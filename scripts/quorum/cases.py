"""Check and contrast the 12 article-quorum examples using the checkout alone."""
from hashlib import sha256
import json
import math
from pathlib import Path

from polynomial import expand, float32, require


def cases():
    base = Path(__file__).resolve().parents[2]/"experiments"
    folder = base/"quorum"
    audit = json.loads((folder/"validation.json").read_bytes())
    inputs = json.loads((folder/"vectors.json").read_bytes())
    model = base/"article-v2/models"
    export = (model/"quorum.json").read_bytes()
    require(sha256(export).hexdigest() == audit["parity"]["export_sha256"], "wrong gate")
    trees = json.loads(export)
    offset = json.loads((model/"config.json").read_bytes())["quorum_offset"]
    require(offset == audit["parity"]["offset"] and inputs["schema"] == trees["schema"],
            "calibration or feature order changed")
    coefficients = expand(trees)
    require(len(inputs["vectors"]) == len(audit["examples"]), "missing vectors")
    for case in audit["examples"]:
        x = list(map(float32, inputs["vectors"][case["uid"]]))
        n = case["words"]
        require(len(x) == len(trees["schema"]) and x[0] == n, "wrong input vector")
        active = {k: c for k, c in coefficients.items() if all(x[j] > b for j, b in k)}
        raw = math.fsum(active.values())
        z = (raw+offset)*n
        k = min(max(math.floor(z+.5), 1), n)
        require(abs(raw-case["raw"]) < 1e-12 and abs(z-case["before_rounding"]) < 1e-12,
                "polynomial differs from reference")
        require(k == case["minimum"] and len(active) == case["active_terms"]+1,
                "minimum or active set size changed")
        yield case, raw, active


def contrast(first, second):
    """Decompose raw(first) - raw(second) using only products that switch."""
    a, b = first[2], second[2]
    changes = [a.get(key, 0.)-b.get(key, 0.) for key in a.keys() ^ b.keys()]
    up = math.fsum(x for x in changes if x > 0.)
    down = math.fsum(x for x in changes if x < 0.)
    require(abs(up+down-(first[1]-second[1])) < 1e-12, "incomplete contrast")
    return len(changes), up, down


if __name__ == "__main__":
    rows = {r[0]["reason"]: r for r in cases()}
    print("raw          z     hit/min   outcome             query")
    for c, raw, _ in rows.values():
        print(f"{raw:.7f} {c['before_rounding']:8.5f}   {c['matched']:2}/{c['minimum']:<2}    "
              f"{c['category']:<19} {c['query']}")
    for left, right in (("high", "low"), ("just_above", "just_below")):
        n, up, down = contrast(rows[left], rows[right])
        print(f"{left} minus {right}    {n} switched    {up:+.8f} {down:+.8f} = {up+down:+.8f}")
