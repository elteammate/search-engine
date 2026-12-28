"""Preconditions for interpreting or pruning the full-article query gate."""
import json
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory

import numpy as np

from gate import minimum, predict_cli
from polynomial import float32, require


def split_probes(gate, val):
    # Synthetic feature vectors. Hold the external distinct count at the real
    # row's value even if probing a fractional border of the count feature.
    splits = sorted({(i, float32(b)) for t in gate.export["trees"] for i, b in t["splits"]})
    rows, counts = [], []
    for j, (col, b) in enumerate(splits):
        for side in (-np.inf, None, np.inf):
            row = val.q[j % len(val.q)].copy()
            counts.append(int(row[0]))
            row[col] = b if side is None else np.nextafter(np.float32(b), np.float32(side))
            rows.append(row)
    _, raw, _, checks = gate.verify(np.stack(rows), np.array(counts))
    triples = raw.reshape(-1, 3)
    require(np.array_equal(triples[:, 0], triples[:, 1]), "strict split equality changed")
    checks.update(borders=len(splits), changed_above=int(np.sum(triples[:, 1] != triples[:, 2])))
    return checks


def rounding_probes(gate):
    """Exercise production minimum() through search without changing any stored model."""
    snap = gate.root/"pilot-60k"
    word_counts = [1, 2, 3, 4, 8, 16, 24]
    requests = [dict(query=" ".join(f"unseenquorum{i}" for i in range(n)),
                     quorum="adaptive", limit=1) for n in word_counts]
    payload = "".join(json.dumps(r)+"\n" for r in requests)
    actual, ties, lower, upper = [], 0, 0, 0
    with TemporaryDirectory() as folder:
        tmp = Path(folder)
        for file in ("config.json", "ranker.json"):
            shutil.copyfile(gate.model_dir/file, tmp/file)
        # Use the original offset. Force post-offset fractions on both sides
        # of a representable tie, exactly at it, and outside both clamps.
        values = [-1., 2.]
        for n in (2, 4, 8, 16):
            values.extend((n//2+.5)/n + d for d in (-1.e-10, 0., 1.e-10))
        for fraction in values:
            model = dict(schema=gate.export["schema"], bias=fraction-gate.offset, scale=1.,
                         trees=[dict(splits=[], leaves=[0.])])
            (tmp/"quorum.json").write_text(json.dumps(model))
            raw = predict_cli(gate.binary, tmp, np.zeros((1, len(model["schema"])), np.float32))[0]
            output = subprocess.run([gate.binary, "search", snap, "--model", tmp],
                                    input=payload, text=True, check=True, stdout=subprocess.PIPE)
            observed = [json.loads(line)["stats"]["minimum_match"]
                        for line in output.stdout.splitlines()]
            expected = minimum(raw, np.array(word_counts), gate.offset)
            require(observed == expected.tolist(), f"boundary mismatch at {raw!r}: {observed}")
            for n, k in zip(word_counts, observed, strict=True):
                z = (raw+gate.offset)*n
                if z % 1 == .5 and 1.5 <= z < n:
                    require(k == int(z)+1, "failed half-up tie")
                    ties += 1
                lower += int(z < .5)
                upper += int(z >= n+.5)
            actual.append(observed)
    for i, n in enumerate((2, 4, 8, 16)):
        window = [arr[word_counts.index(n)] for arr in actual[2+3*i:5+3*i]]
        require(window == [n//2, n//2+1, n//2+1], f"expected adjacent decisions, got {window}")
    require(ties >= 4 and lower and upper, "missing rounding or clipping coverage")
    return dict(cases=len(values)*len(requests), exact_internal_half_ties=ties,
                forced_lower_clips=lower, forced_upper_clips=upper,
                tie_counts=[2, 4, 8, 16], different_minima=0)


def inspect(gate, val):
    fired, raw, k, checks = gate.verify(val.q, val.terms)
    adaptive = gate.replay(val)
    decisions = 0
    for i, (_, row) in enumerate(adaptive):
        stats = row["stats"]
        require(k[i] == stats["minimum_match"], "online policy differs")
        n = int(val.hist[i, k[i]:].sum())
        require(n == stats["scored"] and min(50, n) == len(row["hits"]), "work mismatch")
        rank = {hit["id"] for hit in row["hits"]}
        for doc, matches in zip(val.tasks[i]["gold"], val.probes[i], strict=True):
            if matches < k[i]:
                require(doc not in rank, "a rejected target was returned")
            elif n <= 50 or doc in val.ids[i]:
                require(doc in rank, "an eligible target was dropped without a cap")
        decisions += int(val.hist[i].sum())
    checks.update(union_decisions=decisions, target_decisions=sum(map(len, val.probes)),
                  minimum_mismatches_with_online=0, work_mismatches_with_online=0)
    gate.parity.update(validation=checks, split_probes=split_probes(gate, val),
                       rounding_probes=rounding_probes(gate))
    return fired, raw, k, adaptive
