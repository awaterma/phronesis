//! What a caller can see of `__script__` guards through the MCP tools.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

struct Client {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    id: u64,
}

impl Client {
    fn spawn(root: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .arg("serve")
            .env("PHRONESIS_PROJECT_ROOT", root)
            .env_remove("PHRONESIS_NO_AUTOPERSIST")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn MCP server");
        let mut client = Self {
            stdin: child.stdin.take(),
            stdout: BufReader::new(child.stdout.take().expect("server stdout")),
            child,
            id: 0,
        };
        client.request(
            "initialize",
            serde_json::json!({
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name":"guard-surface-test","version":"0.1"}
            }),
        );
        client.notify("notifications/initialized", serde_json::json!({}));
        client
    }

    fn send(&mut self, message: serde_json::Value) {
        let stdin = self.stdin.as_mut().expect("server stdin open");
        writeln!(stdin, "{message}").expect("write MCP message");
        stdin.flush().expect("flush MCP message");
    }

    fn request(&mut self, method: &str, params: serde_json::Value) -> serde_json::Value {
        self.id += 1;
        let id = self.id;
        self.send(serde_json::json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params}));
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read MCP response");
        serde_json::from_str(&line).expect("valid MCP response")
    }

    fn notify(&mut self, method: &str, params: serde_json::Value) {
        self.send(serde_json::json!({"jsonrpc":"2.0", "method":method, "params":params}));
    }

    fn tool(&mut self, name: &str, arguments: serde_json::Value) -> serde_json::Value {
        let response = self.request(
            "tools/call",
            serde_json::json!({"name":name, "arguments":arguments}),
        );
        let text = response["result"]["content"][0]["text"]
            .as_str()
            .expect("tool text");
        serde_json::from_str(text).unwrap_or_else(|_| serde_json::Value::String(text.to_owned()))
    }

    fn finish(mut self) {
        drop(self.stdin.take());
        let mut stdout = self.stdout;
        let drain = std::thread::spawn(move || {
            let mut remaining = String::new();
            stdout
                .read_to_string(&mut remaining)
                .expect("drain server stdout");
            remaining
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => {
                    let _ = self.child.kill();
                    let _ = self.child.wait();
                    let _ = drain.join();
                    panic!("poll MCP server exit: {error}");
                }
            }
            if std::time::Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                let _ = drain.join();
                panic!("MCP server did not exit within 10 seconds after stdin EOF");
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        };
        let remaining = drain.join().expect("stdout drain thread");
        assert!(
            status.success(),
            "server exited with {status}; trailing output: {remaining}"
        );
    }
}

fn guarded_rule(client: &mut Client, id: &str, script: &str) {
    client.tool(
        "add_rule",
        serde_json::json!({
            "id": id, "priority": 0,
            "conditions":[
                {"predicate":"status", "args":["?s"]},
                {"predicate":"__script__", "args":[], "script": script}
            ],
            "actions":[{"action_type":"log", "params":[id]}]
        }),
    );
}

fn agenda_ids(client: &mut Client) -> Vec<String> {
    client.tool("get_agenda", serde_json::json!({}))["agenda"]
        .as_array()
        .expect("agenda array")
        .iter()
        .map(|item| item["rule_id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

#[test]
fn get_agenda_leaves_out_an_activation_whose_guard_is_false() {
    let root = tempfile::tempdir().expect("project tempdir");
    let mut client = Client::spawn(root.path());
    guarded_rule(&mut client, "passes", "true");
    guarded_rule(&mut client, "refuses", "false");
    client.tool(
        "assert_fact",
        serde_json::json!({"id":"ready", "predicate":"status", "args":["ready"]}),
    );
    assert_eq!(agenda_ids(&mut client), vec!["passes".to_owned()]);
    client.finish();
}

#[test]
fn fire_rules_names_every_rule_that_fired_on_a_guard_error() {
    let root = tempfile::tempdir().expect("project tempdir");
    let mut client = Client::spawn(root.path());
    guarded_rule(&mut client, "passes", "true");
    guarded_rule(&mut client, "broken", "no_such_function()");
    client.tool(
        "assert_fact",
        serde_json::json!({"id":"ready", "predicate":"status", "args":["ready"]}),
    );
    let fired = client.tool("fire_rules", serde_json::json!({}));
    let errors = fired["guard_errors"]
        .as_array()
        .expect("guard_errors array");
    assert_eq!(errors.len(), 1, "{fired}");
    assert_eq!(errors[0]["rule_id"], "broken");
    assert!(errors[0]["error"].as_str().is_some_and(|e| !e.is_empty()));
    client.finish();
}

#[test]
fn fire_rules_reports_no_guard_errors_when_every_guard_evaluates() {
    let root = tempfile::tempdir().expect("project tempdir");
    let mut client = Client::spawn(root.path());
    guarded_rule(&mut client, "passes", "true");
    client.tool(
        "assert_fact",
        serde_json::json!({"id":"ready", "predicate":"status", "args":["ready"]}),
    );
    let fired = client.tool("fire_rules", serde_json::json!({}));
    assert_eq!(fired["guard_errors"], serde_json::json!([]), "{fired}");
    client.finish();
}
