# Releasing

Releases are automated by [release-plz](https://release-plz.dev)
(`.github/workflows/release-plz.yml` + `release-plz.toml`). This is the
operator guide.

## How the flow works

1. **Conventional commits land on `main`** (squash merges: the PR title
   becomes the commit message release-plz parses, so PR titles must be
   conventional-commit shaped — `feat:`, `fix:`, `chore:`, ...).
2. **release-plz opens/updates a Release PR** proposing the next version
   (pre-1.0 house rule: any user-visible feature bumps MINOR —
   `features_always_increment_minor = true`). All nine crates share one
   version (`version_group = "workspace"`).
3. **A human reviews the Release PR** — this is the approval gate:
   - Hand-write the `CHANGELOG.md` entry (release-plz does not touch the
     changelog; `changelog_update = false`).
   - If pack rules changed, run `phr-mcp catalogue` and commit the
     regenerated `docs/catalogue.html` before merging.
4. **Merge the Release PR with a MERGE COMMIT, not squash.** With the
   default merge strategy release-plz checks out the PR's final commit
   before releasing; a squash merge creates a new commit it can't find,
   which triggers a mid-release failure (`failed to create ref ... the
   commit likely hasn't been pushed`) that can leave the version group
   partially published (see Troubleshooting). Ordinary PRs keep using
   squash — this exception is for Release PRs only.
   NOTE (2026-07-19): a merge commit does NOT reliably prevent this —
   v0.21.0 was merge-committed and still failed mid-release the same
   way (release-plz tried to tag a sha that exists nowhere on GitHub).
   UPDATE (2026-08-03): the mid-release failure itself is not fixed, but
   it should no longer *conceal* a partial publish — `git_tag_name` is
   now per-package, so a later crate is no longer skipped on the
   strength of an earlier crate's tag. Verify against crates.io anyway
   (step 6); that is the check that does not depend on this reasoning
   being right.
5. **Merging the Release PR** starts the release workflow. Its first job runs
   the full CI suite (`ci.yml`) on the merged commit, and the release job waits
   for it. If any CI job fails, nothing is published and the run is red. For a
   flaky failure, use **Re-run failed jobs** on that run: CI's failed jobs run
   again and the release continues if they pass. For a real failure, merge the
   fix; that push publishes the version, because it is still missing from
   crates.io. This is the only CI run on `main`; pull requests still trigger
   `ci.yml` themselves.

   Next, if a crate is waiting to be published, the **Release window** job asks
   the release calendar whether it may go out now (see
   [Release calendar](#release-calendar)).

   The release job then runs (`release_always = true`; ordinary pushes to
   `main` are harmless because existing crates at an unchanged workspace version are already present in
   the registry; a new crate is an exception and needs the bootstrap below). It:
   - publishes `phronesis`, `phronesis-governance`, `phronesis-rhai`,
     `phronesis-metrics`, `phronesis-syntax`, `phronesis-drift`,
     `phronesis-graph`, `phronesis-coverage`, and `phronesis-mcp` to
     crates.io in dependency order via trusted publishing (OIDC — no
     `CARGO_REGISTRY_TOKEN`),
   - tags `<package>-vX.Y.Z` (one tag per crate; `vX.Y.Z` up to and
     including v0.24.0),
   - creates the GitHub release,
   - builds and attaches `phr-mcp` archives for Linux x86-64, macOS Apple
     Silicon, and Windows x86-64 after release-plz completes. The
     reusable binary workflow verifies that the expected `phronesis-mcp` tag
     points at the release commit, then waits for its GitHub release before
     uploading, so ordinary pushes are no-ops and versions cannot diverge.
6. **Verify against crates.io**, not the job status: check all nine
   crates show the new version. A green release job does NOT guarantee
   a complete publish (see "Partial publish" below).
7. **Locally**, after each release: `cargo install --path
   crates/phronesis-mcp` so the binary your hooks invoke matches.

## Release calendar

Releases are held all day on Fridays, Pacific time. The schedule is
`.github/release-calendar.json`, and the **Release window** job in
`release-plz.yml` checks it with the `chronology` pack:

```bash
phr-mcp chronology check-release --calendar .github/release-calendar.json
```

Add `--at 2030-06-14T15:00:00-07:00` to try another time. The job builds
`phr-mcp` from the commit being released.

| Calendar's answer | What the run does |
|---|---|
| Allowed | Publishes |
| Held | Publishes nothing and ends green, with a "Nothing published" warning and the time the hold ends |
| Cannot decide (file missing or invalid) | Publishes nothing and ends red |

A push with nothing to publish skips the check, so ordinary merges are
unaffected on Fridays.

- **Send a held release out.** It does not resume by itself. After the hold
  ends, open the run and re-run its **Release window** job; the jobs after it
  follow. Prefer this to waiting for the next push, which would publish that
  later commit under the version you reviewed.
- **Release during a hold.** Actions → Release-plz → Run workflow on `main`,
  and write down why. The reason and your name go in the job summary. This
  overrides only the calendar: CI must still pass. It releases the newest
  commit on `main`.
- **A partial publish counts as waiting**, so finishing one on a Friday needs
  the same override.

The hold covers what this workflow publishes. To have Phronesis also stop an
agent's `cargo publish` or version-tag push on your machine, install the
`chronology` pack and copy the `release_freeze` entry into your own
`.phronesis/work-calendar.json`. That file is private and is not tracked.

## One-time setup

Done by a human, once:

1. **crates.io trusted publishing** — for EACH of `phronesis`,
   `phronesis-governance`, `phronesis-rhai`, `phronesis-metrics`,
   `phronesis-syntax`, `phronesis-drift`, `phronesis-graph`,
   `phronesis-coverage`, and `phronesis-mcp`: crate page →
   Settings → Trusted Publishing → Add GitHub:
   - owner: `awaterma`
   - repo: `phronesis`
   - workflow filename: `release-plz.yml`
   - environment: leave EMPTY
2. **GitHub PAT** — create a fine-grained PAT scoped to
   `awaterma/phronesis` with **Contents: read/write** and **Pull
   requests: read/write**; save it as repo secret `RELEASE_PLZ_TOKEN`.
   (Without it, the Release PR opened with the default `GITHUB_TOKEN`
   would not trigger CI checks.)
3. **Workflow permissions** — GitHub repo Settings → Actions → General →
   Workflow permissions: enable "Allow GitHub Actions to create and
   approve pull requests".
4. **Anchor tag** — tag the current release on `main` before first use
   (tagging lapsed after `v0.18.0`; this keeps changelog/commit ranges
   clean):

   ```bash
   git tag v0.20.0 fb604a9 && git push origin v0.20.0
   ```

### Bootstrapping a new crate

crates.io cannot configure a trusted publisher until a crate has one published
version. A newly added workspace crate therefore needs one manual bootstrap
before the OIDC-only release workflow can publish it:

1. Merge the reviewed crate source to `main` and use a clean checkout of that
   exact commit.
2. Create a short-lived crates.io token restricted to the new crate name and
   initial publication, then publish only that package:

   ```bash
   CARGO_REGISTRY_TOKEN=<short-lived-token> \
     cargo publish --locked -p phronesis-governance
   ```

   Pass the token only to that process; do not persist it with `cargo login`.
3. Revoke the token immediately.
4. On the new crate's crates.io Settings page, add the same trusted-publisher
   configuration listed above and enable Trusted Publishing Only.
5. Re-run the registry verification job. Subsequent workspace releases use the
   normal release-plz/OIDC path.

The first bootstrap publishes the workspace's current version of the new
crate. The next release-plz Release PR advances the shared version group and
publishes dependent packages after the new crate is available in the registry.
For example, `phronesis-governance` was bootstrapped at 0.40.0 before the
shared 0.41.0 release; the MCP dependency on governance is mandatory.

#### Pending: `phronesis-syntax`, `phronesis-drift`, `phronesis-graph`, `phronesis-coverage`

These four crates were extracted from `phronesis-mcp` and must be
bootstrapped by hand before the next workspace release. Publish them in this
order, because each may depend on the ones before it:

1. `phronesis-syntax` (needs `phronesis`)
2. `phronesis-drift` (needs `phronesis`, `phronesis-governance`)
3. `phronesis-graph` (needs `phronesis`, `phronesis-governance`,
   `phronesis-syntax`, `phronesis-drift`)
4. `phronesis-coverage` (needs `phronesis-syntax`, `phronesis-graph`)

From a clean checkout of the merged commit on `main`, run the following for
each crate in turn, with a short-lived token scoped to that crate:

```bash
CARGO_REGISTRY_TOKEN=<short-lived-token> cargo publish --locked -p phronesis-syntax
CARGO_REGISTRY_TOKEN=<short-lived-token> cargo publish --locked -p phronesis-drift
CARGO_REGISTRY_TOKEN=<short-lived-token> cargo publish --locked -p phronesis-graph
CARGO_REGISTRY_TOKEN=<short-lived-token> cargo publish --locked -p phronesis-coverage
```

Then revoke the tokens and register trusted publishing for all four (steps
3–5 above). Publishing requires the workspace versions of `phronesis` and
`phronesis-governance` that these crates depend on to be on crates.io, with
the APIs the new crates use. If either has changed since its last release, the
publish verification build fails; in that case publish the changed dependency
at a new shared version first rather than using `--no-verify`.

Before merging a new crate, add its explicit `[[package]]` entry with
`version_group = "workspace"` to `release-plz.toml`, update the crate lists
in this guide, and plan the first-publish step. The OIDC-only release job
can fail on that initial merge until manual publication and trusted-publisher
registration are complete. `scripts/verify-crates-io.py` discovers all
publishable workspace members automatically; no hard-coded list needs editing.

If a feature was squash-merged with a non-conventional title, release-plz may
propose a patch release instead of the house-rule minor release. Correct the
release PR or replace it before merging, updating the workspace version,
internal dependency requirements, Cargo-generated lockfile, and changelog
together. Do not merge both the superseded and replacement release PRs.

## Troubleshooting

- **Phantom release PR** (a Release PR appears with no real changes):
  two known causes here.
  - *Lockfile drift* (observed before this repo tracked `Cargo.lock`):
    published binary crates embed a lockfile. A newly resolved transitive
    dependency could make local packaging differ from the published tarball,
    so release-plz proposed a patch bump for the whole version group.
    `Cargo.lock` is now committed; preserve it and review intentional
    dependency updates rather than regenerating unrelated resolutions during
    a release.
  - release-plz [issue #1181](https://github.com/release-plz/release-plz/issues/1181)
    — workspace-dependency loop can make it think internal crates
    changed. Close the PR; if it recurs, check path-dependency version
    pins.
- **403 on publish**: the crates.io trusted-publishing registration does
  not match the workflow — verify owner `awaterma`, repo `phronesis`,
  and workflow filename exactly `release-plz.yml` (a renamed workflow
  file breaks the OIDC claim match), environment empty.
- **Release job skipped**: nothing was published, and the registry check was
  skipped too. In a red run, CI failed (see step 5) or the release calendar
  could not be read. In a green run, the release is held: see
  [Release calendar](#release-calendar).
- **Partial publish** (some crates published, then a failure — seen on
  v0.20.1 after a squash merge AND on v0.21.0 after a merge commit, so
  treat it as expected on any group release): a plain re-run
  does NOT fix this. If the failed run already created the `vX.Y.Z`
  tag, the re-run logs `Already published — Tag vX.Y.Z already exists`
  for every crate and exits green, because with
  `version_group = "workspace"` the shared tag is taken as proof the
  whole group is published — the registry is never consulted.

  As of 2026-08-03 `git_tag_name` is per-package, which should stop the
  masking at its source: each crate's tag now speaks only for that
  crate. Treat the recovery below as the fallback if a partial publish
  recurs, not as the expected routine it used to be.

  Recovery (v0.24.0 and earlier, or any future recurrence):

  1. Delete the tag for the crate that did not publish —
     `git push origin :refs/tags/<package>-vX.Y.Z`, or
     `:refs/tags/vX.Y.Z` for v0.24.0 and earlier.
  2. Re-run the release job **on the run whose commit is the release
     commit**, not the newest run — the tag is recreated at whatever
     sha that run checked out. Without the tag, release-plz checks
     crates.io per crate, skips the ones already published, publishes
     the remainder via OIDC, and recreates the tag.
  3. Confirm all nine crates show the new version on crates.io. The
     log wording distinguishes the two paths: `already published` is a
     registry check; `Already published - Tag vX.Y.Z already exists` is
     the tag shortcut that hides the bug.

  Worked example — v0.24.0, recovered 2026-08-03. `phronesis-mcp` was
  the missing crate; deleting `v0.24.0` and re-running the original
  release job (not the newest) published it and recreated the tag at
  the correct commit. A local `cargo publish` is NOT a substitute:
  crates.io rejects it with `403 ... can only be published using
  Trusted Publishing`, so recovery must go through CI.

  Full post-mortem:
  `docs/decisions/2026-07-18-release-tag-masks-partial-publish.md`.
