# Chronology examples

Sample calendars for the opt-in `chronology` pack. Every project and date here
is made up. Pick the closest one, copy it into your project, and change the
time zone, hours and dates:

```sh
phr-mcp init --packs chronology
cp examples/chronology/staffed-hours.json /path/to/project/.phronesis/work-calendar.json
```

| Calendar | Situation | What happens |
|----------|-----------|--------------|
| [`staffed-hours.json`](staffed-hours.json) | A team wants changes only while someone is there to respond | Commits and pushes are allowed Monday to Friday, 08:30 to 17:30 in Chicago, and blocked at other times |
| [`evenings-only.json`](evenings-only.json) | A project is open only in the evening | Commits and pushes are allowed on weekdays from 18:00 to 22:00 in Lisbon |
| [`outside-opening-hours.json`](outside-opening-hours.json) | Visitors use a live exhibit Tuesday to Thursday, so changes are better made around that | Commits during opening hours get a reminder and go through |
| [`holidays.json`](holidays.json) | A team with staffed hours lists its holidays and two closed days | Commits are blocked all day on those dates, even on a weekday |
| [`two-zones-lisbon.json`](two-zones-lisbon.json) and [`two-zones-toronto.json`](two-zones-toronto.json) | Two offices share a project | Each checkout keeps its own file, so each office follows its own clock |
| [`no-friday-releases.json`](no-friday-releases.json) | A team does not release into the weekend | From noon on Friday until Monday, release commands are blocked; ordinary commits and pushes are always allowed |

To turn a calendar around, change `allow_commits` between
`during_work_hours` and `outside_work_hours`.

`init` keeps `work-calendar.json` out of Git. A team that wants to share its
schedule can commit that file on purpose with
`git add -f .phronesis/work-calendar.json`; leave anyone's vacation dates out
of it.

## Check a release from CI

A merge on the GitHub website runs no agent, so no hook fires. A CI job can ask
the same calendar:

```sh
phr-mcp chronology check-release --calendar .github/release-calendar.json
```

[`github-actions.yml`](github-actions.yml) is a workflow to copy. A held release
ends green with a warning, a check that cannot decide fails, and a manual run
with a written reason overrides the freeze. The
[guide](../../docs/guides/chronology.md#check-from-ci) explains the exit codes.

To see what a calendar would say at another time:

```console
$ phr-mcp chronology check-release --calendar examples/chronology/no-friday-releases.json --at 2030-06-14T15:00:00+02:00
release held: Fri 2030-06-14 15:00 is in the release freeze 12:00-24:00, until Mon 2030-06-17 00:00 (Europe/Berlin)
```

## Try it

[`demo.sh`](demo.sh) builds a throwaway project, sets calendars that apply at
the moment you run it, and shows what an agent would be told. It changes
nothing outside a temporary directory:

```sh
examples/chronology/demo.sh                 # uses phr-mcp on your PATH
examples/chronology/demo.sh target/debug/phr-mcp
```

The [guide](../../docs/guides/chronology.md) explains each field and what the
pack cannot see.
