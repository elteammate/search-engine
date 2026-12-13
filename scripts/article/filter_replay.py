"""Replay structured filters on familiar subjects outside the quality experiment."""
import argparse
from collections import Counter
import json
from pathlib import Path
import subprocess

from collection import check, encode
from entities import PAIRS
from replay import digest, percentile


def requests(kind):
    for i, pair in enumerate(PAIRS):
        for lang, title in zip(("en", "fr"), pair):
            if kind == "date":
                filters = dict(wiki=lang+"wiki", edited_from="2024-01-01", edited_to="2026-07-01")
            else:
                # The shared title is a single request on the combined collection.
                if lang == "fr" and pair[0] == pair[1]:
                    continue
                filters = dict(phrase=title, field=kind)
            yield (lang, str(i), dict(query=title, limit=10, filters=filters))


def run(args):
    seen, report = {}, []
    opts = ["--model", args.model] if args.model else []
    # With L2, request the entire pool. If we requested ten results from
    # a 50-candidate model, the other forty successful checks could look
    # like failed predicates and inflate the backfill count.
    cap = json.loads((args.model/"config.json").read_text())["candidate_budget"] if args.model else 10
    with args.out.open("x") as f, subprocess.Popen(
        [args.binary, "search", args.snapshot, *opts], text=True,
        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
    ) as cli:
        for r in range(args.rounds):
            stats, counts = [], Counter()
            for lang, key, request in requests(args.kind):
                request["limit"] = cap
                request["ranking"] = "learned" if args.model else "early"
                print(encode(request), file=cli.stdin, flush=True)
                result = json.loads(cli.stdout.readline())
                hits = result["hits"]
                fingerprint = digest(hits)
                check(seen.setdefault((lang, key), fingerprint) == fingerprint, "unstable hits")
                check(len(hits) <= request["limit"] and len(hits) ==
                      len({(h["wiki"],h["source_page_id"]) for h in hits}), "duplicate article or cap")
                for hit in hits:
                    if args.kind == "date":
                        pred = request["filters"]
                        check(hit["wiki"] == pred["wiki"] and
                              pred["edited_from"] <= hit["edited_on"] <= pred["edited_to"], "bad date or wiki")
                row = dict(result["stats"], lang=lang, qid=key, repeat=r, hash=fingerprint)
                counts["hits"] += len(hits)
                counts["forward_checked"] += row["forward_checked"]
                counts["forward_reads"] += row.get("forward_reads", row["forward_checked"])
                if args.kind != "date":
                    check(row["forward_checked"] >= len(hits), "unchecked result")
                    counts["rejected"] += row["forward_checked"] - len(hits)
                    counts["backfilled"] += int(row["forward_checked"] > cap and len(hits) == cap)
                print(encode(row), file=f, flush=True)
                stats.append(row)
            measures = {k: [percentile([s[k] for s in stats], p) for p in (.5, .95)]
                        for k in ("total_ms", "lookup_ms", "scoring_ms", "forward_ms")}
            report.append(dict(n=len(stats), **counts, **measures))
        cli.stdin.close()
        check(cli.wait() == 0, "CLI failed")
    print(json.dumps(dict(kind=args.kind, cap=cap, rounds=report, hashes=digest(*seen.values())), indent=2))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("snapshot", type=Path)
    parser.add_argument("kind", choices=("title", "body", "date"))
    parser.add_argument("out", type=Path)
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--model", type=Path)
    run(parser.parse_args())
