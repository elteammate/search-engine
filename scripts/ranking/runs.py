"""Fixed comparisons over the rank JSONL entry point. Inputs are never fitted here."""
import math
from struct import pack, unpack

from common import BUDGET, engine, gates, metrics, read
from hybrid import verify_fusion
from prepare import digest
from rerank import MODELS, options


def configurations(root):
    controls = read(root / "lexical.json")["configs"]
    # Isolate each at the same weight as the final combined control as well.
    controls["phrase_matched"] = dict(controls["lexical"], window_weight=0.)
    controls["window_matched"] = dict(controls["lexical"], phrase_weight=0.)
    report = read(root / "quorum-report.json")
    settings = read(root / "bundle" / "config.json")
    if (settings["lexical"] != controls["lexical"]
            or settings["quorum_margin"] != report["points"]["gate_budget"]["quorum_margin"]
            or settings["recall_margin"] != report["points"]["gate_recall"]["quorum_margin"]
            or settings["blend"] != read(root / "blend.json")["weight"]):
        raise ValueError("demo and experiment settings disagree")
    return controls, report, settings["blend"]


def methods(controls, report):
    yield from controls
    yield from gates(report, 1, controls["lexical"])
    for name in MODELS:
        yield "l2_" + name
        yield "blend_" + name
    for name in ("dense", "union_raw", "union"):
        yield name
        yield name + "_l2"
        yield name + "_blend"
    yield "gate_budget_blend"
    yield "gate_union"
    yield "gate_union_blend"


def inspect_pool(q, ids):
    labels = q["labels"]
    positives = sum(labels.values())
    scores = metrics(labels, ids)
    known = [d for d in ids if d in labels]
    gains = sum(labels[d] for d in known)
    ideal = sum(1 / math.log2(i+1) for i in range(1, min(10, positives) + 1))
    scores.update(
        condensed_ndcg10=metrics(labels, known)["ndcg10"],
        oracle_ndcg10=sum(1 / math.log2(i+1) for i in range(1, min(10, gains) + 1)) / ideal,
        unjudged=sum(d not in labels for d in ids),
        shortfall=int(len(ids) < BUDGET),
        known_positives=gains,
    )
    return scores


def exposure(q, run, name):
    channel = run[name]
    a, b = set(run["ids"]), set(channel["ids"])
    positives = {d for d, y in q["labels"].items() if y}
    result = dict(overlap_lexical=len(a & b), gained=len((b - a) & positives),
                  lost=len((a - b) & positives))
    if name != "dense":
        result.update(verify_fusion(run, name))
        lexical, dense = channel["consumed"]
        l = set(run["ids"][:lexical])
        d = set(run["dense"]["ids"][:dense])
        result.update(lexical_only=len((l - d) & positives), dense_only=len((d - l) & positives),
                      shared=len((l & d) & positives))
    return result


def admission(q, run):
    passed = set(run["admitted_probes"])
    positives = {d for d, y in q["labels"].items() if y}
    return dict(admitted=run["admitted"], admission_recall=len(passed & positives)/len(positives))


def as_float32(x):
    return unpack("<f", pack("<f", x))[0]


class Record:
    """Archive the actual ordered outputs and check candidate provenance as we go."""
    def __init__(self, q, snapshot):
        self.q = q
        self.snapshot = snapshot
        self.runs = {}
        self.scores = {}

    def add(self, name, ids, scores, *, parent=None, extra=None, probes=None):
        if name in self.runs or len(ids) != len(scores) or not all(map(math.isfinite, scores)):
            raise ValueError(f"invalid {name} run")
        key = digest("pool-v2", self.snapshot, self.q["lang"], self.q["qid"], *map(str, sorted(ids)))
        if parent and self.runs[parent]["pool"] != key:
            raise ValueError(f"{name} changed the {parent} pool")
        if any(s < t or (s == t and i > j)
               for i, j, s, t in zip(ids, ids[1:], scores, scores[1:])):
            raise ValueError(f"score order or tie violation in {name}")
        entry = dict(ids=ids, scores=scores, pool=key)
        if probes is not None:
            entry["admitted_judged"] = sorted(probes)
        if parent:
            entry["parent"] = parent
        self.runs[name] = entry
        self.scores[name] = dict(inspect_pool(self.q, ids), **(extra or {}))

    def lexical(self, name, run):
        self.add(name, run["ids"], [h["score"] for h in run["hits"]],
                 extra=admission(self.q, run), probes=run["admitted_probes"])

    def channel(self, name, run, source):
        row = run[source]
        self.add(name, row["ids"], [h["cosine" if source == "dense" else "score"] for h in row["hits"]],
                 extra=exposure(self.q, run, source))

    def rescore(self, name, run, relative_column, weight, *, ablations=False, blend_only=False):
        relative = {r["id"]: as_float32(r["features"][relative_column]) for r in run["features"]}
        if sorted(relative) != sorted(run["ids"]):
            raise ValueError("missing candidate features")
        for i, model in enumerate(MODELS if ablations else ["full"]):
            row = run["reranked"][i]
            if not blend_only:
                tag = "l2_" + model if ablations else name + "_l2"
                self.add(tag, row["ids"], row["margins"], parent=name)
            margin = dict(zip(row["ids"], row["margins"], strict=True))
            scores = {d: rel + weight * margin[d] for d, rel in relative.items()}
            order = sorted(scores, key=lambda d: (-scores[d], d))
            if i == 0 and order != run["blended"]["ids"]:
                raise ValueError(f"Rust and Python disagree on {name} interpolation")
            tag = "blend_" + model if ablations else name + "_blend"
            self.add(tag, order, [scores[d] for d in order], parent=name)

    def finish(self, distinct, expected, error=None):
        if set(self.runs) != set(expected):
            raise ValueError("missing or unexpected runs")
        return {k: self.q[k] for k in ("lang", "qid", "group")} | dict(
            distinct=distinct, positives=sum(self.q["labels"].values()), judged=len(self.q["labels"]),
            scores=self.scores, error=error, runs=self.runs)


def driver(root, lang):
    bundle = root / "bundle"
    return engine(root, lang, "--gate", bundle / "quorum.json", "--dense", bundle / f"{lang}.dense",
                  *options(root))


def measure(q, rank, snapshot, configs):
    controls, report, weight = configs
    record = Record(q, snapshot)
    args = dict(details=True, inspect=list(q["labels"]))
    model_args = dict(args, features=True, rerank=True, blend=weight, hybrid=True)
    lexical = controls["lexical"]
    primary = rank(q["query"], runs=[lexical], **model_args)
    column = primary["schema"].index("l1_relative")
    run = primary["results"][0]
    record.lexical("lexical", run)
    record.rescore("lexical", run, column, weight, ablations=True)
    for name in ("dense", "union", "union_raw"):
        record.channel(name, run, name)
        record.rescore(name, run[name], column, weight)
    distinct = primary["distinct"]
    fixed = gates(report, distinct, lexical)
    others = {k: v for k, v in controls.items() if k != "lexical"}
    others.update(fixed)
    outcome = rank(q["query"], runs=list(others.values()), **args)
    results = dict(zip(others, outcome["results"], strict=True))
    for name, result in results.items():
        record.lexical(name, result)
    if results["half"]["admitted"] != results["gate_exact"]["admitted"]:
        raise ValueError("unmatched per-query count")
    # Exercise the complete learned gate -> lexical -> hybrid -> L2 path as
    # well as the main comparisons without the learned upstream gate.
    chain = rank(q["query"], runs=[fixed["gate_budget"]], **model_args)["results"][0]
    if chain["ids"] != results["gate_budget"]["ids"]:
        raise ValueError("gate changed between runs")
    record.rescore("gate_budget", chain, column, weight, blend_only=True)
    record.channel("gate_union", chain, "union")
    record.rescore("gate_union", chain["union"], column, weight, blend_only=True)
    return record.finish(distinct, methods(controls, report))

def rejected(q, snapshot, configs, error):
    """A rejected query gets a zero gain, empty result in every system."""
    controls, report, _ = configs
    admitted = set(controls) | set(gates(report, 1, controls["lexical"]))
    record = Record(q, snapshot)
    for name in methods(controls, report):
        extra = {}
        if name in admitted:
            extra = dict(admitted=0, admission_recall=0.)
        elif name in ("dense", "union", "union_raw", "gate_union"):
            extra = dict(overlap_lexical=0, gained=0, lost=0)
            if name != "dense":
                extra.update(lexical_used=0, dense_used=0, duplicates=0,
                             lexical_only=0, dense_only=0, shared=0)
        record.add(name, [], [], extra=extra)
    return record.finish(-1, methods(controls, report), error)
