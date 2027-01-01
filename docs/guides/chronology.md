# Keep commits to your own time

The `chronology` pack is for a project you work on around a job. You say which
hours belong to the job; evenings, weekends, holidays and vacation days are
yours. During work hours Phronesis holds `git commit` and `git push`, or only
reminds you, whichever the project chooses. It can also keep releases out of
times you pick, such as Friday afternoons.

It is opt-in and not part of `base`:

```sh
phr-mcp init --packs rust,chronology
```

If the project already has a `.phronesis/rules.json`, add the pack to it. This
keeps the rules already in the file:

```sh
phr-mcp init --rules-only --packs chronology
```

## Set your hours

`init` creates `.phronesis/work-calendar.json` with work hours of Monday to
Friday, 09:00 to 17:00, on your machine's clock. Edit it to fit. This example
is made up:

```json
{
  "version": 1,
  "timezone": "Europe/Lisbon",
  "work_hours": {"days": ["Tue", "Wed", "Thu"], "start": "10:30", "end": "15:30"},
  "during_work_hours": "block",
  "holiday_years": [2030],
  "company_holidays": {"2030-04-09": "Founders' Day"},
  "personal_vacation": {"2030-07-02": "Beach", "2030-07-03": "Beach"}
}
```

With this calendar, a commit at 11:00 in Lisbon on an ordinary Tuesday is
blocked. The same commit goes through at 15:30, on a Friday, on April 9 and
on July 2.

| Field | Meaning | If left out |
|-------|---------|-------------|
| `version` | Always `1` | required |
| `timezone` | An IANA name such as `Europe/Lisbon`, or `local` for the machine's clock | required |
| `work_hours` | `days`, `start` and `end`. Times are `HH:MM`; `end` is the first minute that is yours, and can be `24:00` | Monday to Friday, 09:00 to 17:00 |
| `during_work_hours` | `block`, or `warn` for a reminder that lets the command through | `block` |
| `release_freeze` | A list of windows, each with `days`, `start` and `end` | none |
| `during_release_freeze` | `block` or `warn` | `block` |
| `company_holidays` | Dates (`YYYY-MM-DD`) and labels | none |
| `holiday_years` | The years `company_holidays` covers. In any other year, a commit gets a reminder to update the list | none, and no reminder |
| `personal_vacation` | Dates and labels, in any year | none |
| `source_url` | Where the company list came from. Phronesis does not open it | none |

Only the dates you list are days off. Nothing is inferred from public
holidays or from last year, and no network lookup happens.

Ready-to-copy calendars for five situations, and a short demo, are in
[`examples/chronology`](../../examples/chronology/README.md).

## No releases on Friday afternoon

`release_freeze` lists the times when nothing should go out. It is empty until
you fill it in:

```json
{
  "version": 1,
  "timezone": "Europe/Berlin",
  "work_hours": {"days": [], "start": "09:00", "end": "17:00"},
  "release_freeze": [
    {"days": ["Fri"], "start": "12:00", "end": "24:00"},
    {"days": ["Sat", "Sun"], "start": "00:00", "end": "24:00"}
  ]
}
```

The empty `days` in `work_hours` turns the work hours off, so here ordinary
commits and pushes are never held. Days off do not lift a freeze.

These commands count as a release:

- `cargo publish`, `cargo release`, `release-plz release`
- `npm`, `pnpm`, `yarn`, `bun`, `uv` or `poetry` with `publish`, and
  `twine upload` and `gem push`
- `gh release create`
- `git push` with `--tags`, `--follow-tags`, a `refs/tags/` name, or a version
  number such as `v1.2.3`

**What the freeze cannot see.** Phronesis judges commands an agent is about to
run. A release that starts anywhere else goes ahead: merging a release pull
request on the GitHub website or with `gh pr merge`, a CI job that publishes
after a merge, and a command a person types in their own terminal. If your
releases go out from CI, [check the freeze there](#check-from-ci) too. A dry run such as
`cargo publish --dry-run` is held like the real command, and so is a branch
named like a version, such as `release-1.2.3`.

### Check from CI

Keep a calendar in the repository, outside `.phronesis/`, and ask it in a job
that the publishing job needs:

```sh
phr-mcp chronology check-release --calendar .github/release-calendar.json
```

| Exit code | Meaning |
|-----------|---------|
| 0 | A release may go out. With `"during_release_freeze": "warn"` the output says a freeze applies |
| 3 | A freeze holds the release. The output names the window and when it ends |
| 2 | It could not decide: the calendar is missing or invalid. Do not release |

`--json` prints the same answer for scripts. Treat any other exit code as a
failure too.

Use an IANA time zone in that file, because `local` would be the runner's
clock. `--at 2030-06-14T15:00:00+02:00` checks another time, which is a quick
way to test a calendar. [`github-actions.yml`](../../examples/chronology/github-actions.yml)
is a workflow to copy.

The check reads the clock once. A publishing job that starts just before the
freeze can finish inside it, and a job the freeze stopped does not resume by
itself: rerun it when the window has passed.

## The rules

| Rule | Level | When it fires |
|------|-------|---------------|
| `chronology-hold-commit` | block | `git commit` or `git push` in work hours, with `"during_work_hours": "block"` |
| `chronology-remind-commit` | warn | the same, with `"during_work_hours": "warn"` |
| `chronology-hold-release` | block | a release command in a `release_freeze` window |
| `chronology-remind-release` | warn | the same, with `"during_release_freeze": "warn"` |
| `chronology-holidays-out-of-date` | warn | `git commit` or `git push` in a year missing from `holiday_years` |

Your own rules can use the same facts:

- `work_hours_now(?action, ?window)` is present only in work hours. `?action`
  is `block` or `warn`, and `?window` reads like `10:30-15:30 Europe/Lisbon`.
- `release_freeze_now(?action, ?window)` is the same for a release freeze.
- `work_calendar_day_off(?date, ?kind, ?label)` is present on a listed day;
  `?kind` is `company` or `personal`.
- `work_calendar_status(?status)` is `current` or `unconfigured_year`.
- `business_hours_local`, `weekday_local` and `hour_local` follow the calendar
  when there is one, so existing rules that use them pick up your hours, time
  zone and days off.

## Your dates stay on your machine

`init` adds `.phronesis/*` to `.gitignore` and makes no exception for
`work-calendar.json`, because it says when you are away. Check `git status`
if your project tracks `.phronesis/` some other way. In a clone without the
file, the `chronology` rules do nothing.

## What it does not do

- It sees commands an agent runs through Phronesis hooks. Commits you type in
  your own terminal are not checked.
- It matches `git commit` and `git push`. Merging through a website, through
  `gh`, or from inside a script is not caught.
- `work_hours` has one `start` and `end` for all its days, and no window can
  cross midnight.
- A calendar that does not load blocks every checked tool call, so a typo
  cannot quietly switch the pack off. Editing `work-calendar.json` itself
  stays possible, so the file can be repaired.
