"""Confirm optimizations preserve pre-test pools, scores, features and audit counters."""
import argparse
from hashlib import sha256
import json
from pathlib import Path

from collection import check, encode
from retrieve import blocks, checksum, load_panel, results


def canonical(record):
    # Timings alone are machine-dependent. Keep admissions, skipped scores,
    # field features, probe results and tie order in the byte comparison.
    stats = record["stats"]
    return encode(dict(record, stats={k: v for k, v in stats.items() if not k.endswith("_ms")}))


def compare(panels, before, after, split, mode):
    tasks = load_panel(panels, split)
    systems = (before, after)
    plans = [json.loads((blocks(folder, split, mode)/"plan.json").read_text()) for folder in systems]
    binaries = [plan.pop("binary") for plan in plans]
    check(plans[0] == plans[1], "different retrieval plans")
    check(plans[0]["tasks"] == checksum(panels/f"{split}.jsonl"), "different panel")
    rows = [results(folder, split, mode, tasks) for folder in systems]
    h = sha256()
    hits = 0
    for (task, a), (_, b) in zip(*rows, strict=True):
        left = canonical(a)
        check(left == canonical(b), f"different {split} {mode} result on {task['uid']}")
        h.update((left + "\n").encode())
        hits += len(a["candidates" if mode == "pool" else "hits"])
    return dict(split=split, mode=mode, queries=len(tasks), candidates=hits, binary_sha256=binaries,
                panel_sha256=plans[0]["tasks"], results_sha256=h.hexdigest())


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("panels", "before", "after"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    report = [compare(args.panels, args.before, args.after, split, mode)
              for split, modes in (("train", ("pool",)), ("validation", ("pool", "bm25", "fields", "half")))
              for mode in modes]
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
