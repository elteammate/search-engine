"""Require page identity and *entire positive passage* evidence for article proxies."""
import argparse
from collections import Counter, defaultdict
from hashlib import sha256
import html
import json
from pathlib import Path
import re

from collection import canonical, check, digest, documents, pages, read_rows, write_rows
from links import words
from miracl import DEV, dev_rows, hashes, train_rows

MARKUP = re.compile(
    r"<!--.*?-->|<ref\b[^>]*?/\s*>|<ref\b[^>]*>.*?</ref\s*>|<[^<>]{1,400}>",
    flags=re.I | re.S,
)
WIKILINK = re.compile(r"\[\[([^][\n]{1,800})\]\]")
EXTERNAL = re.compile(r"\[https?://[^\s\]]+ ([^\]\n]{1,1000})\]")
DELIMS = re.compile(r"\{\{|\}\}|\{\||\|\}")


def clean_wikitext(text):
    """Conservative approximations to visible text. Never expand a template."""
    s = MARKUP.sub(" ", text)
    stack, start, pieces = [], 0, []
    for token in DELIMS.finditer(s):
        t = token.group()
        if t in ("{{", "{|"):
            if not stack:
                pieces.append(s[start:token.start()])
            stack.append("}}" if t == "{{" else "|}")
        elif stack and t == stack[-1]:
            stack.pop()
            if not stack:
                start = token.end()
    if stack:
        # A broken template must not erase an arbitrary suffix.
        return s
    pieces.append(s[start:])
    s = " ".join(pieces)
    s = WIKILINK.sub(lambda m: m.group(1).split("|")[-1], s)
    s = EXTERNAL.sub(lambda m: m.group(1), s)
    return html.unescape(s)


def parent(pid):
    x, y = pid.split("#")
    check(x.isdigit() and y.isdigit(), "non-numeric MIRACL passage ID")
    return int(x)


def inputs(data, dev, expected):
    check(hashes(dev) == json.loads(expected.read_text()), "dev resource checksum drift")
    pinned = json.loads(Path("scripts/ranking/expected-inputs.json").read_text())
    for lang in DEV:
        for table in ("docs", "ids", "train", "validation"):
            name = f"{lang}/{table}.jsonl"
            check(sha256((data / name).read_bytes()).hexdigest() == pinned[name],
                  "v1 input checksum drift")
        yield from train_rows(data, lang)
        yield from dev_rows(dev, lang)


def resolve(target_ids, targets, snapshot):
    """No label controls membership in the collection. Look up positive parents
    and link titles only after independent publication of the whole snapshot."""
    parents, titles = {}, {}
    for doc, lang, page, title in pages(snapshot):
        key = (lang, page)
        if key in target_ids:
            check(key not in parents, "duplicate original page")
            parents[key] = (doc, title)
        if title in targets:
            key = (lang, title)
            titles[key] = None if key in titles else (doc, page)
    return parents, titles


def locate(reference, raw, cleaned):
    # The same punctuation-insensitive word representation is used on both
    # sides. Space padding prevents accidental substring matches inside words.
    text = words(reference)
    if len(text.split()) < 10 or len(text.replace(" ", "")) < 40:
        return "too_short", None
    raw_match = (" " + text + " ") in (" " + raw + " ")
    offset = (" " + cleaned + " ").find(" " + text + " ")
    if offset >= 0:
        return ("raw" if raw_match else "markup"), offset
    return ("raw_only" if raw_match else "passage_changed"), None


def map_evidence(topics, parents, binary, snapshot):
    by_doc = defaultdict(dict)
    evidence = {}
    for t in topics:
        lang = t["lang"]
        for pid, (title, passage) in t["positives"].items():
            ref = dict(passage_id=pid, lang=lang, title=title, text_hash=digest(passage))
            match = parents.get((lang, parent(pid)))
            if not match:
                ref["status"] = "parent_missing"
            elif canonical(match[1]) != canonical(title):
                ref["status"] = "title_changed"
                ref["unconfirmed_id"] = match[0]
                ref["current_title"] = match[1]
            else:
                ref["id"] = match[0]
                by_doc[match[0]][lang, pid] = passage
            check(evidence.setdefault((lang, pid), ref) == ref, "inconsistent positive")
    for d in documents(binary, snapshot, by_doc):
        meta = d["metadata"]
        raw = words(d["text"])
        clean = words(clean_wikitext(d["text"]))
        for (lang, pid), passage in by_doc[d["id"]].items():
            check(meta["source_wiki"] == lang + "wiki" and meta["source_page_id"] == parent(pid),
                  "hypothesized page ID differs from original record")
            status, offset = locate(passage, raw, clean)
            evidence[lang, pid].update(status=status, normalized_offset=offset,
                source_page_id=meta["source_page_id"], revision=meta["revision_id"],
                last_edited_at=meta["last_edited_at"])
    return evidence


def audit(topics, evidence, directory):
    counts = defaultdict(Counter)
    rows = []
    for t in topics:
        lang = t["lang"]
        refs = [evidence[lang, pid] for pid in t["positives"]]
        targets = sorted({r["id"] for r in refs if r["status"] in ("raw", "markup")})
        possible = {r.get("id", r.get("unconfirmed_id")) for r in refs}
        negatives = {parent(pid) for pid in t["negative_passages"]}
        c = counts[lang + "-" + t["origin"]]
        c["queries"] += 1
        c["with_evidence"] += bool(targets)
        c["verified_pages"] += len(targets)
        c["positive_passages"] += len(refs)
        c["positive_parents"] += len({parent(pid) for pid in t["positives"]})
        c["mixed_parents"] += len(negatives & {parent(pid) for pid in t["positives"]})
        c["negatives_projected"] += 0
        for r in refs:
            c[r["status"]] += 1
            c["identity_verified"] += "id" in r
            cutoff = "2019-02-01" if lang == "en" else "2022-03-01"
            c["edited_after_passage_dump"] += (r.get("last_edited_at") or "")[:10] > cutoff
        rows.append(dict(origin=t["origin"], lang=lang, qid=t["qid"], query=t["query"],
                         original_group=t.get("original_group"), gold=targets,
                         avoid=sorted(possible - set(targets) - {None}),
                         positives=sorted(t["positives"])))
    write_rows(directory / "passages.jsonl", [evidence[k] for k in sorted(evidence)])
    write_rows(directory / "topics.jsonl", rows)
    (directory / "alignment.json").write_text(json.dumps(counts, indent=2, sort_keys=True) + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("snapshot", type=Path)
    parser.add_argument("data", type=Path)
    parser.add_argument("dev", type=Path)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--expected", type=Path, default=Path("experiments/article-v2/dev-sha256.json"))
    args = parser.parse_args()
    topics = list(inputs(args.data, args.dev, args.expected))
    ids = {(t["lang"], parent(pid)) for t in topics for pid in t["positives"]}
    targets = {r["target"] for r in read_rows(args.directory / "links.jsonl")}
    parents, titles = resolve(ids, targets, args.snapshot)
    write_rows(args.directory / "titles.jsonl",
               (dict(lang=lang, title=title, id=row[0], page=row[1])
                for (lang, title), row in sorted(titles.items()) if row))
    print(f"Resolved {len(parents)}/{len(ids)} topical parent identities", flush=True)
    evidence = map_evidence(topics, parents, args.binary, args.snapshot)
    audit(topics, evidence, args.directory)


if __name__ == "__main__":
    main()
