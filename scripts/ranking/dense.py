"""Fit a compact latent semantic index per language. Reads only the Rust term matrix."""
import argparse
from array import array
import json
import math
from pathlib import Path
import struct
import subprocess

import numpy as np
from scipy.sparse import csc_matrix

from common import BINARY, LANGUAGES, new_file, write

DIMS = 128
SEED = 4001


def term_matrix(snapshot):
    indices, weights, offsets = array("I"), array("f"), array("I", [0])
    vocab = []
    with subprocess.Popen([BINARY, "matrix", snapshot], stdout=subprocess.PIPE) as child:
        header = json.loads(child.stdout.readline())
        n = header["rows"]
        for line in child.stdout:
            word, rows = json.loads(line)
            df = len(rows)
            if df < 2 or 2 * df > n:
                continue
            idf = 1 + math.log((n + 1) / (1 + df))
            vocab.append((word, idf))
            for row, title, body in rows:
                indices.append(row)
                weights.append((1 + math.log(2 * title + body)) * idf)
            offsets.append(len(indices))
        if child.wait() != 0:
            raise RuntimeError("matrix export failed")
    if len(vocab) == 0:
        raise ValueError("no dense vocabulary after document frequency filters")
    x = csc_matrix((weights, indices, offsets), shape=(n, len(vocab)), dtype=np.float32).tocsr()
    norms = np.sqrt(np.asarray(x.multiply(x).sum(axis=1)).ravel())
    x = x.multiply((1 / np.maximum(norms, 1e-12))[:, None]).tocsr()
    return header["identity"], x, vocab


def latent(x, dimensions):
    # Randomized truncated SVD of the row-normalized sparse document matrix.
    k = min(dimensions, *x.shape)
    width = min(k + 16, *x.shape)
    rng = np.random.Generator(np.random.PCG64(SEED))
    y = x @ rng.standard_normal((x.shape[1], width), dtype=np.float32)
    for _ in range(4):
        q = np.linalg.qr(y, mode="reduced").Q
        y = x @ (x.T @ q)
    q = np.linalg.qr(y, mode="reduced").Q
    directions, _, _ = np.linalg.svd(x.T @ q, full_matrices=False)
    v = directions[:, :k].copy()
    # Choose a canonical sign for each axis.
    v *= np.sign(v[np.abs(v).argmax(axis=0), np.arange(k)])
    docs = x @ v
    norms = np.linalg.norm(docs, axis=1)
    docs /= np.where(norms == 0, 1, norms)[:, None]
    if not np.isfinite(v).all() or not np.isfinite(docs).all():
        raise ValueError("nonfinite SVD output")
    return v, docs


def build(snapshot, output):
    identity, x, vocab = term_matrix(snapshot)
    v, docs = latent(x, DIMS)
    with new_file(output) as path, path.open("xb") as f:
        f.write(struct.pack("<8sQIII", b"SERDENS1", identity, v.shape[1], *x.shape))
        for (term, idf), vector in zip(vocab, v, strict=True):
            raw = term.encode("utf-8")
            f.write(struct.pack("<I", len(raw)))
            f.write(raw)
            f.write(struct.pack("<f", idf))
            f.write(vector.astype("<f4", copy=False).tobytes())
        f.write(docs.astype("<f4", copy=False).tobytes())
    return {"rows": x.shape[0], "terms": x.shape[1], "dims": v.shape[1],
            "nonzero": int(x.nnz), "zero_documents": int(np.sum(~docs.any(axis=1))),
            "bytes": output.stat().st_size, "seed": SEED}


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("root", type=Path)
    root = cli.parse_args().root
    stats = {}
    for lang in LANGUAGES:
        bundle = root / "bundle"
        stats[lang] = build(bundle / f"{lang}.rank", bundle / f"{lang}.dense")
        print(lang, stats[lang], flush=True)
    write(root / "dense.json", stats)
