"""Validation-only tuning for the shared v2 snapshot. No test inputs."""
import argparse
from collections import Counter
import json
from pathlib import Path
import sys
import time

import catboost as cb
import numpy as np

from collection import check, digest
from experiment import Pools
from retrieve import model_files

# Keep the established v1 numeric export format and its checks unchanged.
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from ranking.trees import export


BASE = dict(learning_rate=.09, l2_leaf_reg=3., border_count=64, random_strength=0.,
            random_seed=4123, bootstrap_type="No", thread_count=1, verbose=False,
            allow_writing_files=False, task_type="CPU")
SETTINGS = ((4, 64), (6, 160), (7, 256))
BLENDS = ((1., .03), (1., .10), (1., .30), (1., 1.), (0., 1.))
ABLATIONS = ("no_l1", "no_title", "no_body", "no_early", "no_language", "navigation", "quarter")
TYPE_MASS = {"topical": .2, "alias": 1., "title": .25}
WEIGHTING = ("query", "cell")


def variant(scheme, depth):
    return ("depth" if scheme == "query" else "balanced") + str(depth)


def variants():
    return [variant(scheme, d) for scheme in WEIGHTING for d, _ in SETTINGS]


def save(path, obj):
    tmp = path.with_suffix(".pending")
    tmp.write_text(json.dumps(obj, indent=2, sort_keys=True, allow_nan=False) + "\n")
    tmp.replace(path)


def save_numeric(model, schema, dest):
    temp = dest.with_suffix(".export")
    if temp.exists():
        raise FileExistsError(temp)
    export(model, schema, temp)
    temp.replace(dest)


class Admission:
    """Use exact complete-union histograms, independent of L1 truncation."""

    def __init__(self, pool):
        self.count = pool.hist[:, ::-1].cumsum(axis=1)[:, ::-1]
        self.recall = np.array([[(np.asarray(hit) >= k).mean() for k in range(25)]
                                for hit in pool.probes])
        self.pool = pool
        self.rows = np.arange(len(pool.tasks))

    def at(self, k):
        return self.count[self.rows, k], self.recall[self.rows, k]

    def aggregate(self, k):
        n, r = self.at(k)
        w = self.pool.weights
        return dict(admitted=float(w @ n), recall=float(w @ r))

    def quorum(self, predictions, offset):
        return np.clip(np.floor((predictions + offset) * self.pool.terms + .5).astype(int),
                       1, self.pool.terms)


def fit_gate(train, val, work, model_dir):
    target = np.array([min(h) for h in train.probes]) / train.terms
    check(np.all((0 <= target) & (target <= 1)), "invalid target term count")
    audit = Admission(val)
    fixed = audit.aggregate((val.terms + 1) // 2)
    rows = []
    regressors = {}
    for name, loss in (("mean", "RMSE"), ("lower", "Quantile:alpha=0.2")):
        model = cb.CatBoostRegressor(**BASE, depth=5, iterations=128, loss_function=loss)
        model.fit(train.q, target)
        regressors[name] = model
        pred = model.predict(val.q, thread_count=1)
        for offset in np.linspace(-1., 1., 401):
            point = audit.aggregate(audit.quorum(pred, offset))
            rows.append(dict(name=name, offset=float(offset), **point))
    # Break ties by the other statistic. Keep selection independent of L2.
    budget = min(rows, key=lambda r: (abs(r["admitted"] - fixed["admitted"]), -r["recall"]))
    recall = min(rows, key=lambda r: (abs(r["recall"] - fixed["recall"]), r["admitted"]))
    for name, fitted in regressors.items():
        fitted.save_model(str(work / f"gate-{name}.cbm"))
    chosen = regressors[budget["name"]]
    save_numeric(chosen, train.schema["quorum"], model_dir / "quorum.json")
    report = dict(rows=len(train.tasks), or_rule=audit.aggregate(np.ones_like(val.terms)),
                  half=fixed, matched_count=budget, matched_recall=recall)
    save(work / "gate-grid.json", rows)
    save(work / "gate-selection.json", report)
    print("Quorum validation", report, flush=True)
    return report


def drop_feature(key, name):
    if key == "no_l1":
        return name.startswith("l1_")
    if key == "no_title":
        return "title" in name
    if key == "no_body":
        return "body" in name or name in ("early_lead", "early_first_weighted")
    if key == "no_early":
        return name.startswith("early_")
    if key == "no_language":
        return name.startswith("language_")
    return False


def training_pairs(train, control, scheme="query"):
    """Explicit within-query pair preferences. No pointwise negative labels.

    A candidate with no evidence is only a contrast. Normalize each query's
    pair mass and use a weaker weight for positive-vs-unlabeled comparisons.
    """
    keep = train.valid & ~train.avoid
    winners = train.positive & keep
    others = ~train.positive & keep
    active = winners.any(axis=1) & others.any(axis=1)
    if control == "navigation":
        active &= np.array([t["kind"] != "topical" for t in train.tasks])
    if control == "quarter":
        active &= np.array([int(digest("quarter-v2", t["group"])[:8], 16) % 4 == 0
                            for t in train.tasks])
    keep &= active[:, None]
    groups, _ = np.nonzero(keep)
    data = train.x[keep]
    disabled = [i for i, name in enumerate(train.names) if drop_feature(control, name)]
    if disabled:
        data[:, disabled] = 0.
    # PairLogit uses the supplied winner/alternative pairs. No query is
    # trained if its L1 pool contains no credited article.
    ids = np.arange(len(data), dtype=np.int32)
    index = np.zeros_like(keep, dtype=np.int32)
    index[keep] = ids
    total = int((winners.sum(axis=1) * others.sum(axis=1) * active).sum())
    pairs = np.empty((total, 2), dtype=np.int32)
    weights = np.empty(total, dtype=np.float32)
    cursor = 0
    check(scheme in WEIGHTING, "unknown pair weighting")
    active_rows = np.flatnonzero(active)
    cells = [r["lang"] + "-" + r["kind"] for r in train.tasks]
    counts = Counter(cells[i] for i in active_rows)
    mass = Counter()
    for i in active_rows:
        task = train.tasks[i]
        good = index[i, winners[i]]
        rest = index[i, others[i]]
        count = len(good) * len(rest)
        end = cursor + count
        pairs[cursor:end, 0] = np.repeat(good, len(rest))
        pairs[cursor:end, 1] = np.tile(rest, len(good))
        weight = TYPE_MASS[task["kind"]]
        if scheme == "cell":
            weight /= counts[cells[i]]
        weights[cursor:end] = weight / count
        mass[cells[i]] += weight
        cursor = end
    check(cursor == total and total > 0, "no training preferences")
    weights /= weights.mean()
    details = dict(queries=len(active_rows), groups=len({train.tasks[i]["group"] for i in active_rows}),
                   candidates=len(data), pairs=total, kinds=counts, omitted=[train.names[i] for i in disabled],
                   weighting=scheme, share={k: v / sum(mass.values()) for k, v in mass.items()})
    pool = cb.Pool(data=data, label=train.positive[keep].astype(np.float32),
                   group_id=groups.astype(np.int32), pairs=pairs, pairs_weight=weights,
                   feature_names=train.names, thread_count=1)
    return pool, details


def fit_one(pool, val, name, depth, it, work, blends):
    t = time.monotonic()
    model = cb.CatBoostRanker(**BASE, depth=depth, iterations=it, loss_function="PairLogit")
    model.fit(pool)
    model.save_model(str(work / f"{name}.cbm"))
    pred = val.predict(model)
    rows = []
    for lexical, weight in blends:
        order = val.orders(pred, lexical, weight)
        rows.append(dict(name=name, depth=depth, iterations=it, lexical=lexical,
                         weight=weight, objective=val.objective(order)))
    print("Validation", name, round(time.monotonic() - t, 2),
          "s", max(rows, key=lambda r: r["objective"]), flush=True)
    return rows


def fit_rankers(train, val, work, model_dir, gate):
    grid, counts = [], {}
    for scheme in WEIGHTING:
        pool, counts[scheme] = training_pairs(train, "full", scheme)
        print("Pairwise supervision", counts[scheme], flush=True)
        for depth, it in SETTINGS:
            rows = fit_one(pool, val, variant(scheme, depth), depth, it, work, BLENDS)
            grid.extend(dict(row, weighting=scheme) for row in rows)
        del pool
    best = max(grid, key=lambda r: r["objective"])
    baseline = val.objective()
    selected = "lexical" if baseline >= best["objective"] else best["name"]
    chosen = cb.CatBoostRanker().load_model(str(work / (best["name"] + ".cbm")))
    save_numeric(chosen, train.names, model_dir / "ranker.json")
    config = dict(version=1, candidate_budget=50, lexical_weight=best["lexical"],
                  model_weight=best["weight"], quorum_offset=gate["matched_count"]["offset"])
    save(model_dir / "config.json", config)
    report = dict(baseline=baseline, supervision=counts[best["weighting"]], pair_weights=counts,
                  base_params=BASE, fit=best, selected=selected,
                  pools=dict(train=train.fingerprint(), validation=val.fingerprint()),
                  ablations={}, validation_grid=grid, model=model_files(model_dir))
    save(work / "selection.json", report)
    for control in ABLATIONS:
        pool, details = training_pairs(train, control, best["weighting"])
        rows = fit_one(pool, val, control, best["depth"], best["iterations"], work,
                       [(best["lexical"], best["weight"])])
        del pool
        report["ablations"][control] = dict(**rows[0], supervision=details)
        save(work / "selection.json", report)
    return report


def fit(panels, retrieval, work, model_dir):
    work.mkdir(parents=True, exist_ok=True)
    model_dir.mkdir(parents=True, exist_ok=True)
    train = Pools(panels, retrieval, "train")
    validation = Pools(panels, retrieval, "validation")
    check(train.schema == validation.schema, "feature schema changed")
    check(all(train.plan[key] == validation.plan[key] for key in ("binary", "manifest")),
          "different retrieval engines or snapshots for training and validation")
    check(not {r["group"] for r in train.tasks} & {r["group"] for r in validation.tasks},
          "fitting/validation overlap")
    gate = fit_gate(train, validation, work, model_dir)
    fit_rankers(train, validation, work, model_dir, gate)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("panels", "retrieval", "work", "model"):
        parser.add_argument(key, type=Path)
    args = parser.parse_args()
    fit(args.panels, args.retrieval, args.work, args.model)
