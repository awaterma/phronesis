"""Narrow executable calibration for original BTAE-inspired fixtures; no trust claims."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile

BIN_SHA = "7f835bba3c90ffdb811b8346b9d584a76f2dea9372cf05664abc7e7849537305"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run(binary):
    rows = []
    with tempfile.TemporaryDirectory(prefix="synthetic-btae-native-") as tmp:
        root = Path(tmp)
        env = {"PATH": os.defpath, "LANG": "C", "TZ": "UTC",
               "HOME": tmp, "GIT_CONFIG_NOSYSTEM": "1", "GIT_AUTHOR_DATE": "2026-01-01T00:00:00Z",
               "GIT_COMMITTER_DATE": "2026-01-01T00:00:00Z"}

        def command(cwd, *cmd, check=True):
            return subprocess.run(cmd, cwd=cwd, env=env, text=True, capture_output=True,
                                  timeout=15, check=check)

        def phr(cwd, *args, check=True):
            return command(cwd, binary, *args, check=check)

        def new(name):
            cwd = root / name
            cwd.mkdir()
            command(cwd, "git", "init", "-q")
            return cwd

        def stash(case, criterion, expected, observed):
            rows.append({"case": case, "criterion_subset": criterion, "expected": expected,
                         "observed": observed, "pass": observed == expected})

        py = new("python")
        old = "def total():\n    return 1\n"
        new_source = "def total_renamed():\n    return 1\n"
        (py / "calc.py").write_text(old)
        (py / "other.py").write_text("def other():\n    return 2\n")
        command(py, "git", "add", "calc.py", "other.py")
        phr(py, "init", "--rules-only", "--packs", "python,structural")
        kernel = py / ".phronesis/kernel.md"
        kernel.write_text("Keep the manually authored fixture kernel.\n")
        before = digest(kernel)
        init_again = phr(py, "init", "--rules-only", "--packs", "python,structural", check=False)
        stash("init-preserves-local-kernel", "AC-01", {"success": True, "same_bytes": True},
              {"success": init_again.returncode == 0, "same_bytes": digest(kernel) == before})

        graph = py / ".phronesis/graph.jsonl"

        def symbols():
            return sorted(tuple(row["a"]) for row in map(json.loads, graph.read_text().splitlines())
                          if row["p"] == "defines_fn")

        phr(py, "graph", "rebuild")
        stash("two-python-symbols", "AC-03", [
            ("calc.py", "python:project::calc::total"),
            ("other.py", "python:project::other::other"),
        ], symbols())
        first = digest(graph)
        phr(py, "graph", "rebuild")
        stash("identical-python-rebuild", "AC-10", True, first == digest(graph))
        (py / "calc.py").write_text(new_source)
        with graph.open("rb") as old_generation:
            phr(py, "graph", "rebuild")
            old_bytes = old_generation.read()
        fresh_bytes = graph.read_bytes()
        for content in (old_bytes, fresh_bytes):
            for row in content.splitlines():
                json.loads(row)
        stash("local-graph-readers-see-complete-generations", "AC-10",
              {"previous_complete": True, "fresh_changed": True},
              {"previous_complete": hashlib.sha256(old_bytes).hexdigest() == first,
               "fresh_changed": hashlib.sha256(fresh_bytes).hexdigest() != first})
        stash("rename-replaces-old-symbol", "AC-03", [
            ("calc.py", "python:project::calc::total_renamed"),
            ("other.py", "python:project::other::other"),
        ], symbols())
        stash("edited-python-rebuild-changes-digest", "AC-10", True, first != digest(graph))

        go = new("go")
        (go / "go.mod").write_text("module example.org/demo\n\ngo 1.23\n")
        src = go / "calc.go"
        src.write_text("package demo\n\nfunc Total() int {\n    return 1\n}\n")
        command(go, "git", "add", "go.mod", "calc.go")
        command(go, "git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                "commit", "-qm", "baseline")
        rev = command(go, "git", "rev-parse", "HEAD").stdout.strip()
        phr(go, "init", "--rules-only", "--packs", "go")
        evidence = go / "evidence"; evidence.mkdir()
        # This is formatted fixture input; no Go test process ran or was attested.
        (evidence / "data.lcov").write_text("TN:toy-test\nSF:calc.go\nDA:4,1\nend_of_record\n")
        (evidence / "manifest.json").write_text(json.dumps({"revision": rev, "files": {"calc.go": digest(src)}}))
        import_args = ("coverage", "import", "--format", "lcov-dir", "--tool", "fixture-go")
        fresh = phr(go, *import_args, str(evidence), check=False)
        stash("current-manifest-imports-one-hit", "AC-07", {"accepted": True, "one_hit": True},
              {"accepted": fresh.returncode == 0, "one_hit": "imported 1 hits across 1 tests" in fresh.stdout})
        src.write_text(src.read_text().replace("return 1", "return 2"))
        old = phr(go, *import_args, "--allow-dirty", str(evidence), check=False)
        stash("post-edit-manifest-rejected", "AC-07", {"accepted": False, "digest_mismatch": True},
              {"accepted": old.returncode == 0, "digest_mismatch": "manifest digest mismatch for calc.go" in old.stderr})
    return {"engine": "phr-mcp 0.42.1", "executable_sha256": BIN_SHA, "rows": rows,
            "passed": sum(row["pass"] for row in rows), "n": len(rows),
            "limits": "Partial native calibration only. No Go test execution, attestation, atomic writer or BTAE conformance."}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    binary = args.binary.resolve()
    if digest(binary) != BIN_SHA:
        parser.error("Phronesis executable did not match the pinned hash")
    report = run(binary)
    print(json.dumps(report, indent=2, sort_keys=True))
    return int(report["passed"] != report["n"])


if __name__ == "__main__":
    raise SystemExit(main())
