//! A rule added through MCP is autosaved; the next tool call must not lose
//! the matches of facts asserted in between.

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
                "clientInfo": {"name":"autosave-activations-test","version":"0.1"}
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

fn add_ready_rule(client: &mut Client, id: &str) {
    client.tool(
        "add_rule",
        serde_json::json!({
            "id": id, "priority": 5,
            "conditions":[{"predicate":"status", "args":["ready"]}],
            "actions":[{"action_type":"constraint_warning", "params":[id]}]
        }),
    );
}

#[test]
fn a_fact_asserted_after_an_autosaved_rule_fires_it_on_the_first_fire() {
    let root = tempfile::tempdir().expect("project tempdir");
    let mut client = Client::spawn(root.path());
    add_ready_rule(&mut client, "warn-ready");
    client.tool(
        "assert_fact",
        serde_json::json!({"id":"ready", "predicate":"status", "args":["ready"]}),
    );
    let fired = client.tool("fire_rules", serde_json::json!({}));
    assert_eq!(
        fired["actions_fired"], 1,
        "first fire lost the match: {fired}"
    );
    client.finish();
}

#[test]
fn adding_a_second_rule_keeps_the_first_rules_pending_activation() {
    let root = tempfile::tempdir().expect("project tempdir");
    let mut client = Client::spawn(root.path());
    add_ready_rule(&mut client, "first");
    client.tool("fire_rules", serde_json::json!({}));
    client.tool(
        "assert_fact",
        serde_json::json!({"id":"ready", "predicate":"status", "args":["ready"]}),
    );
    client.tool(
        "add_rule",
        serde_json::json!({
            "id":"unrelated", "priority":1,
            "conditions":[{"predicate":"other", "args":["x"]}],
            "actions":[{"action_type":"constraint_warning", "params":["unrelated"]}]
        }),
    );
    let fired = client.tool("fire_rules", serde_json::json!({}));
    assert_eq!(
        fired["actions_fired"], 1,
        "an unrelated add dropped the match: {fired}"
    );
    client.finish();
}

#[test]
fn an_unchanged_rule_does_not_fire_twice_for_the_same_fact() {
    let root = tempfile::tempdir().expect("project tempdir");
    let mut client = Client::spawn(root.path());
    add_ready_rule(&mut client, "first");
    client.tool(
        "assert_fact",
        serde_json::json!({"id":"ready", "predicate":"status", "args":["ready"]}),
    );
    client.tool("fire_rules", serde_json::json!({}));
    add_ready_rule(&mut client, "second");
    let fired = client.tool("fire_rules", serde_json::json!({}));
    let again: Vec<&str> = fired["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|action| action["params"][0].as_str())
        .filter(|id| *id == "first")
        .collect();
    assert!(again.is_empty(), "the unchanged rule fired again: {fired}");
    client.finish();
}
