"""Independently recompute headline metrics from saved IDs and official binary qrels."""
import argparse
from collections import defaultdict
import gzip
import json
import math
from pathlib import Path
from statistics import fmean

from common import BUDGET, LANGUAGES, checksum, read
from evaluate import verify
from prepare import SHA, digest


def check_scores(labels, ids, scores):
    positive = {doc for doc, label in labels.items() if label == 1}
    if not positive:
        raise ValueError("unexpected no-positive question")
    hits = positive.intersection(ids)
    denominator = math.fsum(1 / math.log2(i+2) for i in range(min(len(positive), 10)))
    dcg = math.fsum(1 / math.log2(ids.index(d)+2) for d in hits if ids.index(d) < 10)
    known = [d for d in ids if d in labels]
    alt = math.fsum(1 / math.log2(known.index(d)+2) for d in hits if known.index(d) < 10)
    first = min([ids.index(d) for d in hits] + [10])
    expected = {
        "ndcg10": dcg / denominator, "condensed_ndcg10": alt / denominator,
        "recall100": len(hits) / len(positive), "rr10": 0 if first == 10 else 1 / (first+1),
        "judged10": len(labels.keys() & set(ids[:10])) / 10, "judged100": len(known) / BUDGET,
        "empty": int(not ids), "returned": len(ids), "unjudged": len(ids) - len(known),
    }
    for key, value in expected.items():
        if not math.isclose(scores[key], value, abs_tol=1e-12):
            raise ValueError(f"{key} mismatch")


def audit(cache, root, split):
    held_out = split == "test"
    if held_out:
        verify(root)
    folder = root / f"assessment-{split}"
    report = read(folder / "metrics.json")
    if checksum(folder / "orders.jsonl.gz") != report["orders_sha256"]:
        raise ValueError("archive hash mismatch")
    needed, qrels, hashes = set(), defaultdict(dict), {}
    for lang in LANGUAGES:
        hashes[lang] = checksum(root / "bundle" / f"{lang}.rank")
        source = cache / f"{lang}.qrels"
        if checksum(source) != SHA[source.name]:
            raise ValueError("qrels changed")
        ids = {}
        for line in (root / "data" / lang / "ids.jsonl").read_bytes().splitlines():
            row = json.loads(line)
            ids[row["docid"]] = row["id"]
        for line in source.read_text().splitlines():
            qid, _, pid, grade = line.split()
            qrels[lang, qid][ids[pid]] = int(grade)
        for line in (root / "data" / lang / f"{split}.jsonl").read_bytes().splitlines():
            needed.add((lang, json.loads(line)["qid"]))
    averages = defaultdict(list)
    with gzip.open(folder / "orders.jsonl.gz") as archive:
        for line in archive:
            row = json.loads(line)
            lang, qid = row["lang"], row["qid"]
            needed.remove((lang, qid))
            labels = qrels[lang, qid]
            if row["runs"].keys() != report["methods"].keys():
                raise ValueError("missing method")
            for name, run in row["runs"].items():
                ordered = run["ids"]
                if len(set(ordered)) != len(ordered) or len(ordered) > BUDGET:
                    raise ValueError("invalid candidate set")
                key = digest("pool-v2", hashes[lang], lang, qid, *map(str, sorted(ordered)))
                if key != run["pool"] or ("parent" in run and row["runs"][run["parent"]]["pool"] != key):
                    raise ValueError("pool mismatch")
                scores = row["scores"][name]
                check_scores(labels, ordered, scores)
                if "admitted_judged" in run:
                    admitted = run["admitted_judged"]
                    rec = sum(labels[d] for d in admitted) / sum(labels.values())
                    if rec != scores["admission_recall"] or not set(ordered) & labels.keys() <= set(admitted):
                        raise ValueError("inconsistent gate evidence")
                for metric, value in scores.items():
                    averages[lang, name, metric].append(value)
    if needed:
        raise ValueError("missing queries")
    for (lang, name, metric), values in averages.items():
        if not math.isclose(fmean(values), report["methods"][name][lang][metric], abs_tol=1e-12):
            raise ValueError(f"mean mismatch for {lang}/{name}/{metric}")
    print(split, len(report["methods"]), "methods checked against original passage qrels")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("split", choices=["validation", "test"])
    parser.add_argument("cache", type=Path)
    parser.add_argument("root", type=Path)
    args = parser.parse_args()
    audit(args.cache, args.root, args.split)
