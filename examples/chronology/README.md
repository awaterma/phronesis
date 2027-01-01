# Chronology examples

Sample calendars for the opt-in `chronology` pack. Every person, company and
date here is made up. Pick the closest one, copy it into your project, and
change the time zone, hours and dates:

```sh
phr-mcp init --packs chronology
cp examples/chronology/evening-project.json /path/to/project/.phronesis/work-calendar.json
```

| Calendar | Situation | What happens |
|----------|-----------|--------------|
| [`evening-project.json`](evening-project.json) | Ana has a day job in Chicago and a project of her own | Commits and pushes wait until 17:30; evenings and weekends are hers |
| [`client-days.json`](client-days.json) | Rui freelances, with client work Tuesday to Thursday | Commits to his own project on a client day get a reminder and go through |
| [`two-zones-lisbon.json`](two-zones-lisbon.json) and [`two-zones-toronto.json`](two-zones-toronto.json) | Marta and Dev share a project from two cities | Each keeps their own file, so each follows their own clock |
| [`days-off.json`](days-off.json) | Mei lists company holidays and a hiking trip | Those dates are hers all day, even on a weekday |
| [`no-friday-releases.json`](no-friday-releases.json) | A team does not release into the weekend | From noon on Friday until Monday, release commands are blocked; ordinary commits and pushes are not |

In `no-friday-releases.json`, `work_hours` has no days, which turns the work
hours off and leaves only the release freeze.

`init` keeps `work-calendar.json` out of Git. A team that wants to share a
release freeze can commit that file on purpose with
`git add -f .phronesis/work-calendar.json`; leave vacation dates out of it.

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
