"""Construct grouped article tasks without looking at any system output."""
import argparse
from collections import Counter, defaultdict
from hashlib import sha256
import json
from pathlib import Path
import subprocess

from collection import check, digest, read_rows, write_rows
from evidence import parent
from links import words

LANGS = ("en", "fr")
SPLITS = ("train", "validation", "test")
MAX_LINKS = 8000


def link_rows(data, root, blocked):
    # All v1 passage titles are an exclusion list for synthetic tasks. No test
    # queries or grades are opened, even when resolving an alias.
    for lang in LANGS:
        blocked.update(words(d["title"]) for d in read_rows(data / lang / "docs.jsonl"))
    titles = {(r["lang"], r["title"]): (r["id"], r["page"])
              for r in read_rows(root / "titles.jsonl")}
    owners, links = {}, []
    for r in read_rows(root / "links.jsonl"):
        alias, title = words(r["alias"]), words(r["target"])
        key = (r["lang"], r["target"])
        if owners.setdefault(alias, key) != key:
            owners[alias] = None
        if (alias not in blocked and title not in blocked and key in titles
                and titles[key][0] != r["source"]):
            links.append((digest("selection-v2", r), r, alias))
    used_sources, used_targets, used_aliases = set(), set(), set()
    selected = defaultdict(list)
    for _, r, alias in sorted(links, key=lambda item: item[0]):
        lang, title = r["lang"], r["target"]
        doc, page = titles[lang, title]
        if (not owners[alias] or r["source"] in used_sources or doc in used_targets
                or alias in used_aliases or len(selected[lang]) >= MAX_LINKS):
            continue
        used_sources.add(r["source"])
        used_targets.add(doc)
        used_aliases.add(alias)
        other = titles.get(("en" if lang == "fr" else "fr", title))
        key = digest("anchor-v2", lang, r["source"], r["revision"], r["start"], title)
        selected[lang].append(dict(lang=lang, gold=[doc], origin="anchor", family=key,
                                  other_wiki=other[0] if other else None,
                                  parent_id=page, evidence=r, target=title))
    for lang in LANGS:
        for r in selected[lang]:
            yield dict(**r, query=r["evidence"]["alias"], kind="alias", qid=r["family"])
            if int(digest("title-control", r["family"])[:12], 16) % 4 == 0:
                yield dict(**r, query=r["target"], kind="title", qid=r["family"] + "-title")


def all_rows(data, root):
    evidence = {(r["lang"], r["passage_id"]): r for r in read_rows(root / "passages.jsonl")}
    blocked = set()
    for t in read_rows(root / "topics.jsonl"):
        titles = {words(evidence[t["lang"], pid]["title"]) for pid in t["positives"]}
        blocked.update(titles)
        blocked.add(words(t["query"]))
        yield dict(**t, kind="topical", titles=sorted(titles))
    yield from link_rows(data, root, blocked)


def components(rows):
    # Candidate generation for Jaccard >= .85 is lossless. At most floor(.15 n)
    # words of a set of size n can be absent from any qualifying partner.
    token_sets = [set(words(r["query"]).split()) for r in rows]
    df = Counter(t for ts in token_sets for t in ts)
    parent_ix = list(range(len(rows)))
    owner, inv = {}, defaultdict(list)

    def root(i):
        while parent_ix[i] != i:
            parent_ix[i] = parent_ix[parent_ix[i]]
            i = parent_ix[i]
        return i

    def connect(i, j):
        a, b = root(i), root(j)
        parent_ix[max(a, b)] = min(a, b)

    for i, r in enumerate(rows):
        def add(key):
            connect(i, owner.setdefault(key, i))

        add(("query", words(r["query"])))
        if "engine_words" in r:
            add(("engine", tuple(r["engine_words"])))
        for g in r["gold"]:
            add(("doc", g))
        if r["kind"] == "topical":
            for title in r["titles"]:
                add(("title", title))
            for pid in r["positives"]:
                add(("parent", r["lang"], parent(pid)))
            if r.get("original_group"):
                add(("original", r["original_group"]))
        else:
            add(("doc", r["evidence"]["source"]))
            add(("parent", r["lang"], r["parent_id"]))
            add(("title", words(r["target"])))
            add(("family", r["family"]))
        ts = token_sets[i]
        rare = sorted(ts, key=lambda t: (df[t], t))[:1 + len(ts) * 15 // 100]
        for j in {j for t in rare for j in inv[t]}:
            other = token_sets[j]
            if 100 * len(ts & other) >= 85 * len(ts | other):
                connect(i, j)
        for t in ts:
            inv[t].append(i)

    groups = defaultdict(list)
    for i, r in enumerate(rows):
        groups[root(i)].append(r)
    return groups.values()


def allocate(rows):
    panels = {s: [] for s in SPLITS}
    dropped = Counter()
    for group in components(rows):
        gid = digest("article-group-v2", *sorted(r["uid"] for r in group))
        sources = {r["origin"] for r in group}
        # Never move dev into fitting. Drop overlapping dev questions, including
        # a dev topic sharing only an unverified parent with a fitting question.
        if "train" in sources:
            keep, split = "train", "train"
        elif "validation" in sources:
            keep, split = "validation", "validation"
        elif "dev" in sources:
            keep, split = "dev", "test"
        else:
            bucket = int(digest("article-split-v2", gid)[:16], 16) % 100
            keep = "anchor"
            split = "train" if bucket < 70 else ("validation" if bucket < 85 else "test")
        for r in group:
            if r["origin"] != keep:
                dropped[r["origin"] + "_overlap"] += 1
            elif not r["gold"]:
                dropped[r["origin"] + "_no_evidence"] += 1
            elif "engine_words" in r and not 1 <= len(r["engine_words"]) <= 24:
                dropped[r["origin"] + "_length_limit"] += 1
            else:
                panels[split].append(dict(r, group=gid))
    return panels, dropped


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("data", type=Path)
    parser.add_argument("directory", type=Path)
    parser.add_argument("binary", type=Path)
    args = parser.parse_args()
    rows = [dict(r, uid=digest("article-query-v2", r["origin"], r["lang"], r["qid"]))
            for r in all_rows(args.data, args.directory)]
    lines = "".join(json.dumps(row["query"])+"\n" for row in rows)
    engine = subprocess.run([args.binary, "analyze"], text=True, input=lines,
                            stdout=subprocess.PIPE, check=True)
    for row, tokens in zip(rows, engine.stdout.splitlines(), strict=True):
        row["engine_words"] = json.loads(tokens)
    check(len({r["uid"] for r in rows}) == len(rows), "repeated task IDs")
    panels, dropped = allocate(rows)
    summary = {"dropped": dropped}
    used_groups, used_docs, used_queries = set(), set(), set()
    for split, rows in panels.items():
        rows.sort(key=lambda r: digest("article-order-v2", r["uid"]))
        groups = {r["group"] for r in rows}
        docs = {doc for r in rows for doc in r["gold"]}
        queries = {words(r["query"]) for r in rows}
        check(not (used_groups & groups or used_docs & docs or used_queries & queries), "split leakage")
        used_groups |= groups
        used_docs |= docs
        used_queries |= queries
        path = args.directory / (split + ".jsonl")
        write_rows(path, rows)
        summary[split] = dict(rows=len(rows), groups=len(groups), targets=len(docs),
            same_title_other_wiki=sum(bool(r.get("other_wiki")) for r in rows),
            kinds=Counter(r["lang"] + "-" + r["kind"] for r in rows),
            sha256=sha256(path.read_bytes()).hexdigest())
    text = json.dumps(summary, indent=2, sort_keys=True)
    (args.directory / "splits.json").write_text(text + "\n")
    print(text)


if __name__ == "__main__":
    main()
