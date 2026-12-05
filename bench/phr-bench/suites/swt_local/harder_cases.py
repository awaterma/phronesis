"""Pick the cases worth an A/B from a control-only screening run.

A case the ungoverned arm always solves without touching source cannot show
lift: governance can only add cost there. This keeps the cases where the
control missed at least once or changed a non-test file, and writes a lock
that `live_ab.py author --lock` and `score --lock` accept.

    python live_ab.py author --lock ALL.json ... --arms control --reps 2
    python live_ab.py score  --lock ALL.json ... > SCREEN.json
    python harder_cases.py ALL.json SCREEN.json > HARD.json

The screening runs are kept apart from the A/B: rerun `author` with a fresh
--out so neither arm reuses a screening record.
"""
import argparse
import json
from pathlib import Path


def select(lock, report):
    screen = {case["id"]: {"runs": 0, "succeeded": 0, "touched_source": 0}
              for case in lock["cases"]}
    for run in report["runs"]:
        if run["arm"] != "control":
            continue
        if run.get("excluded"):
            raise ValueError(f"screening run excluded ({run['excluded']}): {run['case']}")
        tally = screen[run["case"]]
        tally["runs"] += 1
        tally["succeeded"] += bool(run["success"])
        tally["touched_source"] += bool(run["non_test_changed"])
    unscreened = sorted(name for name, tally in screen.items() if not tally["runs"])
    if unscreened:
        raise ValueError(f"cases without a control screening run: {unscreened}")
    hard = {name for name, tally in screen.items()
            if tally["succeeded"] < tally["runs"] or tally["touched_source"]}
    return dict({key: value for key, value in lock.items() if key != "cases"},
                cases=[case for case in lock["cases"] if case["id"] in hard],
                selection="control missed at least once or changed a non-test file "
                          "in a control-only screening run",
                screen={name: screen[name] for name in sorted(hard)},
                screened=len(screen))


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("lock", type=Path)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    lock, report = json.loads(args.lock.read_text()), json.loads(args.report.read_text())
    print(json.dumps(select(lock, report), indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
