"""Additional exactness checks against the retained f5d8f2d validation runs.

No test paths, judgments, fitting, timing selection or publication.
"""
import argparse
from collections import Counter
import hashlib
import json
from pathlib import Path
from types import SimpleNamespace

from bench import (check, client, counters, checksum, digest, fixed, model_files,
                   validation_row, validate_work)
from collection import output_directory
from retrieve import load_panel, results


def normalized(hits):
    return [(h["id"], h["wiki"], h["source_page_id"], h["score"].hex()) for h in hits]


def source(root, variant, tasks, freeze):
    folder = root/"final-retrieval"
    plan = json.loads((folder/"validation"/variant/"plan.json").read_bytes())
    check(plan["binary"] == freeze["retrieval_binary"]
          and plan["manifest"] == freeze["manifest"]
          and plan["tasks"] == freeze["splits"]["validation"]["sha256"], "wrong source run")
    if variant in ("learned", "adaptive"):
        check(plan["model"] == freeze["model"], "wrong published predictors")
    yield from results(folder, "validation", variant, tasks)


def check_runs(cli, args, mode, tasks, freeze, events):
    pairs = source(args.root, mode, tasks, freeze)
    pools = source(args.root, "pool", tasks, freeze) if mode == "learned" else None
    checksum_rows = hashlib.sha256()
    totals = Counter()
    for task, old in pairs:
        request = dict(query=task["query"], limit=50)
        if mode in ("half", "adaptive"):
            request["quorum"] = mode
        else:
            request["ranking"] = mode
        record = cli.request(request)[0]
        new, audit = record["result"], record["audit"]
        validate_work(audit, new["stats"])
        ordered = normalized(new["hits"])
        code = f"{mode} {task['uid']}"
        check(ordered == normalized(old["hits"]), f"IDs/order/score bits changed at {code}")
        check(new["terms"] == old["terms"] and counters(new) == counters(old),
              f"analyzer or non-timing counter changed at {code}")
        prefix = [(i, v.hex()) for i, v in audit["lexical"]]
        if pools is not None:
            row, pool = next(pools)
            check(task["uid"] == row["uid"], f"unaligned pool at {code}")
            control = pool["candidates"]
            expected = counters(pool)
            histogram = expected.pop("match_counts")
            check(expected == counters(new) and sum(histogram) == new["stats"]["scored"],
                  f"inconsistent source coverage at {code}")
        else:
            control = old["hits"]
        check(prefix == [(h["id"], h["score"].hex()) for h in control],
              f"ordered lexical pool changed at {code}")
        if mode == "learned":
            # Archive only the hashes and work, in the same order as bench.
            # Timed pairs will also compare every hit field against the live
            # published CLI. The older archive retained IDs and scores only.
            lang, qid, group, _ = validation_row(task)
            event = dict(panel="validation", lang=lang, qid=qid, group=group,
                         pre_hash=digest(prefix), result_hash=fixed(new), size=len(prefix),
                         df=audit["df"], payload_bytes=audit["payload_bytes"],
                         blocks=audit["blocks"], **counters(new))
            print(json.dumps(event), file=events)
        checksum_rows.update(json.dumps([code, prefix, ordered, counters(new)],
                                        sort_keys=True, separators=(",", ":")).encode())
        blocks = audit["blocks"]
        totals.update(queries=1, hits=len(ordered), indexed_queries=int(blocks["available"] > 0),
                      skipping_queries=int(blocks["available"] > blocks["read"]),
                      eligible=new["stats"]["scored"], pruned=new["stats"]["pruned"],
                      postings=new["stats"]["postings"],
                      postings_skipped=blocks["postings"]-blocks["decoded"],
                      blocks_read=blocks["read"], blocks_skipped=blocks["available"]-blocks["read"],
                      payload_bytes=audit["payload_bytes"],
                      payload_skipped=blocks["bytes"]-blocks["bytes_read"])
    check(totals["queries"] == len(tasks) and totals["blocks_skipped"] > 0, "incomplete replay")
    return dict(totals, sha256=checksum_rows.hexdigest())


def run(args):
    panels = args.root/"panels"
    freeze = json.loads(Path("experiments/article-v2/freeze.json").read_bytes())
    cfg = SimpleNamespace(snapshot=args.root/"articles-v2", model=args.root/"model",
                          directory=args.directory, bm25=None)
    tasks = load_panel(panels, "validation")
    check(checksum(panels/"validation.jsonl") == freeze["splits"]["validation"]["sha256"],
          "different validation data")
    check(model_files(cfg.model) == freeze["model"] and
          checksum(cfg.snapshot/"manifest.json") == freeze["manifest"], "model or data drift")
    output_directory(args.out)
    data = dict(reference=freeze["retrieval_binary"], candidate=checksum(args.candidate),
                manifest=freeze["manifest"], model=freeze["model"],
                validation=freeze["splits"]["validation"]["sha256"],
                directory=checksum(cfg.directory), groups=len({r["group"] for r in tasks}),
                languages=Counter(r["lang"] for r in tasks), modes={})
    with (client(args.candidate, cfg, args.out/"engine.log", audit=True, blocks=True) as cli,
          (args.out/"events.jsonl").open("x") as events):
        for mode in ("learned", "adaptive", "half", "bm25", "fields"):
            run_data = check_runs(cli, args, mode, tasks, freeze, events)
            data["modes"][mode] = run_data
            print(mode, json.dumps(run_data), flush=True)
    rows = [(dict(panel="validation", lang=lang, qid=qid, group=group),
             dict(req, ranking="learned", limit=50))
            for lang, qid, group, req in map(validation_row, tasks)]
    plan = {key: data[key] for key in ("reference", "candidate", "manifest", "directory")}
    plan.update(mode="proof", panels=["validation"], requests=digest(rows), repeats=0,
                tuning=None, reference_source="retained ordered pools and learned hits")
    with (args.out/"plan.json").open("x") as out:
        print(json.dumps(plan, sort_keys=True, indent=2), file=out)
    with (args.out/"verified.json").open("x") as out:
        print(json.dumps(data, sort_keys=True, indent=2), file=out)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("root", "candidate", "directory", "out"):
        parser.add_argument(name, type=Path)
    run(parser.parse_args())
