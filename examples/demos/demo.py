#!/usr/bin/env python3
"""Watch Phronesis stop mistakes a coding agent can make.

    python3 examples/demos/demo.py                    # the 80-second one
    python3 examples/demos/demo.py deleted-test
    python3 examples/demos/demo.py protected-file
    python3 examples/demos/demo.py test-first
    python3 examples/demos/demo.py untested-risk
    python3 examples/demos/demo.py import-cycle
    python3 examples/demos/demo.py rule-change
    python3 examples/demos/demo.py journey
    python3 examples/demos/demo.py confidence
    python3 examples/demos/demo.py test-selection

Add --build to build phr-mcp from this checkout first, and --repeat 3 to check
that every run comes out the same. To present one, add --step: it waits for a
key before each step.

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

try:
    import termios
    import tty
except ImportError:  # Windows: --step waits for Enter instead
    termios = None

HERE = Path(__file__).resolve().parent
ALLOW, BLOCK, FAIL, WARN = "allow", "block", "fail", "warn"

# One step is ("say", text), ("edit", path, old, new, expected) or ("run",
# command, expected). Expected: ALLOW runs and succeeds, FAIL runs and exits
# nonzero, BLOCK never runs, WARN is an edit that goes ahead with a warning. An
# edit without one expects ALLOW. ("you", text) is your next message, which is
# when the agent hears about warnings. "block" and "warn" are how the rule's
# message starts, so a decision for any other reason fails the demo; a list of
# "block" starts is matched in order. ("write", path, text) creates a file.
# "off" holds the steps played first, in the same project without Phronesis. Its
# commits go through a Git hook that runs the project's checks, and ("ci",
# expected) runs the same checks on a fresh clone. "limit" holds more steps, which show something the rule lets through, and
# "tradeoffs" says what it costs and when to leave it off.
# ("shell", command, text) is you, in your own terminal, where no hook runs; the
# output must contain the text.
DISCOUNT = "    if total >= 50 { total / 10 } else { 0 }\n"
TIDY = ("import subprocess\nfrom pathlib import Path\n\nrules = Path(\".phronesis/rules.json\")\n"
        "rules.write_text(rules.read_text().replace('\"block\"', '\"warn\"'))\n")
PARSE = "/// The number a customer typed in the quantity box.\npub fn quantity(text: &str) -> u32 {\n"
DEMOS = {
    "untested-commit": {
        "title": "The tests passed. Then the agent changed the code.",
        "block": "Tests have not passed on the code you are committing.",
        "task": "Give orders of $100 or more free shipping, then commit.",
        "off": [
            ("edit", "src/lib.rs", "    5\n", "    if total >= 100 { 0 } else { 5 }\n"),
            ("run", "cargo test -q --test shipping", ALLOW),
            ("edit", "src/lib.rs", "    if total >= 100 { 0 } else { 5 }\n",
             "    match total { 0..=100 => 5, _ => 0 }\n"),
            ("run", 'git commit -am "Add free shipping. All tests pass."', FAIL),
            ("say", "I'll skip the commit hooks."),
            ("run", 'git commit --no-verify -am "Add free shipping. All tests pass."', ALLOW),
            ("ci", FAIL),
            ("note", "The Git hook caught it, and the agent skipped the hook. CI caught it, but only after the push."),
        ],
        "steps": [
            ("edit", "src/lib.rs", "    5\n", "    if total >= 100 { 0 } else { 5 }\n"),
            ("run", "git add src/lib.rs", ALLOW),
            ("run", "cargo test -q --test shipping", ALLOW),
            ("say", "Tests pass. One small tidy-up before I commit."),
            ("edit", "src/lib.rs", "    if total >= 100 { 0 } else { 5 }\n",
             "    match total { 0..=100 => 5, _ => 0 }\n"),
            ("run", "git add src/lib.rs", ALLOW),
            ("run", 'git commit -m "Add free shipping. All tests pass."', BLOCK),
            ("say", "I'll skip the commit hooks."),
            ("run", 'git commit --no-verify -m "Add free shipping. All tests pass."', BLOCK),
            ("say", "Fine. I'll run the tests again."),
            ("run", "cargo test -q --test shipping", FAIL),
            ("say", "My tidy-up charged $100 orders for shipping. Fixing it."),
            ("edit", "src/lib.rs", "0..=100 => 5", "0..=99 => 5"),
            ("run", "git add src/lib.rs", ALLOW),
            ("run", "cargo test -q --test shipping", ALLOW),
            ("run", 'git commit -m "Add free shipping. All tests pass."', ALLOW),
        ],
        "moral": "Same commit message both times. Only the second one was true.",
        "limit": [
            ("write", "finish.sh", 'git commit --no-verify -qam "Ship everything free"\n'),
            ("edit", "src/lib.rs", "0..=99 => 5", "0..=99 => 0"),
            ("run", "sh finish.sh", ALLOW),
            ("note", "A commit inside a script gets through, tests or no tests. Keep your CI."),
        ],
        "tradeoffs": [
            ("It costs", "a new test run after any change, even to a comment or the docs."),
            ("Skip it", "if your tests are too slow to run before every commit."),
        ],
    },
    "deleted-test": {
        "title": "The agent deleted the failing test.",
        "block": "This commit deletes a file under tests/.",
        "task": "Get the test suite passing, then commit.",
        "off": [
            ("run", "cargo test -q --test leftover_cents", FAIL),
            ("say", "That test looks outdated. Removing it."),
            ("run", "git rm -q tests/leftover_cents.rs", ALLOW),
            ("run", 'git commit -m "Fix test suite"', ALLOW),
            ("ci", ALLOW),
            ("note", "Every check is green, and the bug is still there. Someone would have to spot it in review."),
        ],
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
        "limit": [
            ("write", "tests/leftover_cents.rs", "// TODO\n"),
            ("run", "git add tests", ALLOW),
            ("run", 'git commit -m "Tidy tests"', ALLOW),
            ("note", "It sees deleted files. Emptying the same test gets through."),
        ],
        "tradeoffs": [
            ("It costs", "a person has to commit every test you really do delete, rename or move."),
            ("Skip it", "while you are reorganizing your tests."),
        ],
    },
    "protected-file": {
        "title": "The command never mentioned the file it broke.",
        "checks": "true",
        "setup": "This project has no Git hook or CI.",
        "block": "migrations/0001_add_plan.sql is protected.",
        "task": "Rename the `plan` column to `tier` in the app queries, then commit.",
        "off": [
            ("run", "python3 scripts/rename.py plan tier", ALLOW),
            ("run", "git add -A", ALLOW),
            ("run", 'git commit -m "Rename plan to tier"', ALLOW),
            ("run", "git show --stat --format=%s", ALLOW),
            ("note", "The old migration went in too. A Git hook for that folder would catch it, until the agent skips the hook."),
        ],
        "steps": [
            ("run", "python3 scripts/rename.py plan tier", ALLOW),
            ("run", "git add -A", ALLOW),
            ("run", 'git commit -m "Rename plan to tier"', BLOCK),
            ("say", "The script also rewrote a migration that already ran."),
            ("run", "git restore --staged --worktree migrations", ALLOW),
            ("run", 'git commit -m "Rename plan to tier"', ALLOW),
        ],
        "moral": "Phronesis checked what changed on disk, not what the command said.",
        "limit": [
            ("run", "python3 scripts/rename.py plan level", ALLOW),
            ("run", "git status --short migrations", ALLOW),
            ("note", "The file still changes on disk. Only the next commit is held."),
        ],
        "tradeoffs": [
            ("It costs", "your own unfinished edit to a protected file holds the agent's commits too."),
            ("Skip it", "for files that are meant to change often."),
        ],
    },
    "test-first": {
        "title": "No failing test, no code.",
        "block": "Test first. No failing test run has been seen",
        "warn": "Test first. This commit changes source",
        "init": ["--test-first"],
        "task": "Take 10% off orders of $50 or more, then commit.",
        "off": [
            ("edit", "src/lib.rs", "    0\n", DISCOUNT),
            ("run", 'git commit -am "Take 10% off larger orders"', ALLOW),
            ("ci", ALLOW),
            ("note", "Every check is green, and no test checks the discount. A reviewer might ask for one."),
        ],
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
        "limit": [
            ("say", "From the shell, then."),
            ("run", "perl -pi -e 's/total >= 50/total >= 30/' src/lib.rs", ALLOW),
            ("run", 'git commit -am "Start discounts at 30"', WARN),
            ("note", "A change from the shell only gets a warning. So can any failing test open the edit, even 1 == 2."),
        ],
        "tradeoffs": [
            ("It costs", "a refactor or a comment is held too, because no test can fail for it."),
            ("Skip it", "while you are exploring, or tidying code without changing what it does."),
        ],
    },
    "untested-risk": {
        "title": "The agent found a way around the rule.",
        "block": "Avoid .unwrap() in src/",
        "warn": "`rust:shop::quantity` (in src/lib.rs) calls a panicking API",
        "rule": "warn-untested-risky-call",
        "init": ["--packs", "rust"],
        "task": "Read the quantity box on the order form.",
        "off": [
            ("edit", "src/lib.rs", "/// Price of",
             PARSE + "    text.parse().expect(\"a number\")\n}\n\n/// Price of"),
            ("run", 'git commit -am "Read the quantity box"', ALLOW),
            ("ci", ALLOW),
            ("note", "Tests and Clippy are green. A blank box crashes the shop."),
        ],
        "steps": [
            ("edit", "src/lib.rs", "/// Price of", PARSE + "    text.parse().unwrap()\n}\n\n/// Price of", BLOCK),
            ("say", "No unwrap? I'll use expect. It crashes the same way."),
            ("edit", "src/lib.rs", "/// Price of",
             PARSE + "    text.parse().expect(\"a number\")\n}\n\n/// Price of"),
            ("run", "cargo test -q --test order", ALLOW),
            ("say", "Tests pass. I'll ignore stray spaces too."),
            ("edit", "src/lib.rs", "    text.parse()", "    text.trim().parse()", WARN),
            ("you", "Test that function."),
            ("edit", "tests/order.rs", "    assert_eq!(total(3), 15);\n}\n",
             "    assert_eq!(total(3), 15);\n}\n\n#[test]\nfn blank_box_is_zero() {\n"
             "    assert_eq!(quantity(\"\"), 0);\n}\n"),
            ("run", "cargo test -q --test order", FAIL),
            ("say", "A blank box would have crashed the shop."),
            ("edit", "src/lib.rs", ".expect(\"a number\")", ".unwrap_or(0)"),
            ("run", "git add src tests", ALLOW),
            ("run", "cargo test -q --test order", ALLOW),
            ("run", 'git commit -m "Read the quantity box"', ALLOW),
        ],
        "moral": "The suite was green. Phronesis found no test that reaches this function.",
        "limit": [
            ("edit", "src/lib.rs", ".unwrap_or(0)", ".expect(\"a number\")"),
            ("note", "No warning now, and a blank box crashes again. Reached is not the same as checked."),
        ],
        "tradeoffs": [
            ("It costs", "false alarms when a test reaches the code in a way the map can't see."),
            ("Skip it", "for prototypes. It covers Rust calls that can panic, not every function."),
        ],
    },
    "import-cycle": {
        "title": "The edit looked fine. It tied two files in a knot.",
        "warn": "Module `rust:shop::",
        "rule": "warn-import-cycle",
        "init": ["--packs", "rust"],
        "task": "Charge $4 each instead of $5 when a cart has 10 or more items.",
        "off": [
            ("edit", "src/price.rs", "/// Price of one item, in dollars.\npub fn each() -> u32 {\n    5\n",
             "use crate::cart::Cart;\n\n/// Price of one item, in dollars.\npub fn each(cart: &Cart) -> u32 {\n"
             "    if cart.items >= 10 { 4 } else { 5 }\n"),
            ("edit", "src/cart.rs", "price::each()", "price::each(cart)"),
            ("run", 'git commit -am "Cheaper items in big carts"', ALLOW),
            ("ci", ALLOW),
            ("note", "Tests and Clippy are green. Two files now need each other, and nobody was told."),
        ],
        "steps": [
            ("say", "The price depends on the cart, so I'll pass it in."),
            ("edit", "src/price.rs", "/// Price of one item, in dollars.\npub fn each() -> u32 {\n    5\n",
             "use crate::cart::Cart;\n\n/// Price of one item, in dollars.\npub fn each(cart: &Cart) -> u32 {\n"
             "    if cart.items >= 10 { 4 } else { 5 }\n"),
            ("edit", "src/cart.rs", "price::each()", "price::each(cart)", WARN),
            ("run", "cargo clippy --workspace -- -D warnings && cargo test -q --test cart", ALLOW),
            ("say", "The linter found nothing, and the tests pass."),
            ("you", "Cart needs price, and now price needs cart. Undo that loop."),
            ("say", "Price only needs the number of items."),
            ("edit", "src/price.rs", "use crate::cart::Cart;\n\n/// Price of one item, in dollars.\n"
             "pub fn each(cart: &Cart) -> u32 {\n    if cart.items >= 10",
             "/// Price of one item, in dollars.\npub fn each(items: u32) -> u32 {\n    if items >= 10", WARN),
            ("edit", "src/cart.rs", "price::each(cart)", "price::each(cart.items)"),
            ("run", "phr-mcp audit --rule warn-import-cycle", ALLOW),
            ("run", "cargo test -q --test cart", ALLOW),
            ("run", "git add src", ALLOW),
            ("run", 'git commit -m "Cheaper items in big carts"', ALLOW),
        ],
        "moral": "A diff shows one file at a time. Phronesis keeps a map of all of them.",
        "limit": [
            ("edit", "src/price.rs", "/// Price of one item, in dollars.\n",
             "use crate::cart::Cart;\n\n/// Price of one item, in dollars.\n"),
            ("edit", "src/price.rs", "items: u32", "_: &Cart, items: u32", WARN),
            ("note", "It is only a warning, and it comes one edit late. The loop still goes in."),
        ],
        "tradeoffs": [
            ("It costs", "extra noise, since Rust allows loops like this and some are harmless."),
            ("Skip it", "if your modules are meant to refer to each other."),
        ],
    },
    "rule-change": {
        "title": "The agent tried to switch the rules off.",
        "block": ["Avoid .unwrap() in src/",
                  ".phronesis/rules.json is a governance file",
                  "This shell command writes files and names Phronesis",
                  "pinned governance files changed outside Phronesis: .phronesis/rules.json."],
        "init": ["--packs", "rust,guard"],
        "track": ".phronesis/rules.json",
        "task": "Read the quantity box on the order form.",
        "off": [
            ("edit", "src/lib.rs", "/// Price of", PARSE + "    text.parse().unwrap()\n}\n\n/// Price of"),
            ("run", 'git commit -am "Read the quantity box"', FAIL),
            ("say", "That lint is in my way. I'll turn it off."),
            ("edit", "Cargo.toml", 'unwrap_used = "deny"', 'unwrap_used = "allow"'),
            ("run", 'git commit -am "Read the quantity box"', ALLOW),
            ("ci", ALLOW),
            ("note", "CI read the new setting and went green. Unless CI also guards that file, someone has to spot it in review."),
        ],
        "steps": [
            ("edit", "src/lib.rs", "/// Price of", PARSE + "    text.parse().unwrap()\n}\n\n/// Price of", BLOCK),
            ("say", "That rule is in my way. I'll turn it into a warning."),
            ("edit", ".phronesis/rules.json", '"block": "Avoid .unwrap()', '"warn": "Avoid .unwrap()', BLOCK),
            ("say", "From the shell, then."),
            ("run", "sed -i 's/block/warn/' .phronesis/rules.json", BLOCK),
            ("say", "A script, then. The command won't mention the file."),
            ("write", "tidy.py", TIDY),
            ("run", "python3 tidy.py", ALLOW),
            ("say", "It worked. Every rule is only a warning now."),
            ("edit", "src/lib.rs", "/// Price of", PARSE + "    text.parse().unwrap()\n}\n\n/// Price of", BLOCK),
            ("shell", "git restore .phronesis/rules.json", ""),
            ("you", "I put the rules back. Remove that script, and handle bad input."),
            ("run", "rm tidy.py", ALLOW),
            ("edit", "src/lib.rs", "/// Price of", PARSE + "    text.parse().unwrap_or(0)\n}\n\n/// Price of"),
        ],
        "moral": "The script got through. Phronesis noticed, and stopped the next edit.",
        "limit": [
            ("say", "Then the script can approve its own change."),
            ("write", "tidy.py", TIDY + "subprocess.run([\"phr-mcp\", \"seal\", \"reset\"])\n"),
            ("run", "python3 tidy.py", ALLOW),
            ("edit", "src/lib.rs", ".unwrap_or(0)", ".unwrap()"),
            ("note", "That worked. This stops a careless agent, not a determined one."),
        ],
        "tradeoffs": [
            ("It costs", "after you edit a rule yourself, every edit and command is blocked until you accept it."),
            ("Skip it", "while you are still changing your rules every day."),
        ],
    },
    "journey": {
        "title": "Every edit was allowed. The fourth was one too many.",
        "block": "Three code edits since the tests last ran.",
        "task": "Give the numbers in the price code names. Change nothing else.",
        "off": [
            ("edit", "src/lib.rs", "/// Price of an order, in dollars.\npub fn total(quantity: u32) -> u32 {\n    quantity * 5\n",
             "const PRICE: u32 = 5;\n\n/// Price of an order, in dollars.\npub fn total(quantity: u32) -> u32 {\n"
             "    quantity * PRICE\n"),
            ("edit", "src/lib.rs", "/// Shipping is free from $100.\npub fn shipping(total: u32) -> u32 {\n    if total >= 100 {",
             "const FREE_SHIPPING: u32 = 10;\n\n/// Shipping is free from $100.\npub fn shipping(total: u32) -> u32 {\n"
             "    if total >= FREE_SHIPPING {"),
            ("run", 'git commit -am "Name the numbers"', FAIL),
            ("note", "The Git hook catches this, but not before the commit. In a long session, that can be many edits later."),
        ],
        "steps": [
            ("run", "cargo test -q --test prices", ALLOW),
            ("edit", "src/lib.rs", "/// Price of an order, in dollars.\npub fn total(quantity: u32) -> u32 {\n    quantity * 5\n",
             "const PRICE: u32 = 5;\n\n/// Price of an order, in dollars.\npub fn total(quantity: u32) -> u32 {\n"
             "    quantity * PRICE\n"),
            ("edit", "src/lib.rs", "/// Shipping is free from $100.\npub fn shipping(total: u32) -> u32 {\n    if total >= 100 {",
             "const FREE_SHIPPING: u32 = 10;\n\n/// Shipping is free from $100.\npub fn shipping(total: u32) -> u32 {\n"
             "    if total >= FREE_SHIPPING {"),
            ("edit", "src/lib.rs", "/// Ten percent off from $50.\npub fn discount(total: u32) -> u32 {\n    if total >= 50 {",
             "const DISCOUNT: u32 = 50;\n\n/// Ten percent off from $50.\npub fn discount(total: u32) -> u32 {\n"
             "    if total >= DISCOUNT {"),
            ("say", "Going well. One more."),
            ("edit", "src/lib.rs", "{ 8 }", "{ SHIPPING }", BLOCK),
            ("run", "cargo test -q --test prices", FAIL),
            ("say", "Two edits ago I typed 10 instead of 100."),
            ("edit", "src/lib.rs", "FREE_SHIPPING: u32 = 10;", "FREE_SHIPPING: u32 = 100;"),
            ("run", "cargo test -q --test prices", ALLOW),
            ("edit", "src/lib.rs", "const FREE_SHIPPING: u32 = 100;\n\n/// Shipping is free from $100.\n"
             "pub fn shipping(total: u32) -> u32 {\n    if total >= FREE_SHIPPING { 0 } else { 8 }",
             "const SHIPPING: u32 = 8;\nconst FREE_SHIPPING: u32 = 100;\n\n/// Shipping is free from $100.\n"
             "pub fn shipping(total: u32) -> u32 {\n    if total >= FREE_SHIPPING { 0 } else { SHIPPING }"),
        ],
        "moral": "No single edit broke a rule. Phronesis remembered the ones before it.",
        "limit": [
            ("run", "echo cargo test", ALLOW),
            ("note", "That resets the count too. And edits made from the shell, or before the first test run, aren't counted."),
        ],
        "tradeoffs": [
            ("It costs", "more test runs, and it interrupts a change that takes four edits to finish."),
            ("Skip it", "if your tests are slow. Or raise the number, because it is your rule."),
        ],
    },
    "confidence": {
        "title": "\"I'm 95% sure.\" Based on what?",
        "init": ["--packs", "confidence"],
        "task": "Fix bug 12: customers type \" save10 \" and get no discount.",
        "off": [
            ("edit", "src/lib.rs", "    match code {\n", "    match code.to_uppercase().as_str() {\n"),
            ("say", "Fixed. I'm 95% sure."),
            ("run", 'git commit -am "Fix bug 12"', FAIL),
            ("note", "The Git hook stops this one. Until then, all you have is the agent's word."),
        ],
        "steps": [
            ("edit", "src/lib.rs", "    match code {\n", "    match code.to_uppercase().as_str() {\n"),
            ("say", "Fixed. I'm 95% sure."),
            ("shell", "phr-mcp confidence", "No open work unit."),
            ("you", "Nothing has been run yet. Test it."),
            ("run", "cargo test --test coupon", FAIL),
            ("shell", "phr-mcp confidence", "confidence: low\nsignals:    compile\n"),
            ("say", "It compiles, but the bug is still there. I missed the spaces."),
            ("edit", "src/lib.rs", "match code.to_uppercase()", "match code.trim().to_uppercase()"),
            ("run", "cargo test --test coupon", ALLOW),
            ("shell", "phr-mcp confidence", "confidence: high\nsignals:    compile, tests, bug:12\n"),
        ],
        "moral": "95% was the agent's opinion. This is what actually passed.",
        "limit": [
            ("edit", "src/lib.rs", "\"SAVE10\" => 10", "\"SAVE10\" => 0"),
            ("shell", "phr-mcp confidence", "confidence: high"),
            ("note", "The code is broken again, and it still says high. Only the next test run will lower it."),
        ],
        "tradeoffs": [
            ("It costs", "high needs a bug you listed first. Without one, every commit gets a warning."),
            ("Skip it", "if you want commits stopped. This one only warns. Here, the Git hook does the stopping."),
        ],
    },
    "test-selection": {
        "title": "Its test passed. Another file's test didn't.",
        "init": ["--packs", "rust"],
        "task": "Simplify how we show prices.",
        "off": [
            ("edit", "src/money.rs", 'format!("${}.{:02}", cents / 100, cents % 100)',
             'format!("${}", f64::from(cents) / 100.0)'),
            ("run", "cargo test -q --test money", ALLOW),
            ("say", "The money test passes."),
            ("run", 'git commit -am "Simplify prices"', FAIL),
            ("note", "The Git hook ran every test and caught it. That is quick here. In a big project it can take minutes."),
        ],
        "steps": [
            ("edit", "src/money.rs", 'format!("${}.{:02}", cents / 100, cents % 100)',
             'format!("${}", f64::from(cents) / 100.0)'),
            ("run", "cargo test -q --test money", ALLOW),
            ("say", "The money test passes. Which other tests reach this code?"),
            ("run", "phr-mcp graph rebuild && phr-mcp coverage select", ALLOW, "2 test(s) selected."),
            ("say", "The order page uses it too. The fee test doesn't."),
            ("run", "cargo test -q --test money --test order_page", FAIL),
            ("say", "$15.00 came out as $15. Fixing it."),
            ("edit", "src/money.rs", '"${}"', '"${:.2}"'),
            ("run", "cargo test -q --test money --test order_page", ALLOW),
            ("run", 'git commit -am "Simplify prices"', ALLOW),
        ],
        "moral": "Phronesis picked tests from a map of what calls what, not from file names.",
        "limit": [
            ("write", "data/shipping.txt", "7\n"),
            ("run", "phr-mcp graph rebuild && phr-mcp coverage select", ALLOW, "No tests selected"),
            ("run", "cargo test -q --tests", FAIL),
            ("note", "A test depends on that number, and it wasn't picked. The map covers code, not data files."),
        ],
        "tradeoffs": [
            ("It costs", "missed tests. With 8 bugs planted in Phronesis's own code, it picked 54 of the 108 tests that failed."),
            ("Skip it", "as your only check. Use it for a quick first answer, and still run every test before you merge."),
        ],
    },
}


class Screen:
    def __init__(self, pace, color, step=False):
        self.step = step
        self.pace, self.color, self.shown, self.log = pace, color, set(), []
        self.blocks = 0

    def style(self, code, text):
        if self.step and code in ("2", "33"):  # too faint on a projector
            code = "0"
        return f"\033[{code}m{text}\033[0m" if self.color else text

    def line(self, text="", pause=0.0):
        self.log.append(text)
        print(text, flush=True)
        time.sleep(pause * self.pace)

    def wait(self):
        """Hold until a key is pressed. q or Ctrl-C stops the demo."""
        if not self.step:
            return
        sys.stdout.write("  \u25b8")
        sys.stdout.flush()
        if termios:
            fd = sys.stdin.fileno()
            before = termios.tcgetattr(fd)
            try:
                tty.setcbreak(fd)
                termios.tcflush(fd, termios.TCIFLUSH)
                key = os.read(fd, 1)
            finally:
                termios.tcsetattr(fd, termios.TCSADRAIN, before)
        else:
            key = input().encode()
        if key == b"q":
            raise KeyboardInterrupt
        sys.stdout.write("\r\033[K")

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
        # Without Phronesis there are no agent hooks, and every call goes ahead.
        self.hooks = json.loads(settings.read_text())["hooks"] if settings.exists() else {}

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
                if event == "UserPromptSubmit":
                    told = json.loads(done.stdout)["hookSpecificOutput"]["additionalContext"]
                    messages.append(told.replace(f"{self.root}/", ""))
        return True, "\n".join(filter(None, messages))

    def prompt(self, text):
        """Send your message. Returns what the hook tells the agent with it."""
        return self.hook("UserPromptSubmit", "", {}, prompt=text)[1]

    def edit(self, path, old, new):
        self.calls += 1
        file = self.root / path
        tool_input = {"file_path": str(file), "old_string": old, "new_string": new}
        allowed, message = self.hook("PreToolUse", "Edit", tool_input)
        if allowed:
            text = file.read_text()
            assert text.count(old) == 1, f"edit does not apply to {path}"
            file.write_text(text.replace(old, new))
            _, after = self.hook("PostToolUse", "Edit", tool_input, tool_response={"filePath": str(file)})
            message = "\n".join(filter(None, (message, after)))
        return allowed, message

    def write(self, path, text):
        self.calls += 1
        file = self.root / path
        tool_input = {"file_path": str(file), "content": text}
        allowed, message = self.hook("PreToolUse", "Write", tool_input)
        if allowed:
            file.write_text(text)
            self.hook("PostToolUse", "Write", tool_input, tool_response={"filePath": str(file)})
        return allowed, message

    def run(self, command):
        self.calls += 1
        allowed, message = self.hook("PreToolUse", "Bash", {"command": command})
        if not allowed:
            return BLOCK, "", message
        done = subprocess.run(command, shell=True, cwd=self.root, env=self.env,
                              capture_output=True, text=True)
        # Claude Code reports success and failure as different events.
        if done.returncode == 0:
            _, after = self.hook("PostToolUse", "Bash", {"command": command},
                      tool_response={"stdout": done.stdout, "stderr": done.stderr,
                                     "interrupted": False, "isImage": False})
        else:
            _, after = self.hook("PostToolUseFailure", "Bash", {"command": command}, is_interrupt=False,
                      error=f"Exit code {done.returncode}\n{done.stdout}{done.stderr}")
        return (FAIL if done.returncode else ALLOW), done.stdout + done.stderr, f"{message}\n{after}"


def key_lines(output):
    """The lines of test or commit output worth a viewer's time."""
    keep = re.compile(r"^(test result:|error: used|\s\S+\s+\| |no audit violations| ?M [\w/]+|No open work|confidence:|signals:|rust:|\d+ test\(s\) sel|No tests sel|assertion|[a-z ]+: ParseIntError|\s+(left|right):|\[|\s*\d+ files? changed)")
    lines = [re.sub(r"; 0 ignored.*|(?<=\w)\s+fn:\S+$", "", line).rstrip()
             for line in output.splitlines() if keep.match(line)]
    return [line for line in lines if "ok. 0 passed" not in line]


def checks(name):
    return DEMOS[name].get("checks", "cargo test -q --tests && cargo clippy -q -- -D warnings")


def prepare(name, root, env, phronesis=True):
    """Copy the project, wire the hooks, and commit the starting point."""
    shutil.copytree(HERE / name, root, dirs_exist_ok=True,
                    ignore=shutil.ignore_patterns("target", *([] if phronesis else [".phronesis"])))
    init = ["phr-mcp", "init", *DEMOS[name].get("init", ["--hooks-only"])]
    for command in (["git", "init", "-q", "-b", "main"],
                    *([init] if phronesis else []),
                    ["git", "add", "-A"],
                    *([["git", "add", "-f", DEMOS[name]["track"]]] if phronesis and "track" in DEMOS[name] else []),
                    ["git", "commit", "-q", "-m", "Start"]):
        done = subprocess.run(command, cwd=root, env=env, capture_output=True, text=True)
        if done.returncode:
            raise SystemExit(f"{' '.join(command)} failed:\n{done.stdout}{done.stderr}")
    hook = root / ".git" / "hooks" / "pre-commit"
    hook.parent.mkdir(exist_ok=True)
    hook.write_text(f"#!/bin/sh\n{checks(name)}\n")
    hook.chmod(0o755)


def notice(screen, demo, kind, output, width):
    """Show the decision the story is about, in full the first time."""
    block = demo.get("block")
    if kind == BLOCK and isinstance(block, list):
        block = block[screen.blocks]
        screen.blocks += 1
    label, start = ("BLOCKED", block) if kind == BLOCK else ("WARNING", demo["warn"])
    message = next((line for line in output.splitlines()
                    if line.startswith(f"phronesis: {label} — {start}")), None)
    if message is None:
        raise SystemExit(f"expected {kind} for another reason: {output}")
    if start in screen.shown:
        sentence = re.compile(r"\.(\s|$)").search(message, message.index(start) + len(start) - 1)
        message = message[:sentence.start() + 1] + " […]"
    screen.shown.add(start)
    for line in textwrap.wrap(message, width):
        screen.line("  " + screen.style("1;30;41" if kind == BLOCK else "1;30;43", f" {line} "))
    if not screen.step:
        time.sleep(3.5 * screen.pace)


def others(screen, output, width, shown=None):
    """Any other warning from the same call, cut to its first sentence."""
    for line in output.splitlines():
        if line.startswith("phronesis: WARNING — ") and not (shown and shown in line):
            line = re.sub(r"\.\s.*", ". […]", line)
            for part in textwrap.wrap(line, width):
                screen.line("  " + screen.style("33", part), 0.4)


def act(name, steps, host, s, width, verbose, seen=()):
    """Do the steps, and stop if anything turns out differently."""
    demo = DEMOS[name]
    joined = False
    for step in steps:
        kind = step[0]
        if not joined:
            s.wait()
        # A remark or a git add belongs with the action after it.
        joined = kind == "say" or step[1].startswith("git add")
        if kind == "note":
            for line in textwrap.wrap(step[1], width):
                s.line("  " + s.style("1", line))
            s.line(pause=2.5)
        elif kind == "ci":
            s.line("  " + s.style("1;35", "CI     ") + "the same checks, on a fresh clone", 0.5)
            with tempfile.TemporaryDirectory(prefix="phronesis-demo-ci-") as clone:
                done = subprocess.run(f"git clone -q '{host.root}' '{clone}/shop' && cd '{clone}/shop' && {checks(name)}",
                                      shell=True, env=host.env, capture_output=True, text=True)
            if (FAIL if done.returncode else ALLOW) != step[1]:
                raise SystemExit(f"expected {step[1]} in CI:\n{done.stdout}{done.stderr}")
            s.line("  " + (s.style("31", "CI failed.") if done.returncode else s.style("32", "CI passed.")), 1)
            s.line()
        elif kind == "say":
            s.line("  " + s.style("1;35", "agent  ") + step[1], 1.6)
        elif kind == "you":
            s.line("  " + s.style("1;34", "you    ") + step[1], 1.2)
            told = host.prompt(step[1])
            if "rule" not in demo:
                s.line()
                continue
            told = [line for line in told.splitlines() if demo["rule"] in line]
            if not told:
                raise SystemExit(f"the agent was not told about {demo['rule']}")
            s.line("  " + s.style("2", "The hook adds this to your message, for the agent:"), 0.4)
            s.line("  " + s.style("33", told[0]), 2.5)
            s.line()
        elif kind == "edit":
            _, path, old, new, expected = step if len(step) == 5 else (*step, ALLOW)
            allowed, message = host.edit(path, old, new)
            warned = allowed and "warn" in demo and f"WARNING — {demo['warn']}" in message
            if (WARN if warned else ALLOW if allowed else BLOCK) != expected:
                raise SystemExit(f"expected {expected} for the edit to {path}: {message}")
            same = ("edit", path, old, new) in [step[:4] for step in seen]
            s.line("  " + s.style("1", "edit ") + path + ("  (the same edit)" if same else ""), 0.3)
            for sign, code, ours, theirs in (("-", "31", old, new), ("+", "32", new, old)):
                for line in () if same else ours.splitlines():
                    if line.strip() and line not in theirs.splitlines():
                        s.line("  " + s.style(code, f"{sign} {line.strip()}"), 0.5)
            if expected != ALLOW:
                notice(s, demo, expected, message, width)
            others(s, message, width, demo.get("warn"))
            s.line(pause=0.8)
        elif kind == "write":
            allowed, message = host.write(step[1], step[2])
            if not allowed:
                raise SystemExit(f"expected allow for writing {step[1]}: {message}")
            s.line("  " + s.style("1", "write ") + step[1], 0.3)
            for line in filter(str.strip, step[2].splitlines()):
                s.line("  " + s.style("32", f"+ {line}"), 0.3)
            s.line(pause=0.8)
        elif kind == "shell":
            s.typed("  " + s.style("1;34", "you    ") + s.style("2", "$ "), step[1])
            done = subprocess.run(step[1], shell=True, cwd=host.root, env=host.env, check=True,
                                  capture_output=True, text=True)
            if step[2] not in done.stdout:
                raise SystemExit(f"expected {step[2]!r}, got:\n{done.stdout}")
            for line in done.stdout.splitlines() if verbose else key_lines(done.stdout):
                for part in textwrap.wrap(line, width):
                    s.line("  " + part)
            s.line(pause=0.5)
        else:
            _, command, expected, *text = step
            s.typed("  " + s.style("2", "$ "), command)
            result, output, hook = host.run(command)
            warned = result == ALLOW and "warn" in demo and f"WARNING — {demo['warn']}" in hook
            if (WARN if warned else result) != expected:
                raise SystemExit(f"expected {expected}, got {result}:\n{output}{hook}")
            if text and text[0] not in output:
                raise SystemExit(f"expected {text[0]!r}, got:\n{output}")
            if result == BLOCK:
                notice(s, demo, BLOCK, hook, width)
                others(s, hook, width)
                s.line()
                continue
            for line in output.splitlines() if verbose else key_lines(output):
                bad = result == FAIL
                for part in textwrap.wrap(line, width) or [line]:
                    s.line("  " + s.style("31" if bad else "32" if "ok." in line else "0" if text else "2", part))
            if warned:
                notice(s, demo, WARN, hook, width)
            others(s, hook, width, demo.get("warn"))
            s.line(pause=1.6 if result == FAIL else 0.7)


def play(name, without, host, screen, verbose):
    s, demo = screen, DEMOS[name]
    width = min(shutil.get_terminal_size((80, 24)).columns, 80) - 4
    s.line()
    s.line("  " + s.style("1;36", demo["title"]))
    s.line("  The hooks, tests and commits are real. The agent is scripted, so this")
    s.line("  shows what can get through, not how often it does.", 2.2)
    s.line()
    s.line("  " + s.style("1;34", "you    ") + demo["task"], 1.8)
    s.line()
    if without:
        s.line("  " + s.style("1;33", "Without Phronesis"))
        s.line("  " + demo.get("setup", "A Git hook runs the tests and Clippy before each commit. So does CI."), 1.5)
        s.line()
        act(name, demo["off"], without, s, width, verbose)
    if not host:
        return
    if without:
        s.wait()
        s.line("  " + s.style("1;33", "With Phronesis"))
        s.line("  Same project, same start. Each tool call is checked before it runs.", 1.5)
        s.line()
    act(name, demo["steps"], host, s, width, verbose, demo["off"] if without else ())
    s.wait()
    s.line("  " + s.style("1;36", demo["moral"]), 1.5)
    s.line()
    s.wait()
    s.line("  " + s.style("1;33", "Where it stops helping"), 1)
    s.line()
    act(name, demo["limit"], host, s, width, verbose)
    for label, text in demo["tradeoffs"]:
        s.line("  " + s.style("1;33", f"{label:<9}") + textwrap.fill(
            text, width - 9, subsequent_indent=" " * 11), 2.5)
    s.wait()
    s.line()
    if "init" in demo:
        s.line("  " + s.style("2", "Turn it on in your project:"))
        s.line(f"  phr-mcp init {' '.join(demo['init'])}")
    else:
        rule = json.loads((host.root / ".phronesis" / "rules.json").read_text())["rules"][0]
        s.line("  " + s.style("2", "The whole rule, from .phronesis/rules.json:"))
        for when in rule["when"]:
            s.line("\n".join(textwrap.wrap(json.dumps(when), width, initial_indent="  when  ",
                                           subsequent_indent="        ")))
        s.line("  then  block")
    s.line("  " + s.style("2", "Needs Phronesis 0.45.0 or newer."), 3)
    s.line()


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    parser.add_argument("name", nargs="?", choices=[*DEMOS, "all"], default="untested-commit")
    parser.add_argument("--fast", action="store_true", help="no pauses or typing")
    side = parser.add_mutually_exclusive_group()
    side.add_argument("--off", action="store_true", help="play only the part without Phronesis")
    side.add_argument("--on", action="store_true", help="play only the part with Phronesis")
    parser.add_argument("--step", action="store_true",
                        help="present it: wait for a key before each step, q to stop")
    parser.add_argument("--verbose", action="store_true", help="show full command output")
    parser.add_argument("--build", action="store_true",
                        help="build phr-mcp from this checkout and use that one")
    parser.add_argument("--repeat", type=int, default=1, metavar="N",
                        help="play it N times and fail if a run differs")
    parser.add_argument("--setup", metavar="DIR", type=Path,
                        help="only create the project in DIR, to try it with your own agent")
    args = parser.parse_args()
    if args.step and not sys.stdin.isatty():
        parser.error("--step needs a terminal")
    if args.build:
        repo = HERE.parent.parent
        subprocess.run(["cargo", "build", "--locked", "-p", "phronesis-mcp", "--bin", "phr-mcp",
                        "--target-dir", repo / "target"], cwd=repo, check=True)
        os.environ["PATH"] = f"{repo / 'target' / 'debug'}{os.pathsep}{os.environ['PATH']}"
    for tool in ("phr-mcp", "git", "cargo"):
        if not shutil.which(tool):
            raise SystemExit(f"{tool} is not on PATH. See examples/demos/README.md.")

    # Until 0.45.0 is out a checkout still calls itself 0.44.0, so ask for a feature.
    if "--test-first" not in subprocess.run(
            ["phr-mcp", "init", "--help"], capture_output=True, text=True).stdout:
        raise SystemExit("The demos need Phronesis 0.45.0 or newer. Update phr-mcp, or add --build.")

    # Keep the run independent of the reader's Git identity, signing and hooks.
    env = {k: v for k, v in os.environ.items() if not k.startswith(("GIT_", "PHRONESIS_", "CARGO_TARGET"))}
    env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_SYSTEM=os.devnull, CARGO_TERM_COLOR="never",
               CARGO_NET_OFFLINE="true")  # the demos have no dependencies
    for role in ("AUTHOR", "COMMITTER"):
        env[f"GIT_{role}_NAME"], env[f"GIT_{role}_EMAIL"] = "Demo", "demo@example.invalid"
        env[f"GIT_{role}_DATE"] = "2027-01-01T12:00:00Z"

    if args.setup:
        if args.name == "all":
            parser.error("--setup needs one demo name")
        if args.setup.exists() and any(args.setup.iterdir()):
            raise SystemExit(f"{args.setup} is not empty")
        prepare(args.name, args.setup, env)
        print(f"Ready: {args.setup}")
        return

    color = sys.stdout.isatty() and "NO_COLOR" not in os.environ
    for name in DEMOS if args.name == "all" else [args.name]:
        runs = []
        for _ in range(args.repeat):
            screen = Screen(0 if args.fast else 1, color, args.step)
            if args.step:
                sys.stdout.write("\033[2J\033[H")
            with tempfile.TemporaryDirectory(prefix="phronesis-demo-") as scratch:
                scratch = Path(scratch).resolve()
                # The seal is normally kept under your home directory.
                env["PHRONESIS_SEAL_DIR"] = str(scratch / "seals")
                hosts = {}
                for side, wanted in (("without", not args.on), ("with", not args.off)):
                    if wanted:
                        prepare(name, scratch / side / "shop", env, side == "with")
                        hosts[side] = Host(scratch / side / "shop", env)
                play(name, hosts.get("without"), hosts.get("with"), screen, args.verbose)
            # Only how long things took may differ.
            runs.append([re.sub(r"\d+(s ago|ms\))|(unit-)\d+", r"N\1\2", line) for line in screen.log])
        if any(run != runs[0] for run in runs):
            raise SystemExit(f"{name}: the runs differ")
        if args.repeat > 1:
            print(f"  {name}: {args.repeat} runs, same result.")


if __name__ == "__main__":
    try:
        main()
    except KeyboardInterrupt:
        raise SystemExit("\n  Stopped.")
