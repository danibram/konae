"""Compare the sides of one or more result directories.

Usage: python3 summary.py [--against SIDE] RESULTS...

The rate and the CPU of each side are medians over the trials that other programs slowed the least.
The factor is the median over the rounds in which the host was about as busy for both sides.
"""
import argparse
import json
import statistics
from collections import defaultdict
from pathlib import Path

QUIET = 1.30  # The slowest a trial can be, against the best time of the fixed work, to count in a median.
BUSY = 1.60  # The same limit for a factor, where both sides had the same handicap.
CLOSE = (1.10, 1.25)  # How far apart the two trials of a round can be. The second value applies when no round meets the first.


def read(directories):
    trials = []
    for batch, directory in enumerate(directories):
        for line in (Path(directory) / "runs.jsonl").read_text().splitlines():
            row = json.loads(line)
            if not row.get("start"):
                trials.append({**row, "round": (batch, row["turn"])})
    return trials


def factors(trials, reference):
    rounds = defaultdict(dict)
    for row in trials:
        rounds[row["task"], row["round"]][row["side"]] = row
    pairs = defaultdict(list)
    for (task, _), sides in rounds.items():
        base = sides.get(reference)
        for side, row in sides.items():
            if not base or side == reference or max(row["slowness"], base["slowness"]) > BUSY:
                continue
            apart = max(row["slowness"], base["slowness"]) / min(row["slowness"], base["slowness"])
            pairs[task, side].append((apart, row["rps"] / base["rps"], row["cpu_us"] / base["cpu_us"]))
    chosen = {}
    for key, values in pairs.items():
        kept = next((k for limit in CLOSE if (k := [v for v in values if v[0] <= limit])), None)
        if kept:
            rates = [rate for _, rate, _ in kept]
            chosen[key] = (statistics.median(rates), min(rates), max(rates), statistics.median(cpu for *_, cpu in kept), len(kept))
    return chosen


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("results", nargs="+", help="Directories that run.sh wrote.")
    parser.add_argument("--against", default="next", help="The side that every factor divides by.")
    args = parser.parse_args()
    trials = read(args.results)
    compared = factors(trials, args.against)
    quiet = defaultdict(list)
    for row in trials:
        if row["slowness"] <= QUIET:
            quiet[row["task"], row["side"]].append(row)
    for task in dict.fromkeys(row["task"] for row in trials):
        print(task)
        for side in dict.fromkeys(row["side"] for row in trials if row["task"] == task):
            rows = quiet[task, side]
            line = f"  {side:40} "
            if rows:
                middle = lambda name: statistics.median(row[name] for row in rows)
                line += (f"{middle('rps'):7.0f} rps  p50 {middle('p50'):6.2f}  p99 {middle('p99'):7.2f} ms  "
                         f"cpu {middle('root_us'):5.0f}+{middle('workers_us'):.0f} us  pss {middle('pss_mib'):5.0f} MiB  n={len(rows)}")
            else:
                line += "no quiet trial"
            if (task, side) in compared:
                rate, low, high, cpu, count = compared[task, side]
                line += f"  | {rate:.2f}x [{low:.2f}-{high:.2f}] cpu {cpu:.2f}x n={count}"
            print(line)
    wrong, refused = (sum(row[name] for row in trials) for name in ("failed", "refused"))
    print(f"{len(trials)} trials, {sum(row['correct'] for row in trials)} correct replies, {wrong} wrong, {refused} refused")


if __name__ == "__main__":
    main()
