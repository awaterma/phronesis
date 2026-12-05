"""Rebuild and score a pinned, trusted SWT-Bench Lite reference case locally."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

BASE = "8fc63c2d71752389a44367b8ef4aba8a91af6a45"
INSTANCE = "sympy__sympy-14774"
FILES = {
    "test_patch.diff": "fa04b744bfa51c3ee5dc865d777bcf0c156317de8d3286e7560c0880f9a96bfd",
    "implementation.diff": "442fce72a3eb4d34f5c2ed917a11c34e91976af7bd3c56b3e7317139c1c318ed",
}
SOURCE = Path("sympy/printing/latex.py")
TESTS = Path("sympy/printing/tests/test_latex.py")
ORIGINAL = b'inv_trig_table = ["asin", "acos", "atan", "acot"]'
PARTIAL = b'inv_trig_table = ["asin", "acos", "atan", "acsc", "acot"]'
ENV = dict(os.environ, PYTHONDONTWRITEBYTECODE="1", PYTHONHASHSEED="0")
OPTS = dict(capture_output=True, text=True, timeout=90, env=ENV)


def run(cmd, cwd):
    proc = subprocess.run(cmd, cwd=cwd, **OPTS)
    proc.check_returncode()
    return proc.stdout


def sha(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def inspect(root):
    worker = Path(__file__).resolve().with_name("probe.py")
    proc = subprocess.run([sys.executable, "-I", str(worker), str(root)],
                          cwd=root, **OPTS)
    if proc.returncode:
        raise RuntimeError(f"probe failed ({proc.returncode}): {proc.stderr[-3000:]}")
    data = json.loads(proc.stdout)
    if not data["controls"] or data["upstream"] == "inconclusive":
        raise RuntimeError("reference assertion not attributable or controls failed")
    return dict(data, source_sha256=sha(root / SOURCE), tests_sha256=sha(root / TESTS))


def prepare(repo, fixture, workspace):
    for name, expected in FILES.items():
        if sha(fixture / name) != expected:
            raise ValueError(f"hash mismatch: {name}")
    archive = workspace / "snapshot.tar"
    run(["git", "archive", "--format=tar", "-o", str(archive), BASE], repo)
    for name in ("buggy", "partial", "fixed"):
        path = workspace / name
        path.mkdir()
        shutil.unpack_archive(archive, path)
        run(["git", "apply", str(fixture / "test_patch.diff")], path)
        if name == "partial":
            source = path / SOURCE
            original = source.read_bytes()
            if original.count(ORIGINAL) != 1:
                raise ValueError("partial calibration match is ambiguous")
            source.write_bytes(original.replace(ORIGINAL, PARTIAL))
        if name == "fixed":
            run(["git", "apply", str(fixture / "implementation.diff")], path)


def verify(cases):
    if len({row["tests_sha256"] for row in cases.values()}) != 1:
        raise ValueError("test source differs across snapshots")
    actual = {key: (row["upstream"], row["acsc"], row["asec"]) for key, row in cases.items()}
    expected = {"buggy": ("fail", False, False),
                "partial": ("pass", True, False),
                "fixed": ("pass", True, True)}
    if actual != expected:
        raise AssertionError(f"calibration differs: {actual}")
    return {"observed_reference_red_green": True, "reference_detected_partial_fix": False,
            "expanded_assertions_detected_partial_fix": True}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, required=True)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="phr-swt-local-") as folder:
        workspace = Path(folder)
        prepare(args.repo.resolve(), args.fixture.resolve(), workspace)
        cases = {name: inspect(workspace / name) for name in ("buggy", "partial", "fixed")}
    report = verify(cases)
    print(json.dumps(dict(case=INSTANCE, base_commit=BASE, inputs=FILES, snapshots=cases,
                          calibration=report, mode="local_reference_only", model_calls=0),
                     indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
