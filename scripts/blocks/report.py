"""Pair warmed CLI timings with exact lexical-pool and main-payload audits."""
import argparse
from collections import defaultdict
import json
from pathlib import Path
import sys

import numpy as np

from bench import check, digest, traffic
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from paired_latency import paired
from output_paths import new_output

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


def single_words(path, rows, events, n):
    """Measure occurrences per matching article independently of document frequency."""
    audit = json.loads(path.read_bytes())
    source = sorted(audit["frequencies"], key=lambda w: (-w["df"], w["word"]))
    check(audit["documents"] == n and len(source) == audit["terms"] == 256
          and sum(w["df"] for w in source) == audit["postings"], "wrong frequency audit")
    cases = []
    for row, (_, rank, _, req) in zip(rows, traffic("single", None, None), strict=True):
        word = source[int(rank)-1]
        check(rank == row["qid"] and req["query"] == word["word"] and row["df"] == [word["df"]]
              and row["payload_bytes"] == word["bytes"] and row["blocks"]["available"],
              "single-word control differs from directory")
        row["mean_tf"] = (word["title"] + word["body"])/word["df"]
        warm = events[identity(row)][1:]
        times = [float(np.median([t[a]["total_ms"] for t in warm])) for a in ARMS]
        cases.append(dict(word, df_rank=int(rank), mean_tf=row["mean_tf"],
                          old_ms=times[0], new_ms=times[1], blocks=row["blocks"]))
    return cases


def slices(panel, rows, n):
    yield "all", rows
    if panel == "validation":
        for kind in ("alias", "topical", "title"):
            yield kind, [r for r in rows if r["qid"].startswith(kind+"-")]
    if panel in ("questions", "adaptive", "aliases", "half", "validation"):
        for lang in ("en","fr"):
            yield lang, [r for r in rows if r["lang"] == lang]
    if panel in ("questions", "adaptive", "aliases", "half", "single", "validation"):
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
    if panel == "single" and "mean_tf" in rows[0]:
        for label, lo, hi in (("tf_under_2", 1, 2), ("tf_2_to_5", 2, 5),
                              ("tf_5_to_10", 5, 10), ("tf_10_plus", 10, float("inf"))):
            part = [r for r in rows if lo <= r["mean_tf"] < hi]
            if part:
                yield label, part


def summarize(snapshot, proof, warm, frequencies=None):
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
    if frequencies:
        check("single" in stamp["panels"], "expected single-word control")
    for name in stamp["panels"]:
        rows = [r for r in trace if r["panel"] == name]
        check(rows and all(len(events[identity(r)]) == stamp["repeats"]+1 for r in rows),
              f"incomplete warm sample {name}")
        parts = {}
        if name == "single" and frequencies:
            parts["frequency_audit"] = checksum(frequencies)
            parts["terms"] = single_words(frequencies, rows, events, n)
        parts.update((k, measures(part, events)) for k, part in slices(name, rows, n))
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
    parser.add_argument("--frequencies", type=Path, help="full block_audit --frequencies JSON")
    args = parser.parse_args()
    result = summarize(args.snapshot, args.proof, args.warm, args.frequencies)
    with new_output(args.out) as f:
        print(json.dumps(result, allow_nan=False, sort_keys=True, indent=2), file=f)
