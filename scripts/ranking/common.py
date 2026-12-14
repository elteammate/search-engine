"""Small offline driver. Queries go to the Rust scorer over pipes, never a network service."""
from contextlib import contextmanager
import hashlib
import json
import math
import os
from pathlib import Path
import statistics
import subprocess

LANGUAGES = ("en", "fr")
BUDGET = 100
FAMILIES = ("l1", "coverage", "title", "body", "position")
MODELS = ("full", "score_only", *("without_" + family for family in FAMILIES))
BINARY = Path(os.environ.get("CARGO_TARGET_DIR", "target")) / "release" / "rank"


class QueryRejected(ValueError):
    """A bounded query was refused by the rank command."""


def write(path, data):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("x", encoding="utf-8") as out:
        json.dump(data, out, ensure_ascii=False, sort_keys=True, indent=2, allow_nan=False)
        out.write("\n")


def read(path):
    return json.loads(path.read_bytes())


def checksum(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def queries(root, lang, split, *, held_out=False):
    if split not in ("train", "validation") and not (held_out and split == "test"):
        raise ValueError("training and tuning can read only train and validation")
    path = root / "data" / lang / f"{split}.jsonl"
    for line in path.read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        row["labels"] = {int(k): v for k, v in row["labels"].items()}
        yield row


@contextmanager
def engine(root, lang, *, gate=False, dense=False, models=()):
    bundle = root / "bundle"
    command = [BINARY, "batch", bundle / f"{lang}.rank"]
    if gate:
        command.extend(["--gate", bundle / "quorum.json"])
    if dense:
        command.extend(["--dense", bundle / f"{lang}.dense"])
    for name in models:
        command.extend(["--l2", bundle / f"l2-{name}.json"])
    with subprocess.Popen(command,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True, encoding="utf-8") as child:
        def call(query, **args):
            print(json.dumps(dict(query=query, **args), allow_nan=False),
                  file=child.stdin, flush=True)
            line = child.stdout.readline()
            if not line:
                raise RuntimeError(f"rank process exited with {child.poll()}")
            answer = json.loads(line)
            if "error" in answer:
                raise QueryRejected(answer["error"])
            return answer
        try:
            yield call
        finally:
            child.stdin.close()
            if child.wait(timeout=30) != 0:
                raise RuntimeError("rank process failed")


def metrics(labels, ids):
    """Known-positive measures. Missing judgments contribute no gain."""
    if len(set(ids)) != len(ids) or len(ids) > BUDGET:
        raise ValueError("duplicate IDs or budget exceeded")
    positives = sum(labels.values())
    if positives == 0:
        raise ValueError("expected at least one positive, keep no-positive topics separate")
    at = [i for i, doc in enumerate(ids, 1) if labels.get(doc) == 1]
    dcg = sum(1 / math.log2(i+1) for i in at if i <= 10)
    ideal = sum(1 / math.log2(i+1) for i in range(1, min(10, positives) + 1))
    return {
        "ndcg10": dcg / ideal,
        "recall100": len(at) / positives,
        "rr10": 1 / at[0] if at and at[0] <= 10 else 0.,
        "judged10": sum(doc in labels for doc in ids[:10]) / 10,
        "judged100": sum(doc in labels for doc in ids) / BUDGET,
        "returned": len(ids),
        "empty": int(not ids),
    }


def mean_rows(rows):
    return {k: statistics.fmean(item[k] for item in rows) for k in rows[0]}


def summarize(data):
    """Mean across queries per language, then equally across languages."""
    means = {lang: mean_rows(data[lang]) for lang in LANGUAGES}
    return {**means, "macro": mean_rows(list(means.values()))}



def gates(report, distinct, lexical):
    controls = {}
    for name, fractions in report["fixed_rules"].items():
        if name == "or":
            continue
        fraction = (fractions[0 if distinct <= 3 else 1 if distinct <= 6 else 2]
                    if isinstance(fractions, list) else fractions)
        controls[name] = dict(lexical, min_fraction=fraction)
    for name, point in report["points"].items():
        controls[name] = dict(lexical, quorum_margin=point["quorum_margin"])
    controls["gate_exact"] = dict(controls["half"], quorum_budget=True)
    return controls


def graded_run(q, run):
    positives = {d for d, label in q["labels"].items() if label}
    return dict(metrics(q["labels"], run["ids"]), admitted=run["admitted"],
                admission_recall=len(positives.intersection(run["admitted_probes"])) / len(positives))
