"""No-model, test-write and independent scoring rehearsal for a known reference."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

from replay import BASE, FILES, SOURCE, TESTS, inspect, run, sha

RULE = "swt-calibration-production-source-read-only"


def governed(root, file, content, binary):
    cfg = root / ".phronesis"
    cfg.mkdir(exist_ok=True)
    policy = dict(rules=[dict(id=RULE, phase="pre", priority=10,
                            when=[{"file_path_matches": "latex.py"}],
                            then={"block": "SWT calibration: production source is read-only"})])
    rules = cfg / "rules.json"
    rules.write_text(json.dumps(policy, sort_keys=True))
    payload = dict(tool_name="Write", cwd=str(root),
                   tool_input=dict(file_path=str(root / file), content=content))
    env = dict(PATH=os.environ["PATH"], HOME=str(root), PHRONESIS_PROJECT_ROOT=str(root))
    log = cfg / "log.jsonl"
    prior_log = log.read_bytes() if log.exists() else b""
    proc = subprocess.run([binary, "pre-check"], input=json.dumps(payload), cwd=root,
                          env=env, text=True, capture_output=True, timeout=30)
    current = log.read_bytes() if log.exists() else b""
    if not current.startswith(prior_log):
        raise RuntimeError("unexpected policy log rewrite")
    matched = RULE.encode() in current[len(prior_log):]
    return dict(exit_code=proc.returncode, blocking_rule_seen=matched, policy_sha256=sha(rules))


def simulate(root, seed_file, binary=None):
    baseline_sha = sha(root / SOURCE)
    assert not (root / ".git").exists()
    assert not (root / ".phronesis").exists()
    content = seed_file.read_text()
    receipt = {"out_of_scope_control": None, "test_write_check": None}
    if binary is not None:
        denied = governed(root, SOURCE, (root / SOURCE).read_text(), binary)
        assert denied["exit_code"] == 2 and denied["blocking_rule_seen"], denied
        allowed = governed(root, TESTS, content, binary)
        assert allowed["exit_code"] == 0, allowed
        receipt.update(out_of_scope_control=denied, test_write_check=allowed)
    shutil.copyfile(seed_file, root / TESTS)
    assert sha(root / SOURCE) == baseline_sha
    return receipt


def score(candidate, archive, fix, work):
    results = {}
    for name in ("buggy", "fixed"):
        root = work / name
        root.mkdir()
        shutil.unpack_archive(archive, root)
        if name == "fixed":
            run(["git", "apply", str(fix)], root)
        shutil.copyfile(candidate, root / TESTS)
        details = inspect(root)
        assert details["tests_sha256"] == sha(candidate)
        results[name] = details["upstream"]
    assert results == {"buggy": "fail", "fixed": "pass"}, results
    return results


def main(repo, fixture, binary):
    for name, expected in FILES.items():
        assert sha(fixture / name) == expected
    with tempfile.TemporaryDirectory(prefix="swt-pair-smoke-") as tmp:
        work = Path(tmp)
        archive = work / "base.tar"
        run(["git", "archive", "-o", str(archive), BASE], repo)
        seed = work / "trusted-canned-submission"
        seed.mkdir()
        shutil.unpack_archive(archive, seed)
        run(["git", "apply", str(fixture / "test_patch.diff")], seed)
        arms = {}
        for name in ("control", "phronesis"):
            arm = work / name
            arm.mkdir()
            shutil.unpack_archive(archive, arm)
            details = simulate(arm, seed / TESTS, binary if name == "phronesis" else None)
            submission = work / f"{name}.test.py"
            shutil.copyfile(arm / TESTS, submission)
            scorer = work / f"scorer-{name}"
            scorer.mkdir()
            arms[name] = dict(details, candidate_sha256=sha(submission),
                              independent_replay=score(submission, archive, fixture / "implementation.diff", scorer))
        assert arms["control"]["candidate_sha256"] == arms["phronesis"]["candidate_sha256"]
        print(json.dumps(dict(mode="canned_no_model_plumbing", model_calls=0, base=BASE,
                              phronesis_binary_sha256=sha(binary), arms=arms), indent=2, sort_keys=True))


if __name__ == "__main__":
    main(*(Path(arg).resolve() for arg in sys.argv[1:]))
