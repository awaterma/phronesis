"""Exercise actual subprocess boundaries with synthetic environment variables."""

import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

from mcp_client import Client
from shadow import _direct


class SubprocessIsolation(unittest.TestCase):
    injected = {
        "EXAMPLE_PRIVATE_TOKEN": "synthetic-only",
        "AWS_SECRET_ACCESS_KEY": "synthetic-only",
        "PHRONESIS_RULES": "/synthetic-private/rules",
        "XDG_CONFIG_HOME": "/synthetic-private/config",
        "XDG_DATA_HOME": "/synthetic-private/data",
        "XDG_CACHE_HOME": "/synthetic-private/cache",
        "XDG_STATE_HOME": "/synthetic-private/state",
        "XDG_RUNTIME_DIR": "/synthetic-private/run",
        "TMPDIR": "/synthetic-private/tmp",
        "HOME": "/synthetic-private/home",
        "PATH": "/synthetic-private/bin",
        "PYTHONPATH": "/synthetic-private/python",
    }

    def fixture(self, body):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        root = Path(scratch.name)
        binary = root / "probe"
        binary.write_text(f"#!{sys.executable}\n" + body)
        binary.chmod(0o700)
        work = root / "work"
        work.mkdir()
        return work, binary

    def assert_isolated(self, data):
        allowed = {
            "HOME", "PATH", "LANG", "LC_ALL", "RUST_LOG", "TMPDIR",
            "XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME",
            "XDG_STATE_HOME", "XDG_RUNTIME_DIR", "LC_CTYPE",
            "__CF_USER_TEXT_ENCODING",
        }
        self.assertFalse(set(data["env"]) - allowed)
        self.assertEqual(data["env"]["PATH"], os.defpath)
        for key in (
            "HOME", "TMPDIR", "XDG_CONFIG_HOME", "XDG_DATA_HOME",
            "XDG_CACHE_HOME", "XDG_STATE_HOME", "XDG_RUNTIME_DIR",
        ):
            value = Path(data["env"][key])
            self.assertTrue(value.is_absolute())
            self.assertTrue(value.is_relative_to(Path(data["cwd"])), (key, value))
            self.assertNotIn("synthetic-private", str(value))

    def test_install_process_has_only_local_environment(self):
        work, binary = self.fixture(
            "import json, os\n"
            "from pathlib import Path\n"
            "Path('install-observed.json').write_text(json.dumps("
            "{'env': dict(os.environ), 'cwd': os.getcwd()}))\n"
        )
        with patch.dict(os.environ, self.injected, clear=True):
            Client(binary, work).install(work)
        self.assert_isolated(json.loads((work / "install-observed.json").read_text()))

    def test_server_process_has_only_local_environment(self):
        work, binary = self.fixture(
            "import json, os, sys\n"
            "for line in sys.stdin:\n"
            "    request = json.loads(line)\n"
            "    if 'id' in request:\n"
            "        print(json.dumps({'id': request['id'], 'result': "
            "{'env': dict(os.environ), 'cwd': os.getcwd()}}), flush=True)\n"
        )
        with patch.dict(os.environ, self.injected, clear=True):
            with Client(binary, work) as client:
                data = client.request("probe", {})
        self.assert_isolated(data)

    def test_embedded_process_has_only_local_environment(self):
        work, binary = self.fixture(
            "import json, os, sys\n"
            "json.load(sys.stdin)\n"
            "print(json.dumps({'diagnostics': [], 'verdict': 'allow', 'reasons': [], "
            "'env': dict(os.environ), 'cwd': os.getcwd()}))\n"
        )
        report = {"mcp": {"facts": []}, "decision": {"outcome": "eligible", "reasons": []}}
        with patch.dict(os.environ, self.injected, clear=True):
            _direct(report, binary)
        self.assert_isolated(report["direct"])
        self.assertNotEqual(Path(report["direct"]["cwd"]), Path.cwd())
        self.assertFalse(Path(report["direct"]["cwd"]).exists())


if __name__ == "__main__":
    unittest.main()
