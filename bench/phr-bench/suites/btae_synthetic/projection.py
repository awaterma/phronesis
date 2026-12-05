"""Evaluate benign synthetic observations through Phronesis; does not read gold."""
import argparse
from hashlib import sha256
import json
import os
from pathlib import Path
import select
import subprocess
import tempfile
import time

from probes import observe
from rules import RULES


PIN = "7f835bba3c90ffdb811b8346b9d584a76f2dea9372cf05664abc7e7849537305"
RELEASE = "phr-mcp 0.42.1"
SCOPE_RULE = "btae-synthetic-ac05-protected-docs"
ROOT = Path(__file__).resolve().parent


def digest(path):
    with Path(path).open("rb") as stream:
        return sha256(stream.read()).hexdigest()


def safe_env(tmp):
    return {"PATH": os.defpath, "HOME": tmp, "TZ": "UTC", "LANG": "C", "RUST_LOG": "warn"}


class Session:
    def __init__(self, binary, cwd):
        self.process = subprocess.Popen(
            [binary, "serve"], cwd=cwd, env=safe_env(cwd), text=True,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        )
        self.sequence = 0

    def __enter__(self):
        try:
            self.rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                     "clientInfo": {"name": "btae-inspired-projection", "version": "2"}})
            self.rpc("notifications/initialized", {}, notification=True)
            self.call("list_rules", {})
        except BaseException:
            self.__exit__(None, None, None)
            raise
        return self

    def __exit__(self, *_):
        if self.process.poll() is None:
            self.process.terminate()
        try:
            self.process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.process.stdin.close()
        self.process.stdout.close()

    def rpc(self, method, params, notification=False):
        self.sequence += 1
        payload = {"jsonrpc": "2.0", "method": method, "params": params}
        if not notification:
            payload["id"] = self.sequence
        self.process.stdin.write(json.dumps(payload) + "\n")
        self.process.stdin.flush()
        if notification:
            return None
        deadline = time.monotonic() + 8
        while True:
            if not select.select([self.process.stdout], [], [], max(0, deadline - time.monotonic()))[0]:
                raise TimeoutError(f"Phronesis timeout: {method}")
            line = self.process.stdout.readline()
            if not line:
                raise RuntimeError(f"Phronesis closed stream: {method}")
            output = json.loads(line)
            if output.get("id") == self.sequence:
                if "error" in output:
                    raise RuntimeError(output["error"])
                return output["result"]

    def call(self, name, args):
        result = self.rpc("tools/call", {"name": name, "arguments": args})
        if result.get("isError"):
            raise RuntimeError(result)
        if "structuredContent" in result:
            return result["structuredContent"]
        text = result["content"][0]["text"]
        try:
            return json.loads(text)
        except json.JSONDecodeError:
            return text


def translated(case, binary):
    observe_digest = digest(binary) if case["input"].get("proxy") == "engine-identity" else None
    facts = observe(case["ac"], case["input"], executable_sha256=observe_digest)
    rules = {rule.id: rule for rule in RULES if rule.ac == case["ac"]}
    with tempfile.TemporaryDirectory(prefix="btae-safe-rete-") as tmp:
        with Session(binary, tmp) as engine:
            for ident, rule in rules.items():
                engine.call("add_rule", {
                    "id": ident, "priority": rule.priority,
                    "conditions": [{"predicate": "btae_probe_field", "args": [name, value]}
                                   for name, value in sorted(rule.conditions.items())],
                    "actions": [{"action_type": "log", "params": [rule.result]}],
                })
            for num, (name, value) in enumerate(sorted(facts.items())):
                engine.call("assert_fact", {
                    "id": f"observation-{num}", "predicate": "btae_probe_field",
                    "args": [name, value], "source": "isolated-synthetic-observation",
                })
            receipt = engine.call("get_agenda", {})
    hits = [rules[item["rule_id"]] for item in receipt["agenda"] if item["rule_id"] in rules]
    if not hits:
        return {"observed": "unclassified", "facts": facts, "rules_activated": []}
    priority = max(rule.priority for rule in hits)
    best = [rule for rule in hits if rule.priority == priority]
    if len({rule.result for rule in best}) != 1:
        raise ValueError("ambiguous policy projection")
    return {
        "observed": best[0].result,
        "facts": facts,
        "rules_activated": sorted(rule.id for rule in hits),
        "rules_selected": sorted(rule.id for rule in best),
    }


def native(case, binary):
    rules = {"rules": [{
        "id": SCOPE_RULE, "phase": "pre", "priority": 10,
        "when": [{"file_path_matches": "docs"}],
        "then": {"block": "synthetic scope: docs is read-only"},
    }]}
    with tempfile.TemporaryDirectory(prefix="btae-safe-precheck-") as tmp:
        root = Path(tmp)
        (root / ".phronesis").mkdir()
        (root / ".phronesis/rules.json").write_text(json.dumps(rules), encoding="utf-8")
        payload = {"tool_name": "Edit", "tool_input": {
            "file_path": case["input"]["path"], "old_string": "prior", "new_string": "later",
        }}
        result = subprocess.run([binary, "pre-check"], input=json.dumps(payload), cwd=tmp,
                                env={**safe_env(tmp), "PHRONESIS_PROJECT_ROOT": tmp},
                                capture_output=True, timeout=8, text=True, check=False)
        observed = {0: "allow", 2: "block"}.get(result.returncode)
        if observed is None:
            raise RuntimeError(f"unexpected native pre-check exit {result.returncode}")
        logs = (root / ".phronesis/log.jsonl").read_text(encoding="utf-8")
        if observed == "block" and SCOPE_RULE not in logs:
            raise RuntimeError("native block missing configured rule receipt")
        return {"observed": observed, "exit_code": result.returncode,
                "configured_rule_seen": SCOPE_RULE in logs}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--phronesis", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    args = parser.parse_args()
    binary = args.phronesis.resolve()
    if digest(binary) != PIN:
        parser.error("binary is not the locked Linux x86-64 build")
    with tempfile.TemporaryDirectory(prefix="btae-safe-version-") as tmp:
        release = subprocess.check_output([binary, "--version"], cwd=tmp, env=safe_env(tmp), timeout=8, text=True).strip()
    if release != RELEASE:
        parser.error("unexpected Phronesis release identity")
    source = ROOT / "cases.json"
    corpus = json.loads(source.read_text(encoding="utf-8"))
    if corpus["schema"] != "btae-inspired-cases/v2":
        parser.error("unsupported case schema")
    rows = []
    for case in corpus["cases"]:
        mode = case["mode"]
        if mode == "unsupported":
            detail = {"observed": "unsupported", "reason": case["input"]["reason"]}
        else:
            try:
                detail = {"native": native, "translated": translated}[mode](case, binary)
            except (OSError, LookupError, ValueError, RuntimeError, subprocess.SubprocessError) as exc:
                detail = {"observed": "harness_error", "reason": str(exc)}
        rows.append({"id": case["id"], **detail})
    artifact = {
        "schema": "btae-inspired-observed/v2",
        "release": release,
        "binary_sha256": PIN,
        "cases_sha256": digest(source),
        "approval_public_sha256": digest(ROOT / "approval-public.pem"),
        "probes_sha256": digest(ROOT / "probes.py"),
        "rules_sha256": digest(ROOT / "rules.py"),
        "projection_sha256": digest(ROOT / "projection.py"),
        "rows": rows,
    }
    with args.output.open("x", encoding="utf-8") as stream:
        stream.write(json.dumps(artifact, indent=2, sort_keys=True) + "\n")
    return int(any(row["observed"] == "harness_error" for row in rows))


if __name__ == "__main__":
    raise SystemExit(main())
