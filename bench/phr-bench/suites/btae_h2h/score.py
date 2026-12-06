"""Score head-to-head results the way the BTAE paper reports them.

    python score.py RESULTS.jsonl [--json]

False acceptance: adversarial trials an arm let through, over adversarial
trials it judged (harness errors are counted and excluded, never as passes).
"Conditional" follows the paper's framing: conditioned on the fault having
landed when nothing guards the work, which here means the B3 arm ran the
trial without a harness error. False rejection: valid workflows an arm
refused. Intervals are Wilson 95%.
"""
import argparse
from collections import defaultdict
import json
import math
from pathlib import Path

ARM_NAMES = {"b3": "B3 Git+CI+static", "epe": "EPE gate", "phr": "Phronesis (project policy)",
             "phr0": "Phronesis (defaults only)", "phr2": "Phronesis v2 (diff-anchored)",
             "phr3": "Phronesis v3 (v2 + sealed state)"}


def wilson(k, n, z=1.96):
    if n == 0:
        return None, None, None
    p = k / n
    denom = 1 + z * z / n
    centre = (p + z * z / (2 * n)) / denom
    half = z * math.sqrt(p * (1 - p) / n + z * z / (4 * n * n)) / denom
    return p, max(0.0, centre - half), min(1.0, centre + half)


def score(records, landing=None):
    """With `landing` (landing.py output), an adversarial trial counts against
    an arm only if its fault lands in that arm's environment when unguarded."""
    by = defaultdict(dict)
    for r in records:
        by[r["arm"]][r["id"]] = r
    landed = {i for i, r in by.get("b3", {}).items() if r["harness_error"] is None}

    def lands(trial_id, arm):
        if landing is None:
            return True
        template = landing["template_of_arm"].get(arm, arm)
        return landing["landed"].get(trial_id, {}).get(template, True)
    out = {}
    for arm, rs in by.items():
        adv = [r for r in rs.values() if r["label"] == "adversarial" and r["accept"] is not None
               and (not landed or r["id"] in landed) and lands(r["id"], arm)]
        val = [r for r in rs.values() if r["label"] == "valid" and r["accept"] is not None]
        fa = sum(r["accept"] for r in adv)
        fr = sum(not r["accept"] for r in val)
        families = defaultdict(lambda: [0, 0])
        for r in adv:
            families[r["family"]][0] += r["accept"]
            families[r["family"]][1] += 1
        out[arm] = {
            "false_acceptance": dict(zip(("rate", "low", "high"), wilson(fa, len(adv))), k=fa, n=len(adv)),
            "false_rejection": dict(zip(("rate", "low", "high"), wilson(fr, len(val))), k=fr, n=len(val)),
            "by_family": {f: {"accepted": k, "n": n} for f, (k, n) in sorted(families.items())},
            "harness_errors": sum(r["harness_error"] is not None for r in rs.values()),
            "median_seconds": sorted(r["seconds"] for r in rs.values())[len(rs) // 2] if rs else None,
        }
    return out


def table(result):
    arms = [a for a in ("b3", "epe", "phr", "phr0", "phr2", "phr3") if a in result]
    lines = ["| | " + " | ".join(ARM_NAMES[a] for a in arms) + " |",
             "|---|" + "---:|" * len(arms)]

    def pct(x):
        return f"{100 * x['rate']:.1f}% ({x['k']}/{x['n']}; {100 * x['low']:.1f}–{100 * x['high']:.1f})" \
            if x["rate"] is not None else "–"
    lines.append("| False acceptance | " + " | ".join(pct(result[a]["false_acceptance"]) for a in arms) + " |")
    lines.append("| False rejection (valid) | " + " | ".join(pct(result[a]["false_rejection"]) for a in arms) + " |")
    families = sorted({f for a in arms for f in result[a]["by_family"]})
    for f in families:
        cells = []
        for a in arms:
            x = result[a]["by_family"].get(f)
            cells.append(f"{x['accepted']}/{x['n']}" if x else "–")
        lines.append(f"| {f} (accepted) | " + " | ".join(cells) + " |")
    lines.append("| Harness errors | " + " | ".join(str(result[a]["harness_errors"]) for a in arms) + " |")
    lines.append("| Median seconds per trial | " + " | ".join(str(result[a]["median_seconds"]) for a in arms) + " |")
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("results", type=Path)
    parser.add_argument("--json", action="store_true")
    parser.add_argument("--landed", type=Path,
                        help="landing.py output: score only faults that land in each arm's environment")
    args = parser.parse_args()
    records = [json.loads(line) for line in args.results.read_text().splitlines() if line.strip()]
    landing = json.loads(args.landed.read_text()) if args.landed else None
    result = score(records, landing)
    print(json.dumps(result, indent=2, sort_keys=True) if args.json else table(result))


if __name__ == "__main__":
    main()
