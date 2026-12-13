"""Cross-check the projection, prefix budgets and L2 pools on validation."""
import argparse
from collections import defaultdict
import math
from pathlib import Path
import struct

import numpy as np

from common import BUDGET, LANGUAGES, engine, metrics, queries, read, summarize, write


def check_cosines(path, rank, terms):
    """Use a separate float64 matrix multiplication on controlled, tokenized inputs."""
    raw = path.read_bytes()
    header = struct.Struct("<8sQIII")
    magic, _, dims, n, m = header.unpack_from(raw)
    if magic != b"SERDENS1":
        raise ValueError("bad magic")
    offset = header.size
    vectors = {}
    for _ in range(m):
        length, = struct.unpack_from("<I", raw, offset)
        offset += 4
        word = raw[offset:offset+length].decode()
        offset += length
        if word in terms:
            idf, = struct.unpack_from("<f", raw, offset)
            vectors[word] = idf * np.frombuffer(raw, "<f4", dims, offset + 4).astype(float)
        offset += 4 * (dims + 1)
    docs = np.frombuffer(raw, "<f4", offset=offset).reshape(n, dims).astype(float)
    max_error, overlap = 0., 0
    for words in ([terms[0]], terms, [*terms, terms[1]]):
        q = sum(vectors[w] * (1 + math.log(words.count(w))) for w in sorted(set(words)))
        reference = docs @ (q / np.linalg.norm(q))
        reference[~docs.any(axis=1)] = -np.inf
        best = np.argsort(-reference, kind="stable")[:BUDGET]
        response = rank(" ".join(words), hybrid=True, details=True)["results"][0]["dense"]
        # The prepared passage IDs are 1..N in ascending row order.
        actual = np.array(response["ids"]) - 1
        scores = np.array([d["cosine"] for d in response["hits"]])
        error = max(np.max(abs(reference[actual] - scores)),
                    np.max(abs(reference[best] - scores)))
        if not error < 2e-6:
            raise ValueError("dense cosine disagreement")
        max_error = max(float(error), max_error)
        overlap += len(set(actual) & set(best))
    return {"max_error": max_error, "top100_overlap": overlap, "probes": 3}


def verify_fusion(run, name):
    sources = (run["ids"], run["dense"]["ids"])
    ranks = defaultdict(float)
    consumed = [0, 0]
    for i in range(BUDGET):
        for j, source in enumerate(sources):
            if i >= len(source):
                continue
            if len(ranks) == BUDGET or (name == "union_raw" and sum(consumed) == BUDGET):
                break
            ranks[source[i]] += 1. / (61 + i)
            consumed[j] += 1
    row = run[name]
    if consumed != row["consumed"] or row["ids"] != sorted(ranks, key=lambda d: (-ranks[d], d)):
        raise ValueError("fusion budget or order disagreement")
    return {"lexical_used": consumed[0], "dense_used": consumed[1],
            "duplicates": sum(consumed) - len(ranks)}


def validate(root):
    data = defaultdict(lambda: {lang: [] for lang in LANGUAGES})
    config = read(root / "lexical.json")["configs"]["lexical"]
    weight = read(root / "blend.json")["weight"]
    checks = {}
    for lang, terms in [("en", ["climate", "change"]), ("fr", ["révolution", "française"])]:
        model = root / "bundle" / f"{lang}.dense"
        with engine(root, lang, "--dense", model, "--l2", root / "bundle" / "l2-full.json") as rank:
            checks[lang] = check_cosines(model, rank, terms)
            print(lang, checks[lang], flush=True)
            for q in queries(root, lang, "validation"):
                run = rank(q["query"], runs=[config], hybrid=True, rerank=True,
                           blend=weight)["results"][0]
                for name in ("lexical", "dense", "union", "union_raw"):
                    channel = run if name == "lexical" else run[name]
                    exposure = verify_fusion(run, name) if "union" in name else {}
                    for suffix, order in [("", channel), ("_l2", channel["reranked"][0]),
                                          ("_blend", channel["blended"])]:
                        if sorted(order["ids"]) != sorted(channel["ids"]):
                            raise ValueError("different pools after reranking")
                        scores = metrics(q["labels"], order["ids"])
                        data[name+suffix][lang].append(dict(scores, **exposure))
    results = {name: summarize(rows) for name, rows in data.items()}
    write(root / "hybrid.json", {"cosines": checks, "validation": results})
    for name, result in results.items():
        print(name, {k: round(v, 5) for k, v in result["macro"].items()})


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    validate(parser.parse_args().root)
