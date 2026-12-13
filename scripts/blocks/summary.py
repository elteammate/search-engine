"""Compare complete audit traces and compact intermediate timing contrasts for review."""
import argparse
from collections import Counter, defaultdict
import json
from pathlib import Path

import numpy as np

from report import ARMS, identity, read
from bench import check, digest, validate_work
from replay import percentile
from paired_latency import paired


SIZES = dict(questions=96, adaptive=96, aliases=96, half=96, filtered=24,
             date=32, title=24, body=24, single=36, validation=3222)


def proofs(paths):
    # Recover the ordered-ID/score and result fingerprints independently
    # of the timing process, and compare successive implementations.
    seen, defaults, out = {}, {}, {}
    for path in paths:
        stamp, rows = read(path)
        check(stamp["mode"] == "proof" and not stamp["repeats"], "expected proof")
        panels = Counter(r["panel"] for r in rows)
        check(panels == {p: SIZES[p] for p in stamp["panels"]}, f"incomplete panels {path}")
        check(len({identity(r) for r in rows}) == len(rows), "duplicate request")
        for row in rows:
            validate_work(row, row)
        arm = "full_lists" if stamp["tuning"] else stamp.get("reference_source", "published")
        order = digest([(identity(r), r["pre_hash"]) for r in rows])
        final = digest([(identity(r), r["result_hash"]) for r in rows])
        key = stamp["manifest"], stamp["requests"], tuple(stamp["tuning"] or ())
        check(seen.setdefault(key, (order, final)) == (order, final),
              f"disagreement between traces at {path}")
        # A retuned pair agreeing with itself would be a weak test if both
        # commands accidentally ignored the override. Compare the ordered
        # lexical scores with the corresponding published default requests.
        control = defaults.setdefault(stamp["manifest"], {})
        if not stamp["tuning"]:
            control.update((identity(r), r) for r in rows)
        out[path.name] = dict(plan=stamp, oracle=arm, counts=panels, pre_l2=order,
                              reranked_and_counts=final, hits=sum(r["size"] for r in rows),
                              queries_skipping=sum(r["blocks"]["read"] < r["blocks"]["available"]
                                                   for r in rows))
        if stamp["tuning"] and all(identity(r) in control for r in rows):
            diff = {k: sum(r[k] != control[identity(r)][k] for r in rows)
                    for k in ("pre_hash", "result_hash", "minimum_match", "scored", "pruned")}
            check(diff["pre_hash"] and not diff["minimum_match"] and not diff["scored"],
                  "retuning did not change scores or changed admission")
            out[path.name]["different_from_default"] = diff
    return out


def relative(rows, repeats):
    """Paired median of within-query time ratios, helpful for the disabled-path control."""
    times = defaultdict(list)
    for r in rows:
        if r["repeat"]:
            times[identity(r)].append([r[a]["total_ms"] for a in ARMS])
    check(all(len(v) == repeats for v in times.values()), "missing observations")
    before, after = np.median(np.array(list(times.values())), axis=1).T
    check(np.all(before > 0), "zero reference time")
    # The reference in this bootstrap is one, so the paired differences
    # are the median relative changes. Keep connected groups intact.
    rate = paired(np.column_stack((np.ones_like(before), after/before)),
                  [key[-1] for key in times])["p50_ms"]
    return [f"{100*v:.3f}" for v in (rate["delta"], *rate["paired_ci95"])]


def contrasts(paths):
    """Each row is a direct pair. Different runs may have different machine load."""
    columns = ["run", "panel", "n", "passes", "before_sha256", "after_sha256",
               "before_p50", "after_p50", "lower50", "upper50", "before_p95", "after_p95",
               "lower95", "upper95", "faster", "new_payload_saved", "new_runs",
               "median_pct_change", "lower_pct", "upper_pct"]
    yield columns
    for path in paths:
        report = json.loads((path/"report.json").read_bytes())
        plan, events = read(path)
        check(plan["mode"] == "warm" and plan == report["plan"], "expected paired CLI times")
        for panel in plan["panels"]:
            part = report["panels"][panel]["all"]
            work, paired = part["work"], part["paired"]
            check(part["n"] == SIZES[panel], "missing timings")
            values = []
            for key in ("p50_ms", "p95_ms"):
                p = paired[key]
                values.extend(f"{v:.5f}" for v in (p["before"], p["after"], *p["paired_ci95"]))
            yield [path.name, panel, part["n"], plan["repeats"],
                   plan.get("baseline_variant", plan["reference"]), plan["candidate"],
                   *values, part["faster"], work["payload_skipped"], work["indexed"]["read_runs"],
                   *relative([r for r in events if r["panel"] == panel], plan["repeats"])]


def initial(paths):
    # Descriptive only. The first arm can populate the page cache for the other.
    yield ["run", "panel", "arm", "n", "charged", "charged_when_first", "storage_bytes",
           "file_bytes", "file_calls", "p50_ms", "p95_ms"]
    for path in paths:
        plan, events = read(path)
        for name in plan["panels"]:
            rows = [r for r in events if r["panel"] == name and not r["repeat"]]
            check(len(rows) == SIZES[name], "missing initial samples")
            for arm in ARMS:
                times = [r[arm]["total_ms"] for r in rows]
                charged = [r for r in rows if r[arm]["storage_bytes"] > 0]
                yield [path.name, name, arm, len(rows), len(charged),
                       sum(r["first"] == arm for r in charged),
                       *(sum(r[arm][key] for r in rows)
                         for key in ("storage_bytes", "file_bytes", "file_calls")),
                       *(f"{percentile(times, q):.5f}" for q in (.5, .95))]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kind", choices=["proofs", "contrasts", "initial"])
    parser.add_argument("paths", type=Path, nargs="+")
    args = parser.parse_args()
    check(len({p.name for p in args.paths}) == len(args.paths), "use distinct run names")
    if args.kind == "proofs":
        print(json.dumps(proofs(args.paths), allow_nan=False, indent=2, sort_keys=True))
    else:
        for line in (contrasts if args.kind == "contrasts" else initial)(args.paths):
            print(*line, sep="\t")
