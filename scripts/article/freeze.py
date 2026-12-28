"""Write the evaluation boundary after validation and before the first test run."""
import argparse
import json
from pathlib import Path
import subprocess
import sys

import catboost
import numpy

from collection import check, save
from fit import ABLATIONS, BLENDS, variants
from retrieve import checksum, model_files, verify_sources


def artifacts(work):
    keys = ["gate-mean", "gate-lower", *variants(), *ABLATIONS]
    names = ["selection.json", "gate-selection.json", "parity.json", *(key+".cbm" for key in keys)]
    return {name: checksum(work/name) for name in names}


def build_freeze(binary, snapshot, panels, work, model):
    root = Path("experiments/article-v2")
    files = [root / "protocol.md", root / "dev-sha256.json", root / "entities.json",
             Path("scripts/output_paths.py"), Path("scripts/ranking/expected-inputs.json"),
             *sorted(Path("scripts/article").glob("*.py")), Path("scripts/ranking/trees.py"),
             *sorted(Path("crates/engine/src/article").rglob("*.rs")),
             Path("crates/engine/src/ranking/trees.rs"), Path("crates/engine/src/tokenizer.rs"),
             Path("crates/engine/src/corpus/mod.rs"), Path("crates/engine/src/corpus/documents.rs"),
             Path("crates/engine/src/publication.rs"), Path("crates/engine/src/varint.rs"),
             Path("crates/engine/src/bin/article.rs"), Path("Cargo.lock")]
    selected = json.loads((work/"selection.json").read_text())
    parity = json.loads((work/"parity.json").read_text())
    check(model_files(model) == selected["model"], "export drift")
    check(parity["max_margin_error"] < 1e-9 and parity["max_quorum_error"] < 1e-9
          and parity.get("online_top50_orders", 0) > 0, "missing validation parity checks")
    check(set(selected["ablations"]) == set(ABLATIONS), "missing ablations")
    check({(r["name"], r["lexical"], r["weight"]) for r in selected["validation_grid"]}
          == {(name, a, b) for name in variants() for a, b in BLENDS}, "incomplete model grid")
    split_info = json.loads((panels/"splits.json").read_text())
    for split in ("train", "validation"):
        pool = selected["pools"][split]
        check(pool["binary"] == checksum(binary) and
              pool["manifest"] == checksum(snapshot/"manifest.json") and
              pool["panel_sha256"] == split_info[split]["sha256"] == checksum(panels/f"{split}.jsonl"),
              f"retrieval or input change since fit for {split}")
    return dict(
        git=subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip(),
        retrieval_binary=checksum(binary), manifest=checksum(snapshot/"manifest.json"),
        splits=split_info, pools=selected["pools"],
        evidence={f:checksum(panels/f) for f in ("links.jsonl", "passages.jsonl", "alignment.json", "topics.jsonl")},
        model=model_files(model), selected=selected["selected"], parameters=selected["fit"],
        predictors=artifacts(work), files={str(p):checksum(p) for p in files},
        environment=dict(python=sys.version.split()[0], catboost=catboost.__version__, numpy=numpy.__version__),
    )


def validate(path, work, panels):
    frozen = json.loads(path.read_text())
    check(frozen["predictors"] == artifacts(work), "predictors changed after freeze")
    check(frozen["splits"] == json.loads((panels/"splits.json").read_text()), "split change")
    verify_sources(frozen, panels)
    return frozen


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("binary", "snapshot", "panels", "work", "model", "out"):
        parser.add_argument(key, type=Path)
    args = parser.parse_args()
    check(not args.out.exists(), "choose a new freeze path")
    save(args.out, build_freeze(args.binary, args.snapshot, args.panels, args.work, args.model))
