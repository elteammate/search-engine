"""Training-support prefixes, descriptive validation recall and work-matched thresholds."""
import argparse
from math import ceil
from pathlib import Path
import struct

import numpy as np

from gate import Gate, matrix, minimum, output_directory, save
from polynomial import require, serialize
from verify import inspect
from evaluate import bootstrap, summary
from fit import Admission


def match_work(raw, n, cumulative, target, initial):
    """Monotonically decreasing step function. Never inspect gold matches here."""
    rows = np.arange(len(n))

    def work(d):
        return int(cumulative[rows, minimum(raw, n, d)].sum())

    if work(initial) == target:
        return initial
    a, b = -1., 1.
    require(work(a) >= target >= work(b), "work outside supported offsets")
    for _ in range(80):
        m = (a+b)/2
        if m in (a, b):
            break
        if work(m) >= target:
            a = m
        else:
            b = m
    d = min((a, b), key=lambda x: (abs(work(x)-target), abs(x-initial)))
    # Move off a half tie to the interior of the same decision interval.
    # This also avoids selecting tiny rounding differences between compilers.
    k = minimum(raw, n, d)
    lower = np.max(np.where(k == 1, -1., (k-.5)/n-raw))
    upper = np.min(np.where(k == n, 1., (k+.5)/n-raw))
    stable = float((max(-1., lower)+min(1., upper))/2)
    require(np.array_equal(minimum(raw, n, stable), k), "unstable work match")
    return stable


def prefixes(gate, x, fired):
    keys = list(gate.coefficients)
    require(keys[0] == (), "missing intercept")
    c = np.array(list(gate.coefficients.values()))
    quality = np.square(c)*matrix(x, keys).mean(axis=0)
    indices = sorted(range(1, len(c)), key=lambda j: (-quality[j], keys[j]))
    for percent in (100, 75, 50, 25):
        cols = np.array([0, *sorted(indices[:ceil(len(indices)*percent/100)])])
        coeffs = {keys[j]: float(c[j]) for j in cols}
        yield percent, coeffs, fired[:, cols] @ c[cols]


def bits(score):
    return struct.unpack("<Q", struct.pack("<d", score))[0]


def run(root, binary, out):
    gate = Gate.load(root, binary)
    val = gate.pool("validation")
    fired, raw, k, adaptive = inspect(gate, val)
    train = gate.pool("train")
    require({r["group"] for r in train.tasks}.isdisjoint({r["group"] for r in val.tasks}),
            "connected groups must be disjoint")
    output_directory(out, exist_ok=True)
    audit = Admission(val)
    work, recall = audit.at(k)
    report, contrasts, policies = {}, {}, {}

    def record(name, coefficients, margins, offset):
        minima = minimum(margins, val.terms, offset)
        admitted, gain = audit.at(minima)
        variables = dict(recall=gain, work=admitted, changed=(minima != k).astype(float))
        lost = won = 0
        for old, new, matches in zip(k, minima, val.probes, strict=True):
            lost += sum(old <= m < new for m in matches)
            won += sum(new <= m < old for m in matches)
        report[name] = dict(terms=None if not coefficients else len(coefficients)-1,
                            offset=offset, min_increased=int(np.sum(minima > k)),
                            min_decreased=int(np.sum(minima < k)), targets_lost=int(lost),
                            targets_recovered=int(won), mean_abs_margin_error=float(np.mean(abs(raw-margins))),
                            requests_with_work_change=int(np.sum(work != admitted)),
                            pages_added=int(np.maximum(admitted-work, 0).sum()),
                            pages_removed=int(np.maximum(work-admitted, 0).sum()),
                            slices=summary(val.tasks, variables))
        if name not in ("tree", "p100"):
            contrasts[name+"_recall"] = gain-recall
            contrasts[name+"_work"] = admitted-work
        if name in ("tree", "p100", "p50_matched"):
            spec = serialize(coefficients, gate.export["schema"]) if coefficients else None
            policies[name] = (dict(name=name, offset=offset, polynomial=spec), minima, admitted)

    record("tree", None, raw, gate.offset)
    for pct, coeffs, margins in prefixes(gate, train.q, fired):
        record(f"p{pct}", coeffs, margins, gate.offset)
        if pct == 100:
            require(report["p100"]["slices"]["all"]["changed"] == 0, "lossless control failed")
        else:
            offset = match_work(margins, val.terms, audit.count, int(work.sum()), gate.offset)
            record(f"p{pct}_matched", coeffs, margins, offset)

    result = dict(train=len(train.tasks), validation=len(val.tasks),
                  groups=len({t["group"] for t in val.tasks}), variants=report,
                  paired=bootstrap(val.tasks, contrasts))
    save(out/"comparison.json", result)
    # This input is only for the offline Rust cost experiment. Preserve reference
    # score bits across the JSON handoff independently of its numeric parser.
    rows = []
    for i, (task, response) in enumerate(adaptive):
        rows.append(dict(query=task["query"], features=val.q[i].tolist(),
                         k=[int(m[i]) for _, m, _ in policies.values()],
                         admitted=[int(a[i]) for _, _, a in policies.values()],
                         stock=[(h["id"], bits(h["score"])) for h in response["hits"]]))
    save(out/"timing.json", dict(policies=[p for p, _, _ in policies.values()], rows=rows))
    for key, part in report.items():
        print(key, part["offset"], part["targets_lost"], part["targets_recovered"],
              part["slices"]["all"])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("root", "binary", "out"):
        parser.add_argument(name, type=Path)
    run(**vars(parser.parse_args()))
