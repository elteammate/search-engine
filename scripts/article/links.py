"""Harvest a bounded set of literal, displayed wikilink aliases from pilot pages."""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import unicodedata

from collection import canonical, check, digest, documents, pages, write_rows

LINK = re.compile(r"\[\[([^][\n|:#{}<>]{1,150})\|([^][\n|{}<>]{1,100})\]\]")


def words(text):
    text = unicodedata.normalize("NFKC", text).casefold()
    return " ".join(re.findall(r"[^\W_]+", unicodedata.normalize("NFKC", text)))


def links(doc):
    lang = doc["metadata"]["source_wiki"][:2]
    rows = {}
    for link in LINK.finditer(doc["text"]):
        target, alias = link.groups()
        target = canonical(target)
        # No redirect guessing. Only exact titles (after normalizing initial
        # lowercase and spaces) will resolve against the independent directory.
        target = target[:1].upper() + target[1:]
        alias = unicodedata.normalize("NFC", alias.strip())
        norm = words(alias)
        if (target == doc["title"] or not target or norm == words(target)
                or not 1 <= len(norm.split()) <= 6 or not 1 <= len(words(target).split()) <= 9
                or sum(t.isalpha() for t in norm) < 4 or any(s in alias for s in ("''", "&", "://"))
                or any(s in target for s in ("''", "&", "://"))):
            continue
        key = (target, norm)
        rows.setdefault(key, dict(lang=lang, target=target, alias=alias,
                                   source=doc["id"], revision=doc["metadata"]["revision_id"],
                                   start=link.start(), end=link.end(), evidence=digest(link.group())))
    # Bound highly linked pages. Selection never sees retrieval scores.
    selected = sorted(rows.values(), key=lambda r: digest("link-v2", r["source"], r["target"], r["alias"]))
    return selected[:8]


def harvest(binary, pilot, stats):
    sample = [doc for doc, _, _, _ in pages(pilot, sampled=True)]
    check(len(sample) == 60000, "expected the independent 60k pilot")
    for d in documents(binary, pilot, sample):
        found = links(d)
        lang = d["metadata"]["source_wiki"][:2]
        stats[lang + "_records"] += 1
        stats[lang + "_with_links"] += bool(found)
        stats[lang + "_links"] += len(found)
        yield from found


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("pilot", type=Path)
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    stats = Counter()
    write_rows(args.out, harvest(args.binary, args.pilot, stats))
    print(json.dumps(stats, sort_keys=True))


if __name__ == "__main__":
    main()
