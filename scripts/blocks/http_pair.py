"""Loopback-only, paired browser POSTs verified against the complete CLI result hashes."""
import argparse
from pathlib import Path
import json
import sys
import time

from bench import check, digest, fixed, traffic, checksum, model_files, PANELS
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from smoke_web_ui import serve
from output_paths import output_directory


def run(args):
    plan = json.loads((args.proof/"plan.json").read_bytes())
    check(plan["mode"] == "proof" and not plan["tuning"], "wrong CLI proof")
    expected = {}
    for row in map(json.loads, (args.proof/"events.jsonl").read_bytes().splitlines()):
        key = (row["panel"], row["lang"], row["qid"], row["group"])
        check(key not in expected, "duplicate CLI evidence")
        expected[key] = row["result_hash"]
    check(plan["directory"] == checksum(args.directory) and
          plan["manifest"] == checksum(args.snapshot/"manifest.json"), "different directory or snapshot")
    freeze = json.loads(Path("experiments/article-v2/freeze.json").read_bytes())
    check(plan["reference"] == freeze["retrieval_binary"] and
          model_files(args.model) == freeze["model"], "wrong published reference or model")
    rows = []
    for name in args.panels:
        for lang, qid, group, req in traffic(name, args.v1, args.training):
            if "filters" not in req:
                req["filters"] = dict(include_missing_dates=False, field="either")
            rows.append((dict(panel=name, lang=lang, qid=qid, group=group),
                         dict(req, limit=50, ranking="learned")))
    check(1 <= args.repeats <= 8 and rows, "invalid run")
    output_directory(args.out)
    common = ("--articles", args.snapshot, "--model", args.model)
    t = time.monotonic()
    with serve(args.old, *common) as old:
        base_loaded = time.monotonic()-t
        original = old("/api/articles")
        t = time.monotonic()
        with serve(args.new, *common, "--blocks", args.directory) as new:
            fast_loaded = time.monotonic()-t
            live = new("/api/articles")
            directory = live.pop("blocks")
            check(directory["terms"] > 0 and live == original, "unexpected API metadata")
            check("id=\"applied\"" in new("/") and "edited_from" in new("/articles.js"), "missing UI")
            for req, status in [({"query":""},400), ({"query":"echo echo","minimum_match":2},400),
                                ({"query":"Paris","block_override":1},422),
                                ({"query":"Paris","filters":{"edited_from":"2024-02-30"}},400)]:
                for api in (old, new):
                    check("error" in api("/api/articles", req, status=status), "expected bad request")
            plan.update(reference=checksum(args.old), candidate=checksum(args.new),
                        cli_proof=args.proof.name, cli_requests=plan["requests"],
                        requests=digest(rows), mode="loopback", panels=args.panels,
                        repeats=args.repeats, open_seconds=[base_loaded, fast_loaded])
            (args.out/"plan.json").write_text(json.dumps(plan, indent=2, sort_keys=True)+"\n")
            with (args.out/"events.jsonl").open("x") as out:
                for repeat in range(1+args.repeats):
                    start = time.monotonic()
                    for i, (key, req) in enumerate(rows):
                        code = expected[(key["panel"], key["lang"], key["qid"], key["group"])]
                        pair = [("before", old), ("after", new)]
                        if (repeat+i) % 2:
                            pair.reverse()
                        event = dict(key, repeat=repeat, first=pair[0][0], result_hash=code)
                        for name, api in pair:
                            t = time.perf_counter_ns()
                            res = api("/api/articles", req)
                            elapsed = (time.perf_counter_ns()-t) / 1e6
                            check(fixed(res) == code, f"HTTP differs from CLI: {key} {name}")
                            event[name] = dict(total_ms=elapsed, engine_ms=res["stats"]["total_ms"])
                        print(json.dumps(event), file=out)
                    out.flush()
                    print("pass", repeat, len(rows), round(time.monotonic()-start, 3), flush=True)
            sample = new("/api/articles", dict(query="Paris", limit=1, ranking="learned"))
            target = sample["hits"][0]["id"]
            check(new(f"/api/articles/{target}/source") == old(f"/api/articles/{target}/source"),
                  "stored text changed")
            print("matched POSTs", 2*len(rows)*(args.repeats+1), "open", base_loaded, fast_loaded)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("old", "new", "snapshot", "model", "directory", "v1", "training", "proof", "out"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--repeats", default=2, type=int)
    parser.add_argument("--panels", choices=PANELS, nargs="+", default=["questions"])
    run(parser.parse_args())
