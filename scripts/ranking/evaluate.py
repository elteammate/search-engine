"""Validate first, seal the protocol, then score the internal test once in a new directory."""
import argparse
import gzip
import json
from pathlib import Path
import subprocess

from common import (BINARY, BUDGET, LANGUAGES, MODELS, QueryRejected, checksum, engine,
                    output_directory, queries, read, write)
from estimates import DRAWS, PRIMARY, SEED, comparisons, describe
from known import CAP, probe
from runs import configurations, measure, methods, rejected

HERE = Path(__file__).resolve().parent
REPO = HERE.parent.parent
SEAL = "freeze.json"


def signature(root):
    inputs = read(HERE / "expected-inputs.json")
    if read(root / "data" / "sha256.json") != inputs:
        raise ValueError("unexpected split manifest")
    for name, expected in inputs.items():
        if checksum(root / "data" / name) != expected:
            raise ValueError(f"input bytes changed: {name}")
    configs, report, weight = configurations(root)
    paths = [
        "snapshots.json", "lexical.json", "gate-validation.json", "quorum-report.json",
        "l2-report.json", "l2-training-pools.jsonl", "blend.json", "dense.json", "hybrid.json",
        "environment.json", "assessment-validation/metrics.json", "assessment-validation/orders.jsonl.gz",
        "assessment-validation/known.json", "assessment-validation/known-outputs.jsonl",
        "bundle/config.json", "bundle/quorum.json", *[f"bundle/l2-{n}.json" for n in MODELS],
        *[f"bundle/{l}.{ext}" for l in LANGUAGES for ext in ("rank", "dense")],
    ]
    sources = [*HERE.glob("*.py"), HERE / "requirements.txt", HERE / "expected-inputs.json",
               REPO / "scripts/output_paths.py", REPO / "Cargo.lock", REPO / "crates/engine/src/bin/rank.rs",
               REPO / "crates/engine/src/publication.rs", REPO / "crates/engine/src/varint.rs",
               REPO / "crates/engine/src/tokenizer.rs", *(REPO / "crates/engine/src/ranking").glob("*.rs")]
    if read(root / "environment.json")["binary"] != checksum(BINARY):
        raise ValueError("use the release rank binary that generated the training pools")
    return {
        "inputs": inputs, "artifacts": {p: checksum(root / p) for p in paths},
        "source": {str(p.relative_to(REPO)): checksum(p) for p in sources},
        "binary": checksum(BINARY), "web_ui": checksum(BINARY.with_name("web-ui")),
        "unit": "MIRACL train passage, internal grouped test, closed judged-passage collection",
        "budget": BUDGET, "lexical": configs, "gate_controls": report["fixed_rules"],
        "gate_points": report["points"], "models": list(MODELS), "blend": weight,
        "fusion": "alternating from lexical, RRF k=60, unique and raw",
        "known_item_cap_per_language_and_family": CAP,
        "methods": list(methods(configs, report)), "primary": PRIMARY,
        "all_contrasts": comparisons(MODELS), "seed": SEED, "draws": DRAWS,
    }


def freeze(root):
    protocol = signature(root)
    git = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=REPO, text=True).strip()
    write(root / SEAL, dict(revision=git, protocol=protocol))
    print("Frozen", git, checksum(root / SEAL), flush=True)


def verify(root):
    current = json.loads(json.dumps(signature(root)))
    if current != read(root / SEAL)["protocol"]:
        raise ValueError("protocol, inputs, validation evidence or binaries changed after freezing")


def locked_groups(root, split):
    other = ["train"] if split == "validation" else ["train", "validation"]
    return {q["group"] for current in other for lang in LANGUAGES for q in queries(root, lang, current)}


def summarize_archive(directory):
    rows = []
    with gzip.open(directory / "orders.jsonl.gz", "rt", encoding="utf-8") as f:
        for line in f:
            row = json.loads(line)
            row.pop("runs")
            rows.append(row)
    summary = describe(rows, MODELS)
    return dict(summary, orders_sha256=checksum(directory / "orders.jsonl.gz"))


def score(root, split):
    held_out = split == "test"
    if held_out:
        verify(root)
    folder = root / f"assessment-{split}"
    output_directory(folder)
    configs = configurations(root)
    excluded = locked_groups(root, split)
    seen = set()
    # Fixed metadata and no timers in the ranking archive, for byte-level replay.
    with (folder / "orders.jsonl.gz").open("xb") as raw, gzip.GzipFile(
            filename="", mode="wb", compresslevel=3, fileobj=raw, mtime=0) as log:
        for lang in LANGUAGES:
            snapshot = checksum(root / "bundle" / f"{lang}.rank")
            count = 0
            with engine(root, lang, gate=True, dense=True, models=MODELS) as rank:
                for q in queries(root, lang, split, held_out=held_out):
                    key = (lang, q["qid"])
                    if q["lang"] != lang or key in seen or q["group"] in excluded:
                        raise ValueError("duplicate, wrong language or overlapping query group")
                    seen.add(key)
                    try:
                        row = measure(q, rank, snapshot, configs)
                    except QueryRejected as e:
                        if not str(e).startswith("query exceeds "):
                            raise
                        row = rejected(q, snapshot, configs, str(e))
                    blob = json.dumps(row, separators=(",", ":"), sort_keys=True, allow_nan=False)
                    log.write(blob.encode() + b"\n")
                    count += 1
            print(split, lang, count, flush=True)
    summary = summarize_archive(folder)
    write(folder / "metrics.json", summary)
    probe(root, split, folder)
    print("Queries", len(seen), "groups", summary["groups"], "digest", summary["orders_sha256"])
    for name in ("body", "lexical", "half", "gate_budget", "gate_recall", "gate_exact",
                 "l2_full", "blend_full", "dense", "union", "union_blend", "gate_union_blend"):
        scores = summary["methods"][name]["macro"]
        print(name, {k: round(scores[k], 5) for k in ("ndcg10", "recall100", "judged10")})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["validation", "freeze", "test", "verify"])
    parser.add_argument("root", type=Path)
    args = parser.parse_args()
    if args.action == "freeze":
        freeze(args.root)
    elif args.action == "verify":
        verify(args.root)
    else:
        score(args.root, args.action)
