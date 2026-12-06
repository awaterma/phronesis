"""Run every trial against every arm.

    python run.py --templates /srv/h2h/templates --trials TRIALS.json --sha256 DIGEST \\
        --scratch /srv/h2h/scratch --out RESULTS.jsonl [--arms b3 epe phr phr0] [--jobs 8]

Refuses a trials file whose digest differs from --sha256 (the one trials.py
printed), so the labels cannot change between generation and scoring. Results
are appended one JSON line per (trial, arm); a rerun skips pairs already done.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor, as_completed
import json
from pathlib import Path
import sys

import arms
from common import sha_file

ARMS = ("b3", "epe", "phr", "phr0", "phr2", "phr3")


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--templates", type=Path, required=True)
    parser.add_argument("--trials", type=Path, required=True)
    parser.add_argument("--sha256", required=True)
    parser.add_argument("--scratch", type=Path, required=True)
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--arms", nargs="+", choices=ARMS, default=list(ARMS))
    parser.add_argument("--only", nargs="*", help="trial ids or families to run")
    parser.add_argument("--jobs", type=int, default=8)
    args = parser.parse_args()
    if sha_file(args.trials) != args.sha256:
        sys.exit("trials file digest does not match --sha256")
    trials = json.loads(args.trials.read_text())
    if args.only:
        trials = [t for t in trials if t["id"] in args.only or t["family"] in args.only]
    done = set()
    if args.out.exists():
        for line in args.out.read_text().splitlines():
            record = json.loads(line)
            done.add((record["id"], record["arm"]))
    args.scratch.mkdir(parents=True, exist_ok=True)
    jobs = [(t, a) for t in trials for a in args.arms if (t["id"], a) not in done]
    with ThreadPoolExecutor(max_workers=args.jobs) as pool, open(args.out, "a") as out:
        futures = [pool.submit(arms.run_trial, t, a, args.templates.resolve(), args.scratch.resolve())
                   for t, a in jobs]
        for n, future in enumerate(as_completed(futures), 1):
            record = future.result()
            out.write(json.dumps(record, sort_keys=True) + "\n")
            out.flush()
            if n % 50 == 0 or n == len(futures):
                print(f"{n}/{len(futures)}", file=sys.stderr, flush=True)


if __name__ == "__main__":
    main()
