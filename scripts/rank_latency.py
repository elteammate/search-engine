"""Measure the release web-ui demo on a fixed, interleaved validation workload."""
import argparse
from collections import defaultdict
from pathlib import Path
import resource
import time

from ranking.common import BINARY, LANGUAGES, checksum, queries, read, write
from ranking.prepare import digest
from smoke_web_ui import serve

METHODS = {
    "body": ("body", "or", "none"),
    "lexical": ("lexical", "or", "none"),
    "half": ("lexical", "half", "none"),
    "gate_budget": ("lexical", "boosted", "none"),
    "gate_recall": ("lexical", "recall", "none"),
    "gate_exact": ("lexical", "equal_count", "none"),
    "l2": ("lexical", "or", "l2"),
    "blend": ("lexical", "or", "blend"),
    "dense": ("dense", "or", "none"),
    "union": ("hybrid", "or", "none"),
    "union_blend": ("hybrid", "or", "blend"),
}
SEED = 4001
ROUNDS = 3
SAMPLE = 64


def sample(root):
    selected, seen = [], set()
    for lang in LANGUAGES:
        before = len(selected)
        for q in sorted(queries(root, lang, "validation"),
                        key=lambda q: digest("latency-v1", str(SEED), lang, q["qid"])):
            if q["group"] in seen:
                continue
            selected.append(q)
            seen.add(q["group"])
            if len(selected)-before == SAMPLE + 3:
                break
        if len(selected)-before != SAMPLE + 3:
            raise ValueError("not enough independent validation groups")
    warmup = [q for i, q in enumerate(selected) if i % (SAMPLE + 3) < 3]
    return warmup, [q for q in selected if q not in warmup]


def request(api, q, name):
    source, admission, rescore = METHODS[name]
    payload = dict(query=q["query"], plan=dict(lang=q["lang"], source=source,
                   admission=admission, rescore=rescore), page=1)
    start = time.perf_counter_ns()
    result = api("/api/rank", payload)
    duration = time.perf_counter_ns() - start
    stages = dict(result["timings"], dispatch_ns=result["dispatch_ns"],
                  documents_ns=result["documents_ns"], client_ns=duration)
    hits = [(row["hit"]["id"], row["hit"]["score"]) for row in result["items"]]
    return stages, digest("latency-page-v1", hits, result["candidates"], result["consumed"],
                          result["admitted"], result["matched"])


def measure(root, binary, destination):
    warmup, workload = sample(root)
    timings, signatures = [], {}
    start = time.perf_counter_ns()
    with serve(binary, "--rank-demo", root / "bundle") as api:
        startup = time.perf_counter_ns() - start
        first = {}
        for q in warmup:
            for name in METHODS:
                stages, _ = request(api, q, name)
                first.setdefault(q["lang"] + "/" + name, stages["client_ns"])
        start = time.perf_counter_ns()
        for r in range(ROUNDS):
            ordered = sorted(workload, key=lambda q: digest("order-v1", str(SEED), str(r), q["group"]))
            methods = sorted(METHODS, key=lambda m: digest("method-v1", str(SEED), str(r), m))
            for i, q in enumerate(ordered):
                # Rotate first position in a deterministic, differently shuffled order per round.
                offset = i % len(methods)
                for name in methods[offset:] + methods[:offset]:
                    stages, ids = request(api, q, name)
                    key = "/".join([q["lang"], q["qid"], name])
                    if signatures.setdefault(key, ids) != ids:
                        raise ValueError(f"unstable result on {key}")
                    timings.append(dict(lang=q["lang"], qid=q["qid"], group=q["group"],
                                        method=name, repeat=r, **stages))
            print(f"round {r+1}, {len(timings)} warm HTTP requests", flush=True)
        wall_ns = time.perf_counter_ns() - start
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    write(destination, dict(binary=checksum(binary), methods=METHODS, seed=SEED,
          rounds=ROUNDS, groups_per_language=SAMPLE, startup_ns=startup, first_ns=first,
          warmups=len(warmup)*len(METHODS), wall_ns=wall_ns, peak_kib=usage.ru_maxrss,
          child_input_blocks=usage.ru_inblock, signatures=signatures, rows=timings))


def describe(file, output, reference):
    import numpy as np
    trial = read(file)
    if reference:
        old = read(reference)
        if trial["signatures"] != old["signatures"]:
            raise ValueError("result changed between latency trials")
    arrays = {}
    stages = [k for k in trial["rows"][0] if k.endswith("_ns")]
    for name, data in [("current", trial)] + ([("old", old)] if reference else []):
        if data["methods"] != {m: list(v) for m, v in METHODS.items()}:
            raise ValueError("wrong methods")
        grouped = defaultdict(list)
        for row in data["rows"]:
            grouped[row["method"]].append(row)
        for m, rows in grouped.items():
            rows.sort(key=lambda r: (r["lang"], r["group"], r["repeat"]))
            if [(r["lang"], r["group"], r["repeat"]) for r in rows] != sorted(
                    (lang, group, i)
                    for lang, group in {(r["lang"], r["group"]) for r in trial["rows"]}
                    for i in range(ROUNDS)):
                raise ValueError("unpaired timing sample")
            for k in stages:
                arrays[name, m, k] = np.array([r[k] / 1e6 for r in rows]).reshape(-1, ROUNDS)
    summary = {
        "binary": trial["binary"], "n": len(trial["rows"]), "startup_ms": trial["startup_ns"]/1e6,
        "warmup_n": trial["warmups"], "first_ms": {k: v/1e6 for k, v in trial["first_ns"].items()},
        "peak_kib": trial["peak_kib"], "child_input_blocks": trial["child_input_blocks"],
        "mixed_qps": len(trial["rows"])/(trial["wall_ns"]/1e9),
        "numpy": np.__version__, "groups_per_language": SAMPLE, "rounds": ROUNDS,
        "failures": 0, "metrics_ms": {}, "paired_client_ms": {},
    }
    rng = np.random.Generator(np.random.PCG64(SEED))
    # Stratify by language, resampling all three repeats as a block per group.
    draws = rng.integers(0, SAMPLE, size=(10000, 2*SAMPLE))
    draws[:, SAMPLE:] += SAMPLE
    sampled = {}
    for version, name, k in arrays:
        x = arrays[version, name, k]
        if version == "current":
            for lang, sub in (("both", x), ("en", x[:SAMPLE]), ("fr", x[SAMPLE:])):
                m = summary["metrics_ms"].setdefault(lang, {}).setdefault(name, {})
                m[k[:-3]] = np.percentile(sub, [50, 95, 99]).tolist()
        if k == "client_ns":
            sampled[version, name] = np.percentile(x[draws].reshape(len(draws), -1), [50, 95], axis=1)
    pairs = [(a, "current", b) for a, b in [
        ("lexical", "body"), ("gate_budget", "half"), ("gate_recall", "half"),
        ("gate_exact", "half"), ("blend", "lexical"), ("dense", "lexical"),
        ("union", "lexical"), ("union_blend", "blend")]]
    if reference:
        pairs += [(m, "old", m) for m in METHODS]
        summary["reference_binary"] = old["binary"]
    for a, version, b in pairs:
        delta = sampled["current", a] - sampled[version, b]
        q = np.percentile(arrays["current", a, "client_ns"], [50, 95])
        q -= np.percentile(arrays[version, b, "client_ns"], [50, 95])
        summary["paired_client_ms"][f"{a} minus {version} {b}"] = {
            p: [float(d), *np.percentile(samples, [2.5, 97.5]).tolist()]
            for p, d, samples in zip(("p50", "p95"), q, delta, strict=True)}
    write(output, summary)
    print("Median stages (ms) and client p50, p95, p99")
    for method, m in summary["metrics_ms"]["both"].items():
        print(method, {k: round(v[0], 3) for k, v in m.items() if v[0] and k != "client"},
              [round(x, 3) for x in m["client"]])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    cli = parser.add_subparsers(dest="command", required=True)
    collect = cli.add_parser("measure")
    collect.add_argument("root", type=Path)
    collect.add_argument("destination", type=Path)
    collect.add_argument("--binary", type=Path, default=BINARY.with_name("web-ui"))
    report = cli.add_parser("describe")
    report.add_argument("file", type=Path)
    report.add_argument("output", type=Path)
    report.add_argument("--reference", type=Path)
    args = parser.parse_args()
    if args.command == "measure":
        measure(args.root, args.binary, args.destination)
    else:
        describe(args.file, args.output, args.reference)
