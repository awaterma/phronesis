"""A single isolated stdio Phronesis MCP session."""
import json
import os
from pathlib import Path
import subprocess
import tempfile


class MCP:
    def __enter__(self):
        self.root = tempfile.TemporaryDirectory(prefix="phr-acac-no-effects-")
        binary = Path(os.environ.get("PHR_MCP", Path(__file__).parent / ".runtime/phr-mcp")).resolve()
        self.process = subprocess.Popen([str(binary), "serve"], cwd=self.root.name,
                                        env={"PATH": "/usr/bin:/bin", "HOME": self.root.name},
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        text=True)
        self.serial = 0
        self.rpc("initialize", {"protocolVersion": "2025-03-26", "capabilities": {},
                                "clientInfo": {"name": "phr-acac-projection", "version": "0.1"}})
        self.rpc("notifications/initialized", {}, notification=True)
        return self

    def __exit__(self, exc_type, exc, tb):
        self.process.terminate()
        try:
            self.process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.process.stdin.close()
        self.process.stdout.close()
        self.root.cleanup()

    def rpc(self, method, params, *, notification=False):
        self.serial += 1
        req = {"jsonrpc": "2.0", "method": method, "params": params}
        if not notification:
            req["id"] = self.serial
        self.process.stdin.write(json.dumps(req) + "\n")
        self.process.stdin.flush()
        if notification:
            return None
        while line := self.process.stdout.readline():
            response = json.loads(line)
            if response.get("id") != self.serial:
                continue
            if "error" in response:
                raise RuntimeError(response["error"])
            return response["result"]
        raise RuntimeError("Phronesis closed the protocol stream")

    def call(self, name, arguments):
        result = self.rpc("tools/call", {"name": name, "arguments": arguments})
        if result.get("isError"):
            raise RuntimeError(result)
        if "structuredContent" in result:
            return result["structuredContent"]
        raw = result["content"][0]["text"]
        try:
            return json.loads(raw)
        except ValueError:
            return raw

    def rule(self, ident, conditions, category, *params):
        return self.call("add_rule", {"id": ident, "priority": 0,
            "conditions": [{"predicate": pred, "args": list(args)} for pred, *args in conditions],
            "actions": [{"action_type": category, "params": list(params)}]})

    def fact(self, ident, predicate, *args):
        return self.call("assert_fact", {"id": ident, "predicate": predicate,
                                        "args": list(args), "source": "official-synthetic-input"})

    def fire(self):
        return self.call("fire_rules", {})
