"""Pairwise L2 controls. The frozen top 100 from OR + L1 is the only source of candidates."""
import argparse
import collections
from pathlib import Path

import numpy as np
from catboost import CatBoostRanker, Pool

from common import LANGUAGES, engine, metrics, queries, read, summarize, write
from prepare import digest, write_jsonl
from trees import PARAMS, export, verify

FAMILIES = ("l1", "coverage", "title", "body", "position")
MODELS = ("full", "score_only", *("without_" + family for family in FAMILIES))


def path(root, name):
    return root / "bundle" / f"l2-{name}.json"


def options(root):
    return [arg for name in MODELS for arg in ("--l2", path(root, name))]


def pool_id(q, ids):
    if len(set(ids)) != len(ids):
        raise ValueError("duplicate candidates")
    return digest("pool-v1", q["lang"], q["qid"], *map(str, sorted(ids)))


def training_data(root, config):
    features, labels, groups, pairs, weights, manifests, counts = [], [], [], [], [], [], {}
    for lang in LANGUAGES:
        stats = collections.Counter()
        start = len(pairs)
        with engine(root, lang) as rank:
            for q in queries(root, lang, "train"):
                result = rank(q["query"], runs=[config], features=True)
                schema = result["schema"]
                run = result["results"][0]
                ids = run["ids"]
                if [r["id"] for r in run["features"]] != ids:
                    raise ValueError("wrong training pool")
                manifests.append({"qid": q["qid"], "lang": lang, "group": q["group"],
                                  "pool": pool_id(q, ids), "ordered": ids})
                stats["queries"] += 1
                stats["candidates"] += len(ids)
                known = [(item["features"], q["labels"][item["id"]])
                         for item in run["features"] if item["id"] in q["labels"]]
                stats["judged"] += len(known)
                pos = [len(labels)+i for i, (_, y) in enumerate(known) if y == 1]
                neg = [len(labels)+i for i, (_, y) in enumerate(known) if y == 0]
                if not pos or not neg:
                    stats["no_pair"] += 1
                    continue
                stats["used_queries"] += 1
                for row, y in known:
                    features.append(row)
                    labels.append(y)
                    groups.append(len(manifests))
                for a in pos:
                    for b in neg:
                        pairs.append((a, b))
                        weights.append(1 / (len(pos) * len(neg)))
        stats["pairs"] = len(pairs) - start
        counts[lang] = dict(stats)
        if not stats["pairs"]:
            raise ValueError(f"no training pairs for {lang}")
        weights[start:] = [v / stats["used_queries"] for v in weights[start:]]
        print(lang, counts[lang], flush=True)
    write_jsonl(root / "l2-training-pools.jsonl", manifests)
    return (schema, np.asarray(features, dtype=np.float32), counts,
            dict(label=labels, group_id=groups, pairs=pairs,
                 pairs_weight=np.asarray(weights) / np.mean(weights), thread_count=1))


def fit(root, config):
    schema, all_features, counts, params = training_data(root, config)
    models = {}
    for name in MODELS:
        keep = [name == "full" or (name == "score_only" and col == "l1_score")
                or (name.startswith("without_") and col.split("_")[0] != name[8:])
                for col in schema]
        # Keep the wire schema stable. A constant column cannot supply a split.
        masked = all_features.copy()
        masked[:, np.logical_not(keep)] = 0.
        model = CatBoostRanker(loss_function="PairLogit", **PARAMS)
        model.fit(Pool(masked, **params))
        export(model, schema, path(root, name))
        if any(not keep[feature] for tree in read(path(root, name))["trees"]
               for feature, _ in tree["splits"]):
            raise ValueError("masked feature in exported tree")
        models[name] = model
    return models, counts, schema


def validate(root, config, models, counts, schema):
    scores = {name: {l: [] for l in LANGUAGES} for name in ("lexical", "oracle", *MODELS)}
    features = []
    margins = {name: [] for name in MODELS}
    for lang in LANGUAGES:
        with engine(root, lang, *options(root)) as rank:
            for q in queries(root, lang, "validation"):
                result = rank(q["query"], runs=[config], features=True, rerank=True)
                run = result["results"][0]
                ids = run["ids"]
                source = pool_id(q, ids)
                scores["lexical"][lang].append(metrics(q["labels"], ids))
                oracle = sorted(ids, key=lambda doc: -q["labels"].get(doc, 0))
                scores["oracle"][lang].append(metrics(q["labels"], oracle))
                features.extend(r["features"] for r in run["features"])
                for name, scored in zip(MODELS, run["reranked"], strict=True):
                    if source != pool_id(q, scored["ids"]):
                        raise ValueError("mismatched ablation pool")
                    scores[name][lang].append(metrics(q["labels"], scored["ids"]))
                    by_id = dict(zip(scored["ids"], scored["margins"], strict=True))
                    margins[name].extend(by_id[r["id"]] for r in run["features"])
    errors = {name: verify(models[name], features, margins[name], classifier=False) for name in MODELS}
    summary = {name: summarize(rows) for name, rows in scores.items()}
    write(root / "l2-report.json", {"train": counts, "schema": schema, "parameters": PARAMS,
                                  "validation": summary, "margins_per_model": len(features),
                                  "max_margin_errors": errors})
    print("Validation macro nDCG@10", {k: round(v["macro"]["ndcg10"], 5) for k, v in summary.items()})
    print("Verified scores per model", len(features), "max error", max(errors.values()))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("root", type=Path)
    root = cli.parse_args().root
    config = read(root / "lexical.json")["configs"]["lexical"]
    validate(root, config, *fit(root, config))
