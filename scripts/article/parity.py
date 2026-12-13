"""Check held-out-from-fitting validation rows in Rust and CatBoost before test."""
import argparse
import json
from pathlib import Path
import subprocess

import catboost as cb
import numpy as np

from collection import check, encode
from experiment import Pools
from fit import save
from retrieve import model_files


def models(work):
    rank = json.loads((work / "selection.json").read_text())["fit"]
    gate = json.loads((work / "gate-selection.json").read_text())["matched_count"]
    return (cb.CatBoostRanker().load_model(str(work / (rank["name"] + ".cbm"))),
            cb.CatBoostRegressor().load_model(str(work / ("gate-" + gate["name"] + ".cbm"))))


def verify(binary, panels, output, work, model, snapshot=None):
    val = Pools(panels, output, "validation")
    trees, quorum = models(work)
    check(model_files(model) == json.loads((work / "selection.json").read_text())["model"],
          "unexpected numeric model hashes")
    cfg = json.loads((model / "config.json").read_text())
    expected = val.predict(trees)
    gate = quorum.predict(val.q, thread_count=1)
    max_error, gate_error, checked = 0., 0., 0
    for lo in range(0, len(val.tasks), 64):
        indices = range(lo, min(lo+64, len(val.tasks)))
        payload = [dict(query_features=val.q[i].tolist(),
                        candidates=val.x[i, val.valid[i]].tolist()) for i in indices]
        result = subprocess.run([binary, "predict", model], input="".join(encode(r)+"\n" for r in payload),
                                text=True, stdout=subprocess.PIPE, check=True)
        for i, line in zip(indices, result.stdout.splitlines(), strict=True):
            p = json.loads(line)
            valid = val.valid[i]
            delta = np.abs(np.asarray(p["margins"]) - expected[i, valid])
            if len(delta):
                max_error = max(max_error, float(delta.max()))
            gate_error = max(gate_error, float(abs(p["gate"] - gate[i])))
            checked += int(valid.sum())
    check(checked and max_error < 1e-9 and gate_error < 1e-9, "numeric prediction mismatch")
    info = dict(queries=len(val.tasks), articles=checked, max_margin_error=max_error,
                max_quorum_error=gate_error)
    if snapshot:
        subset = val.tasks[:48]
        payload = [dict(query=t["query"], ranking="learned", limit=cfg["candidate_budget"]) for t in subset]
        outcome = subprocess.run([binary, "search", snapshot, "--model", model],
                                 input="".join(encode(r)+"\n" for r in payload),
                                 text=True, stdout=subprocess.PIPE, check=True)
        order = val.orders(expected, cfg["lexical_weight"], cfg["model_weight"])
        for i, line in zip(range(len(subset)), outcome.stdout.splitlines(), strict=True):
            ids = [h["id"] for h in json.loads(line)["hits"]]
            check(ids == [doc for doc in val.ids[i, order[i]] if doc], "online and offline orders differ")
        info["online_top50_orders"] = len(subset)
    save(work / "parity.json", info)
    print(encode(info))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("binary", "panels", "output", "work", "model"):
        parser.add_argument(key, type=Path)
    parser.add_argument("--snapshot", type=Path)
    args = parser.parse_args()
    verify(args.binary, args.panels, args.output, args.work, args.model, args.snapshot)
