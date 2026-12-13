"""Recount observed gains directly from Rust results, without NumPy or CatBoost."""
import argparse
from collections import defaultdict
import json
from math import isclose, log2
from pathlib import Path
from statistics import fmean

from collection import check, pages
from retrieve import K, checksum, load_panel, results, verify_sources


def scores(ids, targets):
    """Count all verified targets in the ideal order, including retrieval misses."""
    gold = set(targets)
    check(gold and len(gold) == len(targets), "expected distinct nonempty targets")
    check(len(ids) <= K and len(ids) == len(set(ids)), "invalid article list")
    ranks = [i for i, doc in enumerate(ids, 1) if doc in gold]
    top = [i for i in ranks if i <= 10]
    ideal = sum(1/log2(i+1) for i in range(1, min(len(gold), 10)+1))
    return dict(ndcg10=sum(1/log2(i+1) for i in top)/ideal,
                rr10=1/top[0] if top else 0., r10=len(top)/len(gold),
                r50=len(ranks)/len(gold), first=float(1 in top))


def audit(snapshot, panels, output, report, freeze):
    split = report["split"]
    tasks = load_panel(panels, split)
    verify_sources(freeze, panels)
    check(checksum(snapshot/"manifest.json") == freeze["manifest"], "different directory")
    check(checksum(panels/f"{split}.jsonl") == freeze["splits"][split]["sha256"],
          "panel differs from freeze")
    modes = ("pool", "bm25", "fields", "half", "adaptive", "learned")
    streams = [results(output, split, mode, tasks) for mode in modes]
    keys = {}
    cells = defaultdict(list)
    records = 0
    targets = set()
    for task, *rows in zip(tasks, *streams, strict=True):
        cell = task["lang"] + "-" + task["kind"]
        targets.update(task["gold"])
        hist = rows[0][1]["stats"]["match_counts"]
        for mode, (_, row) in zip(modes, rows, strict=True):
            docs = row["candidates"] if mode == "pool" else row["hits"]
            ids = [d["id"] for d in docs]
            records += len(ids)
            for doc in docs:
                key = (doc["wiki"], doc["source_page_id"])
                check(keys.setdefault(doc["id"], key) == key, "inconsistent page identity")
            minimum = row["stats"]["minimum_match"]
            count = sum(hist[minimum:])
            check(row["stats"]["scored"] == count and len(ids) == min(K, count),
                  "wrong number of eligible results")
            if mode == "pool":
                pool = set(ids)
            elif mode == "learned":
                check(set(ids) == pool, "reranker changed the candidate set")
            name = "early" if mode == "pool" else mode
            for metric, value in scores(ids, task["gold"]).items():
                cells[name, cell, metric].append(value)

    # Verify all identities against the independent page directory, including
    # the IDs credited as targets but missed by every online system.
    distinct = len(keys)
    for doc, lang, page, _ in pages(snapshot):
        targets.discard(doc)
        if doc in keys:
            check(keys.pop(doc) == (lang+"wiki", page), "wrong source page or wiki")
    check(not keys and not targets, "unknown result or target")
    primary = defaultdict(list)
    for (name, cell, metric), samples in cells.items():
        value = fmean(samples)
        check(isclose(value, report["quality"][name][cell][metric], abs_tol=1e-12),
              f"recount mismatch {name} {cell} {metric}")
        if cell in ("en-alias", "fr-alias", "en-topical", "fr-topical"):
            primary[name, metric].append(value)
    for (name, metric), values in primary.items():
        check(len(values) == 4 and
              isclose(fmean(values), report["quality"][name]["primary"][metric], abs_tol=1e-12),
              f"primary mismatch {name} {metric}")
    check(len(cells) == len(modes)*6*5, "incomplete slices")
    return dict(queries=len(tasks), systems=len(modes), result_rows=records, distinct_pages=distinct,
                cell_means=len(cells), primary_means=len(primary))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("snapshot", "panels", "output", "report"):
        parser.add_argument(key, type=Path)
    parser.add_argument("--freeze", type=Path, default=Path("experiments/article-v2/freeze.json"))
    args = parser.parse_args()
    print(json.dumps(audit(args.snapshot, args.panels, args.output, json.loads(args.report.read_text()),
                           json.loads(args.freeze.read_text())), sort_keys=True))
