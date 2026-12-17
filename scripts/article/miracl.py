"""Load v1 fitting splits and prepare an independent, never-tuned topical panel.

The official dev topics and binary passage grades are authoritative. Use the
pinned repack only to resolve those exact passage IDs to title and text.
"""
import argparse
from collections import defaultdict
import hashlib
import json
from pathlib import Path
import time
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import urlopen

from collection import output_directory

OFFICIAL = "5be20db9509754dadad47689368639fcec739c00"
PASSAGES = "9b453f1e93e8d385b583c46c6b7b0843ddfea296"
DEV = {"en": 799, "fr": 343}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def resources():
    for lang, n in DEV.items():
        for key in ("topics", "qrels"):
            name = f"{key}.miracl-v1.0-{lang}-dev.tsv"
            yield f"{lang}.{key}", (
                f"https://huggingface.co/datasets/miracl/miracl/resolve/{OFFICIAL}/"
                f"miracl-v1.0-{lang}/{key}/{name}"
            ), False
        for offset in range(0, n, 100):
            query = urlencode(dict(dataset="crystina-z/miracl", config=lang, split="dev",
                                   offset=offset, length=100))
            yield f"{lang}.{offset}.json", f"https://datasets-server.huggingface.co/rows?{query}", True


def fetch(dest):
    output_directory(dest, exist_ok=True)
    remaining = 24_000_000
    for name, url, rows in resources():
        path = dest / name
        limit = min(2_000_000 if rows else 1_000_000, remaining)
        require(limit > 0, "download budget exhausted")
        if not path.exists():
            for attempt in range(4):
                try:
                    with urlopen(url, timeout=40) as response:
                        if rows:
                            require(response.headers.get("X-Revision") == PASSAGES,
                                    "repack revision changed")
                        data = response.read(limit + 1)
                    break
                except HTTPError as exc:
                    if exc.code not in (429, 502, 503, 504) or attempt == 3:
                        raise
                    time.sleep(60 if exc.code == 429 else 2 ** (1 + attempt))
            require(len(data) <= limit, "response exceeded bound")
            with path.open("xb") as out:
                out.write(data)
        remaining -= path.stat().st_size
        print(name, path.stat().st_size, flush=True)


def dev_rows(dest, lang):
    topics = dict(s.split("\t", 1) for s in (dest / f"{lang}.topics").read_text().splitlines())
    labels = defaultdict(dict)
    for line in (dest / f"{lang}.qrels").read_text().splitlines():
        qid, _, pid, grade = line.split()
        require(grade in {"0", "1"} and pid not in labels[qid], "bad qrels")
        labels[qid][pid] = int(grade)
    n = DEV[lang]
    require(topics.keys() == labels.keys() and len(topics) == n, "missing qrels or topic")
    seen, texts = set(), {}
    for offset in range(0, n, 100):
        page = json.loads((dest / f"{lang}.{offset}.json").read_bytes())
        require(len(page["rows"]) == min(100, n - offset) and page["num_rows_total"] == n,
                "incomplete page or wrong split")
        for i, entry in enumerate(page["rows"], offset):
            require(entry["row_idx"] == i and not entry["truncated_cells"], "incomplete row")
            row = entry["row"]
            qid = row["query_id"]
            require(qid not in seen and row["query"] == topics[qid], "question mismatch")
            seen.add(qid)
            grades = {}
            for grade, field in enumerate(("negative_passages", "positive_passages")):
                for p in row[field]:
                    pid = p["docid"]
                    text = (p["title"], p["text"])
                    require(pid not in grades and texts.setdefault(pid, text) == text,
                            "inconsistent or repeated passage")
                    grades[pid] = grade
            require(grades == labels[qid], "official grades disagree")
            yield dict(lang=lang, qid=qid, query=topics[qid], origin="dev",
                       positives={pid: texts[pid] for pid in grades if grades[pid] == 1},
                       negative_passages=[pid for pid in grades if grades[pid] == 0])


def read_jsonl(path):
    with path.open() as file:
        for line in file:
            yield json.loads(line)


def train_rows(data, lang):
    """Never load v1 test queries or project any negative to article level."""
    loc = data / lang
    ids = {r["id"]: r["docid"] for r in read_jsonl(loc / "ids.jsonl")}
    text = {r["id"]: (r["title"], r["text"]) for r in read_jsonl(loc / "docs.jsonl")}
    for split in ("train", "validation"):
        for r in read_jsonl(loc / f"{split}.jsonl"):
            yield dict(lang=lang, qid=r["qid"], query=r["query"], origin=split,
                       original_group=r["group"],
                       positives={ids[int(k)]: text[int(k)] for k, v in r["labels"].items() if v},
                       negative_passages=[ids[int(k)] for k, v in r["labels"].items() if not v])


def hashes(dest):
    return {name: hashlib.sha256((dest / name).read_bytes()).hexdigest()
            for name, _, _ in resources()}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("dest", type=Path)
    parser.add_argument("--fetch", action="store_true")
    args = parser.parse_args()
    if args.fetch:
        fetch(args.dest)
    for lang, n in DEV.items():
        require(sum(1 for _ in dev_rows(args.dest, lang)) == n, "incomplete dev set")
    print(json.dumps(hashes(args.dest), indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
