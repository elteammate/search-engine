"""Supplemental source checks. Read validation evidence, never rankings or test tasks."""
import argparse
from collections import Counter
import json
from pathlib import Path
import subprocess
import sys
import unicodedata

sys.path.insert(0, str(Path(__file__).parent / "article"))
from collection import canonical, check, digest, documents, read_rows
from evidence import clean_wikitext
from links import words
from retrieve import checksum, load_panel


def audit_link(task, source, dest):
    """Check the recorded substring and both article identities in the full store."""
    ref = task["evidence"]
    wiki = task["lang"]+"wiki"
    check(source["metadata"]["source_wiki"] == dest["metadata"]["source_wiki"] == wiki
          and source["metadata"]["revision_id"] == ref["revision"]
          and dest["metadata"]["source_page_id"] == task["parent_id"], "link identity drift")
    text = source["text"]
    start, end = ref["start"], ref["end"]
    raw = text[start:end]
    check(digest(raw) == ref["evidence"] and raw.startswith("[[") and raw.endswith("]]"),
          "link offset drift")
    name, label = raw[2:-2].split("|")
    name = canonical(name)
    check(name[0].upper()+name[1:] == task["target"] == dest["title"]
          and unicodedata.normalize("NFC", label.strip()) == task["query"], "link text drift")
    # Put the marker *inside* this label so another occurrence of the same
    # text cannot count. This is a diagnostic on our cleaner, not rendering.
    marker = "audit"+ref["evidence"][:24]
    check(marker not in text, "marker collision")
    marked = text[:end-2] + " " + marker + text[end-2:]
    return marker in clean_wikitext(marked)


def passage_inputs(data, lang):
    files = json.loads(Path("scripts/ranking/expected-inputs.json").read_text())
    for table in ("docs", "ids", "validation"):
        file = f"{lang}/{table}.jsonl"
        check(checksum(data/file) == files[file], "v1 input drift")
    ids = {r["id"]: r["docid"] for r in read_rows(data/lang/"ids.jsonl")}
    texts = {ids[r["id"]]: (r["title"], r["text"]) for r in read_rows(data/lang/"docs.jsonl")}
    grades = {r["qid"]: {ids[int(i)] for i, grade in r["labels"].items() if grade == 1}
              for r in read_rows(data/lang/"validation.jsonl")}
    return texts, grades


def audit_passage(task, ref, page, inputs):
    texts, grades = inputs
    pid = ref["passage_id"]
    title, passage = texts[pid]
    meta = page["metadata"]
    check(pid in grades[task["qid"]] and ref["id"] in task["gold"] and
          digest(passage) == ref["text_hash"], "unexpected passage credit")
    check(meta["source_wiki"] == task["lang"]+"wiki" and
          meta["source_page_id"] == int(pid.split("#")[0]) and
          meta["revision_id"] == ref["revision"] and
          canonical(title) == canonical(page["title"]), "historical parent mismatch")
    passage = words(passage)
    offset = ref["normalized_offset"]
    body = " "+words(clean_wikitext(page["text"]))+" "
    check(len(passage.split()) >= 10 and len(passage.replace(" ", "")) >= 40 and
          body.startswith(" "+passage+" ", offset), "incomplete passage at recorded offset")


def recount(binary, text, word):
    """Run the public analyzer on whitespace-delimited chunks below the byte limit."""
    parts = []
    for line in text.split("\n"):
        while len(line.encode()) > 2048:
            cut = line.rfind(" ", 0, 512)
            check(cut > 0, "choose a different whitespace boundary")
            parts.append(line[:cut])
            line = line[cut+1:]
        parts.append(line)
    payload = "".join(json.dumps(p)+"\n" for p in parts)
    data = subprocess.check_output([binary, "analyze"], input=payload, text=True)
    tokens = [t for row in data.splitlines() for t in json.loads(row)]
    positions = [i for i, t in enumerate(tokens) if t == word]
    return len(tokens), dict(tf=len(positions), first=positions[:3])


def run(binary, snapshot, data, panels):
    # Make the sample independent of every retrieval output.
    validation = load_panel(panels, "validation")
    evidence = {(p["lang"], p["passage_id"]): p for p in read_rows(panels/"passages.jsonl")}
    aliases, topics = [], []
    ids = {9915, 8136469}
    for lang in ("en", "fr"):
        pool = sorted((t for t in validation if t["lang"] == lang),
                      key=lambda t: digest("validation-origin-check-v1", t["uid"]))
        for t in [r for r in pool if r["kind"] == "alias"][:64]:
            ids.update([t["evidence"]["source"], *t["gold"]])
            aliases.append(t)
        for t in [r for r in pool if r["kind"] == "topical"][:32]:
            refs = [evidence[lang, pid] for pid in t["positives"]]
            ref = next(r for r in refs if r["status"] in ("raw", "markup"))
            ids.add(ref["id"])
            topics.append((t, ref))
    check(len(aliases) == 128 and len(topics) == 64 and len(ids) <= 322, "unexpected sample")
    docs = {d["id"]: d for d in documents(binary, snapshot, ids)}
    stats = {lang: Counter() for lang in ("en", "fr")}
    for task in aliases:
        survived = audit_link(task, docs[task["evidence"]["source"]], docs[task["gold"][0]])
        counts = stats[task["lang"]]
        counts["links_verified"] += 1
        counts["marker_survived_cleanup"] += int(survived)
    for lang in stats:
        inputs = passage_inputs(data, lang)
        for t, ref in topics:
            if t["lang"] == lang:
                audit_passage(t, ref, docs[ref["id"]], inputs)
                stats[lang]["passages_verified"] += 1
    examples = []
    for doc in (9915, 8136469):
        page = docs[doc]
        check(page["title"] == "Marie Curie", "unexpected example")
        row = json.loads(subprocess.check_output([binary, "coords", snapshot, str(doc), "CURIE"]))
        for i, (field, text) in enumerate((("title", page["title"]), ("body", page["text"]))):
            length, tally = recount(binary, text, "curie")
            check(length == row["page"]["lengths"][i] and tally == row["coordinates"][field],
                  "source tokens differ from posting")
        examples.append(row)
    return dict(documents=len(docs), validation=stats, examples=examples)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("binary", "snapshot", "data", "panels"):
        parser.add_argument(key, type=Path)
    args = parser.parse_args()
    print(json.dumps(run(args.binary, args.snapshot, args.data, args.panels), indent=2, sort_keys=True))
