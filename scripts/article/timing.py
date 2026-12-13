"""Pair training-panel timings by question. Skip the first pass of each process."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
import random
from statistics import median

from replay import percentile


def read(paths, metric="total_ms"):
    times, outputs = defaultdict(list), {}
    for path in paths:
        for line in path.read_text().splitlines():
            row = json.loads(line)
            key = (row["lang"], row["qid"])
            if outputs.setdefault(key, row["hash"]) != row["hash"]:
                raise ValueError("nondeterministic top K")
            if row["repeat"] > 0:
                times[key].append(row[metric])
    if times.keys() != outputs.keys() or len(set(map(len, times.values()))) != 1:
        raise ValueError("incomplete measured rounds")
    return {k: median(v) for k, v in times.items()}, outputs, len(next(iter(times.values())))


def compare(before, after, same=True, metric="total_ms"):
    a, ids, n = read(before, metric)
    b, actual, m = read(after, metric)
    if a.keys() != b.keys() or (same and ids != actual):
        raise ValueError("unpaired questions or changed result IDs/scores")
    keys = sorted(a)
    out = dict(queries=len(keys), warm_repeats=[n, m], identical=ids == actual)
    if metric != "total_ms":
        out["metric"] = metric
    out.update(paired_times(a, b))
    return out


def paired_times(a, b):
    if not a or a.keys() != b.keys():
        raise ValueError("empty or unmatched timings")
    keys = sorted(a)
    out = {}
    for q in (50, 95):
        rng = random.Random(4123)

        def stat(rows, sample):
            return percentile([rows[k] for k in sample], q / 100)

        da, db = stat(a, keys), stat(b, keys)
        deltas = []
        for _ in range(10000):
            sample = rng.choices(keys, k=len(keys))
            deltas.append(stat(b, sample) - stat(a, sample))
        out[f"p{q}_ms"] = dict(before=da, after=db, delta=db-da,
                               diff_ci95=[percentile(deltas, p) for p in (.025, .975)])
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--before", nargs="+", type=Path, required=True)
    parser.add_argument("--after", nargs="+", type=Path, required=True)
    parser.add_argument("--allow-ranking-change", action="store_true")
    parser.add_argument("--metric", default="total_ms",
                        choices=("total_ms", "lookup_ms", "scoring_ms", "forward_ms", "features_ms"))
    args = parser.parse_args()
    print(json.dumps(compare(args.before, args.after, not args.allow_ranking_change, args.metric), indent=2))


if __name__ == "__main__":
    main()
