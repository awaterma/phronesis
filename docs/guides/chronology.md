# Choose when commits are allowed

The `chronology` pack gives a project a schedule. You set its work hours, then
choose whether `git commit` and `git push` are allowed only during those hours
or only outside them. At other times Phronesis blocks them, or only reminds
you. The pack can also keep releases out of times you pick, such as Friday
afternoons.

It is opt-in and not part of `base`:

```sh
phr-mcp init --packs rust,chronology
```

If the project already has a `.phronesis/rules.json`, add the pack to it. This
keeps the rules already in the file:

```sh
phr-mcp init --rules-only --packs chronology
```

## Set the schedule

`init` creates `.phronesis/work-calendar.json` with work hours of Monday to
Friday, 09:00 to 17:00, on your machine's clock, and allows commits outside
them. Edit it to fit. This made-up project allows commits only while its team
is there:

```json
{
  "version": 1,
  "timezone": "Europe/Lisbon",
  "work_hours": {"days": ["Tue", "Wed", "Thu"], "start": "10:30", "end": "15:30"},
  "allow_commits": "during_work_hours",
  "when_not_allowed": "block",
  "holiday_years": [2030],
  "holidays": {"2030-04-09": "Founders' Day"},
  "days_off": {"2030-07-02": "Office move", "2030-07-03": "Office move"}
}
```

With this calendar, a commit at 11:00 in Lisbon on an ordinary Tuesday goes
through. The same commit is blocked at 15:30, on a Friday, on April 9 and on
July 2. With `"allow_commits": "outside_work_hours"` each of those answers is
the other way around.

| Field | Meaning | If left out |
|-------|---------|-------------|
| `version` | Always `1` | required |
| `timezone` | An IANA name such as `Europe/Lisbon`, or `local` for the machine's clock | required |
| `work_hours` | `days`, `start` and `end`. Times are `HH:MM`; `end` is the first minute after work hours, and can be `24:00` | Monday to Friday, 09:00 to 17:00 |
| `allow_commits` | `during_work_hours`, `outside_work_hours` or `anytime` | `outside_work_hours` |
| `when_not_allowed` | `block`, or `warn` for a reminder that lets the command through | `block` |
| `release_freeze` | A list of windows, each with `days`, `start` and `end` | none |
| `during_release_freeze` | `block` or `warn` | `block` |
| `holidays` | Dates (`YYYY-MM-DD`) and labels | none |
| `holiday_years` | The years `holidays` covers. In any other year, a commit gets a reminder to update the list | none, and no reminder |
| `days_off` | Other dates and labels, in any year | none |
| `source_url` | Where the holiday list came from. Phronesis does not open it | none |

### Days off

A date in `holidays` or `days_off` has no work hours:

| `allow_commits` | On a day off |
|-----------------|--------------|
| `outside_work_hours` | Commits are allowed all day |
| `during_work_hours` | Commits are closed all day |
| `anytime` | Commits are allowed, as on any day |

A weekday missing from `work_hours.days` works the same way. Only the dates
you list are days off. Nothing is inferred from public holidays or from last
year, and no network lookup happens.

Ready-to-copy calendars for six situations, and a short demo, are in
[`examples/chronology`](../../examples/chronology/README.md).

## No releases on Friday afternoon

`release_freeze` lists the times when nothing should go out. It is empty until
you fill it in:

```json
{
  "version": 1,
  "timezone": "Europe/Berlin",
  "allow_commits": "anytime",
  "release_freeze": [
    {"days": ["Fri"], "start": "12:00", "end": "24:00"},
    {"days": ["Sat", "Sun"], "start": "00:00", "end": "24:00"}
  ]
}
```

With `"allow_commits": "anytime"`, ordinary commits and pushes are never held
here. Days off do not lift a freeze.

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
| `chronology-hold-commit` | block | `git commit` or `git push` at a time `allow_commits` does not allow |
| `chronology-remind-commit` | warn | the same, with `"when_not_allowed": "warn"` |
| `chronology-hold-release` | block | a release command in a `release_freeze` window |
| `chronology-remind-release` | warn | the same, with `"during_release_freeze": "warn"` |
| `chronology-holidays-out-of-date` | warn | `git commit` or `git push` in a year missing from `holiday_years` |

Your own rules can use the same facts:

- `commits_closed_now(?action, ?reason)` is present only when `allow_commits`
  does not allow a commit. `?action` is `block` or `warn`, and `?reason` says
  which hours apply.
- `release_freeze_now(?action, ?window)` is present in a release freeze.
  `?window` reads like `Fri 12:00-24:00 Europe/Berlin`.
- `work_calendar_day_off(?date, ?kind, ?label)` is present on a listed day;
  `?kind` is `holiday` or `day_off`.
- `work_calendar_status(?status)` is `current` or `unconfigured_year`.
- `business_hours_local`, `weekday_local` and `hour_local` follow the calendar
  when there is one, so existing rules that use them pick up its hours, time
  zone and days off. `business_hours_local` means work hours, whichever way
  `allow_commits` is set.

## Your dates stay on your machine

`init` adds `.phronesis/*` to `.gitignore` and makes no exception for
`work-calendar.json`, because it can say when someone is away. Check `git status`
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
