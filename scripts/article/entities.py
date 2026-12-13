"""Small, descriptive cross-edition diagnostic. Never used for fitting or tuning."""
import argparse
from collections import Counter
import json
from pathlib import Path
import subprocess

from collection import check, digest, documents, encode, pages
from evidence import clean_wikitext
from links import words
from retrieve import checksum, model_files

# Deliberately common subjects. Verify the identity of BOTH leads in the
# frozen forward store before measuring. This is not a Wikidata join.
PAIRS = [
    ("Marie Curie", "Marie Curie"),
    ("Albert Einstein", "Albert Einstein"),
    ("Paris", "Paris"),
    ("Apollo 11", "Apollo 11"),
    ("Charles Darwin", "Charles Darwin"),
    ("Nelson Mandela", "Nelson Mandela"),
    ("William Shakespeare", "William Shakespeare"),
    ("Canada", "Canada"),
    ("Eiffel Tower", "Tour Eiffel"),
    ("Solar System", "Système solaire"),
    ("Earth", "Terre"),
    ("Moon", "Lune"),
    ("Mount Everest", "Everest"),
    ("Leonardo da Vinci", "Léonard de Vinci"),
    ("Nile", "Nil"),
    ("Black hole", "Trou noir"),
]


def resolve(binary, snapshot):
    expected = {(lang, title) for pair in PAIRS for lang, title in zip(("en", "fr"), pair)}
    ids = {}
    for doc, lang, page, title in pages(snapshot):
        key = (lang, title)
        if key in expected:
            check(key not in ids, f"ambiguous title {key}")
            ids[key] = (doc, page)
    check(ids.keys() == expected, f"unresolved {expected - ids.keys()}")
    resolved = {}
    for d in documents(binary, snapshot, [value[0] for value in ids.values()]):
        m = d["metadata"]
        lang = m["source_wiki"][:2]
        key = (lang, d["title"])
        check((d["id"], m["source_page_id"]) == ids[key], "source identity mismatch")
        lead = " ".join(words(clean_wikitext(d["text"])).split()[:50])
        check(len(lead) >= 40, "missing lead")
        print(lang, d["title"], lead[:190])
        resolved[key] = dict(title=d["title"], id=d["id"], page=m["source_page_id"],
                             revision=m["revision_id"], text_sha1=m["text_sha1"],
                             lead_hash=digest(lead))
    return [dict(en=resolved["en", en], fr=resolved["fr", fr]) for en, fr in PAIRS]


def questions(pairs):
    for i, record in enumerate(pairs):
        en, fr = record["en"], record["fr"]
        if en["title"] == fr["title"]:
            yield i, "shared", en["title"]
        else:
            for lang in ("en", "fr"):
                yield i, lang, record[lang]["title"]


def describe(rows):
    counts = Counter()
    for r in rows:
        counts["queries"] += 1
        found = [(k, v) for k, v in r["ranks"].items() if v is not None]
        for k in (1, 10, 50):
            languages = {lang for lang, rank in found if rank <= k}
            counts[f"either{k}"] += bool(languages)
            counts[f"both{k}"] += len(languages) == 2
            if r["kind"] != "shared":
                counts[f"own{k}"] += r["kind"] in languages
                counts[f"alternate{k}"] += ("en" if r["kind"] == "fr" else "fr") in languages
    return dict(counts)


def probe(binary, snapshot, model, pairs, freeze):
    boundary = json.loads(freeze.read_text())
    check(boundary["retrieval_binary"] == checksum(binary) and
          boundary["manifest"] == checksum(snapshot/"manifest.json") and
          boundary["model"] == model_files(model), "unfrozen serving inputs")
    check(boundary["files"][str(pairs)] == checksum(pairs), "unfrozen entity panel")
    records = json.loads(pairs.read_text())
    out = {}
    with subprocess.Popen([binary, "search", snapshot, "--model", model],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as cli:
        for ranking in ("bm25", "early", "learned"):
            rows = []
            for i, kind, q in questions(records):
                print(encode(dict(query=q, ranking=ranking, limit=50)), file=cli.stdin, flush=True)
                hits = json.loads(cli.stdout.readline())["hits"]
                ranks = {(h["wiki"], h["source_page_id"]): j for j, h in enumerate(hits, 1)}
                check(len(ranks) == len(hits) <= 50, "duplicate article key or cap violation")
                row = {lang: ranks.get((lang+"wiki", d["page"])) for lang, d in records[i].items()}
                rows.append(dict(pair=i, kind=kind, query=q, ranks=row))
            out[ranking] = dict(rows=rows, counts={
                key: describe([r for r in rows if r["kind"] == key]) for key in ("shared", "en", "fr")
            })
        cli.stdin.close()
        check(cli.wait() == 0, "CLI failed")
    return out


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("resolve", "probe"))
    for arg in ("binary", "snapshot", "dest"):
        parser.add_argument(arg, type=Path)
    parser.add_argument("--model", type=Path)
    parser.add_argument("--pairs", type=Path, default=Path("experiments/article-v2/entities.json"))
    parser.add_argument("--freeze", type=Path, default=Path("experiments/article-v2/freeze.json"))
    args = parser.parse_args()
    if args.action == "resolve":
        data = resolve(args.binary, args.snapshot)
    else:
        check(args.model, "need the frozen article model")
        data = probe(args.binary, args.snapshot, args.model, args.pairs, args.freeze)
    with args.dest.open("x") as output:
        print(json.dumps(data, indent=2, ensure_ascii=False, sort_keys=True), file=output)
