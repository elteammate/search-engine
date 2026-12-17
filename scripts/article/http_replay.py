"""Measure the article UI's real loopback POST with the CLI replay as an oracle."""
import argparse
import json
from pathlib import Path
import sys
import time

from collection import check, encode, new_output
from replay import digest, panel
from timing import paired_times, read

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from smoke_web_ui import serve


def measure(args):
    # The browser fetches one block of 50, then pages through it locally.
    topics = panel(args.data, args.per_lang)
    _, expected, _ = read([args.cli])
    check(set(expected) == {(r["lang"], r["qid"]) for r in topics}, "different CLI topics")
    opts = ["--model", args.model] if args.model else []
    start = time.perf_counter()
    with new_output(args.output) as out, serve(args.web, "--articles", args.snapshot, *opts) as api:
        opened = time.perf_counter() - start
        info = api("/api/articles")
        check(info["model_budget"] == (50 if args.model else None), "unexpected article model")
        for repetition in range(args.rounds):
            for item in topics:
                req = dict(query=item["query"], ranking=args.ranking, quorum="fixed", limit=50,
                           filters=dict(include_missing_dates=False, field="either"))
                t = time.perf_counter_ns()
                response = api("/api/articles", req)
                client_ms = (time.perf_counter_ns() - t) / 1.e6
                key = (item["lang"], item["qid"])
                ids = digest(*[(h["id"], h["score"]) for h in response["hits"]])
                check(ids == expected[key], "HTTP IDs/scores differ from CLI")
                row = dict(lang=key[0], qid=key[1], repeat=repetition, hash=ids,
                           total_ms=response["stats"]["total_ms"], client_ms=client_ms)
                print(encode(row), file=out, flush=True)
    engines, _, warm = read([args.output])
    clients, _, _ = read([args.output], "client_ms")
    return dict(open_seconds=opened, documents=info["index"]["documents"], model=bool(args.model),
                ranking=args.ranking, queries=len(expected), warm_repeats=warm, limit=50,
                cli_hashes_verified=len(expected)*args.rounds,
                engine_to_loopback_ms=paired_times(engines, clients))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("web", "snapshot", "data", "cli", "output"):
        parser.add_argument(arg, type=Path)
    parser.add_argument("--model", type=Path)
    parser.add_argument("--ranking", default="learned", choices=("early", "learned"))
    parser.add_argument("--per-lang", type=int, default=48)
    parser.add_argument("--rounds", type=int, default=3)
    args = parser.parse_args()
    if args.rounds < 2 or not 1 <= args.per_lang <= 100:
        parser.error("expected a warm pass and 1–100 questions per language")
    if args.ranking == "learned" and not args.model:
        parser.error("reranking requires --model")
    print(json.dumps(measure(args), indent=2))
