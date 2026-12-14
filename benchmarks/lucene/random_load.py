#!/usr/bin/env python3
"""Seeded, closed-loop process-worker load comparison. No production engine changes."""
import argparse
import collections
from contextlib import ExitStack
import datetime
import hashlib
import json
import math
import mmap
import os
from pathlib import Path
import random
import statistics
import struct
import subprocess
import time

from bench_paths import BUNDLE, L0, ROOT


def vocabulary(index, rng):
    pools = collections.defaultdict(list)
    seen = collections.Counter()
    for field in ("title", "content"):
        for path in sorted(index.glob(f"{field}-*.bin")):
            with path.open("rb") as f, mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as data:
                version, block_size, pos, _, entries = struct.unpack_from("<IIQQQ", data, 8)
                if version != 4 or block_size != 4096:
                    raise ValueError("unsupported native index")
                for _ in range(entries):
                    length, _, _, _, _, docs, blocks, _, _ = struct.unpack_from("<IIIIQQQQQ", data, pos)
                    pos += 56
                    if 3 <= length <= 24 and docs >= 10:
                        key = data[pos:pos + length]
                        if key.isalpha() and key.islower() and key.isascii():
                            bucket = "rare" if docs < 1000 else "medium" if docs < 20000 else "common"
                            pool_key = (field, bucket)
                            seen[pool_key] += 1
                            item = (key.decode(), docs)
                            pool = pools[pool_key]
                            if len(pool) < 500:
                                pool.append(item)
                            else:
                                slot = rng.randrange(seen[pool_key])
                                if slot < len(pool):
                                    pool[slot] = item
                    pos += length
    return pools, seen


def generate(args):
    rng = random.Random(args.seed)
    pools, seen = vocabulary(args.l0_index, rng)
    def term(field, bucket):
        word, _ = rng.choice(pools[field, bucket])
        return f"{field}:{word}"
    def c(bucket):
        return term("content", bucket)
    rows = []
    for i in range(args.per_family):
        bucket = rng.choice(["rare", "medium", "common"])
        expressions = {
            "single": c(bucket),
            "and_balanced": f"{c(bucket)} {c(bucket)} &",
            "and_skewed": f"{c('common')} {c('rare')} &",
            "or": f"{c('medium')} {c('common')} |",
            "and_three": f"{c('medium')} {c('medium')} & {c('medium')} &",
            "nested": f"{c('medium')} {c('common')} & {c('rare')} {c('common')} & |",
            "cross_field": f"{term('title', 'rare')} {c('medium')} &",
            "or_three": f"{c('medium')} {c('medium')} | {c('common')} |",
        }
        for family, expr in expressions.items():
            for limit, mode in [(0, "full"), (100, "limit100")]:
                rows.append((f"{family}-{mode}-{i:03}", limit, expr))
    rng.shuffle(rows)
    queries = args.output / "queries.tsv"
    queries.write_text("".join(f"{name}\t{limit}\t{expr}\n" for name, limit, expr in rows))
    (args.output / "vocabulary.json").write_text(json.dumps({
        f"{field}/{bucket}": {"eligible_terms": seen[field, bucket], "reservoir": pool}
        for (field, bucket), pool in pools.items()
    }, indent=2) + "\n")
    for worker in range(max(args.workers)):
        order_rng = random.Random(args.seed + 10000 + worker)
        order = []
        for _ in range(args.warmup + args.rounds):
            permutation = list(range(len(rows)))
            order_rng.shuffle(permutation)
            order.extend(permutation)
        (args.output / f"order-{worker}.txt").write_text(" ".join(map(str, order)) + "\n")
    return rows, queries


def quantile(values, q):
    return sorted(values)[max(0, math.ceil(len(values) * q) - 1)] / 1000


def snapshot_affinity(pid, path):
    affinities = {}
    for task in Path(f"/proc/{pid}/task").iterdir():
        try:
            status = (task / "status").read_text()
            affinities[task.name] = [line for line in status.splitlines()
                                     if line.startswith(("Name:", "Cpus_allowed_list:"))]
        except FileNotFoundError:
            pass
    path.write_text(json.dumps(affinities, indent=2))


def sample_memory(pid, peaks):
    try:
        status = Path(f"/proc/{pid}/status").read_text()
    except FileNotFoundError:
        return
    for line in status.splitlines():
        if line.startswith(("VmRSS:", "VmSwap:")):
            key = "peak_rss_kib" if line.startswith("VmRSS:") else "peak_swap_kib"
            peaks[key] = max(peaks[key], int(line.split()[1]))


def run_trial(args, queries, engine, workers, trial):
    """One barrier and one timing calculation for both worker arrangements."""
    prefix = args.output / f"{engine}-c{workers}-t{trial}"
    go = Path(f"{prefix}.go")
    outputs = [f"{prefix}-w{i}" for i in range(workers)]
    binary = L0 if engine == "l0" else args.bundle / "lucene"
    index = args.l0_index if engine == "l0" else args.lucene_index
    inputs = [str(index), str(queries), str(args.warmup), str(args.rounds)]
    env = os.environ.copy()
    for key in ("BENCH_PERF_CONTROL", "BENCH_PERF_ACK", "BENCH_JFR", "BENCH_RETAIN_QUERY_TERMS"):
        env.pop(key, None)
    processes = []
    extra = {}

    def wait_for(phase, pending=()):
        deadline = time.monotonic() + 600
        while True:
            codes = [p.poll() for p in processes]
            if any(code not in (None, 0) for code in codes) or (pending and 0 in codes):
                raise RuntimeError(f"{prefix}: worker exited during {phase}, see logs")
            if pending:
                if all(Path(p + ".ready").exists() for p in pending):
                    return
            elif None not in codes:
                return
            if time.monotonic() > deadline:
                raise TimeoutError(f"{prefix}: {phase} timeout")
            if args.threaded:
                sample_memory(processes[0].pid, extra)
            time.sleep(.1)

    def start(command, base, pending):
        log = files.enter_context(open(base + ".log", "w"))
        stdout = log if args.threaded else files.enter_context(open(base + ".jsonl", "w"))
        processes.append(subprocess.Popen(command, env=env, stdout=stdout, stderr=log))
        wait_for("warmup", pending)

    with ExitStack() as files:
        try:
            if args.threaded:
                cpus = ",".join(map(str, args.cpus[:workers]))
                command = ["taskset", "-c", cpus, str(binary), "threads", *inputs,
                           cpus, str(prefix), str(args.output), str(go)]
                env["BENCH_AFFINITY"] = str(args.bundle / "libbench-affinity.so")
                extra.update(command=command, peak_rss_kib=0, peak_swap_kib=0)
                start(command, str(prefix), outputs)
                snapshot_affinity(processes[0].pid, Path(f"{prefix}.affinity.json"))
            else:
                # Open process workers in sequence to bound startup memory and I/O.
                for i, base in enumerate(outputs):
                    command = ["taskset", "-c", str(args.cpus[i]), str(binary), "bench", *inputs]
                    env.update(BENCH_ORDER=str(args.output / f"order-{i}.txt"),
                               BENCH_READY=base + ".ready", BENCH_GO=str(go),
                               BENCH_METRICS=base + ".metrics.json")
                    start(command, base, [base])
            go.write_text("go")
            wait_for("measurement")
        finally:
            for p in processes:
                if p.poll() is None:
                    p.terminate()
            for p in processes:
                try:
                    p.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()

    results = [[json.loads(line) for line in Path(p + ".jsonl").read_text().splitlines()]
               for p in outputs]
    metrics = [json.loads(Path(p + ".metrics.json").read_text()) for p in outputs]
    start = min(m["start_unix_ms"] for m in metrics)
    end = max(m["start_unix_ms"] + m["elapsed_ns"] / 1e6 for m in metrics)
    seconds = (end - start) / 1000
    requests = sum(m["requests"] for m in metrics)
    return results, dict(engine=engine, workers=workers, trial=trial, requests=requests,
                         seconds=seconds, qps=requests / seconds, worker_metrics=metrics, **extra)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--l0-index", type=Path, required=True)
    parser.add_argument("--lucene-index", type=Path, required=True)
    parser.add_argument("--bundle", type=Path, default=BUNDLE)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--threaded", action="store_true", help="Share immutable index data in one process with pinned query threads")
    parser.add_argument("--seed", type=int, default=20261018)
    parser.add_argument("--per-family", type=int, default=20)
    parser.add_argument("--warmup", type=int, default=40)
    parser.add_argument("--rounds", type=int, default=200)
    parser.add_argument("--trials", type=int, default=3)
    parser.add_argument("--workers", type=int, nargs="+", default=[1, 2])
    parser.add_argument("--cpus", type=int, nargs="+", default=[0, 2])
    args = parser.parse_args()
    if min(args.per_family, args.warmup, args.rounds, args.trials, *args.workers) < 1:
        parser.error("all counts must be positive")
    if max(args.workers) > len(args.cpus) or len(set(args.cpus)) != len(args.cpus):
        parser.error("provide a distinct CPU for each worker")
    if not set(args.cpus) <= os.sched_getaffinity(0):
        parser.error("CPU unavailable")
    for key in ("l0_index", "lucene_index", "bundle", "output"):
        setattr(args, key, getattr(args, key).resolve())
    args.output.mkdir(parents=True, exist_ok=False)
    print("Selecting vocabulary and generating fixed random query schedules", flush=True)
    rows, queries = generate(args)
    metadata = {k: str(v) if isinstance(v, Path) else v for k, v in vars(args).items()}
    metadata.update(utc=datetime.datetime.now(datetime.timezone.utc).isoformat(),
                    queries_sha256=hashlib.sha256(queries.read_bytes()).hexdigest(),
                    query_count=len(rows),
                    git_head=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
                    git_status=subprocess.check_output(["git", "status", "--short"], cwd=ROOT, text=True),
                    meminfo_before=Path("/proc/meminfo").read_text())
    (args.output / "metadata.json").write_text(json.dumps(metadata, indent=2) + "\n")
    expected = None
    samples = collections.defaultdict(list)
    families = collections.defaultdict(list)
    trials = []
    for concurrency in args.workers:
        for trial in range(args.trials):
            for engine in (["l0", "lucene"] if trial % 2 == 0 else ["lucene", "l0"]):
                print(f"{engine}: {concurrency} workers, trial {trial + 1}", flush=True)
                results, measurement = run_trial(args, queries, engine, concurrency, trial)
                for result in results:
                    digest = {r["name"]: (r["count"], r["hash"]) for r in result}
                    if len(digest) != len(rows) or (expected is not None and digest != expected):
                        raise RuntimeError("RESULT MISMATCH: refusing timing report")
                    expected = digest
                    for r in result:
                        samples[engine, concurrency].extend(r["samples_ns"])
                        family = r["name"].rsplit("-", 1)[0]
                        families[engine, concurrency, family].extend(r["samples_ns"])
                trials.append(measurement)
                print(f"  {measurement['qps']:,.0f} queries/s; measured {measurement['seconds']:.2f}s", flush=True)
    summary = []
    for concurrency in args.workers:
        for engine in ("l0", "lucene"):
            values = samples[engine, concurrency]
            summary.append({"engine": engine, "workers": concurrency,
                            "qps_median": statistics.median(t["qps"] for t in trials if t["engine"] == engine and t["workers"] == concurrency),
                            "p50_us": quantile(values, .5), "p95_us": quantile(values, .95),
                            "p99_us": quantile(values, .99), "requests": len(values)})
    family_rows = [
        {"engine": e, "workers": c, "family": f, "mean_us": statistics.mean(v) / 1000,
         "p50_us": quantile(v, .5), "p95_us": quantile(v, .95), "p99_us": quantile(v, .99)}
        for (e, c, f), v in sorted(families.items())]
    report = {"metadata": metadata, "summary": summary, "trials": trials,
              "families": family_rows, "digests": expected}
    (args.output / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    lines = ["Seeded random-query closed-loop load; warmed indexes specified in metadata.",
             "One outstanding query per worker; pinned to the specified logical CPUs.",
             f"CPU list: {args.cpus}; threaded shared index: {args.threaded}.",
             "Preplanned/unscored L0 enumeration; excludes HTTP, snippets, planning and index startup.",
             "All per-query result counts and ordered hashes match across engines/workers/trials.",
             "Equal-weight synthetic workload, not a real search-query distribution.",
             "", "engine workers    median QPS       p50 us       p95 us       p99 us"]
    for row in summary:
        lines.append(f"{row['engine']:6} {row['workers']:7} {row['qps_median']:13,.0f} {row['p50_us']:12.2f} {row['p95_us']:12.2f} {row['p99_us']:12.2f}")
    if args.threaded:
        lines += ["", "Peak sampled process memory, including preparation:"]
        for concurrency in args.workers:
            for engine in ("l0", "lucene"):
                selected = [t for t in trials if t["engine"] == engine and t["workers"] == concurrency]
                lines.append(f"{engine} c={concurrency}: RSS {max(t['peak_rss_kib'] for t in selected)/1024:.1f} MiB; swap {max(t['peak_swap_kib'] for t in selected)/1024:.1f} MiB")
    lines += ["", "QPS is median of trial throughputs; percentiles pool requests from all trials.",
              "Throughput uses overlapping worker measurement windows, not process startup/teardown.",
              "Closed-loop latency excludes an external arrival queue and is not an overload/SLA test.",
              f"Zero-hit queries: {sum(count == 0 for count, _ in expected.values())}/{len(expected)}.",
              "Raw worker timings, schedules, vocabulary frequencies and digests are retained.",
              "", "Family means in microseconds (full vs limit100 kept separate):"]
    for concurrency in args.workers:
        for family in sorted({r["family"] for r in family_rows}):
            selected = {r["engine"]: r["mean_us"] for r in family_rows if r["workers"] == concurrency and r["family"] == family}
            lines.append(f"c={concurrency} {family:24} L0 {selected['l0']:10.2f} Lucene {selected['lucene']:10.2f}")
    (args.output / "report.txt").write_text("\n".join(lines) + "\n")
    print("\n".join(lines))


if __name__ == "__main__":
    main()
