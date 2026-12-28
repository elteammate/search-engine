"""Verified MonoForest report for the original shared-index minimum-match policy."""
import argparse
from collections import Counter, defaultdict
from math import fsum
import json
from pathlib import Path
import subprocess

import numpy as np

from gate import Gate, minimum, output_directory, save
from polynomial import condition, require, serialize
from verify import inspect
from collection import digest, documents


def distance(raw, n, offset):
    """Distance in unrounded word counts to the nearest change of minimum."""
    return min((abs((raw+offset)*n - (k + .5)) for k in range(1, n)), default=None)


def states(val, adaptive, minima):
    for i, (task, response) in enumerate(adaptive):
        ranks = {h["id"]: r for r, h in enumerate(response["hits"], 1)}
        original = val.ids[i].tolist()
        for doc, m in zip(task["gold"], val.probes[i], strict=True):
            missed = doc not in ranks
            category = ("no_overlap" if m == 0 else "quorum_reject" if m < minima[i]
                        else "admitted_below_50" if missed else "returned")
            yield dict(row=i, doc=doc, matched=m, category=category,
                       or_rank=original.index(doc)+1 if doc in original else None,
                       adaptive_rank=ranks.get(doc))


def breakdown(val, items, k):
    groups = defaultdict(set)
    for i, t in enumerate(val.tasks):
        n = val.terms[i]
        length = "1" if n == 1 else "2" if n == 2 else "3-5" if n <= 5 else "6-24"
        for label in ("all", t["lang"], t["kind"], length, t["lang"]+"-"+length,
                      t["lang"]+"-"+t["kind"]):
            groups[label].add(i)
    out = {}
    for name, indices in groups.items():
        ii = sorted(indices)
        rows = [r for r in items if r["row"] in indices]
        counts = Counter(r["category"] for r in rows)
        histogram = Counter(k[ii].tolist())
        work = [int(val.hist[i, k[i]:].sum()) for i in ii]
        out[name] = dict(queries=len(ii), groups=len({val.tasks[i]["group"] for i in ii}),
                         targets=len(rows), classes=counts, minima=histogram,
                         mean_minimum=float(k[ii].mean()), mean_admitted=float(np.mean(work)),
                         gate_recall=float(np.mean([np.mean(np.array(val.probes[i]) >= k[i]) for i in ii])),
                         differs_from_half=int(np.sum(k[ii] != (val.terms[ii]+1)//2)),
                         or_top50_rejected=sum(bool(r["or_rank"]) and r["category"] == "quorum_reject"
                                               for r in rows))
    return out


def support(gate, val, fired, raw, k):
    names = gate.export["schema"]
    ids, g = np.unique([t["group"] for t in val.tasks], return_inverse=True)
    seen = np.zeros((len(ids), fired.shape[1]), dtype=bool)
    for i, group in enumerate(g):
        seen[group] |= fired[i]
    features = dict.fromkeys(names, 0.)
    counts = fired.sum(axis=0)
    group_counts = seen.sum(axis=0)
    rows = []
    for i, (key, coeff) in enumerate(gate.coefficients.items()):
        avg = coeff*float(counts[i])/len(fired)
        for j, _ in key:  # Equation 8 counts the whole active interaction for each constituent.
            features[names[j]] += avg
        if key:
            changed = minimum(raw-coeff, val.terms, gate.offset) != k
            rows.append(dict(condition=condition(key, names), degree=len(key),
                             active=int(counts[i]), groups=int(group_counts[i]),
                             when_active=coeff, signed_mean=avg, contribution_to_word_count=float(
                                 coeff * val.terms[fired[:, i]].sum()/len(fired)),
                             different_k_if_omitted=int(np.sum(changed & fired[:, i]))))
    rows.sort(key=lambda r: -abs(r["signed_mean"]))
    selected = []
    for degree in (1, 2, 3):
        for sign in (1, -1):
            selected += [r for r in rows if r["degree"] == degree
                         and r["groups"] >= 100 and r["when_active"] * sign > 0][:2]
    return rows, dict(conditions=selected, inactive=sum(r["active"] == 0 for r in rows),
                      degree=Counter(r["degree"] for r in rows), equation8_validation=features)


def examples(val, items, k, raw, offset):
    """Choose distinct validation groups by structural criteria, never by system score."""
    selected, used = [], set()
    n = val.terms
    gaps = [distance(z, int(w), offset) for z, w in zip(raw, n, strict=True)]

    def take(label, eligible, priority):
        choices = [(priority(i), digest(label, val.tasks[i]["uid"], r["doc"]), r)
                   for r in items for i in (r["row"],)
                   if val.tasks[i]["group"] not in used and eligible(i, r)]
        if choices:
            r = min(choices)[-1]
            used.add(val.tasks[r["row"]]["group"])
            selected.append(dict(reason=label, **r))

    reject = "quorum_reject"
    take("lost_from_or_pool", lambda i, r: r["category"] == reject and r["or_rank"], lambda i: 0)
    for lang in ("en", "fr"):
        take(lang+"_rejected", lambda i, r: r["category"] == reject and val.tasks[i]["lang"] == lang,
             lambda i: gaps[i])
        take(lang+"_topical_loss", lambda i, r: r["category"] == reject and r["or_rank"]
             and val.tasks[i]["kind"] == "topical" and val.tasks[i]["lang"] == lang,
             lambda i: gaps[i])
    for side in ("just_above", "just_below"):
        def eligible(i, r):
            v = (raw[i]+offset) * n[i]
            if side == "just_above":
                return k[i] > 1 and v >= k[i]-.5 and v < k[i]
            return k[i] < n[i] and k[i] <= v < k[i]+.5
        take(side, eligible, lambda i: gaps[i])
    take("high", lambda i, r: r["category"] == "returned", lambda i: (-k[i], -k[i]/n[i]))
    take("low", lambda i, r: r["category"] == "returned" and n[i] >= 4,
         lambda i: (k[i]/n[i], raw[i]))
    take("just_admitted", lambda i, r: r["category"] == "returned" and r["matched"] == k[i] > 1,
         lambda i: gaps[i])
    for kind in ("no_overlap", "admitted_below_50"):
        take(kind, lambda i, r: r["category"] == kind, lambda i: 0)
    return selected, [g for g in gaps if g is not None]


def tokens(binary, text):
    # Split only at ASCII whitespace, keeping the public analyzer's input byte limit.
    parts = []
    for line in text.split("\n"):
        while len(line.encode()) > 2048:
            cut = line.rfind(" ", 0, 512)
            require(cut > 0, "no word boundary in long token")
            parts.append(line[:cut])
            line = line[cut+1:]
        parts.append(line)
    lines = "".join(json.dumps(s)+"\n" for s in parts)
    out = subprocess.check_output([binary, "analyze"], input=lines, text=True)
    return {word for row in out.splitlines() for word in json.loads(row)}


def evidence(gate, val, chosen, fired, raw, minima, adaptive):
    snap = gate.root/"articles-v2"
    docs = {r["id"]: r for r in documents(gate.binary, snap, (e["doc"] for e in chosen))}
    requests = [dict(query=val.tasks[r["row"]]["query"], quorum="adaptive", limit=50)
                for r in chosen]
    inputs = "".join(json.dumps(r)+"\n" for r in requests)
    online = subprocess.check_output([gate.binary, "search", snap, "--model", gate.model_dir],
                                     input=inputs, text=True)
    out = []
    for item, line in zip(chosen, online.splitlines(), strict=True):
        row = json.loads(line)
        i = item["row"]
        t = val.tasks[i]
        doc = docs[item["doc"]]
        meta = doc["metadata"]
        require(meta["source_wiki"] == t["lang"]+"wiki", "edition mismatch")
        actual = tokens(gate.binary, doc["title"]+"\n"+doc["text"])
        matches = [w for w in row["terms"] if w in actual]
        require(len(matches) == item["matched"], "target overlap differs from full forward record")
        require(row["stats"]["minimum_match"] == minima[i] and
                [(h["id"], h["score"]) for h in row["hits"]] ==
                [(h["id"], h["score"]) for h in adaptive[i][1]["hits"]], "live replay drift")
        n = int(val.terms[i])
        active = [(v, condition(key, gate.export["schema"]))
                  for (key, v), on in zip(gate.coefficients.items(), fired[i], strict=True)
                  if key and on]
        total = fsum(v for v, _ in active)
        require(abs(total + gate.coefficients[()] - raw[i]) < 1.e-12, "incomplete explanation")
        outside = sorted(active, key=lambda t: -abs(t[0]))[:4]
        out.append(dict(**item, uid=t["uid"], group=t["group"], task=t["kind"], query=t["query"],
                        wiki=meta["source_wiki"], page=meta["source_page_id"], title=doc["title"],
                        revision=meta["revision_id"], matched_terms=matches,
                        words=n, raw=float(raw[i]), before_rounding=float((raw[i]+gate.offset)*n),
                        minimum=int(minima[i]), distance_to_change=distance(raw[i], n, gate.offset),
                        active_terms=len(active), largest_terms=outside,
                        remainder=total-fsum(v for v, _ in outside)))
    return out


def check_rejections(gate, val, cases, adaptive):
    """Separate gate exclusion from top-50 truncation at the same lexical scores.

    The matched-count control uses hindsight about a particular target.
    It is a diagnostic, never a candidate admission policy.
    """
    probes = set()
    for r in cases:
        i, m, k = r["row"], r["matched"], r["minimum"]
        require(0 < m < k, "expected a rejection with positive overlap")
        probes.update((i, n) for n in (1, m, k-1, k))
    requests = [dict(query=val.tasks[i]["query"], minimum_match=n, ranking="early", limit=50)
                for i, n in sorted(probes)]
    payload = "".join(json.dumps(req)+"\n" for req in requests)
    output = subprocess.check_output([gate.binary, "search", gate.root/"articles-v2"],
                                     text=True, input=payload)
    pools = {}
    for (i, n), line in zip(sorted(probes), output.splitlines(), strict=True):
        resp = json.loads(line)
        stats, hits = resp["stats"], resp["hits"]
        work = int(val.hist[i, n:].sum())
        require(stats["minimum_match"] == n and stats["scored"] == work
                and len(hits) == min(work, 50), "unexpected fixed-minimum work or pool size")
        order = [h["id"] for h in hits]
        if n == 1:
            require(order == val.ids[i, val.valid[i]].tolist(), "original any-word pool changed")
        if n == adaptive[i][1]["stats"]["minimum_match"]:
            def signature(rows):
                return [(h["id"], h["score"].hex()) for h in rows]
            require(signature(hits) == signature(adaptive[i][1]["hits"]),
                    "fixed and adaptive runs differ at the same minimum")
        pools[i, n] = {h["id"]: j for j, h in enumerate(hits, 1)}
    results = []
    for r in sorted(cases, key=lambda r: (r["row"], r["doc"])):
        i, doc, m, k = r["row"], r["doc"], r["matched"], r["minimum"]
        entry = {key: r[key] for key in ("uid", "group", "task", "query", "doc", "wiki", "page",
                                         "revision", "title", "words", "matched_terms", "matched",
                                         "raw", "before_rounding", "minimum", "or_rank")}
        require(doc not in pools[i, k] and pools[i, 1].get(doc) == r["or_rank"],
                "unexpected target rank")
        results.append(dict(entry, one_less_rank=pools[i, k-1].get(doc),
                            at_overlap_rank=pools[i, m].get(doc)))
    return dict(probes=len(probes), targets=len(results), cases=results)


def run(root, binary, out, all_rejections=False):
    gate = Gate.load(root, binary)
    val = gate.pool("validation")
    fired, raw, k, adaptive = inspect(gate, val)
    items = list(states(val, adaptive, k))
    rows, terms = support(gate, val, fired, raw, k)
    chosen, gaps = examples(val, items, k, raw, gate.offset)
    if all_rejections:
        selected = {(r["row"], r["doc"]) for r in chosen}
        extra = [r for r in items if r["category"] == "quorum_reject"
                 and (r["row"], r["doc"]) not in selected]
    else:
        extra = []
    checked = evidence(gate, val, chosen+extra, fired, raw, k, adaptive)
    report = dict(parity=gate.parity, terms=terms, counts=breakdown(val, items, k),
                  boundaries=dict(closest=min(gaps), within_01=sum(1 for g in gaps if g < .01),
                                  multiword=len(gaps)), examples=checked[:len(chosen)])
    if all_rejections:
        cases = [r for r in checked if r["category"] == "quorum_reject"]
        require(len(cases) == report["counts"]["all"]["classes"].get("quorum_reject", 0),
                "incomplete rejection coverage")
        verified = check_rejections(gate, val, cases, adaptive)
    output_directory(out, exist_ok=True)
    save(out/"polynomial.json", serialize(gate.coefficients, gate.export["schema"]))
    save(out/"support.json", rows)
    save(out/"validation.json", report)
    # Keep the small worked examples checkable with just the exported
    # tree file. Do not export the train or validation feature matrices.
    vectors = {r["uid"]: val.q[r["row"]].tolist() for r in report["examples"]}
    save(out/"vectors.json", dict(schema=gate.export["schema"], vectors=vectors))
    if all_rejections:
        save(out/"rejections.json", verified)
    print(json.dumps(dict(parity=gate.parity, counts=report["counts"]["all"],
                          examples=len(chosen), boundaries=report["boundaries"])))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("root", "binary", "out"):
        parser.add_argument(name, type=Path)
    parser.add_argument("--all-rejections", action="store_true",
                        help="also replay every known positive with nonzero overlap below quorum")
    run(**vars(parser.parse_args()))
