"""Validation-only sensitivity check after observing sparse coverage for raw L2."""
import argparse
from pathlib import Path

from common import LANGUAGES, engine, metrics, queries, read, summarize, write

WEIGHTS = [0., .025, .05, .1, .15, .2, .3, .5, 1.]


def calibrate(root):
    config = read(root / "lexical.json")["configs"]["lexical"]
    observations = {w: {l: [] for l in LANGUAGES} for w in [*WEIGHTS, "raw"]}
    for lang in LANGUAGES:
        with engine(root, lang, "--l2", root / "bundle" / "l2-full.json") as rank:
            for q in queries(root, lang, "validation"):
                answer = rank(q["query"], runs=[config], rerank=True, features=True)
                run = answer["results"][0]
                model = run["reranked"][0]
                column = answer["schema"].index("l1_relative")
                l1 = {row["id"]: row["features"][column] for row in run["features"]}
                l2 = dict(zip(model["ids"], model["margins"], strict=True))
                for w, slices in observations.items():
                    if w == "raw":
                        ids = model["ids"]
                    elif w == 0.:
                        ids = run["ids"]
                    else:
                        ids = sorted(l1, key=lambda i: (-(l1[i] + w*l2[i]), i))
                    measures = metrics(q["labels"], ids)
                    known = [i for i in ids if i in q["labels"]]
                    measures["condensed_ndcg10"] = metrics(q["labels"], known)["ndcg10"]
                    slices[lang].append(measures)
    summary = {str(w): summarize(v) for w, v in observations.items()}
    best = max(WEIGHTS, key=lambda w: summary[str(w)]["macro"]["ndcg10"])
    checked = 0
    for lang in LANGUAGES:
        with engine(root, lang, "--l2", root / "bundle" / "l2-full.json") as rank:
            for q in queries(root, lang, "validation"):
                answer = rank(q["query"], runs=[config], rerank=True, features=True, blend=best)
                row = answer["results"][0]
                model = row["reranked"][0]
                column = answer["schema"].index("l1_relative")
                l1 = {r["id"]: r["features"][column] for r in row["features"]}
                l2 = dict(zip(model["ids"], model["margins"], strict=True))
                expected = sorted(l1, key=lambda i: (-(l1[i] + best*l2[i]), i))
                if row["blended"]["ids"] != expected:
                    raise ValueError("Rust and Python interpolation disagree")
                checked += 1
    print("Blended orders verified", checked)
    write(root / "blend.json", {"weight": best, "validation": summary})
    print("Validation", {w: tuple(round(row["macro"][k], 5) for k in
          ("ndcg10", "condensed_ndcg10", "judged10")) for w, row in summary.items()})
    print("Selected residual weight", best)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    calibrate(parser.parse_args().root)
