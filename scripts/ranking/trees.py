"""Train with CatBoost, export only the numeric inference parameters used by Rust."""
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from output_paths import new_output

PARAMS = dict(depth=4, iterations=64, learning_rate=0.12, l2_leaf_reg=3.,
              border_count=32, random_strength=0., random_seed=4001,
              bootstrap_type="No", thread_count=1, verbose=False, allow_writing_files=False)


def export(model, schema, dest):
    with TemporaryDirectory() as tmp:
        path = Path(tmp) / "catboost.json"
        model.save_model(str(path), format="json")
        saved = json.loads(path.read_bytes())
    trees = []
    for tree in saved["oblivious_trees"]:
        splits = []
        for split in tree["splits"] or []:
            if split["split_type"] != "FloatFeature":
                raise ValueError("only numeric trees are supported")
            splits.append([split["float_feature_index"], split["border"]])
        leaves = tree["leaf_values"]
        if len(leaves) != 2 ** len(splits):
            raise ValueError("expected a scalar symmetric tree")
        trees.append({"leaves": leaves, "splits": splits})
    scale, [bias] = saved["scale_and_bias"]
    result = dict(schema=schema, scale=scale, bias=bias, trees=trees)
    with new_output(dest) as f:
        print(json.dumps(result, allow_nan=False, separators=(",", ":"), sort_keys=True), file=f)


def verify(model, features, observed, *, classifier=True):
    if not observed:
        raise ValueError("no margins to verify")
    kwargs = {"prediction_type": "RawFormulaVal"} if classifier else {}
    expected = model.predict(np.asarray(features, dtype=np.float32), thread_count=1, **kwargs)
    delta = float(np.max(np.abs(expected - observed)))
    if not np.isfinite(delta) or delta > 1e-9:
        raise ValueError(f"Rust and CatBoost disagree by {delta}")
    return delta
