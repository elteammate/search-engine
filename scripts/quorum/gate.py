"""Load only the full-article gate, training pools and grouped validation controls."""
from dataclasses import dataclass
import json
from pathlib import Path
import subprocess
import sys

import catboost as cb
import numpy as np

from polynomial import compare_coefficients, expand, native_terms, ordered, require

sys.path.insert(0, str(Path(__file__).resolve().parents[1]/"article"))
from experiment import Pools
from retrieve import checksum, model_files, results

FROZEN = Path("experiments/article-v2/freeze.json")


def read(path):
    return json.loads(path.read_bytes())


def save(path, obj):
    payload = json.dumps(obj, ensure_ascii=False, allow_nan=False, indent=2, sort_keys=True)
    with path.open("x") as out:
        print(payload, file=out)


def minimum(raw, count, offset):
    # Both operations before floor are float64. There is no sigmoid.
    v = (np.asarray(raw, dtype=np.float64) + offset) * count
    return np.clip(np.floor(v + .5), 1, count).astype(int)


def matrix(x, keys):
    """One firing bit per numeric monomial, including the unconditional intercept."""
    require(x.dtype == np.float32 and np.isfinite(x).all(), "use finite float32 features")
    result = np.ones((len(x), len(keys)), dtype=bool, order="F")
    for column, key in enumerate(keys):
        for i, border in key:
            result[:, column] &= x[:, i] > np.float32(border)
    return result


def predict_cli(binary, model_dir, rows):
    lines = "".join(json.dumps(dict(query_features=x.tolist(), candidates=[]))+"\n" for x in rows)
    run = subprocess.run([binary, "predict", model_dir], input=lines, text=True,
                         check=True, stdout=subprocess.PIPE)
    raw = np.array([json.loads(s)["gate"] for s in run.stdout.splitlines()])
    require(len(raw) == len(rows), "incomplete Rust predictions")
    return raw


@dataclass
class Gate:
    root: Path
    binary: Path
    model_dir: Path
    cbm: object
    export: dict
    coefficients: dict
    parity: dict
    offset: float
    freeze: dict

    @classmethod
    def load(cls, root, binary):
        fit, model = root/"fit", root/"model"
        freeze = read(FROZEN)
        require(checksum(root/"articles-v2/manifest.json") == freeze["manifest"], "snapshot drift")
        require(checksum(binary) == freeze["retrieval_binary"], "expected the frozen article CLI")
        require(model_files(model) == freeze["model"], "export changed")
        selection = fit/"gate-selection.json"
        require(checksum(selection) == freeze["predictors"][selection.name], "gate selection drift")
        chosen = read(selection)["matched_count"]
        native = fit/f"gate-{chosen['name']}.cbm"
        require(checksum(native) == freeze["predictors"][native.name], "native gate drift")
        offset = read(model/"config.json")["quorum_offset"]
        require(chosen["offset"] == offset, "unexpected calibration")
        cbm = cb.CatBoostRegressor().load_model(str(native))
        export = read(model/"quorum.json")
        require(cbm.get_scale_and_bias() == (export["scale"], export["bias"]), "scale or bias changed")
        original = native_terms(cbm)
        exact = expand(export)
        parity = compare_coefficients(original, exact)
        # Neither round coefficients for display nor prune small nonzero terms.
        coefficients = {k: original[k] for k in ordered(original) if original[k] or not k}
        parity.update(native_sha256=checksum(native), export_sha256=checksum(model/"quorum.json"),
                      intercept=coefficients[()], offset=offset, trees=len(export["trees"]),
                      catboost=cb.__version__, terms_including_intercept=len(coefficients))
        return cls(root, binary, model, cbm, export, coefficients, parity, offset, freeze)

    def pool(self, split):
        require(split in ("train", "validation"), "unsupported split")
        p = Pools(self.root/"panels", self.root/"final-retrieval", split)
        require(p.fingerprint() == self.freeze["pools"][split], "wrong frozen feature pool")
        require(p.schema["quorum"] == self.export["schema"], "wrong column order")
        return p

    def replay(self, val):
        folder = self.root/"final-retrieval"
        plan = read(folder/"validation/adaptive/plan.json")
        require(all(plan[k] == self.freeze[f] for k, f in
                    (("manifest", "manifest"), ("model", "model"), ("binary", "retrieval_binary")))
                and plan["tasks"] == self.freeze["splits"]["validation"]["sha256"],
                "adaptive run has different provenance")
        return list(results(folder, "validation", "adaptive", val.tasks))

    def verify(self, x, n):
        native = self.cbm.predict(x, prediction_type="RawFormulaVal", thread_count=1)
        rust = predict_cli(self.binary, self.model_dir, x)
        fired = matrix(x, self.coefficients)
        poly = fired @ np.asarray(list(self.coefficients.values()))
        errors = dict(vs_catboost=float(np.max(abs(poly-native))),
                      vs_rust=float(np.max(abs(poly-rust))),
                      catboost_vs_rust=float(np.max(abs(native-rust))))
        require(max(errors.values()) < 1e-12, f"raw predictions differ {errors}")
        original = minimum(rust, n, self.offset)
        mismatches = [int(np.sum(minimum(v, n, self.offset) != original)) for v in (native, poly)]
        require(not any(mismatches), f"rounded minimum mismatch {mismatches}")
        return fired, rust, original, dict(rows=len(n), raw_max_errors=errors,
                                         different_minima=mismatches[-1])
