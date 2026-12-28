"""Numerical views of fixed, rank-ordered Rust pools. No network or model fitting."""
from hashlib import sha256
import json

import numpy as np

from collection import check
from retrieve import K, blocks, checksum, load_panel, results


CELLS = tuple((lang, kind) for lang in ("en", "fr") for kind in ("alias", "topical"))
DISCOUNT = 1. / np.log2(np.arange(2, 12, dtype=float))


def cells(tasks):
    return {(lang, kind): np.array([r["lang"] == lang and r["kind"] == kind for r in tasks])
            for lang in ("en", "fr") for kind in ("alias", "topical", "title")}


def primary_weights(tasks):
    slices = cells(tasks)
    weights = np.zeros(len(tasks))
    for key in CELLS:
        mask = slices[key]
        check(mask.any(), f"empty validation cell {key}")
        weights[mask] = 1. / (mask.sum() * len(CELLS))
    return weights


def relevance(gains, positives):
    """Unobserved pages earn no observed gain. Use all surviving targets in ideal DCG."""
    check(np.all(positives > 0), "evaluation requires evidence")
    top = gains[:, :10]
    denom = DISCOUNT.cumsum()[np.minimum(10, positives) - 1]
    return dict(ndcg10=(top * DISCOUNT).sum(axis=1) / denom,
                rr10=(top / np.arange(1., 11.)).max(axis=1),
                r10=top.sum(axis=1)/positives,
                r50=gains.sum(axis=1)/positives,
                first=gains[:, 0].astype(float))


class Outputs:
    """One unique row per article, padding with ID 0 for short result lists."""

    def __init__(self, tasks):
        shape = (len(tasks), K)
        self.ids = np.zeros(shape, dtype=np.uint32)
        self.positive = np.zeros(shape, dtype=bool)
        self.avoid = np.zeros(shape, dtype=bool)
        self.same_language = np.zeros(shape, dtype=bool)
        self.other = np.zeros(shape, dtype=bool)
        self.has_other = np.array([bool(t.get("other_wiki")) for t in tasks])
        self.positives = np.array([len(t["gold"]) for t in tasks])
        self.times = np.zeros(len(tasks))
        self.scored = np.zeros(len(tasks))
        self.tasks = tasks

    def id_hash(self):
        """In split order, hash all ranked IDs with zero padding, excluding timing."""
        return sha256(self.ids.astype("<u4", copy=False)).hexdigest()

    def record(self, i, task, record):
        self.times[i] = record["stats"]["total_ms"]
        self.scored[i] = record["stats"]["scored"]
        docs = record.get("hits", record.get("candidates"))
        check(len(docs) <= K and len({c["id"] for c in docs}) == len(docs), "duplicate pages")
        check(len({(c["wiki"], c["source_page_id"]) for c in docs}) == len(docs), "duplicate source")
        check(all((-a["score"], a["id"]) < (-b["score"], b["id"])
                  for a, b in zip(docs, docs[1:])), "score or tie order changed")
        skip = set(task.get("avoid", [])) | {task.get("other_wiki")}
        for j, d in enumerate(docs):
            self.ids[i, j] = d["id"]
            self.positive[i, j] = d["id"] in task["gold"]
            self.avoid[i, j] = d["id"] in skip
            self.same_language[i, j] = d["wiki"] == task["lang"] + "wiki"
            self.other[i, j] = d["id"] == task.get("other_wiki")

    def metrics(self, order=None):
        def rerank(values):
            return values if order is None else np.take_along_axis(values, order, 1)

        ids = rerank(self.ids)
        same = rerank(self.same_language)
        alt = rerank(self.other)[:, :10].any(axis=1)
        gains = rerank(self.positive)
        found = gains[:, :10].any(axis=1)
        rows = relevance(gains, self.positives)
        size = (ids[:, :10] > 0).sum(axis=1)
        rows.update(same_wiki_at1=same[:, 0].astype(float),
                    same_wiki10=same[:, :10].sum(axis=1)/np.maximum(size, 1),
                    mixed10=((same[:, :10].sum(axis=1) > 0) &
                             (same[:, :10].sum(axis=1) < size)).astype(float),
                    empty=(size == 0).astype(float))
        # Only include probes for which the directory verified an exact title
        # in both wikis. These metrics are reported separately.
        for name, values in (("alt10", alt), ("both10", alt & found), ("either10", alt | found)):
            rows[name] = np.where(self.has_other, values.astype(float), np.nan)
        return rows


class Pools(Outputs):
    def __init__(self, panels, output, split):
        tasks = load_panel(panels, split)
        super().__init__(tasks)
        self.plan = json.loads((blocks(output, split, "pool") / "plan.json").read_text())
        check(self.plan["tasks"] == checksum(panels / f"{split}.jsonl"), "wrong panel for pool")
        self.schema = self.plan["schema"]
        self.names = self.schema["article"]
        check(self.names[1] == "l1_relative", "unexpected lexical feature order")
        n = len(tasks)
        self.x = np.zeros((n, K, len(self.names)), dtype=np.float32)
        self.q = np.zeros((n, len(self.schema["quorum"])), dtype=np.float32)
        self.probes = []
        self.hist = np.zeros((n, 25), dtype=np.int32)
        coverage = self.names.index("coverage_words")
        for i, (t, record) in enumerate(results(output, split, "pool", tasks)):
            self.record(i, t, record)
            self.q[i] = record["query_features"]
            self.probes.append(record["probe_counts"])
            freq = record["stats"]["match_counts"]
            check(sum(freq) == self.scored[i], "incorrect admission totals")
            nwords = len(record["terms"])
            check(nwords == self.q[i, 0] == len(freq)-1 and freq[0] == 0, "quorum schema mismatch")
            targets = dict(zip(t["gold"], record["probe_counts"], strict=True))
            check(all(0 <= v <= nwords for v in targets.values()), "target coverage outside range")
            self.hist[i, :len(freq)] = freq
            for j, d in enumerate(record["candidates"]):
                self.x[i, j] = d["features"]
                if d["id"] in targets:
                    check(self.x[i, j, coverage] == targets[d["id"]], "probe disagrees with scored row")
        check(np.all(np.isfinite(self.x)) and np.all(np.isfinite(self.q)), "non-finite features")
        self.valid = self.ids != 0
        self.weights = primary_weights(self.tasks)
        self.terms = self.q[:, 0].astype(int)

    def fingerprint(self):
        matrix = sha256()
        for block in (self.x, self.q):
            matrix.update(block.astype("<f4", copy=False))
        return dict(queries=len(self.tasks), candidates=int(self.valid.sum()),
                    ids_sha256=self.id_hash(), features_sha256=matrix.hexdigest(),
                    panel_sha256=self.plan["tasks"], binary=self.plan["binary"],
                    manifest=self.plan["manifest"])

    def orders(self, margins, lexical_weight, model_weight):
        # Use the serialized float32 relative score exactly as the Rust model does.
        scores = lexical_weight * self.x[:, :, 1].astype(float) + model_weight * margins
        scores[~self.valid] = -np.inf
        return np.lexsort((self.ids, -scores), axis=1)

    def predict(self, model):
        result = np.zeros((len(self.tasks), K), dtype=float)
        result[self.valid] = model.predict(self.x[self.valid], thread_count=1)
        return result

    def objective(self, order=None):
        gains = self.positive if order is None else np.take_along_axis(self.positive, order, 1)
        return float(self.weights @ relevance(gains, self.positives)["ndcg10"])


def controls(panels, results_dir, split, mode):
    tasks = load_panel(panels, split)
    observed = Outputs(tasks)
    for i, (task, record) in enumerate(results(results_dir, split, mode, tasks)):
        observed.record(i, task, record)
    return observed
