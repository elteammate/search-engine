"""Paired query-group inference for the isolated Rust polynomial cost replay."""
import argparse
from pathlib import Path
import json

import numpy as np

from gate import FROZEN, read, save
from polynomial import require
from retrieve import checksum, load_panel


def paired(times, groups, reps=10_000):
    """Nearest-rank percentiles of per-query medians. Resample entire groups together."""
    _, inv = np.unique(groups, return_inverse=True)
    n = int(inv.max()) + 1
    rng = np.random.default_rng(4123)
    order = np.argsort(times, axis=0)
    ps = np.array([50, 95])
    observed = np.percentile(times, ps, axis=0, method="inverted_cdf")
    draws = np.zeros((reps, len(ps)))
    for first in range(0, reps, 64):
        size = min(64, reps-first)
        indexes = rng.integers(n, size=(size, n)) + (np.arange(size)*n)[:, None]
        weights = np.bincount(indexes.ravel(), minlength=size*n).reshape(size, n)
        for system in range(2):
            idx = order[:, system]
            counts = weights[:, inv[idx]].cumsum(axis=1)
            for i, p in enumerate(ps):
                ranks = (counts*100 < p*counts[:, -1:]).sum(axis=1)
                draws[first:first+size, i] += (2*system-1)*times[idx[ranks], system]
    bounds = np.quantile(draws, [.025, .975], axis=0)
    return {f"p{p}_ms": dict(tree=float(a), half_terms=float(b), delta=float(b-a),
                             paired_ci95=bounds[:, i].tolist())
            for i, (p, (a, b)) in enumerate(zip(ps, observed, strict=True))}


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
