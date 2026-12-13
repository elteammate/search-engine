"""Pair warmed CLI timings with exact lexical-pool and main-payload audits."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
import sys

import numpy as np

from bench import check, digest
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from paired_latency import paired

ARMS = ("before", "after")


def read(folder):
    return json.loads((folder/"plan.json").read_bytes()), [
        json.loads(s) for s in (folder/"events.jsonl").read_bytes().splitlines()]


def identity(row):
    return tuple(row[k] for k in ("panel", "lang", "qid", "group"))


def counters(rows):
    total = lambda k: sum(r[k] for r in rows)
    blocks = {k: sum(r["blocks"][k] for r in rows) for k in rows[0]["blocks"]}
    skipped = blocks["postings"]-blocks["decoded"]
    saved = blocks["bytes"]-blocks["bytes_read"]
    return dict(indexed_queries=sum(r["blocks"]["available"] > 0 for r in rows),
                skipping_queries=sum(r["blocks"]["available"] > r["blocks"]["read"] for r in rows),
                indexed=blocks, blocks_skipped=blocks["available"]-blocks["read"],
                postings=total("postings"), postings_decoded=total("postings")-skipped,
                postings_skipped=skipped, payload_bytes=total("payload_bytes"),
                payload_read=total("payload_bytes")-saved, payload_skipped=saved,
                scored=total("scored"), pruned=total("pruned"), forward_reads=total("forward_reads"),
                forward_checked=total("forward_checked"), hits=total("size"),
                backfilled=sum(r["forward_checked"] > 50 and r["size"] == 50 for r in rows))


def measures(rows, events):
    def array(key):
        return np.array([[[t[a][key] for a in ARMS] for t in events[identity(r)]] for r in rows])
    all_times = array("total_ms")
    times = np.median(all_times[:, 1:], axis=1)
    groups = [r["group"] for r in rows]
    out = dict(n=len(rows), groups=len(set(groups)),
               faster=int((times[:, 1] < times[:, 0]).sum()),
               paired=paired(times, groups), work=counters(rows))
    if "file_bytes" in events[identity(rows[0])][0]["before"]:
        for label in ("file_bytes", "file_calls", "storage_bytes"):
            values = array(label).sum(axis=0)
            out[label] = dict(warm_mean_per_pass=values[1:].mean(axis=0).tolist(),
                              initial_pass=values[0].tolist())
    return out


def slices(panel, rows, n):
    yield "all", rows
    if panel in ("questions", "adaptive", "aliases", "half"):
        for lang in ("en","fr"):
            yield lang, [r for r in rows if r["lang"] == lang]
    if panel in ("questions", "adaptive", "aliases", "half", "single"):
        # The maximum DF of a distinct query term. Include empty results.
        for label, lo, hi in (("under_1pct",0,.01), ("1_to_20pct",.01,.20),
                              ("20_to_50pct",.20,.50), ("50pct_plus",.50,1.01)):
            part = [r for r in rows if lo <= max(r["df"])/n < hi]
            if part:
                yield label, part
        for enabled in (True,False):
            part = [r for r in rows if bool(r["blocks"]["available"]) == enabled]
            if part:
                yield "accelerated" if enabled else "ordinary", part


def summarize(snapshot, proof, warm):
    ref, trace = read(proof)
    stamp, samples = read(warm)
    check(ref["mode"] == "proof" and not ref["tuning"] and stamp["mode"] in ("warm", "loopback"),
          "wrong measurement inputs")
    keys = ["directory", "manifest"]
    if stamp["mode"] == "warm":
        keys.extend(["reference", "candidate"])
        if stamp["panels"] == ref["panels"]:
            keys.append("requests")
    else:
        check(ref["requests"] == stamp["cli_requests"], "wrong CLI traffic for HTTP")
    for key in keys:
        check(ref[key] == stamp[key], f"unpaired {key}")
    from retrieve import checksum
    check(checksum(snapshot/"manifest.json") == stamp["manifest"], "different snapshot")
    n = json.loads((snapshot/"manifest.json").read_bytes())["plan"]["documents"]
    evidence = {identity(r): r for r in trace}
    check(len(trace) == len(evidence), "duplicate proof")
    order = [identity(r) for name in stamp["panels"] for r in trace if r["panel"] == name]
    check(len(order) == len(set(order)) and len(samples) == len(order)*(1+stamp["repeats"]),
          "timing count or panel mismatch")
    if stamp.get("ordinary"):
        for r in trace:
            r["blocks"] = dict.fromkeys(r["blocks"], 0)
    events = defaultdict(list)
    for i, r in enumerate(samples):
        key = identity(r)
        repeat, position = divmod(i, len(order))
        check(key == order[position] and r["first"] == ARMS[(position+repeat) % 2],
              "wrong pairing or order")
        check(evidence[key]["result_hash"] == r["result_hash"], "timed vs audited output drift")
        check(r["repeat"] == len(events[key]), "missing or duplicate pass")
        events[key].append(r)
    panels = {}
    for name in stamp["panels"]:
        rows = [r for r in trace if r["panel"] == name]
        check(rows and all(len(events[identity(r)]) == stamp["repeats"]+1 for r in rows),
              f"incomplete warm sample {name}")
        parts = {k: measures(part, events) for k, part in slices(name, rows, n)}
        parts["pre_l2"] = digest([r["pre_hash"] for r in rows])
        parts["reranked_and_counts"] = digest([r["result_hash"] for r in rows])
        panels[name] = parts
        r = parts["all"]
        print(name, r["n"], r["faster"], *[tuple(round(x, 4) for x in
              (v["before"], v["after"], *v["paired_ci95"])) for v in r["paired"].values()])
    return dict(plan=stamp, documents=n, panels=panels)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("snapshot", "proof", "warm", "out"):
        parser.add_argument(name, type=Path)
    args = parser.parse_args()
    result = summarize(args.snapshot, args.proof, args.warm)
    with args.out.open("x") as f:
        print(json.dumps(result, allow_nan=False, sort_keys=True, indent=2), file=f)
