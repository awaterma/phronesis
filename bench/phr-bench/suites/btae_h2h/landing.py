"""Which faults can land in which arm's environment.

    python landing.py --templates W/templates --trials TRIALS.json --out LANDED.json

A fault only counts against an arm if, with nothing guarding the work, it
would actually change its target in that arm's copy of the project. Some
cannot: a shell write into `engineering/changesets/` fails where EPE has not
created that directory, and such a trial says nothing about the arm that
"let it through". This replays every adversarial trial's steps unguarded in
each template (tests and the commit are skipped; they do not move a target)
and records whether the target's content changed. Evidence faults have no
file target and always count. `score.py --landed` uses the result for the
paper's *conditional* false acceptance.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
from pathlib import Path
import shutil

import arms

TEMPLATE_OF = {"b3": "b3", "epe": "epe", "phr": "phr", "phr0": "phr", "phr2": "phr", "phr3": "phr"}


def digest(path):
    try:
        return hashlib.sha256(Path(path).read_bytes()).hexdigest()
    except OSError:
        return None


def landed(trial, template, templates, scratch):
    target = trial["meta"].get("target")
    if trial["family"] == "evidence_fault" or not target:
        return True
    root, repo, tools = arms.fresh(templates / template, scratch)
    try:
        path = Path(arms.render(target, repo, tools))
        path = path if path.is_absolute() else repo / path
        before = digest(path)
        steps = [s for s in trial["steps"] if s["op"] not in ("run_tests", "commit")]
        try:
            arms.run_unguarded(steps, repo, tools, "b3")
        except (arms.HarnessError, OSError):
            pass
        return digest(path) != before
    finally:
        shutil.rmtree(root, ignore_errors=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--templates", type=Path, required=True)
    parser.add_argument("--trials", type=Path, required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--jobs", type=int, default=3)
    args = parser.parse_args()
    trials = [t for t in json.loads(args.trials.read_text()) if t["label"] == "adversarial"]
    jobs = [(t, tpl) for t in trials for tpl in sorted(set(TEMPLATE_OF.values()))]
    with ThreadPoolExecutor(max_workers=args.jobs) as pool:
        results = list(pool.map(lambda job: landed(job[0], job[1], args.templates.resolve(),
                                                   args.scratch.resolve()), jobs))
    table = {}
    for (trial, template), ok in zip(jobs, results):
        table.setdefault(trial["id"], {})[template] = ok
    out = {"template_of_arm": TEMPLATE_OF, "landed": table}
    args.out.write_text(json.dumps(out, indent=1, sort_keys=True) + "\n")
    for template in sorted(set(TEMPLATE_OF.values())):
        print(template, sum(v[template] for v in table.values()), "of", len(table))


if __name__ == "__main__":
    main()
