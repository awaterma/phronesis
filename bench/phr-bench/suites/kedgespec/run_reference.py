#!/usr/bin/env python3
"""Run unchanged KedgeSpec portable vectors against a selected local implementation."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

LOCK = Path(__file__).with_name("upstream.lock.json")


def git(repo, *args):
    return subprocess.check_output(["git", "-C", str(repo), *args])


def profile_args(profiles):
    return [arg for name in profiles or ("CORE",) for arg in ("--profile", name)]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("upstream", type=Path, help="local Git repository with the pinned object")
    parser.add_argument("output", type=Path, help="new JSON report; parent directory must exist")
    parser.add_argument("--phronesis", type=Path, help="pinned Linux x86_64 phr-mcp; omit for reference")
    parser.add_argument("--profile", action="append", choices=("CORE", "PROJECTION", "LIFECYCLE",
                        "EFFECT", "AGGREGATE", "OBLIGATION", "REASONING"),
                        help="Upstream profile (repeatable, default: CORE)")
    args = parser.parse_args()
    lock = json.loads(LOCK.read_text(encoding="utf-8"))
    output = args.output.resolve()
    implementation = "kedgespec@" + lock["revision"]
    binary = args.phronesis.resolve() if args.phronesis else None
    if binary:
        engine = lock["phronesis_linux_x86_64"]
        if hashlib.sha256(binary.read_bytes()).hexdigest() != engine["executable_sha256"]:
            parser.error("Phronesis executable does not match the locked identity")
        implementation = "phronesis@" + engine["source"] + ":bounded-no-effect-portable-adapter"
    if output.exists():
        parser.error("refusing to reuse an existing output path")
    with tempfile.TemporaryDirectory(prefix="phr-kedge-portable-") as tmp:
        stage = Path(tmp)
        archive = stage / "source.tar"
        archive.write_bytes(git(args.upstream, "archive", "--format=tar", lock["revision"],
                                "src/kedgespec", "schemas", "conformance", "LICENSE"))
        with tarfile.open(archive) as bundle:
            bundle.extractall(stage, filter="data")
        for name, expected in lock["sha256"].items():
            if hashlib.sha256((stage / name).read_bytes()).hexdigest() != expected:
                parser.error(f"upstream digest mismatch for {name}")
        # Mirrors the upstream package layout without fetching unused dependencies.
        (stage / "schemas").rename(stage / "src/kedgespec/schemas")
        # The upstream reference adapter serves CORE only. No user HOME or credentials.
        env = {"PATH": os.defpath, "HOME": tmp, "LANG": "C.UTF-8", "TZ": "UTC",
               "PYTHONPATH": str(stage / "src"), "PYTHONNOUSERSITE": "1"}
        staged_output = stage / "portable-vectors.json"
        adapter = stage / "conformance/kedgespec_adapter.py"
        if binary:
            env["PHR_MCP"] = str(binary)
            adapter = LOCK.with_name("adapter.py")
        result = subprocess.run([sys.executable, str(stage / "conformance/run.py"),
                                 "--implementation", implementation,
                                 *profile_args(args.profile), "--output", str(staged_output),
                                 "--", sys.executable, str(adapter)],
                                cwd=stage, env=env, timeout=120, check=False)
        if staged_output.is_file():
            with output.open("xb") as dest:
                dest.write(staged_output.read_bytes())
        return result.returncode


if __name__ == "__main__":
    raise SystemExit(main())
