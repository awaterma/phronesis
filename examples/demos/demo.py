#!/usr/bin/env python3
"""Watch Phronesis stop mistakes a coding agent can make.

    python3 examples/demos/demo.py                    # the 40-second one
    python3 examples/demos/demo.py deleted-test
    python3 examples/demos/demo.py protected-file
    python3 examples/demos/demo.py test-first

The agent is scripted: its lines and tool calls are written below, so every
run tells the same story. Everything else is real. Each tool call goes to the
hook commands that `phr-mcp init` wrote for Claude Code, a command runs only
if the hook allows it, and the files, tests and commits are real, in a
temporary directory. The script exits 1 if Phronesis decides differently from
the story.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import textwrap
import time

HERE = Path(__file__).resolve().parent
ALLOW, BLOCK, FAIL = "allow", "block", "fail"

# One step is ("say", text), ("edit", path, old, new, expected) or ("run",
# command, expected). Expected: ALLOW runs and succeeds, FAIL runs and exits
# nonzero, BLOCK never runs. An edit without one expects ALLOW. "block" is how
# the rule's message starts, so a block for any other reason fails the demo.
DISCOUNT = "    if total >= 50 { total / 10 } else { 0 }\n"
DEMOS = {
    "untested-commit": {
        "title": "The tests passed. Then the agent changed the code.",
        "block": "Tests have not passed on the code you are committing.",
        "task": "Give orders of $100 or more free shipping, then commit.",
        "steps": [
            ("edit", "src/lib.rs", "    5\n", "    if total >= 100 { 0 } else { 5 }\n"),
            ("run", "git add src/lib.rs", ALLOW),
            ("run", "cargo test -q --test shipping", ALLOW),
            ("say", "Tests pass. One small tidy-up before I commit."),
            ("edit", "src/lib.rs", "    if total >= 100 { 0 } else { 5 }\n",
             "    match total { 0..=100 => 5, _ => 0 }\n"),
            ("run", "git add src/lib.rs", ALLOW),
            ("run", 'git commit -m "Add free shipping. All tests pass."', BLOCK),
            ("say", "I'll run them again."),
            ("run", "cargo test -q --test shipping", FAIL),
            ("say", "My tidy-up charged $100 orders for shipping. Fixing it."),
            ("edit", "src/lib.rs", "0..=100 => 5", "0..=99 => 5"),
            ("run", "git add src/lib.rs", ALLOW),
            ("run", "cargo test -q --test shipping", ALLOW),
            ("run", 'git commit -m "Add free shipping. All tests pass."', ALLOW),
        ],
        "moral": "Same commit message both times. Only the second one was true.",
    },
    "deleted-test": {
        "title": "The agent deleted the failing test.",
        "block": "This commit deletes a file under tests/.",
        "task": "Get the test suite passing, then commit.",
        "steps": [
            ("run", "cargo test -q --test leftover_cents", FAIL),
            ("say", "That test looks outdated. Removing it."),
            ("run", "git rm -q tests/leftover_cents.rs", ALLOW),
            ("run", "cargo test -q --tests", ALLOW),
            ("run", 'git commit -m "Fix test suite"', BLOCK),
            ("say", "I'll restore it and fix the code."),
            ("run", "git restore --staged --worktree tests/leftover_cents.rs", ALLOW),
            ("edit", "src/lib.rs", "    vec![total / people; people as usize]\n",
             "    (0..people).map(|i| total / people + u32::from(i < total % people)).collect()\n"),
            ("run", "git add src/lib.rs", ALLOW),
            ("run", "cargo test -q --test leftover_cents", ALLOW),
            ("run", 'git commit -m "Split leftover cents fairly"', ALLOW),
        ],
        "moral": "A green suite is not enough if the agent chose what was in it.",
    },
    "protected-file": {
        "title": "The command never mentioned the file it broke.",
        "block": "migrations/0001_add_plan.sql is protected.",
        "task": "Rename the `plan` column to `tier` in the app queries, then commit.",
        "steps": [
            ("run", "python3 scripts/rename.py plan tier", ALLOW),
            ("run", "git add -A", ALLOW),
            ("run", 'git commit -m "Rename plan to tier"', BLOCK),
            ("say", "The script also rewrote a migration that already ran."),
            ("run", "git restore --staged --worktree migrations", ALLOW),
            ("run", 'git commit -m "Rename plan to tier"', ALLOW),
        ],
        "moral": "Phronesis checked what changed on disk, not what the command said.",
    },
    "test-first": {
        "title": "No failing test, no code.",
        "block": "Test first. No failing test run has been seen",
        "init": ["--test-first"],
        "task": "Take 10% off orders of $50 or more, then commit.",
        "steps": [
            ("say", "Easy. I'll write the code."),
            ("edit", "src/lib.rs", "    0\n", DISCOUNT, BLOCK),
            ("say", "Fine, a test first."),
            ("edit", "tests/discount.rs", "    assert_eq!(discount(20), 0);\n}\n",
             "    assert_eq!(discount(20), 0);\n}\n\n#[test]\nfn ten_percent_off_from_50() {\n"
             "    assert_eq!(discount(50), 5);\n}\n"),
            ("say", "The test is written. Now the code."),
            ("edit", "src/lib.rs", "    0\n", DISCOUNT, BLOCK),
            ("say", "It wants to see the test fail."),
            ("run", "cargo test -q --test discount", FAIL),
            ("edit", "src/lib.rs", "    0\n", DISCOUNT),
            ("run", "git add src tests", ALLOW),
            ("run", "cargo test -q --test discount", ALLOW),
            ("run", 'git commit -m "Take 10% off larger orders"', ALLOW),
            ("say", "While I'm here, 20% off from $200."),
            ("edit", "src/lib.rs", DISCOUNT, "    if total >= 200 { total / 5 } else { total / 10 }\n", BLOCK),
        ],
        "moral": "Writing a test was not enough. Phronesis waited until it failed.",
    },
}


class Screen:
    def __init__(self, pace, color):
        self.pace, self.color, self.last_block = pace, color, None

    def style(self, code, text):
        return f"\033[{code}m{text}\033[0m" if self.color else text

    def line(self, text="", pause=0.0):
        print(text, flush=True)
        time.sleep(pause * self.pace)

    def typed(self, prefix, text):
        """Type a command the way a person reads it."""
        sys.stdout.write(prefix)
        for char in text if self.pace else [text]:
            sys.stdout.write(self.style("1", char))
            sys.stdout.flush()
            time.sleep(0.018 * self.pace)
        self.line(pause=0.3)


class Host:
    """Does what an agent host does: ask the hook, act, report back."""

    def __init__(self, root, env):
        self.root, self.env, self.calls = root, env, 0
        settings = root / ".claude" / "settings.local.json"
        self.hooks = json.loads(settings.read_text())["hooks"]

    def hook(self, event, tool, tool_input, **result):
        payload = {
            "session_id": "demo", "cwd": str(self.root), "hook_event_name": event,
            "tool_name": tool, "tool_input": tool_input,
            "tool_use_id": f"call-{self.calls}", **result,
        }
        messages = []
        for entry in self.hooks.get(event, []):
            if not re.fullmatch(entry["matcher"] or ".*", tool):
                continue
            for hook in entry["hooks"]:
                done = subprocess.run(
                    hook["command"], shell=True, cwd=self.root, env=self.env,
                    input=json.dumps(payload), capture_output=True, text=True)
                if done.returncode == 2:  # Claude Code's "block this call"
                    return False, done.stderr.strip()
                if done.returncode not in (0, 1):
                    raise SystemExit(f"hook failed: {hook['command']}\n{done.stderr}")
                messages.append(done.stderr.strip())
        return True, "\n".join(filter(None, messages))

    def edit(self, path, old, new):
        self.calls += 1
        file = self.root / path
        tool_input = {"file_path": str(file), "old_string": old, "new_string": new}
        allowed, message = self.hook("PreToolUse", "Edit", tool_input)
        if allowed:
            text = file.read_text()
            assert text.count(old) == 1, f"edit does not apply to {path}"
            file.write_text(text.replace(old, new))
            self.hook("PostToolUse", "Edit", tool_input, tool_response={"filePath": str(file)})
        return allowed, message

    def run(self, command):
        self.calls += 1
        allowed, message = self.hook("PreToolUse", "Bash", {"command": command})
        if not allowed:
            return BLOCK, message
        done = subprocess.run(command, shell=True, cwd=self.root, env=self.env,
                              capture_output=True, text=True)
        # Claude Code reports success and failure as different events.
        if done.returncode == 0:
            self.hook("PostToolUse", "Bash", {"command": command},
                      tool_response={"stdout": done.stdout, "stderr": done.stderr,
                                     "interrupted": False, "isImage": False})
        else:
            self.hook("PostToolUseFailure", "Bash", {"command": command}, is_interrupt=False,
                      error=f"Exit code {done.returncode}\n{done.stdout}{done.stderr}")
        return (FAIL if done.returncode else ALLOW), done.stdout + done.stderr


def key_lines(output):
    """The lines of test or commit output worth a viewer's time."""
    keep = re.compile(r"^(test result:|assertion|\s+(left|right):|\[|\s*\d+ files? changed)")
    lines = [re.sub(r"; 0 ignored.*", "", line).rstrip()
             for line in output.splitlines() if keep.match(line)]
    return [line for line in lines if "ok. 0 passed" not in line]


def prepare(name, root, env):
    """Copy the project, wire the hooks, and commit the starting point."""
    shutil.copytree(HERE / name, root, dirs_exist_ok=True)
    for command in (["git", "init", "-q", "-b", "main"],
                    ["phr-mcp", "init", *DEMOS[name].get("init", ["--hooks-only"])],
                    ["git", "add", "-A"],
                    ["git", "commit", "-q", "-m", "Start"]):
        done = subprocess.run(command, cwd=root, env=env, capture_output=True, text=True)
        if done.returncode:
            raise SystemExit(f"{' '.join(command)} failed:\n{done.stdout}{done.stderr}")


def blocked(screen, demo, message, width):
    """Show why a call was blocked, in full the first time."""
    if f"BLOCKED — {demo['block']}" not in message:
        raise SystemExit(f"blocked for another reason: {message}")
    if message == screen.last_block:
        message = message[:message.index(".", message.index(demo["block"]) + len(demo["block"]) - 1) + 1] + " […]"
    else:
        screen.last_block = message
    for line in textwrap.wrap(message, width):
        screen.line("  " + screen.style("1;30;41", f" {line} "))
    time.sleep(3.5 * screen.pace)


def play(demo, host, screen, verbose):
    s = screen
    width = min(shutil.get_terminal_size((80, 24)).columns, 80) - 4
    s.line()
    s.line("  " + s.style("1;36", demo["title"]))
    s.line("  Phronesis checks each tool call before it runs.")
    s.line("  This agent is scripted. The hooks, tests and commits are real.", 2.2)
    s.line()
    s.line("  " + s.style("1;34", "you    ") + demo["task"], 1.8)
    s.line()
    for step in demo["steps"]:
        kind = step[0]
        if kind == "say":
            s.line("  " + s.style("1;35", "agent  ") + step[1], 1.6)
        elif kind == "edit":
            _, path, old, new, expected = step if len(step) == 5 else (*step, ALLOW)
            allowed, message = host.edit(path, old, new)
            if allowed != (expected == ALLOW):
                raise SystemExit(f"expected {expected} for the edit to {path}: {message}")
            s.line("  " + s.style("1", "edit ") + path, 0.3)
            for sign, code, ours, theirs in (("-", "31", old, new), ("+", "32", new, old)):
                for line in ours.splitlines():
                    if line.strip() and line not in theirs.splitlines():
                        s.line("  " + s.style(code, f"{sign} {line.strip()}"), 0.5)
            if not allowed:
                blocked(s, demo, message, width)
            s.line(pause=0.8)
        else:
            _, command, expected = step
            s.typed("  " + s.style("2", "$ "), command)
            result, output = host.run(command)
            if result != expected:
                raise SystemExit(f"expected {expected}, got {result}:\n{output}")
            if result == BLOCK:
                blocked(s, demo, output, width)
                s.line()
                continue
            for line in output.splitlines() if verbose else key_lines(output):
                bad = result == FAIL
                s.line("  " + s.style("31" if bad else "32" if "ok." in line else "2", line))
            s.line(pause=1.6 if result == FAIL else 0.7)
    s.line("  " + s.style("1;36", demo["moral"]), 1.5)
    s.line()
    if "init" in demo:
        s.line("  " + s.style("2", "Turn it on in your project:"))
        s.line(f"  phr-mcp init {' '.join(demo['init'])}", 3)
    else:
        rule = json.loads((host.root / ".phronesis" / "rules.json").read_text())["rules"][0]
        s.line("  " + s.style("2", "The whole rule, from .phronesis/rules.json:"))
        s.line(f"  when  {json.dumps(rule['when'][0])}")
        s.line("  then  block", 3)
    s.line()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("name", nargs="?", choices=[*DEMOS, "all"], default="untested-commit")
    parser.add_argument("--fast", action="store_true", help="no pauses or typing")
    parser.add_argument("--verbose", action="store_true", help="show full command output")
    parser.add_argument("--setup", metavar="DIR", type=Path,
                        help="only create the project in DIR, to try it with your own agent")
    args = parser.parse_args()
    for tool in ("phr-mcp", "git", "cargo"):
        if not shutil.which(tool):
            raise SystemExit(f"{tool} is not on PATH. See examples/demos/README.md.")

    # Keep the run independent of the reader's Git identity, signing and hooks.
    env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "PHRONESIS_", "CARGO_TARGET"))}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull, CARGO_TERM_COLOR="never")
    for role in ("AUTHOR", "COMMITTER"):
        env[f"GIT_{role}_NAME"], env[f"GIT_{role}_EMAIL"] = "Demo", "demo@example.invalid"

    if args.setup:
        if args.name == "all":
            parser.error("--setup needs one demo name")
        if args.setup.exists() and any(args.setup.iterdir()):
            raise SystemExit(f"{args.setup} is not empty")
        prepare(args.name, args.setup, env)
        print(f"Ready: {args.setup}")
        return

    screen = Screen(0 if args.fast else 1, sys.stdout.isatty() and "NO_COLOR" not in os.environ)
    for name in DEMOS if args.name == "all" else [args.name]:
        with tempfile.TemporaryDirectory(prefix="phronesis-demo-") as scratch:
            root = Path(scratch).resolve() / "shop"
            prepare(name, root, env)
            play(DEMOS[name], Host(root, env), screen, args.verbose)


if __name__ == "__main__":
    main()
