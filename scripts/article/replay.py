"""Replay v1 training questions or v2 training aliases on one persistent article CLI."""
import argparse
from hashlib import sha256
import json
import math
from pathlib import Path
import subprocess
import time


def digest(*parts):
    return sha256(json.dumps(parts, separators=(",", ":"), ensure_ascii=False).encode()).hexdigest()


def percentile(values, p):
    return sorted(values)[max(0, math.ceil(len(values) * p) - 1)]


def panel(data, per_lang, aliases=False):
    result = []
    links = []
    if aliases:
        with (data / "train.jsonl").open() as f:
            links = [r for r in map(json.loads, f) if r["kind"] == "alias"]
    seen = set()
    for lang in ("en", "fr"):
        if aliases:
            rows = [r for r in links if r["lang"] == lang]
        else:
            rows = [json.loads(line) for line in (data / lang / "train.jsonl").read_text().splitlines()]
        rows.sort(key=lambda r: digest("article-timing", lang, r["qid"]))
        sample = []
        for row in rows:
            if aliases and row["group"] in seen:
                continue
            if aliases:
                seen.add(row["group"])
            sample.append(row)
            if len(sample) == per_lang:
                break
        if len(sample) != per_lang:
            raise ValueError("insufficient timing questions")
        result.extend(sample)
    return sorted(result, key=lambda r: digest("interleave", r["lang"], r["qid"]))


def summarize(rows):
    keys = ["total_ms", "lookup_ms", "scoring_ms", "forward_ms", "postings", "scored"]
    keys.extend(k for k in ("features_ms", "rerank_ms") if k in rows[0])
    out = {k: {f"p{p}": round(percentile([r[k] for r in rows], p / 100), 5)
               for p in (50, 95)} for k in keys}
    out["n"] = len(rows)
    out["sum_ms"] = round(sum(r["total_ms"] for r in rows), 3)
    out["scoring_share"] = round(sum(r["scoring_ms"] for r in rows) / sum(r["total_ms"] for r in rows), 4)
    out["result_hash"] = digest(*[r["hash"] for r in rows])
    return out


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary")
    parser.add_argument("snapshot")
    parser.add_argument("data", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--per-lang", type=int, default=48)
    parser.add_argument("--rounds", type=int, default=2)
    parser.add_argument("--limit", type=int, default=50)
    parser.add_argument("--ranking", default="early")
    parser.add_argument("--quorum", choices=("fixed", "half", "adaptive"), default="fixed")
    parser.add_argument("--aliases", action="store_true", help="use the grouped v2 training panel")
    parser.add_argument("--extra", nargs=argparse.REMAINDER, default=[])
    args = parser.parse_args()
    if args.per_lang < 1 or args.rounds < 1:
        parser.error("expected a positive number of questions and repetitions")
    topics = panel(args.data, args.per_lang, args.aliases)
    report = {"panel": digest(*[(r["lang"], r["qid"]) for r in topics]),
              "per_lang": args.per_lang, "ranking": args.ranking, "limit": args.limit, "rounds": []}
    if args.aliases:
        report["task"] = "training_aliases"
    if args.quorum != "fixed":
        report["quorum"] = args.quorum
        if args.ranking == "pool":
            parser.error("the audit pool requires OR admission")
    start = time.monotonic()
    pool = args.ranking == "pool"
    with args.output.open("w") as out, subprocess.Popen(
        [args.binary, "pool" if pool else "search", args.snapshot, *args.extra], stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, text=True, encoding="utf8",
    ) as cli:
        for repeat in range(args.rounds):
            rows = []
            for r in topics:
                payload = dict(query=r["query"], ranking=args.ranking, limit=args.limit)
                if args.quorum != "fixed":
                    payload["quorum"] = args.quorum
                if pool:
                    payload = {"request": dict(query=r["query"], limit=args.limit)}
                print(json.dumps(payload), file=cli.stdin, flush=True)
                res = json.loads(cli.stdout.readline())
                fingerprint = (digest(res["candidates"], res["query_features"]) if pool
                               else digest(*[(h["id"], h["score"]) for h in res["hits"]]))
                stats = dict(res["stats"], lang=r["lang"], qid=r["qid"], repeat=repeat,
                             hash=fingerprint)
                rows.append(stats)
                print(json.dumps(stats), file=out, flush=True)
            report["rounds"].append(summarize(rows))
        cli.stdin.close()
        if cli.wait():
            raise RuntimeError("article search failed")
    report["wall_s_incl_open"] = round(time.monotonic() - start, 4)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
