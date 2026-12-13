"""Fit a numeric boosted admission model, then calibrate on validation OR sets."""
import argparse
import math
from pathlib import Path

import numpy as np
from catboost import CatBoostClassifier

from common import LANGUAGES, engine, gates, graded_run, queries, read, summarize, write
from trees import PARAMS, export, verify

CUTS = sorted({i / 100 for i in range(-1000, 1001)} | {i / 2000 for i in range(-600, 601)})
FRACTIONS = [i / 10 for i in range(11)]


def train(root):
    x, y, weights, counts = [], [], [], {}
    for lang in LANGUAGES:
        start, used = len(y), 0
        with engine(root, lang) as rank:
            for q in queries(root, lang, "train"):
                probes = rank(q["query"], runs=[], inspect=list(q["labels"]))
                schema = probes["gate_features"]
                examples = probes["inspected"]
                labels = [q["labels"][item["id"]] for item in examples]
                if not labels:
                    continue
                used += 1
                # Equal query mass, split evenly among the represented classes.
                for item, label in zip(examples, labels):
                    x.append(item["features"])
                    y.append(label)
                    weights.append(1 / (len(set(labels)) * labels.count(label)))
        weights[start:] = [w / used for w in weights[start:]]
        counts[lang] = {"queries": used, "examples": len(y)-start, "positives": sum(y[start:])}
    model = CatBoostClassifier(loss_function="Logloss", **PARAMS)
    model.fit(np.asarray(x, dtype=np.float32), y, sample_weight=np.asarray(weights) / np.mean(weights))
    export(model, schema, root / "bundle" / "quorum.json")
    print("Gate fit", counts, flush=True)
    return model, counts


def bucket(n):
    return 0 if n <= 3 else (1 if n <= 6 else 2)


def fixed(row, fraction):
    minimum = max(1, math.ceil(fraction * row["distinct"]))
    return (sum(row["counts"][minimum:]),
            sum(m >= minimum for m in row["positive_matches"]) / row["total"])


def calibrate(root, model, counts):
    features, margins = [], []
    rows = {lang: [] for lang in LANGUAGES}
    for lang in LANGUAGES:
        with engine(root, lang, "--gate", root / "bundle" / "quorum.json") as rank:
            for q in queries(root, lang, "validation"):
                result = rank(q["query"], runs=[], inspect=list(q["labels"]), cuts=CUTS)
                hits = result["inspected"]
                features.extend(h["features"] for h in hits)
                margins.extend(h["margin"] for h in hits)
                pos = [h for h in hits if q["labels"][h["id"]] == 1]
                rows[lang].append({
                    "distinct": result["distinct"], "counts": result["matches"],
                    "above": result["above"], "total": sum(q["labels"].values()),
                    "positive_matches": [h["features"][1] for h in pos],
                    "positive_margins": [h["margin"] for h in pos],
                })
    error = verify(model, features, margins)

    # Select the strictest fixed gate per length band that retains at least
    # 97% of OR positive recall in the pooled validation queries for that band.
    by_length = []
    for band in range(3):
        subset = [r for group in rows.values() for r in group if bucket(r["distinct"]) == band]
        def coverage(fraction):
            return sum(fixed(r, fraction)[1] for r in subset)
        by_length.append(max(f for f in FRACTIONS if coverage(f) >= .97 * coverage(0.)) if subset else 0.)
    rules = {"or": 0., "half": .5, "three_quarters": .75, "and": 1., "by_length": by_length}
    controls = {}
    for name, fractions in rules.items():
        means = [np.mean([fixed(r, fractions[bucket(r["distinct"])] if isinstance(fractions, list)
                               else fractions) for r in rows[l]], axis=0) for l in LANGUAGES]
        controls[name] = np.mean(means, axis=0).tolist()

    admitted, recall = [], []
    for lang in LANGUAGES:
        admitted.append(np.mean([r["above"] for r in rows[lang]], axis=0))
        recall.append(np.mean([
            (np.asarray(r["positive_margins"])[:, None] >= CUTS).sum(axis=0) / r["total"]
            for r in rows[lang]], axis=0))
    cost, quality = np.mean(admitted, axis=0), np.mean(recall, axis=0)
    target_cost, target_quality = controls["half"]
    # Deterministic closest operating points. Resolve ties in favour of recall
    # at matched cost and fewer admissions at matched recall.
    budget = min(range(len(CUTS)), key=lambda i: (abs(cost[i] - target_cost), -quality[i], i))
    matched = min(range(len(CUTS)), key=lambda i: (abs(quality[i] - target_quality), cost[i], i))
    points = {name: {"quorum_margin": CUTS[i], "admitted": float(cost[i]), "recall": float(quality[i])}
              for name, i in [("gate_budget", budget), ("gate_recall", matched)]}
    curve = [[c, float(m), float(r)] for c, m, r in zip(CUTS, cost, quality)]
    report = {"parameters": PARAMS, "train": counts, "validation_checked": len(margins),
              "max_margin_error": error, "fixed_rules": rules, "fixed": controls,
              "points": points, "curve": curve}
    write(root / "quorum-report.json", report)
    print("Validation OR and fixed controls", controls)
    print("Calibrated margins", points)
    print("Rust inference comparison", len(margins), error)


def validate_gates(root):
    report = read(root / "quorum-report.json")
    lexical = read(root / "lexical.json")["configs"]["lexical"]
    rows = {}
    for lang in LANGUAGES:
        with engine(root, lang, "--gate", root / "bundle" / "quorum.json") as rank:
            for q in queries(root, lang, "validation"):
                words = rank(q["query"], runs=[])["distinct"]
                configs = gates(report, words, lexical)
                result = rank(q["query"], runs=list(configs.values()), inspect=list(q["labels"]))
                runs = dict(zip(configs, result["results"], strict=True))
                if runs["half"]["admitted"] != runs["gate_exact"]["admitted"]:
                    raise ValueError("unmatched L0 admission budget")
                for name, run in runs.items():
                    series = rows.setdefault(name, {l: [] for l in LANGUAGES})
                    series[lang].append(graded_run(q, run))
    summary = {k: summarize(v) for k, v in rows.items()}
    for name, point in report["points"].items():
        m = summary[name]["macro"]
        if abs(m["admission_recall"] - point["recall"]) > 1e-9 or abs(m["admitted"] - point["admitted"]) > 1e-8:
            raise ValueError("calibration and live gate disagree")
    write(root / "gate-validation.json", summary)
    for name, row in summary.items():
        print(name, {k: round(row["macro"][k], 4) for k in
                     ("admitted", "admission_recall", "recall100", "ndcg10")})


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("root", type=Path)
    root = cli.parse_args().root
    calibrate(root, *train(root))
    validate_gates(root)
