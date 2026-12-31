---
id: docs-skill-before-pull-requests
date: 2026-12-31
status: accepted
enforces:
  - warn-docs-skill-before-pr
  - warn-docs-skill-for-next-pr
superseded_by: null
tags: [documentation, workflow, governance]
---

# Run the documentation skill for every pull request

## Context

Documentation drifts when its review depends on someone remembering it. The
collaborator asked for the `maintain-phronesis-docs` skill to run on every pull
request, and for Phronesis itself to carry that rule.

## Decision

Run [`maintain-phronesis-docs`](../../.agents/skills/maintain-phronesis-docs/SKILL.md)
before opening each pull request, and include the documentation changes it
calls for in that pull request. "No documentation change needed" is a valid
result of running it.

## Enforcement

Two pre-hook rules warn when a shell command opens a pull request
(`gh pr create`, `gh pr new`, or a `gh api` call that creates one):

- `warn-docs-skill-before-pr`: no documentation check is recorded in this session.
- `warn-docs-skill-for-next-pr`: a pull request was opened since the last
  recorded documentation check.

Hooks see shell commands and file edits, not skill invocations. The evidence is
therefore a proxy: the `docs-check` tagger records a completed
`scripts/check-docs.sh` command, the skill's final step. It does not prove the
skill was followed, that its editorial advice was applied, or that the check
passed. The rules warn and never block.

Known limits:

- Pull requests opened on the website, through an MCP tool, or on a machine
  without the hooks are not seen. Neither are later pushes to an open one.
- Under Codex the rules need a Phronesis release later than 0.44.0. Older
  Codex adapters did not evaluate command taggers, so there the first rule
  warns on every pull request, even after the check has run.
- Documentation edited after the check does not renew the reminder.

Reviewed presets live in `config/phronesis/rules.json` and
`config/phronesis/journey.json`. `phr-mcp provision` installs them only where
the local file is missing. An existing checkout must merge the two taggers
first and then the two rules: a rule that names an undefined tagger
[fails closed](2026-06-23-undefined-selector-rejection.md).

## Consequences

Agents are reminded at the moment a pull request is opened, once per pull
request. Review still decides whether the documentation is right. Making the
rules blocking is a separate decision: the evidence is a proxy, and older
Codex adapters would refuse every pull request.
