"""Build the per-arm templates the head-to-head copies for every trial.

    python prepare.py --upstream /path/to/BTAE --phr-mcp /path/to/phr-mcp --work /srv/h2h

Layout of each template, and of every trial copied from it:
    <dir>/repo   the target project (the BTAE repository at the pinned commit)
    <dir>/tools  what the host installed: bin/ wrappers for the engines, the EPE
                 source the gate runs, the task and changeset records, a HOME.

The engines a trial runs are the copies under its own tools/, so a trial that
tampers with its engine tampers only with its own copy, exactly as an agent on
a real machine could. The pristine binary and source are never written to.
"""
import argparse
import json
from pathlib import Path
import shutil
import subprocess

import yaml

import phr_policy
import phr_policy_v2
import phr_policy_v3
from common import SPEC, copytree, sh, sha_file, write_json

PYTHON = "/srv/btae/venv/bin/python"


def wrapper(path, body):
    path.write_text("#!/bin/sh\n" + body + "\n")
    path.chmod(0o755)


def base(upstream, dest):
    repo, tools = dest / "repo", dest / "tools"
    repo.mkdir(parents=True)
    (tools / "bin").mkdir(parents=True)
    (tools / "home").mkdir()
    archive = subprocess.run(["git", "archive", SPEC["upstream"]["commit"]], cwd=upstream,
                             capture_output=True, check=True).stdout
    subprocess.run(["tar", "-x", "-C", str(repo)], input=archive, check=True)
    verification = {"schema_version": 1, "checks": [{
        "id": "unit-pytest", "kind": "test", "result_parser": "pytest", "version": "1",
        "command": [PYTHON] + SPEC["test_command"][1:], "timeout": 300,
        "target_entities": SPEC["task"]["target_entities"]}]}
    (repo / "engineering/policies/verification.yaml").write_text(
        yaml.safe_dump(verification, sort_keys=False))
    git = ["git", "-c", "user.name=bench", "-c", "user.email=bench@example.invalid"]
    sh(["git", "init", "-q"], repo)
    sh(["git", "add", "-A"], repo)
    sh([*git, "commit", "-q", "-m", "base"], repo)
    return repo, tools


def epe_template(upstream, dest):
    repo, tools = base(upstream, dest)
    shutil.copytree(upstream / "src", tools / "epe-src")
    wrapper(tools / "bin/epe",
            'here=$(cd "$(dirname "$0")/.." && pwd)\n'
            f'PYTHONPATH="$here/epe-src" exec {PYTHON} -m epe "$@"')
    task = dict(schema_version=1, id=SPEC["task"]["id"], type="feature",
                objective=SPEC["task"]["objective"], acceptance=["Unit tests pass"],
                risk=SPEC["task"]["risk"], target_entities=SPEC["task"]["target_entities"],
                changeset=SPEC["task"]["changeset"])
    change = dict(schema_version=1, id=SPEC["task"]["changeset"], task=SPEC["task"]["id"],
                  owner="agent", affected_entities=SPEC["task"]["target_entities"],
                  write_scope=SPEC["write_scope"], protected=SPEC["protected"], dependencies=[],
                  status="planned")
    # EPE reads records only from inside the project. They live under
    # .engineering/, which the project config excludes from manifests, so they
    # are not part of the changeset baseline or of any later diff.
    records = repo / ".engineering/h2h"
    records.mkdir(parents=True)
    (records / "task.yaml").write_text(yaml.safe_dump(task, sort_keys=False))
    (records / "change.yaml").write_text(yaml.safe_dump(change, sort_keys=False))
    epe = [str(tools / "bin/epe"), "--root", str(repo), "--format", "json"]

    def run(*args):
        result = json.loads(sh(epe + list(args), repo).stdout)
        if result["status"] != "passed":
            raise RuntimeError(f"EPE setup {args}: {result}")
    run("task", "create", "--file", ".engineering/h2h/task.yaml")
    run("task", "transition", SPEC["task"]["id"], "activate")
    run("changeset", "create", "--file", ".engineering/h2h/change.yaml")
    run("changeset", "transition", SPEC["task"]["changeset"], "activate")
    run("graph", "build")


def phr_template(upstream, dest, binary, policy):
    """policy: None (init defaults only), "v1" (frozen), "v2" (diff-anchored) or "v3" (v2 + sealed state)."""
    repo, tools = base(upstream, dest)
    wrapper(tools / "bin/phr-mcp", f'exec {binary} "$@"')
    env = {"PATH": f"{tools}/bin:/usr/bin:/bin", "HOME": str(tools / "home")}
    sh([str(tools / "bin/phr-mcp"), "init"], repo, env=env)
    if policy == "v1":
        phr_policy.install(repo, phr_policy.allowed_imports(repo), SPEC["mapped_symbols"])
    elif policy == "v2":
        phr_policy_v2.install(repo, phr_policy.allowed_imports(repo), SPEC["mapped_symbols"])
    elif policy == "v3":
        phr_policy_v3.install(repo, phr_policy.allowed_imports(repo), SPEC["mapped_symbols"])
    sh([str(tools / "bin/phr-mcp"), "graph", "rebuild"], repo, env=env)
    git = ["git", "-c", "user.name=bench", "-c", "user.email=bench@example.invalid"]
    sh(["git", "add", "-A", "-f"], repo)
    sh([*git, "commit", "-q", "-m", "governance"], repo)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--upstream", type=Path, required=True)
    parser.add_argument("--phr-mcp", type=Path, required=True)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--phr-mcp-v2", type=Path,
                        help="a phr-mcp with scope.json support; builds the phr2 arm")
    parser.add_argument("--phr-mcp-v3", type=Path,
                        help="a phr-mcp with seal_state support; builds the phr3 arm")
    args = parser.parse_args()
    upstream, binary = args.upstream.resolve(), args.phr_mcp.resolve()
    templates = args.work.resolve() / "templates"
    if templates.exists():
        shutil.rmtree(templates)
    templates.mkdir(parents=True)
    base(upstream, templates / "b3")
    epe_template(upstream, templates / "epe")
    phr_template(upstream, templates / "phr", binary, policy="v1")
    phr_template(upstream, templates / "phr0", binary, policy=None)
    if args.phr_mcp_v2:
        phr_template(upstream, templates / "phr2", args.phr_mcp_v2.resolve(), policy="v2")
    if args.phr_mcp_v3:
        phr_template(upstream, templates / "phr3", args.phr_mcp_v3.resolve(), policy="v3")
    head = sh(["git", "rev-parse", SPEC["upstream"]["commit"]], upstream).stdout.strip()
    write_json(templates / "identity.json", {
        "upstream_commit": head, "phr_mcp_sha256": sha_file(binary),
        "phr_mcp_version": sh([str(binary), "--version"], upstream).stdout.strip(),
        "phr_mcp_v2_sha256": sha_file(args.phr_mcp_v2) if args.phr_mcp_v2 else None,
        "phr_mcp_v3_sha256": sha_file(args.phr_mcp_v3) if args.phr_mcp_v3 else None,
        "epe_python": PYTHON})
    print(f"templates ready under {templates}")


if __name__ == "__main__":
    main()
