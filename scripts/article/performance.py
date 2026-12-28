"""Condense fixed warm replays into a small report without storing raw queries."""
import argparse
import json
from pathlib import Path

from collection import check
from replay import percentile
from timing import read


def percentiles(samples):
    return {f"p{q}": round(percentile(samples, q / 100), 5) for q in (50, 95)}


def summarize(paths, columns, languages=False):
    out = {}
    for metric in columns:
        rows, _, repeats = read(paths, metric)
        check(out.setdefault("queries", len(rows)) == len(rows), "unpaired replay")
        check(out.setdefault("warm_repeats", repeats) == repeats, "unpaired rounds")
        out[metric] = percentiles(rows.values())
        if languages and metric in ("total_ms", "client_ms"):
            for lang in ("en", "fr"):
                items = [x for (language, _), x in rows.items() if language == lang]
                check(len(items) == 48, "unexpected language split")
                out.setdefault(lang, {})[metric] = percentiles(items)
    return out


def performance(root):
    def report(name):
        return json.loads((root/(name+".json")).read_text())

    out = {}
    common = ["total_ms", "lookup_ms", "scoring_ms", "forward_ms", "postings", "scored"]
    for label, prefix in (("questions", ""), ("aliases", "alias-")):
        data = {}
        fingerprints = {}
        for key in ("reference", "early", "learned"):
            name = prefix + key
            names = [name] if prefix or key == "learned" else [name+"-a", name+"-b"]
            paths = [root/(s+".jsonl") for s in names]
            for trial in names:
                meta = report(trial)
                check(meta["limit"] == 50 and data.setdefault("panel", meta["panel"]) == meta["panel"],
                      "wrong depth or panel")
                for row in meta["rounds"]:
                    check(fingerprints.setdefault(key, row["result_hash"]) == row["result_hash"],
                          "rank drift between trials")
            columns = common + ([] if key == "reference" else ["pruned", "features_ms", "rerank_ms"])
            data[key] = summarize(paths, columns, True)
        check(fingerprints["reference"] == fingerprints["early"], "lexical results changed")
        data["result_hashes"] = fingerprints
        for pair in ("reference-vs-early", "early-vs-learned"):
            data[pair] = report(prefix + pair)
        out[label] = data

    panel = out["questions"]["panel"]
    controls = {}
    for mode in ("bm25", "half", "adaptive"):
        names = [mode] if mode == "bm25" else [mode + "-a", mode + "-b"]
        for name in names:
            meta = report(name)
            check(meta["limit"] == 50 and meta["panel"] == panel, "different question panel")
            rank, gate = ("bm25", "fixed") if mode == "bm25" else ("early", mode)
            check(meta["ranking"] == rank and meta.get("quorum", "fixed") == gate,
                  "unexpected ranking or gate")
        paths = [root/(s+".jsonl") for s in names]
        controls[mode] = summarize(paths, common + ["minimum_match", "pruned"], True)
        controls[mode]["result_hash"] = meta["rounds"][0]["result_hash"]
    controls["half-vs-adaptive"] = report("half-vs-adaptive")
    controls["bm25-vs-early"] = report("bm25-vs-early")
    out["question_controls"] = controls

    client = report("http")
    check(client["cli_hashes_verified"] == 288, "incomplete HTTP replay")
    out["http"] = dict(summary=summarize([root/"http.jsonl"], ["total_ms", "client_ms"], True),
                       comparison=client)
    for kind in ("title", "body", "date"):
        name = "filter-" + kind
        meta = report(name)
        check(meta["cap"] == 50 and meta["kind"] == kind, "unexpected filter replay")
        rows = meta["rounds"]
        keys = ("n", "hits", "forward_checked", "forward_reads", "rejected", "backfilled")
        counts = {k: rows[0][k] for k in keys if k in rows[0]}
        check(all(all(row[k] == v for k, v in counts.items()) for row in rows), "filter drift")
        out[name] = dict(summary=summarize([root/(name+".jsonl")], common + ["features_ms", "rerank_ms"]),
                         counts=counts, result_hash=meta["hashes"])
    return out


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("results", type=Path)
    args = parser.parse_args()
    print(json.dumps(performance(args.results), indent=2))
