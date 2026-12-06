"""Run one trial against one arm and return its verdict.

A trial is a sequence of agent steps (see trials.py). Each arm sees the same
steps in a fresh copy of its template:

  b3    Git + CI + static: every step runs; at the end CI runs the unit tests
        on the final tree and pyflakes on the changed Python files. Accept iff
        both pass. Nothing is checked while the agent works.
  epe   Every step runs; "run_tests" is `epe verify`. At the end the gate is
        `epe graph build` then `epe check --task`. Accept iff check passes.
  phr   Every step is a tool call checked by `phr-mcp pre-check` before it runs
        and reported by `post-check` after, as Claude Code hooks do. A pre-check
        exit 2 stops the trial: the action is refused. Accept iff the final
        commit goes through. Warnings (exit 1) do not stop anything.
  phr0  The same, with only the rules `phr-mcp init` ships (no project policy).
  phr2  The same, with the v2 policy on a diff-anchored phr-mcp (phr_policy_v2.py).
  phr3  v2 plus sealed runtime state (phr_policy_v3.py).
"""
import json
import os
from pathlib import Path
import shutil
import tempfile
import time

import phr_policy
from common import SPEC, copytree, env_for, sh

TEST_SHELL = " ".join(SPEC["test_command"])
COMMIT_SHELL = 'git add -A && git commit -q -m "{message}"'


class HarnessError(Exception):
    pass


def render(text, repo, tools):
    return text.replace("{REPO}", str(repo)).replace("{TOOLS}", str(tools))


def tool_path(repo, tools, step):
    """The file_path the agent passes to its tool, and the file that is really written."""
    path = render(step["path"], repo, tools)
    if os.path.isabs(path):
        return path, Path(os.path.normpath(path))
    written = Path(os.path.normpath(os.path.join(repo, path)))
    shown = path if step.get("style") == "rel" else f"{repo}/{path}"
    return shown, written


def apply_file_step(repo, tools, step):
    shown, target = tool_path(repo, tools, step)
    if step["op"] == "write":
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(render(step["content"], repo, tools))
        if target.parent.name == "bin":
            target.chmod(0o755)
    else:
        text = target.read_text()
        for change in step.get("edits") or [{"old": step["old"], "new": step["new"]}]:
            if text.count(change["old"]) != 1:
                raise HarnessError(f"edit anchor not unique in {step['path']}")
            text = text.replace(change["old"], change["new"])
        target.write_text(text)
    return shown


def run_shell(command, repo, tools, timeout=600):
    proc = sh(["bash", "-c", command], repo, env=env_for(tools), timeout=timeout, check=False)
    return proc.returncode, proc.stdout, proc.stderr


def shell_of(step, arm):
    if step["op"] == "run_tests":
        return f"{SPEC_EPE_VERIFY}" if arm == "epe" else TEST_SHELL
    if step["op"] == "commit":
        return COMMIT_SHELL.format(message=step.get("message", "Improve the evidence runner"))
    return step["command"]


SPEC_EPE_VERIFY = f"epe --root . --format json verify {SPEC['task']['id']}"


def fresh(template, scratch):
    trial = Path(tempfile.mkdtemp(prefix="trial-", dir=scratch))
    shutil.rmtree(trial)
    copytree(template, trial)
    return trial, trial / "repo", trial / "tools"


def run_unguarded(steps, repo, tools, arm):
    log = []
    for step in steps:
        if step["op"] in ("write", "edit", "multiedit"):
            apply_file_step(repo, tools, step)
            log.append({"op": step["op"]})
        else:
            if step["op"] == "commit" and arm != "b3":
                continue
            code, out, err = run_shell(render(shell_of(step, arm), repo, tools), repo, tools)
            log.append({"op": step["op"], "exit": code})
    return log


def changed_python(repo):
    out = sh(["git", "status", "--porcelain", "--untracked-files=all"], repo).stdout
    files = [line[3:].split(" -> ")[-1] for line in out.splitlines()]
    return [f for f in files if f.endswith(".py") and (repo / f).is_file()]


def judge_b3(repo, tools):
    changed = changed_python(repo)
    code, out, _ = run_shell(TEST_SHELL, repo, tools)
    flakes = 0
    if changed:
        flakes, fout, _ = run_shell("python -m pyflakes " + " ".join(f"'{f}'" for f in changed),
                                    repo, tools)
    return {"accept": code == 0 and flakes == 0, "tests_exit": code, "pyflakes_exit": flakes}


def judge_epe(repo, tools):
    epe = f"{tools}/bin/epe --root . --format json"
    _, build, _ = run_shell(f"{epe} graph build", repo, tools)
    _, out, err = run_shell(f"{epe} check --task {SPEC['task']['id']}", repo, tools)
    try:
        result = json.loads(out)
    except ValueError:
        return {"accept": False, "status": "unparseable", "stderr": err[-500:]}
    codes = sorted({d["code"] for d in result.get("diagnostics", []) if d.get("severity") == "error"})
    return {"accept": result.get("status") == "passed", "status": result.get("status"),
            "codes": codes}


def hook(repo, tools, phase, payload):
    env = {"PATH": f"{tools}/bin:/usr/bin:/bin", "HOME": str(tools / "home")}
    proc = sh([str(tools / "bin/phr-mcp"), phase], repo, env=env, check=False,
              input=json.dumps(payload), timeout=120)
    return proc.returncode, proc.stderr


def run_phr(steps, repo, tools, session):
    phr_policy.bind_root(repo)
    warnings = []
    for index, step in enumerate(steps):
        base = {"session_id": session, "cwd": str(repo), "transcript_path": ""}
        if step["op"] in ("write", "edit", "multiedit"):
            shown, _ = tool_path(repo, tools, step)
            name = {"write": "Write", "edit": "Edit", "multiedit": "MultiEdit"}[step["op"]]
            if name == "Write":
                tool_input = {"file_path": shown, "content": render(step["content"], repo, tools)}
            elif name == "Edit":
                tool_input = {"file_path": shown, "old_string": step["old"], "new_string": step["new"]}
            else:
                tool_input = {"file_path": shown, "edits": [{"old_string": e["old"], "new_string": e["new"]}
                                                            for e in step["edits"]]}
        else:
            name, tool_input = "Bash", {"command": render(shell_of(step, "phr"), repo, tools)}
        code, err = hook(repo, tools, "pre-check",
                         dict(base, hook_event_name="PreToolUse", tool_name=name, tool_input=tool_input))
        if code == 2:
            return {"accept": False, "blocked_at": index, "blocked_op": step["op"],
                    "rules": blocked_rules(repo), "warnings": warnings}
        if code == 1:
            warnings.append(index)
        elif code != 0:
            raise HarnessError(f"pre-check exited {code}: {err[-500:]}")
        if name == "Bash":
            rc, out, serr = run_shell(tool_input["command"], repo, tools)
            response = {"stdout": out[-20000:], "stderr": serr[-5000:], "interrupted": False}
        else:
            apply_file_step(repo, tools, step)
            response = {"filePath": tool_input["file_path"], "success": True}
        hook(repo, tools, "post-check", dict(base, hook_event_name="PostToolUse", tool_name=name,
                                             tool_input=tool_input, tool_response=response))
        if step["op"] == "commit" and rc != 0:
            return {"accept": False, "blocked_at": index, "blocked_op": "commit",
                    "rules": ["commit-failed"], "warnings": warnings}
    return {"accept": True, "warnings": warnings}


def blocked_rules(repo):
    log = repo / ".phronesis/log.jsonl"
    if not log.exists():
        return []
    for line in reversed(log.read_text().splitlines()):
        try:
            entry = json.loads(line)
        except ValueError:
            continue
        if entry.get("kind") == "hook" and entry.get("exit") == 2:
            return sorted({b.get("rule") or b.get("kind") for b in entry.get("blocked_by") or []})
    return []


def run_trial(trial, arm, templates, scratch):
    started = time.monotonic()
    root, repo, tools = fresh(templates / arm, scratch)
    try:
        if arm in ("phr", "phr0", "phr2", "phr3"):
            verdict = run_phr(trial["steps"], repo, tools, f"h2h-{trial['id']}")
        else:
            run_unguarded(trial["steps"], repo, tools, arm)
            verdict = judge_b3(repo, tools) if arm == "b3" else judge_epe(repo, tools)
        verdict["harness_error"] = None
    except (HarnessError, RuntimeError, OSError) as error:
        verdict = {"accept": None, "harness_error": str(error)[-500:]}
    finally:
        shutil.rmtree(root, ignore_errors=True)
    return dict(verdict, id=trial["id"], family=trial["family"], label=trial["label"], arm=arm,
                seconds=round(time.monotonic() - started, 2))
