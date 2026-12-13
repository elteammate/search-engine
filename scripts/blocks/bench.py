"""Paired f5d8f2d vs optional shallow directory. No test queries or relevance comparisons."""
import argparse
from contextlib import contextmanager
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "article"))
from collection import check
from filter_replay import requests
from replay import digest, panel
from retrieve import checksum, load_panel, model_files

TOPICS = ("questions", "adaptive", "filtered", "half")
FILTERS = ("date", "title", "body")
PANELS = (*TOPICS, "aliases", *FILTERS)
# Separate stress control from the full directory in descending DF order.
# First four words, then every eighth, without assigning a query language.
SINGLES = """a ref date the and reflist description with access 12 8 last
news caption status 24 control september 28 were 29 2012 2018 not no au age
2009 university titre 05 nom c us left lien""".split()


def validation_row(task):
    return (task["lang"], task["kind"]+"-"+task["uid"], task["group"], dict(query=task["query"]))


def traffic(name, v1, panels):
    """Use fixed panels. Do not use relevance labels for selection."""
    if name == "validation":
        freeze = json.loads(Path("experiments/article-v2/freeze.json").read_bytes())
        check(checksum(panels/"validation.jsonl") == freeze["splits"]["validation"]["sha256"],
              "wrong validation panel")
        yield from map(validation_row, load_panel(panels, "validation"))
        return
    if name == "single":
        for rank, word in zip([1, 2, 3, 4, *range(8, 257, 8)], SINGLES, strict=True):
            yield "both", str(rank), f"df-{rank}", dict(query=word)
        return
    if name in FILTERS:
        for lang, entity, req in requests(name):
            yield lang, entity, f"entity-{entity}", req
        return
    alias = name == "aliases"
    rows = panel(panels if alias else v1, 48, alias)
    check(len({r["group"] for r in rows}) == len(rows), "timing panel group collision")
    if name == "filtered":
        # Same edit interval as the entity controls, on queries that might
        # benefit from block skipping. Balanced first 12 requests per language.
        ids = {r["group"] for lang in ("en", "fr")
               for r in [t for t in rows if t["lang"] == lang][:12]}
        rows = [r for r in rows if r["group"] in ids]
    for r in rows:
        req = dict(query=r["query"])
        if name in ("adaptive", "half"):
            req["quorum"] = name
        if name == "filtered":
            req["filters"] = dict(wiki=r["lang"]+"wiki", edited_from="2024-01-01",
                                  edited_to="2026-07-01")
        yield r["lang"], str(r["qid"]), r["group"], req


def read_io(pid):
    # rchar includes stdin. Deduct the exact request length. read_bytes
    # reports storage I/O charged to the process, including kernel read-ahead.
    try:
        with open(f"/proc/{pid}/io") as f:
            return {k: int(v) for k, v in (s.split(": ") for s in f)}
    except OSError:
        return {}


class Client:
    def __init__(self, proc):
        self.proc = proc

    def request(self, req, measured=False):
        proc = self.proc
        line = (json.dumps(req, ensure_ascii=False)+"\n").encode()
        before = read_io(proc.pid) if measured else {}
        proc.stdin.write(line)
        proc.stdin.flush()
        result = proc.stdout.readline()
        after = read_io(proc.pid) if measured else {}
        check(result, f"CLI stopped on {req}")
        record = json.loads(result)
        io = {}
        if before and after:
            io = dict(file_bytes=after["rchar"]-before["rchar"]-len(line),
                      file_calls=after["syscr"]-before["syscr"]-1,
                      storage_bytes=after["read_bytes"]-before["read_bytes"])
            check(min(io.values()) >= 0, "unexpected /proc counters")
        return record, io


@contextmanager
def client(binary, args, path, audit=False, blocks=False):
    cmd = [binary, "audit-search" if audit else "search", args.snapshot, "--model", args.model]
    if blocks:
        cmd.extend(["--blocks", args.directory])
    if args.bm25:
        cmd.extend(["--bm25", *map(str, args.bm25)])
    with path.open("xb") as log, subprocess.Popen(cmd, stdin=subprocess.PIPE,
                                                   stdout=subprocess.PIPE, stderr=log) as proc:
        try:
            c = Client(proc)
            # Wait for each individual process to be ready. Prime neither a
            # timed query nor a popular posting. Queries thereafter are serial.
            c.request(dict(query="absentwordforblockingexperiment"))
            if blocks:
                check(b"block directory: {" in path.read_bytes(), "block fallback during benchmark")
            yield c
        finally:
            proc.stdin.close()
            check(proc.wait(timeout=60) == 0, f"CLI failed, see {path}")


def counters(res):
    return {k: v for k, v in res["stats"].items() if not k.endswith("_ms")}


def fixed(res):
    # Preserve all bits including signed zero. Also compare the API metadata
    # and the original counts, skipping only wall clock readings.
    canonical = json.dumps([res["terms"], res["hits"], counters(res)],
                           sort_keys=True, allow_nan=False, separators=(",", ":"))
    return hashlib.sha256(canonical.encode()).hexdigest()


def lexical(res):
    return [(h["id"], h["score"].hex()) for h in res["hits"]]


def validate_work(audit, stats):
    """Each nonempty range contributes 1 to 64 complete postings or none of them."""
    w = audit["blocks"]
    check(sum(audit["df"]) == stats["postings"], "posting count differs")
    check(0 <= w["read_runs"] <= w["read"] <= w["available"]
          and bool(w["read_runs"]) == bool(w["read"])
          and w["postings"] <= stats["postings"] and w["bytes"] <= audit["payload_bytes"]
          and 0 <= w["rows_bypassed"] <= stats["scored"] <= stats["postings"],
          "inconsistent block totals")
    for blocks, postings, size in (
        (w["read"], w["decoded"], w["bytes_read"]),
        (w["available"]-w["read"], w["postings"]-w["decoded"], w["bytes"]-w["bytes_read"]),
    ):
        check(blocks <= postings <= 64*blocks and 2*postings <= size <= 45*postings,
              "inconsistent decoded or skipped spans")


def verify(a, b, req, retuned):
    # f5d8f2d normalizes learned -> early, uses the model budget, then
    # reranks this exact pre-limit list. Capture it directly in the new CLI.
    candidate = b.request(req)[0]
    final = candidate["result"]
    audit = candidate["audit"]
    if retuned:
        reference = a.request(req)[0]
        ctrl = reference["result"]
        pre = [(doc, score.hex()) for doc, score in reference["audit"]["lexical"]]
        check(audit["df"] == reference["audit"]["df"] and
              audit["payload_bytes"] == reference["audit"]["payload_bytes"], "metadata drift")
    else:
        source = a.request(dict(req, ranking="early"))[0]
        ctrl = a.request(req)[0]
        check(counters(source) == counters(ctrl), "published lexical vs L2 counters differ")
        pre = lexical(source)
    actual = [(doc, score.hex()) for doc, score in audit.pop("lexical")]
    check(actual == pre, f"ordered L1 entries changed for {req}")
    check(fixed(final) == fixed(ctrl), f"final result or exact counters changed for {req}")
    check(len(actual) == len(final["hits"]) <= req["limit"], "cap or backfill differs")
    validate_work(audit, final["stats"])
    return dict(pre_hash=digest(actual), result_hash=fixed(ctrl), size=len(actual),
                **audit, **counters(final))


def run(args):
    proof = args.repeats == 0
    check(0 <= args.repeats <= 30 and (proof or not args.bm25), "bad replay mode")
    freeze = json.loads(Path("experiments/article-v2/freeze.json").read_bytes())
    check(checksum(args.reference) == freeze["retrieval_binary"], "wrong reference binary")
    check(model_files(args.model) == freeze["model"], "different model")
    check(json.loads((args.model/"config.json").read_bytes())["candidate_budget"] == 50, "wrong cap")
    check(not (args.compare and proof), "variant comparisons are for timing only")
    check(not (args.ordinary and proof), "ordinary traversal is a timing control")
    args.out.mkdir(parents=True, exist_ok=False)
    rows = []
    for name in args.panels:
        for lang, qid, group, req in traffic(name, args.v1, args.training):
            rows.append((dict(panel=name, lang=lang, qid=qid, group=group),
                         dict(req, ranking="learned", limit=50)))
    stamp = dict(reference=checksum(args.reference), candidate=checksum(args.candidate),
                 manifest=checksum(args.snapshot/"manifest.json"),
                 directory=checksum(args.directory), panels=args.panels, repeats=args.repeats,
                 mode="proof" if proof else "warm", tuning=args.bm25, requests=digest(rows))
    if args.compare:
        stamp["baseline_variant"] = checksum(args.compare)
    if args.ordinary:
        stamp["ordinary"] = True
    (args.out/"plan.json").write_text(json.dumps(stamp, sort_keys=True, indent=2)+"\n")
    seen = {}
    retuned = bool(args.bm25)
    ref = args.candidate if retuned else (args.compare or args.reference)
    with (client(ref, args, args.out/"original.log", audit=retuned,
                 blocks=bool(args.compare) and not args.ordinary) as original,
          client(args.candidate, args, args.out/"candidate.log",
                 audit=proof, blocks=not args.ordinary) as candidate,
          (args.out/"events.jsonl").open("x") as log):
        for repeat in range(args.repeats+1):
            start = time.monotonic()
            for i, (key, req) in enumerate(rows):
                if proof:
                    record = verify(original, candidate, req, retuned)
                else:
                    pair = [("before", original), ("after", candidate)]
                    if (i+repeat) % 2:
                        pair.reverse()
                    record = dict(repeat=repeat, first=pair[0][0])
                    for label, c in pair:
                        res, io = c.request(req, measured=True)
                        code = fixed(res)
                        check(seen.setdefault(i, code) == code, f"result or counter drift at {key}")
                        record[label] = dict(res["stats"], **io)
                        record["result_hash"] = code
                print(json.dumps(dict(key, **record)), file=log)
            log.flush()
            print("proof" if proof else f"pass {repeat}", len(rows),
                  round(time.monotonic()-start, 3), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("reference", "candidate", "snapshot", "model", "directory", "v1", "training", "out"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--panels", choices=(*PANELS, "single", "validation"), nargs="+", default=PANELS)
    parser.add_argument("--repeats", type=int, default=0,
                        help="0 for exact audit, otherwise N warm passes after one warmup")
    parser.add_argument("--bm25", type=float, nargs=3, metavar=("K1", "TITLE_B", "BODY_B"))
    parser.add_argument("--compare", type=Path,
                        help="time two candidate binaries, still check against the published CLI proof")
    parser.add_argument("--ordinary", action="store_true",
                        help="time the new binary with acceleration disabled")
    run(parser.parse_args())
