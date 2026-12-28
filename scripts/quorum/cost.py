"""Paired query-group inference for the isolated Rust polynomial cost replay."""
import argparse
from pathlib import Path
import json
import sys

import numpy as np

from gate import FROZEN, read, save
from polynomial import require
from retrieve import checksum, load_panel

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from paired_latency import paired as grouped


def paired(times, groups, reps=10_000):
    return grouped(times, groups, reps, labels=("tree", "half_terms"))


def run(panels, folder):
    require(checksum(panels/"validation.jsonl") == read(FROZEN)["splits"]["validation"]["sha256"],
            "wrong panel")
    tasks = load_panel(panels, "validation")
    events = [json.loads(r) for r in (folder/"elapsed.jsonl").read_text().splitlines()]
    require(len(events) == 15+len(tasks), "expected 15 timing passes and all validation queries")
    gate = np.array([row["gate_ns"] for row in events[:15]])
    require(gate.shape == (15, 3) and (gate > 0).all(), "incomplete gate timings")
    measured = events[15:]
    require([r["row"] for r in measured] == list(range(len(tasks))), "unpaired timings")
    retrieval = np.array([row["search_ms"] for row in measured])
    require(retrieval.shape == (len(tasks), 2, 2) and (retrieval > 0).all(), "bad timing")
    times = np.median(retrieval, axis=2)
    result = dict(queries=len(tasks), warm_repeats=2, passes=len(gate),
                  gate_median_ns=dict(zip(("tree", "full", "half_terms"),
                                          np.median(gate, axis=0).tolist(), strict=True)),
                  retrieval=paired(times, [r["group"] for r in tasks]))
    save(folder/"cost.json", result)
    print(json.dumps(result))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("panels", type=Path)
    parser.add_argument("folder", type=Path)
    run(**vars(parser.parse_args()))
