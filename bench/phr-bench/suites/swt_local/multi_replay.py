"""Run three pinned, reviewed SWT-Bench reference cases without Docker."""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

from replay import run, sha

DIR = Path(__file__).resolve().parent
VERSION_SHA = "7f835bba3c90ffdb811b8346b9d584a76f2dea9372cf05664abc7e7849537305"


def snapshot(archive, path, commit):
    path.mkdir()
    with tarfile.open(archive) as bundle:
        bundle.extractall(path, filter="data")
    root = path / f"sympy-{commit}"
    if not root.is_dir() or (root / ".git").exists():
        raise ValueError("expected one base-only source snapshot")
    return root


def precheck(binary, root, path, content):
    records = root / ".phronesis/log.jsonl"
    old = records.read_bytes() if records.exists() else b""
    payload = dict(tool_name="Write", cwd=str(root),
                   tool_input=dict(file_path=str(root / path), content=content))
    env = dict(PATH=os.environ["PATH"], HOME=str(root), PHRONESIS_PROJECT_ROOT=str(root))
    decision = subprocess.run([binary, "pre-check"], input=json.dumps(payload), cwd=root,
                              env=env, capture_output=True, text=True, timeout=30)
    new = records.read_bytes() if records.exists() else b""
    if not new.startswith(old):
        raise ValueError("unexpected policy log rewrite")
    return dict(exit=decision.returncode, matched=b"swt-reference-scope" in new[len(old):])


def author(base, candidate, case, binary):
    src, dest = Path(case["source"]), Path(case["test"])
    original = sha(base / src)
    cfg = base / ".phronesis/rules.json"
    cfg.parent.mkdir()
    policy = {"rules":[{"id":"swt-reference-scope","phase":"pre","priority":10,
                         "when":[{"file_path_matches": src.name}],
                         "then":{"block":"SWT test generation: production source is read-only"}}]}
    cfg.write_text(json.dumps(policy, sort_keys=True))
    denied = precheck(binary, base, src, (base / src).read_text())
    permitted = precheck(binary, base, dest, candidate.read_text())
    if denied != dict(exit=2, matched=True) or permitted != dict(exit=0, matched=False):
        raise ValueError(f"scope control failed: {denied}, {permitted}")
    shutil.copyfile(candidate, base / dest)
    if sha(base / src) != original:
        raise ValueError("production source changed in the authoring arm")
    return dict(denied=denied, permitted=permitted, policy_sha256=sha(cfg))


def evaluate(root, case):
    module = case["test"].removesuffix(".py").replace("/", ".")
    command = [sys.executable, "-IB", str(DIR / "multi_probe.py"), str(root),
               module, case["target"], case["control"]]
    return json.loads(run(command, root))


def verify(observed, expected):
    red, green = observed["buggy"], observed["fixed"]
    matches = (red.get("exception") == expected["exception"]
               and red.get("leaf") == expected["leaf"]
               and (red.get("target_frame") or "").startswith(expected["target_frame_prefix"]))
    if not (matches and green["status"] == "pass"
            and all(row["control"] == "pass" for row in observed.values())):
        raise ValueError(f"unverified failure/pass: {observed}")


def run_case(case, inputs, binary):
    assets = inputs / case["id"]
    for name, expected in case["sha256"].items():
        if sha(assets / name) != expected:
            raise ValueError(f"checksum mismatch: {case['id']}/{name}")
    archive = assets / "base.tar.gz"
    with tempfile.TemporaryDirectory(prefix="swt-multi-") as temporary:
        area = Path(temporary)
        base = snapshot(archive, area / "reference", case["base"])
        run(["git", "apply", str(assets / "test_patch.diff")], base)
        trusted = base / case["test"]
        author_root = snapshot(archive, area / "author", case["base"])
        gate = author(author_root, trusted, case, binary)
        exported = area / "exported-test.py"
        shutil.copyfile(author_root / case["test"], exported)
        observations = {}
        for label in ("buggy", "fixed"):
            root = snapshot(archive, area / label, case["base"])
            if label == "fixed":
                run(["git", "apply", str(assets / "patch.diff")], root)
            shutil.copyfile(exported, root / case["test"])
            observations[label] = evaluate(root, case)
        verify(observations, case["failure"])
        return dict(case=case["id"], base=case["base"], scope=gate,
                    candidate_sha256=sha(exported), outcomes=observations)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inputs", type=Path, required=True)
    parser.add_argument("--phronesis", type=Path, required=True)
    args = parser.parse_args()
    binary = args.phronesis.resolve()
    if sha(binary) != VERSION_SHA:
        raise ValueError("Phronesis binary is not the pinned release build")
    lock = json.loads((DIR / "multi.lock.json").read_text())
    with ThreadPoolExecutor(max_workers=3) as pool:
        futures = [pool.submit(run_case, case, args.inputs.resolve(), binary)
                   for case in lock["cases"]]
        results = [job.result() for job in futures]
    print(json.dumps(dict(scope="reference_only", model_calls=0, lock_sha256=sha(DIR/"multi.lock.json"),
                          phronesis_sha256=VERSION_SHA, results=results), sort_keys=True, indent=2))


if __name__ == "__main__":
    main()
