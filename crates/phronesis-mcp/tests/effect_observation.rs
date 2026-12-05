//! Host-owned effect observations over the MCP server.
//!
//! `effect_*` facts say what an external target durably did. A client may
//! not assert them: they enter working memory only through `observe_effect`,
//! which runs an observer the project configured and records what it read.
#![cfg(unix)]

use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};
use tempfile::TempDir;

struct Client {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    fn spawn(root: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_phr-mcp"))
            .arg("serve")
            .env("PHRONESIS_PROJECT_ROOT", root)
            .env("PHRONESIS_NO_ACTION_LOG", "1")
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn server");
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        let mut client = Self {
            child,
            stdin,
            stdout,
            next_id: 0,
        };
        client.call(
            "initialize",
            json!({"protocolVersion": "2024-11-05", "capabilities": {},
                   "clientInfo": {"name": "effect", "version": "0.1"}}),
        );
        writeln!(
            client.stdin,
            "{}",
            json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}})
        )
        .expect("notify");
        client
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next_id += 1;
        let id = self.next_id;
        writeln!(
            self.stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        )
        .expect("write request");
        self.stdin.flush().expect("flush");
        loop {
            let mut line = String::new();
            let read = self.stdout.read_line(&mut line).expect("read response");
            assert!(read > 0, "server closed stdout before answering id {id}");
            let value: Value = serde_json::from_str(&line).expect("JSON-RPC line");
            if value.get("id").and_then(Value::as_u64) == Some(id) {
                return value;
            }
        }
    }

    fn tool(&mut self, name: &str, args: Value) -> Value {
        let reply = self.call("tools/call", json!({"name": name, "arguments": args}));
        let result = &reply["result"];
        assert_eq!(result["isError"], false, "tool {name} failed: {reply}");
        let text = result["content"][0]["text"].as_str().expect("text content");
        serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_string()))
    }

    fn tool_error(&mut self, name: &str, args: Value) -> String {
        let reply = self.call("tools/call", json!({"name": name, "arguments": args}));
        if let Some(message) = reply["error"]["message"].as_str() {
            return message.to_string();
        }
        assert_eq!(
            reply["result"]["isError"], true,
            "expected a failure: {reply}"
        );
        reply["result"]["content"][0]["text"]
            .as_str()
            .expect("error text")
            .to_string()
    }

    fn effect_facts(&mut self) -> Vec<Value> {
        self.tool("list_facts", json!({"predicate": "observed_effect"}))["facts"]
            .as_array()
            .expect("facts array")
            .clone()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A project whose one observer, `store`, replies with whatever the test
/// last wrote, and keeps the request it was sent.
struct Project {
    dir: TempDir,
    script: PathBuf,
}

impl Project {
    fn new(timeout_ms: u64) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let script = dir.path().join("observer.sh");
        std::fs::write(
            &script,
            "cat > \"$0.request\"\n\
             if [ -f \"$0.sleep\" ]; then sleep 5; fi\n\
             cat \"$0.reply\"\n\
             exit \"$(cat \"$0.exit\" 2>/dev/null || echo 0)\"\n",
        )
        .expect("write observer");
        std::fs::create_dir_all(dir.path().join(".phronesis")).expect("state dir");
        std::fs::write(
            dir.path().join(".phronesis/observers.json"),
            json!({"observers": [{"id": "store", "command": ["/bin/sh", script],
                                  "timeout_ms": timeout_ms}]})
            .to_string(),
        )
        .expect("write observers");
        Self { dir, script }
    }

    fn side(&self, suffix: &str) -> PathBuf {
        PathBuf::from(format!("{}.{suffix}", self.script.display()))
    }

    fn reply(&self, body: &str) {
        std::fs::write(self.side("reply"), body).expect("write reply");
    }

    fn client(&self) -> Client {
        Client::spawn(self.dir.path())
    }
}

fn observe(client: &mut Client) -> Value {
    client.tool(
        "observe_effect",
        json!({"observer": "store", "operation": "r1", "binding": "b1"}),
    )
}

#[test]
fn a_client_cannot_assert_the_observation_fact() {
    let project = Project::new(2000);
    let mut client = project.client();
    let message = client.tool_error(
        "assert_fact",
        json!({"id": "forged", "predicate": "observed_effect",
               "args": ["r1", "b1", "committed"], "source": "observer:store"}),
    );
    assert!(message.contains("host-owned"), "{message}");
    assert!(message.contains("observe_effect"), "{message}");
    assert!(client.effect_facts().is_empty());
}

/// Only the one observation predicate is reserved. A project's own
/// vocabulary that happens to begin `effect_` (a game's `effect_applied`)
/// stays assertable.
#[test]
fn a_project_vocabulary_beginning_effect_is_not_reserved() {
    let project = Project::new(2000);
    let mut client = project.client();
    for predicate in ["effect_applied", "effect_expired", "effect_state"] {
        client.tool(
            "assert_fact",
            json!({"id": predicate, "predicate": predicate, "args": ["hero", "bless"]}),
        );
    }
    let held = client.tool("list_facts", json!({"predicate": "effect_applied"}));
    assert_eq!(held["facts"].as_array().map(Vec::len), Some(1), "{held}");
}

#[test]
fn an_observation_is_recorded_as_a_host_fact_with_its_receipt() {
    let project = Project::new(2000);
    project.reply(r#"{"outcome": "committed", "receipt": "rcpt-7"}"#);
    let mut client = project.client();

    let seen = observe(&mut client);
    assert_eq!(seen["state"], "committed");
    assert_eq!(seen["receipt"], "rcpt-7");
    assert_eq!(seen["observer"], "store");

    let facts = client.effect_facts();
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(facts[0]["args"], json!(["r1", "b1", "committed"]));
    assert_eq!(facts[0]["source"], "observer:store");

    let request: Value =
        serde_json::from_str(&std::fs::read_to_string(project.side("request")).expect("request"))
            .expect("request JSON");
    assert_eq!(request, json!({"operation": "r1", "binding": "b1"}));
}

#[test]
fn a_later_observation_replaces_the_earlier_one() {
    let project = Project::new(2000);
    let mut client = project.client();
    project.reply(r#"{"outcome": "no_effect"}"#);
    assert_eq!(observe(&mut client)["state"], "no_effect");
    project.reply(r#"{"outcome": "rejected"}"#);
    assert_eq!(observe(&mut client)["state"], "rejected");

    let facts = client.effect_facts();
    assert_eq!(facts.len(), 1, "{facts:?}");
    assert_eq!(facts[0]["args"], json!(["r1", "b1", "rejected"]));
}

#[test]
fn an_observer_that_cannot_answer_is_unavailable_never_committed() {
    let project = Project::new(2000);
    let mut client = project.client();
    let cases = [
        ("not json", None),
        (r#"{"outcome": "probably"}"#, None),
        (r#"{"outcome": "committed"}"#, None),
        (r#"{"outcome": "committed", "receipt": ""}"#, None),
        (r#"{"outcome": "committed", "receipt": "r"}"#, Some("3")),
    ];
    for (reply, exit) in cases {
        project.reply(reply);
        match exit {
            Some(code) => std::fs::write(project.side("exit"), code).expect("exit"),
            None => {
                let _ = std::fs::remove_file(project.side("exit"));
            }
        }
        let seen = observe(&mut client);
        assert_eq!(seen["state"], "unavailable", "{reply} -> {seen}");
        assert!(seen["receipt"].is_null(), "{seen}");
        assert!(!seen["reason"].as_str().unwrap_or("").is_empty(), "{seen}");
    }
    assert_eq!(
        client.effect_facts()[0]["args"],
        json!(["r1", "b1", "unavailable"])
    );
}

#[test]
fn a_slow_observer_times_out_as_unavailable() {
    let project = Project::new(200);
    project.reply(r#"{"outcome": "committed", "receipt": "late"}"#);
    std::fs::write(project.side("sleep"), "").expect("sleep marker");
    let mut client = project.client();
    let started = std::time::Instant::now();
    let seen = observe(&mut client);
    assert_eq!(seen["state"], "unavailable", "{seen}");
    assert!(started.elapsed() < std::time::Duration::from_secs(4));
}

#[test]
fn an_unconfigured_observer_is_an_error_and_records_nothing() {
    let project = Project::new(2000);
    let mut client = project.client();
    let message = client.tool_error(
        "observe_effect",
        json!({"observer": "elsewhere", "operation": "r1", "binding": "b1"}),
    );
    assert!(message.contains("elsewhere"), "{message}");
    assert!(client.effect_facts().is_empty());
}

#[test]
fn a_rule_joins_the_observation_to_the_approved_operation() {
    let project = Project::new(2000);
    project.reply(r#"{"outcome": "committed", "receipt": "rcpt-7"}"#);
    let mut client = project.client();
    client.tool(
        "add_rule",
        json!({"id": "replay", "priority": 0,
               "conditions": [
                   {"predicate": "approved", "args": ["?operation", "?binding"]},
                   {"predicate": "observed_effect", "args": ["?operation", "?binding", "committed"]}],
               "actions": [{"action_type": "log", "params": ["replay"]}]}),
    );
    client.tool(
        "assert_fact",
        json!({"id": "approval", "predicate": "approved", "args": ["r1", "other-binding"]}),
    );
    observe(&mut client);
    assert_eq!(client.tool("get_agenda", json!({}))["agenda"], json!([]));

    client.tool(
        "assert_fact",
        json!({"id": "approval-exact", "predicate": "approved", "args": ["r1", "b1"]}),
    );
    let agenda = client.tool("get_agenda", json!({}));
    assert_eq!(agenda["agenda"][0]["rule_id"], "replay", "{agenda}");
}
