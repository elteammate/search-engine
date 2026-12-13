"""Separate title-derived known-item diagnostic. No topical or human alias claims."""
from collections import defaultdict
import json
import re
from statistics import fmean

from common import LANGUAGES, engine, queries, read, write
from prepare import digest, normalized, write_jsonl

CAP = 100
PARENTHETICAL = re.compile(r"\s+\([^()]+\)$")


def shortened(title):
    return PARENTHETICAL.sub("", title).strip()


def cases(root, lang, split):
    data = root / "data" / lang
    # X in the original X#Y key identifies a passage family in this snapshot.
    # It is not assumed to be a page ID in the local article dump.
    parents = {}
    for line in (data / "ids.jsonl").read_text(encoding="utf-8").splitlines():
        row = json.loads(line)
        parents[row["id"]] = row["docid"].rsplit("#", 1)[0]
    titles, canonical, base = {}, defaultdict(set), defaultdict(set)
    with (data / "docs.jsonl").open(encoding="utf-8") as f:
        for line in f:
            doc = json.loads(line)
            key, title = parents[doc["id"]], doc["title"].strip()
            if titles.setdefault(key, title) != title:
                raise ValueError(f"inconsistent titles for {lang} parent")
            canonical[normalized(title)].add(key)
            base[normalized(shortened(title))].add(key)
    used, seen_text = set(), set()
    for part in (["train"] if split == "validation" else ["train", "validation"]):
        for q in queries(root, lang, part):
            used.update(parents[d] for d in q["labels"])
            seen_text.add(normalized(q["query"]))
    eligible = {parents[d] for q in queries(root, lang, split, held_out=(split == "test"))
                for d in q["labels"]} - used
    local, counts = [], {}
    for label in ("title", "shortened"):
        candidates, ambiguous = [], 0
        for key in eligible:
            title = titles[key]
            text = title if label == "title" else shortened(title)
            norm = normalized(text)
            if (not norm or norm in seen_text or len(text.encode()) > 4096
                    or len(norm.split()) > 40 or (label == "shortened" and text == title)):
                continue
            possible = canonical[norm] if label == "title" else base[norm]
            if len(possible) != 1:
                ambiguous += 1
                continue
            candidates.append((digest("title-probe-v1", lang, key), key, text))
        chosen = sorted(candidates)[:CAP]
        counts[label] = dict(eligible=len(candidates), ambiguous=ambiguous, used=len(chosen))
        local.extend((label, *row) for row in chosen)
    return parents, local, counts


def probe(root, split, folder):
    settings = read(root / "bundle" / "config.json")
    results, archive = {}, []
    for lang in LANGUAGES:
        parents, local, counts = cases(root, lang, split)
        table = {label: defaultdict(list) for label in counts}
        with engine(root, lang, "--dense", root / "bundle" / f"{lang}.dense",
                    "--l2", root / "bundle" / "l2-full.json") as rank:
            for label, group, key, text in local:
                answer = rank(text, runs=[settings["lexical"]], hybrid=True, blend=settings["blend"])
                run = answer["results"][0]
                entry = dict(lang=lang, family=label, group=group, target=key, query=text, top10={})
                for method, order in [("lexical", run), ("blend_full", run["blended"]),
                                      ("dense", run["dense"]), ("union", run["union"]),
                                      ("union_blend", run["union"]["blended"])]:
                    ids = order["ids"][:10]
                    first = next((i for i, d in enumerate(ids, 1) if parents[d] == key), None)
                    table[label][method].append(1 / first if first else 0.)
                    entry["top10"][method] = ids
                archive.append(entry)
        for label, methods in table.items():
            counts[label]["results"] = {
                method: {"hit1": fmean(v == 1 for v in values), "rr10": fmean(values)}
                for method, values in methods.items()}
        results[lang] = counts
    write_jsonl(folder / "known-outputs.jsonl", archive)
    write(folder / "known.json", results)
    print("Title diagnostics", {lang: {k: v["used"] for k, v in counts.items()}
                                for lang, counts in results.items()})
