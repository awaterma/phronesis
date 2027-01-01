# Guides

Task-oriented instructions: how to accomplish a specific job with Phronesis.

- [Private ADR repositories](private-decision-repository.md) — create and inspect personal decisions in an external checkout with local-only routing.

- [Phronesis for Loop-Based Agent Programming](loop-programming-guide.md) — govern the iterative propose/act/observe loop so it does not drift across long sessions.
- [Diff-anchored governance](diff-anchored-governance.md) — judge what the working tree shows at commit time, pin governance files, and seal runtime state; opt-in via `.phronesis/scope.json`.
- [Choose when commits are allowed](chronology.md) — only during a project's work hours or only outside them, with its time zone and days off, and no releases in the windows you freeze; opt-in through the `chronology` pack.
- [Test-first enforcement](test-first.md) — hold source edits until a new or changed test has been seen to fail; optional, turned on with `phr-mcp init --test-first`.
- [Go runtime coverage evidence](GO-COVERAGE.md) — import per-test Go coverage, attribute hits to changed functions, and use `coverage select`.
- [Community signals](COMMUNITY-SIGNALS.md) — how the weekly community-signals snapshots work and what they do and do not measure.
- [Payload-corpus promotion](payload-corpus-promotion.md) — turn a live-captured hook payload into a committed contract fixture (capture, scrub, human review).
- [Phronesis for Coding Agents](FOR_AGENTS.md) — for agents discovering Phronesis: what it does, when to use it, how to verify its claims on your own repository.

Crate-scoped guides stay beside their code: [patterns-guide workflow](../../crates/phronesis-mcp/docs/PATTERNS-WORKFLOW.md) and the [Rust patterns guide](../../crates/phronesis-mcp/docs/RUST-PATTERNS-GUIDE.md) (the `extract_rules` source).
