"""Make small passage collections using only MIRACL train. Network is opt-in."""
import argparse
from collections import defaultdict
from hashlib import sha256
import json
from pathlib import Path
import re
import sys
import time
import unicodedata
from urllib.error import HTTPError
from urllib.parse import quote, urlencode
from urllib.request import urlopen

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from output_paths import new_output, output_directory

OFFICIAL = "5be20db9509754dadad47689368639fcec739c00"
PASSAGES = "9b453f1e93e8d385b583c46c6b7b0843ddfea296"
COUNTS = {"en": 2863, "fr": 1143}
# Inspected at the foundation checkpoint. Their entire connected components stay in train.
AUDITED = {("en", "1"), ("en", "7"), ("fr", "3114283#0"), ("fr", "9315246#0")}
SHA = {
    "en.topics": "bf468c592e1e72ac447705b1bebac4bab2a4923ac997f69f5b125992a72a8ce9",
    "fr.topics": "26ddc6d1a7872cd5d0432bce1d138fff02dc7aea64c335a0e95f272930eb9e85",
    "en.qrels": "d4fbfb2d0a49541b93c3ff7cfd3d9fcf5973d887b8f7b5bf385f0d2921ca205e",
    "fr.qrels": "f3c04f12f6cb2f68ccf2887e1833577b89a2983856f65c0520ef071bf342f774",
}


def check(ok, why):
    if not ok:
        raise ValueError(why)


def digest(*parts):
    data = json.dumps(parts, ensure_ascii=False, separators=(",", ":"))
    return sha256(data.encode()).hexdigest()


def fetch(cache):
    output_directory(cache, exist_ok=True)
    left = 64_000_000
    for lang, count in COUNTS.items():
        for key in ["topics", "qrels", *range(0, count, 100)]:
            rows = isinstance(key, int)
            dest = cache / (f"{lang}.{key}.json" if rows else f"{lang}.{key}")
            if dest.exists():
                left -= dest.stat().st_size
                continue
            if rows:
                url = "https://datasets-server.huggingface.co/rows?" + urlencode(dict(
                    dataset="crystina-z/miracl", config=lang, split="train", offset=key, length=100))
            else:
                url = (f"https://huggingface.co/datasets/miracl/miracl/resolve/{OFFICIAL}/"
                       f"miracl-v1.0-{lang}/{key}/{key}.miracl-v1.0-{lang}-train.tsv")
            limit = min(left, 2_000_000 if rows else 1_000_000)
            check(limit > 0, "download budget exhausted")
            for attempt in range(5):
                try:
                    with urlopen(url, timeout=45) as response:
                        if rows:
                            check(response.headers.get("X-Revision") == PASSAGES,
                                  "preview revision changed, review before use")
                        data = response.read(limit + 1)
                    break
                except HTTPError as e:
                    if e.code not in (429, 502, 503, 504) or attempt == 4:
                        raise
                    delay = 60 * (attempt + 1) if e.code == 429 else 2 ** (attempt + 1)
                    retry = e.headers.get("Retry-After", "")
                    if retry.isdigit():
                        delay = max(delay, int(retry))
                    print("Retry after", e.code, "in", delay, "seconds", flush=True)
                    time.sleep(delay)
            check(len(data) <= limit, "oversized response")
            if rows:
                check(json.loads(data)["num_rows_total"] == count, "wrong split")
            else:
                check(sha256(data).hexdigest() == SHA[dest.name], dest.name)
            with dest.open("xb") as f:
                f.write(data)
            left -= len(data)
            print("Cached", dest.name, len(data), flush=True)


def load_language(cache, lang):
    for key in ("topics", "qrels"):
        name = f"{lang}.{key}"
        check(sha256((cache / name).read_bytes()).hexdigest() == SHA[name], name)
    topics = dict(line.split("\t") for line in (cache / f"{lang}.topics").read_text().splitlines())
    labels = defaultdict(dict)
    for line in (cache / f"{lang}.qrels").read_text().splitlines():
        qid, _, pid, grade = line.split()
        check(grade in {"0", "1"} and pid not in labels[qid], "invalid qrels")
        labels[qid][pid] = int(grade)
    n = COUNTS[lang]
    check(len(topics) == n and topics.keys() == labels.keys(), "official files disagree")
    docs, queries = {}, {}
    for offset in range(0, n, 100):
        page = json.loads((cache / f"{lang}.{offset}.json").read_bytes())
        check(len(page["rows"]) == min(100, n - offset), "incomplete rows page")
        for i, record in enumerate(page["rows"], offset):
            check(record["row_idx"] == i and not record["truncated_cells"], "incomplete row")
            row = record["row"]
            qid = row["query_id"]
            check(qid not in queries and topics[qid] == row["query"], f"{lang} {i} topic mismatch")
            found = {}
            for grade, field in enumerate(("negative_passages", "positive_passages")):
                for item in row[field]:
                    pid = item["docid"]
                    check(pid not in found, f"{lang} {i} duplicate passage")
                    found[pid] = grade
                    doc = (item["title"], item["text"])
                    check(docs.setdefault(pid, doc) == doc, f"{lang} inconsistent passage")
            check(found == labels[qid], f"{lang} {i} label mismatch")
            queries[qid] = {"qid": qid, "lang": lang, "query": topics[qid], "labels": found}
    return docs, queries


def normalized(text):
    folded = unicodedata.normalize("NFKC", text).casefold()
    return " ".join(re.findall(r"\w+", unicodedata.normalize("NFKC", folded)))


def group_queries(corpora):
    # Only the split builder sees relevance for all groups. No scores enter it.
    parent, owner, tokens, by_word, edges = {}, {}, {}, defaultdict(list), []

    def find(a):
        while parent[a] != a:
            parent[a] = parent[parent[a]]
            a = parent[a]
        return a

    def link(a, b, why):
        x, y = find(a), find(b)
        if x != y:
            parent[max(x, y)] = min(x, y)
            edges.append((a, b, why))

    for lang, (docs, queries) in sorted(corpora.items()):
        for qid, row in sorted(queries.items()):
            key = (lang, qid)
            parent[key] = key
            text = normalized(row["query"])
            rules = [("same query", text)]
            for pid, label in sorted(row["labels"].items()):
                if label:
                    rules += [("same parent", lang, pid.rsplit("#", 1)[0]),
                              ("same positive title", normalized(docs[pid][0]))]
            for rule in rules:
                if rule[-1]:
                    link(key, owner.setdefault(rule, key), rule[0])
            words = frozenset(text.split())
            # A pair with nonzero Jaccard similarity has a common token.
            previous = {q for w in words for q in by_word[w]}
            for q in sorted(previous):
                if 100 * len(words & tokens[q]) >= 85 * len(words | tokens[q]):
                    link(key, q, "near duplicate")
            tokens[key] = words
            for word in words:
                by_word[word].append(key)

    groups = defaultdict(list)
    for key in sorted(parent):
        groups[find(key)].append(key)
    assignments = {}
    for keys in groups.values():
        hashes = sorted(digest("miracl", "train", *k) for k in keys)
        group = digest("group-v1", *hashes)
        bucket = int(digest("split-v1", group)[:16], 16) % 100
        split = "train" if bucket < 70 or AUDITED.intersection(keys) else (
            "validation" if bucket < 85 else "test")
        for k in keys:
            assignments[k] = group, split
    return assignments, edges


def write_jsonl(path, items):
    with new_output(path) as f:
        for item in items:
            print(json.dumps(item, sort_keys=True, ensure_ascii=False, separators=(",", ":")), file=f)


def prepare(cache, output):
    corpora = {lang: load_language(cache, lang) for lang in COUNTS}
    assignment, edges = group_queries(corpora)
    output_directory(output)
    write_jsonl(output / "edges.jsonl", edges)
    for lang, (docs, queries) in corpora.items():
        folder = output / lang
        folder.mkdir()
        order = sorted(docs, key=lambda p: digest("passage-v1", lang, p))
        ids = {p: i for i, p in enumerate(order, 1)}
        write_jsonl(folder / "ids.jsonl", ({"id": ids[p], "docid": p} for p in order))
        write_jsonl(folder / "docs.jsonl", (
            {"id": ids[p], "title": docs[p][0], "text": docs[p][1],
             "url": f"https://{lang}.wikipedia.org/wiki/" + quote(docs[p][0].replace(" ", "_")),
             "metadata": {"source_wiki": f"{lang}wiki"}} for p in order))
        print(lang, len(ids), "passages")
        for name in ("train", "validation", "test"):
            rows = []
            for qid, row in sorted(queries.items()):
                group, split = assignment[lang, qid]
                if split == name:
                    rows.append({**row, "group": group, "labels": {
                        ids[p]: y for p, y in row["labels"].items()}})
            write_jsonl(folder / f"{name}.jsonl", rows)
            print(name, len(rows), "queries", len({q["group"] for q in rows}), "groups")
    hashes = {str(f.relative_to(output)): sha256(f.read_bytes()).hexdigest()
              for f in sorted(output.rglob("*.jsonl"))}
    (output / "sha256.json").write_text(json.dumps(hashes, indent=2, sort_keys=True) + "\n")
    expected = json.loads(Path(__file__).with_name("expected-inputs.json").read_bytes())
    check(hashes == expected, "passage text or grouped splits differ from the reference manifest")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("cache", type=Path)
    cli.add_argument("output", type=Path, help="new directory")
    cli.add_argument("--fetch", action="store_true", help="download missing public training inputs")
    args = cli.parse_args()
    if args.fetch:
        fetch(args.cache)
    prepare(args.cache, args.output)
