"""Paired full-collection observed-gain metrics on immutable article pools."""
import argparse
import json
from pathlib import Path

import catboost as cb
import numpy as np

from collection import check, save
from experiment import CELLS, Pools, cells, controls
from fit import ABLATIONS, WEIGHTING, Admission, variant, variants
from freeze import validate

SEED, REPLICATES = 4123, 10_000


def finite_mean(values, mask):
    x = values[mask]
    valid = np.isfinite(x)
    return float(x[valid].mean()) if valid.any() else None


def slices(tasks):
    group = cells(tasks)
    masks = {lang+"-"+kind: mask for (lang, kind), mask in group.items()}
    for lang in ("en", "fr"):
        masks[lang] = np.array([r["lang"] == lang for r in tasks])
    for kind in ("alias", "title", "topical"):
        masks[kind] = np.array([r["kind"] == kind for r in tasks])
    masks["all"] = np.ones(len(tasks), dtype=bool)
    return masks


def summary(tasks, data):
    out = {}
    table = slices(tasks)
    for key, mask in table.items():
        out[key] = {metric: finite_mean(values, mask) for metric, values in data.items()}
    names = [lang+"-"+kind for lang, kind in CELLS]
    out["primary"] = {metric: float(np.mean([out[s][metric] for s in names]))
                      for metric in data if all(out[s][metric] is not None for s in names)}
    return out


def bootstrap(tasks, contrasts, reps=REPLICATES):
    """Resample connected query groups, keeping all contrasts and slices paired.

    Aggregate group sums/counts before resampling. Recompute each cell mean
    in every draw, including for the equally weighted primary statistic.
    """
    rng = np.random.default_rng(SEED)
    groups = [r["group"] for r in tasks]
    _, inverse = np.unique(groups, return_inverse=True)
    g = int(inverse.max()+1)
    matrix = np.column_stack(list(contrasts.values()))
    check(np.isfinite(matrix).all(), "non-finite contrast")
    ncols = matrix.shape[1]
    masks = slices(tasks)
    present = [k for k, v in masks.items() if v.any()]
    cells_primary = [present.index(a+"-"+b) for a, b in CELLS]
    values = np.zeros((g, len(present), ncols + 1))
    for i, key in enumerate(present):
        selected = masks[key]
        np.add.at(values[:, i, :-1], inverse[selected], matrix[selected])
        np.add.at(values[:, i, -1], inverse[selected], 1.)
    totals = values.sum(axis=0)
    observed = totals[:, :-1]/totals[:, -1:]
    observed = np.vstack([observed, observed[cells_primary].mean(axis=0)])
    estimates = np.empty((reps, len(present)+1, ncols))
    weights = values.reshape(g, -1)
    for start in range(0, reps, 128):
        b = min(128, reps-start)
        draws = rng.integers(g, size=(b, g)) + (np.arange(b)*g)[:, None]
        w = np.bincount(draws.ravel(), minlength=b*g).reshape(b, g).astype(float)
        v = (w @ weights).reshape(b, len(present), ncols+1)
        with np.errstate(divide="ignore", invalid="ignore"):
            means = v[:, :, :-1]/v[:, :, -1:]
        estimates[start:start+b, :-1] = means
        estimates[start:start+b, -1] = means[:, cells_primary].mean(axis=1)
    lo, hi = np.nanquantile(estimates, (.025, .975), axis=0)
    return {key: {name: [float(observed[i,j]), float(lo[i,j]), float(hi[i,j])]
                  for j, name in enumerate(contrasts)}
            for i, key in enumerate([*present, "primary"])}


def assess_gates(pool, models, observed):
    meta = json.loads((models / "gate-selection.json").read_text())
    diagnostic = Admission(pool)
    settings = dict(or_rule=np.ones_like(pool.terms), half=(pool.terms+1)//2)
    for key in ("matched_count", "matched_recall"):
        cfg = meta[key]
        gate = cb.CatBoostRegressor().load_model(str(models / ("gate-"+cfg["name"]+".cbm")))
        settings[key] = diagnostic.quorum(gate.predict(pool.q, thread_count=1), cfg["offset"])
    values = {}
    for key, k in settings.items():
        count, recall = diagnostic.at(k)
        values[key] = dict(admitted=count.astype(float), admission_recall=recall, min_words=k.astype(float))
    for actual, computed in (("half","half"), ("adaptive","matched_count")):
        check(np.array_equal(observed[actual].scored, values[computed]["admitted"]),
              "online admission does not match offline histogram")
    return values


def by_length(pool, admission):
    """Expose the often large share for which a quorum cannot change admission."""
    out = {}
    for lo, hi in ((1, 1), (2, 2), (3, 5), (6, 24)):
        mask = (lo <= pool.terms) & (pool.terms <= hi)
        if not mask.any():
            continue
        key = str(lo) if lo == hi else f"{lo}–{hi}"
        row = dict(queries=int(mask.sum()))
        for mode, scores in admission.items():
            changed = scores["min_words"] != admission["half"]["min_words"]
            row[mode] = dict(changed_from_half=int(changed[mask].sum()),
                             **{m:finite_mean(v, mask) for m,v in scores.items()})
        out[key] = row
    return out


def miss_counts(pool, reranked):
    """Account for every question once, keeping all misses in the denominator."""
    overlap = np.array([max(probes) > 0 for probes in pool.probes])
    present = pool.positive.any(axis=1)
    early = pool.positive[:, :10].any(axis=1)
    learned = reranked.positive[:, :10].any(axis=1)
    check(np.all(~present | overlap), "positive in pool without word overlap")
    check(np.array_equal(pool.positive.sum(axis=1), reranked.positive.sum(axis=1)),
          "positive count changed after reranking")
    states = dict(no_overlap=~overlap, outside_pool=overlap & ~present,
                  below_both=present & ~early & ~learned, promoted=~early & learned,
                  demoted=early & ~learned, both=early & learned)
    check(np.all(sum(states.values()) == 1), "incomplete failure accounting")
    return {key: {state: int((mask & rows).sum()) for state, rows in states.items()}
            for key, mask in slices(pool.tasks).items()}


def compare(pool, modes, admission, work, include_online=True):
    meta = json.loads((work / "selection.json").read_text())
    fit = meta["fit"]
    data = {name: run.metrics() for name, run in modes.items()}
    data["early"] = pool.metrics()
    other = next(s for s in WEIGHTING if s != fit["weighting"])
    for spec in [*variants(), *ABLATIONS]:
        trees = cb.CatBoostRanker().load_model(str(work / f"{spec}.cbm"))
        # Compare ablations at the selected mixture. Give each full-sized
        # depth control its own validation-selected mixing weight.
        cfg = (max((r for r in meta["validation_grid"] if r["name"] == spec),
                   key=lambda r: r["objective"]) if spec in variants() else fit)
        prediction = pool.predict(trees)
        order = pool.orders(prediction, cfg["lexical"], cfg["weight"])
        data[spec] = pool.metrics(order)
        if spec == variant(other, fit["depth"]):
            matched = pool.orders(prediction, fit["lexical"], fit["weight"])
            data["other_weights"] = pool.metrics(matched)
        if spec == fit["name"]:
            data["tree_only"] = pool.metrics(pool.orders(prediction, 0., 1.))
            if include_online:
                ids = np.take_along_axis(pool.ids, order, axis=1)
                check(np.array_equal(ids, modes["learned"].ids), "different Rust and offline top-50 order")
            data["learned"] = data[spec]
    contrasts = {}
    for a, b in [("fields","bm25"), ("early","fields"), ("learned","early"), ("learned","bm25"),
                 ("adaptive","half"), ("learned","depth4"), ("learned","tree_only")]:
        for m in ("ndcg10", "rr10", "r10", "r50"):
            contrasts[f"{a}-{b}.{m}"] = data[a][m] - data[b][m]
    for control in (*ABLATIONS, "other_weights"):
        contrasts["learned-"+control+".ndcg10"] = data["learned"]["ndcg10"] - data[control]["ndcg10"]
    for key in ("matched_count", "matched_recall"):
        for metric in ("admitted", "admission_recall"):
            contrasts[key+"-half."+metric] = admission[key][metric] - admission["half"][metric]
    return data, contrasts


def assess(panels, output, work, split, dest, freeze):
    if split == "test":
        frozen = validate(freeze, work, panels)
    pool = Pools(panels, output, split)
    required = ["pool", "bm25", "fields", "half", "adaptive", "learned"]
    if split == "test":
        for mode in required:
            plan = json.loads((output / split / mode / "plan.json").read_text())
            check(plan["binary"] == frozen["retrieval_binary"] and plan["manifest"] == frozen["manifest"]
                  and plan["tasks"] == frozen["splits"][split]["sha256"], "pool identity mismatch")
            if mode in ("learned", "adaptive"):
                check(plan["model"] == frozen["model"], "changed online model")
    observed = {key: controls(panels, output, split, key) for key in required[1:]}
    if split == "validation":
        selected = json.loads((work / "selection.json").read_text())
        check(pool.fingerprint() == selected["pools"]["validation"], "validation candidates changed")
    gates = assess_gates(pool, work, observed)
    quality, contrasts = compare(pool, observed, gates, work)
    tasks = pool.tasks
    counts = {key: dict(queries=int(sel.sum()), groups=len({r["group"] for r, keep in zip(tasks,sel) if keep}),
                         collision_probes=int((pool.has_other & sel).sum()),
                         targets=int(pool.positives[sel].sum()))
              for key, sel in slices(tasks).items()}
    report = dict(split=split, counts=counts, online_orders_verified=len(tasks),
                  pool=pool.fingerprint(), online_ids_sha256={k:v.id_hash() for k,v in observed.items()},
                  quality={k:summary(tasks,v) for k,v in quality.items()},
                  gates={k:summary(tasks,v) for k,v in gates.items()},
                  by_length=by_length(pool, gates), miss_counts=miss_counts(pool, observed["learned"]),
                  timing_ms={k:{s:np.quantile(v.times[mask],[.5,.95]).tolist()
                                for s,mask in slices(tasks).items() if mask.any()}
                             for k,v in dict(observed, pool=pool).items()},
                  seed=SEED, replicates=REPLICATES, paired=bootstrap(tasks, contrasts))
    save(dest, report)
    print(split, {key:round(value["primary"]["ndcg10"], 5)
                  for key,value in report["quality"].items()})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("panels", "output", "work"):
        parser.add_argument(key, type=Path)
    parser.add_argument("split", choices=("validation", "test"))
    parser.add_argument("dest", type=Path)
    parser.add_argument("--freeze", type=Path, default=Path("experiments/article-v2/freeze.json"))
    args = parser.parse_args()
    assess(args.panels, args.output, args.work, args.split, args.dest, args.freeze)
