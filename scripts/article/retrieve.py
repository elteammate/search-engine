"""Resumable, single-stream top-50 article retrieval for one frozen split."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import shutil
import subprocess
import time

from collection import check, digest, encode, read_rows, write_rows

K = 50
BLOCK = 100
MODES = ("pool", "bm25", "fields", "early", "half", "adaptive", "learned")


def checksum(path):
    with path.open("rb") as f:
        return sha256(f.read()).hexdigest()


def model_files(model):
    return {name: checksum(model / name) for name in ("ranker.json", "quorum.json", "config.json")}


def verify_sources(frozen, panels):
    for name, expected in frozen["evidence"].items():
        check(checksum(panels / name) == expected, f"source evidence changed {name}")
    for name, expected in frozen["files"].items():
        check(checksum(Path(name)) == expected, f"code/input change since freeze {name}")


def freeze_guard(args, split_hash):
    if args.split == "test":
        frozen = json.loads(args.freeze.read_text())
        verify_sources(frozen, args.panels)
        check(frozen["splits"]["test"]["sha256"] == split_hash, "test split changed")
        check(frozen["retrieval_binary"] == checksum(args.binary), "unfrozen test binary")
        check(frozen["manifest"] == checksum(args.snapshot / "manifest.json"), "snapshot changed")
        if args.model:
            check(model_files(args.model) == frozen["model"], "model differs from freeze")


def load_panel(panels, split):
    split_info = json.loads((panels / "splits.json").read_text())[split]
    path = panels / f"{split}.jsonl"
    check(checksum(path) == split_info["sha256"], "split checksum mismatch")
    rows = list(read_rows(path))
    check(len(rows) == split_info["rows"], "incomplete split")
    return rows


def blocks(output, split, mode):
    return output / split / mode


def results(output, split, mode, rows):
    directory = blocks(output, split, mode)
    plan = json.loads((directory / "plan.json").read_text())
    check(plan["size"] == len(rows) and plan["mode"] == mode and plan["limit"] == K,
          "unexpected retrieval plan")
    for j in range(0, len(rows), BLOCK):
        path = directory / f"{j:06}.jsonl"
        for task, result in zip(rows[j:j+BLOCK], read_rows(path), strict=True):
            check(result["uid"] == task["uid"], "pool and task disagree")
            yield task, result


def lookup(cli, task, mode):
    request = dict(query=task["query"], limit=K)
    if mode == "pool":
        payload = dict(request=request, probe_ids=task["gold"])
    else:
        if mode in ("adaptive", "half"):
            request["quorum"] = mode
        else:
            request["ranking"] = mode
        payload = request
    print(encode(payload), file=cli.stdin, flush=True)
    raw = cli.stdout.readline()
    check(raw, f"CLI closed on {task['uid']}")
    result = json.loads(raw)
    if "engine_words" in task:
        check(result["terms"] == list(dict.fromkeys(task["engine_words"])), "analyzer drift")
    key = "candidates" if mode == "pool" else "hits"
    candidates = result[key]
    check(len(candidates) <= K and len({(c["wiki"], c["source_page_id"]) for c in candidates})
          == len(candidates), "article cap or unique key violation")
    if mode == "pool":
        check(len(result["probe_counts"]) == len(task["gold"]), "incomplete coverage audit")
        check(sum(result["stats"]["match_counts"]) == result["stats"]["scored"], "histogram mismatch")
    else:
        # Store the article IDs and language, not complete page titles and URLs.
        result["hits"] = [{k: h[k] for k in ("wiki", "source_page_id", "id", "score")}
                          for h in candidates]
    return dict(uid=task["uid"], **result)


def describe(args):
    check(args.mode not in ("learned", "adaptive") or args.model, "missing model")
    split_hash = checksum(args.panels / f"{args.split}.jsonl")
    freeze_guard(args, split_hash)
    manifest = json.loads((args.snapshot / "manifest.json").read_text())
    check(manifest["plan"]["sample_per_decile"] == 0, "evaluation requires the whole snapshot")
    return dict(binary=checksum(args.binary), manifest=checksum(args.snapshot / "manifest.json"),
                tasks=split_hash, mode=args.mode, model=model_files(args.model) if args.model else None,
                limit=K, block=BLOCK, schema=json.loads(subprocess.check_output([args.binary, "schema"])))


def run(args):
    plan = describe(args)
    rows = load_panel(args.panels, args.split)
    plan["size"] = len(rows)
    dest = blocks(args.output, args.split, args.mode)
    dest.mkdir(parents=True, exist_ok=True)
    saved = dest / "plan.json"
    if saved.exists():
        check(json.loads(saved.read_text()) == plan, "resume plan changed")
    else:
        check(not list(dest.glob("*.jsonl")), "unexpected existing results")
        saved.write_text(encode(plan) + "\n")
    command = [args.binary, "pool" if args.mode == "pool" else "search", args.snapshot]
    if args.model:
        command.extend(["--model", args.model])
    start = time.monotonic()
    new = count = 0
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          text=True, encoding="utf8") as cli:
        for i in range(0, len(rows), BLOCK):
            target = dest / f"{i:06}.jsonl"
            batch = rows[i:i+BLOCK]
            if target.exists():
                check([r["uid"] for r in read_rows(target)] == [r["uid"] for r in batch],
                      "invalid retrieval checkpoint")
                continue
            if args.stop_after is not None and new >= args.stop_after:
                break
            check(shutil.disk_usage(dest).free > 8 << 30, "less than 8 GiB free for experiment")
            write_rows(target, (lookup(cli, task, args.mode) for task in batch))
            count += len(batch)
            new += 1
            seconds = time.monotonic() - start
            print(encode(dict(phase=f"{args.split}-{args.mode}", done=i+len(batch),
                              total=len(rows), seconds=round(seconds, 2), qps=round(count/seconds, 3))),
                  flush=True)
        cli.stdin.close()
        check(cli.wait() == 0, "CLI retrieval failed")
    if args.stop_after is None:
        check(sum(1 for _ in results(args.output, args.split, args.mode, rows)) == len(rows),
              "incomplete results")
        print(encode(dict(complete=True, plan_hash=digest(plan), count=len(rows))), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for arg in ("binary", "snapshot", "panels", "output"):
        parser.add_argument(arg, type=Path)
    parser.add_argument("split", choices=("train", "validation", "test"))
    parser.add_argument("mode", choices=MODES)
    parser.add_argument("--model", type=Path)
    parser.add_argument("--stop-after", type=int)
    parser.add_argument("--freeze", type=Path, default=Path("experiments/article-v2/freeze.json"))
    run(parser.parse_args())


if __name__ == "__main__":
    main()
