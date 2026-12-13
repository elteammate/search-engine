"""Paired, group-resampled estimates on fixed runs. No fitting or query generation."""
from collections import Counter

import numpy as np

from common import LANGUAGES, summarize

SEED, DRAWS = 4001, 10000
# Left minus right. All quality measures are higher-is-better. For admitted,
# fewer candidates is cheaper at comparable recall. Predeclare one family.
PRIMARY = [
    ("fields", "body_tuned", "ndcg10"),
    ("lexical", "fields", "ndcg10"),
    ("gate_budget", "half", "admission_recall"),
    ("gate_recall", "half", "admitted"),
    ("gate_exact", "half", "admission_recall"),
    ("l2_full", "lexical", "ndcg10"),
    ("blend_full", "lexical", "ndcg10"),
    ("dense", "lexical", "recall100"),
    ("union", "lexical", "recall100"),
    ("union_blend", "blend_full", "ndcg10"),
]


def comparisons(models):
    extra = [
        ("body", "count", "ndcg10"),
        ("body_tuned", "body", "ndcg10"),
        ("lexical", "body", "ndcg10"),
        ("gate_budget", "half", "admitted"),
        ("gate_budget", "half", "recall100"),
        ("gate_recall", "half", "admission_recall"),
        ("gate_exact", "half", "recall100"),
        ("gate_budget_blend", "blend_full", "ndcg10"),
        ("gate_union_blend", "blend_full", "ndcg10"),
        ("l2_full", "lexical", "condensed_ndcg10"),
        ("blend_full", "lexical", "condensed_ndcg10"),
        ("blend_full", "lexical", "judged10"),
        ("dense", "lexical", "ndcg10"),
        ("union", "lexical", "ndcg10"),
        ("union_raw", "lexical", "recall100"),
        ("union_raw_blend", "blend_full", "ndcg10"),
        ("union_l2", "l2_full", "ndcg10"),
    ]
    extra.extend((prefix+"full", prefix+name, "ndcg10")
                 for name in models if name != "full" for prefix in ("l2_", "blend_"))
    return PRIMARY + extra


def holm(values):
    order = np.argsort(values, kind="stable")
    corrected = np.empty_like(values, dtype=float)
    adjusted = [min(1., (len(values) - i) * values[j]) for i, j in enumerate(order)]
    corrected[order] = np.maximum.accumulate(adjusted)
    return corrected


def paired(rows, contrasts):
    if contrasts[:len(PRIMARY)] != PRIMARY:
        raise ValueError("the predeclared family must be first")
    groups, codes = np.unique([r["group"] for r in rows], return_inverse=True)
    g = len(groups)
    diffs = np.array([[r["scores"][a][k] - r["scores"][b][k] for a, b, k in contrasts]
                      for r in rows])
    # Reuse the same draws for all systems, including cross-language groups.
    rng = np.random.Generator(np.random.PCG64(SEED))
    draws = rng.multinomial(g, np.full(g, 1. / g), DRAWS).astype(float)
    samples, points, contributions, masks = {}, {}, [], {}
    for lang in LANGUAGES:
        mask = np.array([r["lang"] == lang for r in rows])
        masks[lang] = mask
        counts = np.bincount(codes[mask], minlength=g)
        sums = np.zeros((g, len(contrasts)))
        np.add.at(sums, codes[mask], diffs[mask])
        points[lang] = sums.sum(axis=0) / counts.sum()
        contributions.append(sums / counts.sum())
        denominators = draws @ counts
        if np.any(denominators == 0):
            raise ValueError("too few independent groups for a language bootstrap")
        samples[lang] = (draws @ sums) / denominators[:, None]
    masks["macro"] = np.ones(len(rows), dtype=bool)
    points["macro"] = np.mean(list(points.values()), axis=0)
    samples["macro"] = np.mean(list(samples.values()), axis=0)
    bands = {k: np.percentile(sample, [2.5, 97.5], axis=0) for k, sample in samples.items()}

    # Paired two-sided randomization. One sign per group preserves the original
    # language denominators. Holm only for the predeclared primary macro tests.
    n = len(PRIMARY)
    signs = rng.integers(0, 2, (DRAWS, g), dtype=np.int8) * 2 - 1
    permuted = signs @ np.mean(contributions, axis=0)[:, :n]
    extreme = (abs(permuted) >= abs(points["macro"][:n]) - 1e-12).sum(axis=0)
    p = (1 + extreme) / (DRAWS + 1)
    corrected = holm(p)
    result = []
    for i, (a, b, metric) in enumerate(contrasts):
        item = {"a": a, "b": b, "metric": metric, "primary": i < n}
        if i < n:
            item.update(p=float(p[i]), holm_p=float(corrected[i]))
        for lang, mask in masks.items():
            d = diffs[mask, i]
            if metric == "admitted":
                d = -d
            item[lang] = {
                "delta": float(points[lang][i]), "ci95": bands[lang][:, i].tolist(),
                "wtl": [int((d > 1e-12).sum()), int((abs(d) <= 1e-12).sum()), int((d < -1e-12).sum())],
            }
        result.append(item)
    return result


def length_bucket(n):
    if n < 0:
        return "rejected"
    return "0-1" if n < 2 else "2-3" if n <= 3 else "4-6" if n <= 6 else "7+"


def means(rows):
    out = {}
    for method in rows[0]["scores"]:
        by_lang = {l: [row["scores"][method] for row in rows if row["lang"] == l] for l in LANGUAGES}
        out[method] = summarize(by_lang)
        for lang, items in by_lang.items():
            if "admitted" in items[0]:
                out[method][lang]["admitted_p95"] = float(np.percentile(
                    [s["admitted"] for s in items], 95))
    return out


def describe(rows, models):
    lengths, sizes = {}, {}
    for lang in LANGUAGES:
        local = [r for r in rows if r["lang"] == lang]
        sizes[lang] = {
            "queries": len(local), "groups": len({r["group"] for r in local}),
            "judged": sum(r["judged"] for r in local),
            "positives": sum(r["positives"] for r in local),
            "failures": sum(bool(r["error"]) for r in local),
            "distinct_words": dict(Counter(r["distinct"] for r in local)),
        }
        lengths[lang] = {}
        for band in ("rejected", "0-1", "2-3", "4-6", "7+"):
            subset = [r for r in local if length_bucket(r["distinct"]) == band]
            result = {"n": len(subset)}
            if subset:
                for name in ("lexical", "half", "gate_budget", "gate_recall", "gate_exact"):
                    result[name] = {k: float(np.mean([r["scores"][name][k] for r in subset]))
                                    for k in ("ndcg10", "recall100", "admission_recall", "admitted")}
            lengths[lang][band] = result
    return {"sizes": sizes, "groups": len({r["group"] for r in rows}),
            "methods": means(rows), "lengths": lengths, "paired": paired(rows, comparisons(models)),
            "seed": SEED, "draws": DRAWS, "numpy": np.__version__}
