"""One short-lived MCP server per fact snapshot. No project policy edits."""

import json
import os
import select
import shutil
import subprocess
from pathlib import Path
from time import monotonic


def isolated_env(root):
    """Run local evaluators without inheriting caller credentials or settings."""
    root = Path(root).resolve()
    home = root / ".local-home"
    tmp = root / ".local-tmp"
    paths = {
        "HOME": home,
        "TMPDIR": tmp,
        "XDG_CONFIG_HOME": home / "config",
        "XDG_DATA_HOME": home / "data",
        "XDG_CACHE_HOME": home / "cache",
        "XDG_STATE_HOME": home / "state",
        "XDG_RUNTIME_DIR": home / "run",
    }
    for path in paths.values():
        path.mkdir(mode=0o700, parents=True, exist_ok=True)
    return {
        "PATH": os.defpath,
        "LANG": "C",
        "LC_ALL": "C",
        "RUST_LOG": "error",
        **{name: str(path) for name, path in paths.items()},
    }


class Client:
    def __init__(self, binary, root):
        executable = shutil.which(str(binary))
        if not executable:
            raise FileNotFoundError("supply a local phr-mcp binary")
        self.binary = Path(executable).resolve()
        self.root = Path(root).resolve()
        self.env = isolated_env(self.root)
        self.seq = 0
        self.transcript = []

    def install(self, pack):
        result = subprocess.run(
            [self.binary, "pack", "install", Path(pack).resolve()],
            cwd=self.root,
            env=self.env,
            capture_output=True,
            timeout=30,
        )
        if result.returncode:
            raise RuntimeError("pack install: " + result.stderr.decode(errors="replace")[:1400])

    def __enter__(self):
        self.process = subprocess.Popen(
            [self.binary, "serve"],
            cwd=self.root,
            env=self.env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            bufsize=0,
        )
        try:
            self.request(
                "initialize",
                {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {},
                    "clientInfo": {"name": "local-evidence", "version": "1"},
                },
            )
            self.send({"method": "notifications/initialized", "params": {}})
            return self
        except BaseException:
            self.close()
            raise

    def send(self, part):
        payload = {"jsonrpc": "2.0", **part}
        self.transcript.append({"request": payload})
        self.process.stdin.write((json.dumps(payload) + "\n").encode())

    def request(self, method, params):
        self.seq += 1
        self.send({"id": self.seq, "method": method, "params": params})
        limit = monotonic() + 30
        data = b""
        while len(data) < 8 * 1024**2:
            ready, _, _ = select.select([self.process.stdout], [], [], max(0, limit - monotonic()))
            if not ready:
                raise TimeoutError(f"MCP timed out during {method}")
            chunk = os.read(self.process.stdout.fileno(), 65536)
            if not chunk:
                raise RuntimeError(f"MCP stopped during {method}")
            data += chunk
            while b"\n" in data:
                line, data = data.split(b"\n", 1)
                reply = json.loads(line)
                if "id" not in reply:
                    continue
                if reply["id"] != self.seq or reply.get("error"):
                    raise RuntimeError(f"MCP error: {str(reply)[:1000]}")
                self.transcript[-1]["reply"] = reply
                return reply["result"]
        raise RuntimeError("MCP response too large")

    def call(self, name, **kwargs):
        result = self.request("tools/call", {"name": name, "arguments": kwargs})
        if result.get("isError"):
            raise RuntimeError(f"{name} failed: {str(result)[:1200]}")
        if "structuredContent" in result:
            return result["structuredContent"]
        value = result["content"][0]["text"]
        return value if name in {"assert_fact", "check_constraints"} else json.loads(value)

    def close(self):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        finally:
            self.process.stdout.close()

    def __exit__(self, *args):
        self.close()
