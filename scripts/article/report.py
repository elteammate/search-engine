"""Render the deterministic article tables from an evaluate.py aggregate, offline."""
import argparse
import json
from pathlib import Path

from collection import check

NAMES = {
    "bm25": "Merged BM25", "fields": "Field BM25", "early": "Fields + early",
    "learned": "Reranked", "half": "Half + early", "adaptive": "Adaptive + early",
    "depth4": "Query depth 4", "depth6": "Query depth 6", "depth7": "Query depth 7",
    "balanced4": "Cell depth 4", "balanced6": "Cell depth 6", "balanced7": "Cell depth 7",
    "tree_only": "Pure tree", "other_weights": "Opposite weights",
    "no_l1": "No explicit L1", "no_title": "No title", "no_body": "No body",
    "no_early": "No early", "no_language": "No language",
    "navigation": "Navigation only", "quarter": "Quarter sample",
}
GATES = {"or_rule": "At least one", "half": "Half", "matched_count": "Match count",
         "matched_recall": "Match recall"}
CELLS = ("en-alias", "fr-alias", "en-topical", "fr-topical", "en-title", "fr-title")


def table(headers, rows):
    def row(values):
        return "| " + " | ".join(map(str, values)) + " |"

    return "\n".join([row(headers), row(["---"] + ["---:"]*(len(headers)-1)), *map(row, rows)])


def num(x, digits=4):
    return "—" if x is None else f"{x:,.{digits}f}"


def change(estimate, digits=4):
    d, lo, hi = estimate
    return f"{d:+,.{digits}f} [{lo:+,.{digits}f}, {hi:+,.{digits}f}]"


def render(report):
    quality = report["quality"]
    paired = report["paired"]
    count = report["counts"]
    gates = report["gates"]
    p = report["pool"]
    check(p["queries"] == report["online_orders_verified"] == count["all"]["queries"], "order coverage")
    check(set(quality) == NAMES.keys(), "unexpected controls")
    check(sum(c["queries"] for c in report["by_length"].values()) == p["queries"], "length coverage")
    for key in (*CELLS, "all", "primary"):
        check(quality["early"][key]["r50"] == quality["learned"][key]["r50"], "candidate loss")
        for model, control in (("learned", "early"), ("fields", "bm25"), ("adaptive", "half")):
            delta = quality[model][key]["ndcg10"] - quality[control][key]["ndcg10"]
            check(abs(paired[key][f"{model}-{control}.ndcg10"][0] - delta) < 1.e-10,
                  "paired and marginal means disagree")

    result = [f"# Article {report['split']} results",
        "Exploratory article proxies on the combined index. A known link target or a "
        "current page containing a surviving positive passage earns credit. Other "
        "results have unknown relevance. See the [methods and coverage](../../docs/article-methods.md).",
        f"The Rust and offline model orders agree for {num(p['queries'], 0)} queries "
        f"and {num(p['candidates'], 0)} eligible pool rows. The cap is 50 distinct articles. "
        "An absent target stays in the denominator. An empty list scores zero.",
        table(("Slice", "Queries", "Groups", "Target occurrences", "Collision probes"),
              ([k, *[num(count[k][m], 0) for m in ("queries", "groups", "targets", "collision_probes")]]
               for k in (*CELLS, "all"))),
        "## Ranking",
        "Primary weights the two languages and the two harder tasks equally. "
        "Pooled averages over all queries including known titles. "
        "RR is reciprocal rank, R is observed recall. The half and adaptive rows "
        "apply a different admission rule before the same early score.",
        table(("Method", "Primary nDCG@10", "RR@10", "R@10", "R@50", "Top 1", "Pooled nDCG@10"),
              ([NAMES[key], *[num(quality[key]["primary"][m]) for m in
                 ("ndcg10", "rr10", "r10", "r50", "first")], num(quality[key]["all"]["ndcg10"])]
               for key in NAMES)),
        "Query and cell refer to the two training weight schemes. Each depth and scheme "
        "uses its own validation mixing weights. Opposite weights switches only the "
        "training weights at the chosen depth and mixture. Feature ablations, "
        "the navigation-only fit and the quarter sample share the chosen full model's "
        "settings. Each sees the same 50 rows. A feature can still affect pool membership "
        "or the explicit lexical mix after its tree inputs are dropped.",
        "### Observed nDCG@10 by task and language",
        table(("Method", *CELLS),
              ([NAMES[key], *[num(quality[key][s]["ndcg10"]) for s in CELLS]] for key in NAMES)),
        "### Retrieval and final order",
        table(("Slice", "Merged R@50", "Fields R@50", "Early R@50", "Early R@10",
               "Reranked R@10", "Reranked RR@10"),
              ([s, *[num(quality[m][s]["r50"]) for m in ("bm25", "fields", "early")],
                num(quality["early"][s]["r10"]), num(quality["learned"][s]["r10"]),
                num(quality["learned"][s]["rr10"])] for s in CELLS)),
        "### Where known targets fall out",
        "Each query counts once. No overlap means no known target shares a query word. "
        "Outside pool means a target shares a word but none reached the early top 50. "
        "The remaining columns require at least one target in that pool and count "
        "whether either order places a target in the top ten. Missing judgments "
        "can make observed coverage look low.",
        table(("Slice", "No overlap", "Outside pool", "Neither at 10", "Reranker only",
               "Early only", "Both at 10"),
              ([s, *[num(report["miss_counts"][s][m],0) for m in
                  ("no_overlap","outside_pool","below_both","promoted","demoted","both")]]
               for s in (*CELLS, "all"))),
        "## Paired differences",
        "Each cell shows the first method minus the second and a 95% percentile interval. "
        f"Resampling uses {num(report['replicates'],0)} paired draws of connected groups "
        f"with seed {report['seed']}. Intervals condition on these labels, the fitted models "
        "and the split. There is no correction for multiple comparisons.",
        table(("Comparison", "Primary Δ nDCG@10", "Δ RR@10", "Δ R@10", "Δ R@50"),
              ([NAMES[a]+" vs "+NAMES[b], *[change(paired["primary"][a+"-"+b+"."+m])
                  for m in ("ndcg10", "rr10", "r10", "r50")]]
               for a,b in (("fields","bm25"), ("early","fields"), ("learned","early"),
                           ("learned","bm25"), ("adaptive","half"), ("learned","depth4"),
                           ("learned","tree_only")))),
        table(("Slice", "Reranked vs early nDCG@10", "Δ RR@10", "Δ R@10"),
              ([s, *[change(paired[s]["learned-early."+m]) for m in ("ndcg10","rr10","r10")]]
               for s in (*CELLS, "alias", "topical", "title", "all"))),
        table(("Slice", "Fields vs merged Δ R@50", "Early vs fields Δ R@50",
               "Reranked vs merged Δ nDCG@10"),
              ([s, *[change(paired[s][m]) for m in
                  ("fields-bm25.r50", "early-fields.r50", "learned-bm25.ndcg10")]] for s in CELLS)),
        table(("Full fit vs control", "Primary Δ nDCG@10", "Alias Δ", "Topical Δ"),
              ([NAMES[m], *[change(paired[s]["learned-"+m+".ndcg10"])
                            for s in ("primary","alias","topical")]]
               for m in ("other_weights","no_l1","no_title","no_body","no_early","no_language","navigation","quarter"))),
        "## L0 minimum-match tradeoff",
        "Count and recall matching use validation offsets. Counts are mean eligible pages "
        "before the article cap, measured from complete match histograms. The online "
        "adaptive policy uses the count-matched setting. The other offset is diagnostic.",
        table(("Rule", "Primary required words", "Mean admitted", "Admission recall",
               "Admitted Δ vs half", "Recall Δ vs half"),
              ([name, num(gates[k]["primary"]["min_words"], 2), num(gates[k]["primary"]["admitted"], 0),
                num(gates[k]["primary"]["admission_recall"]),
                *([change(paired["primary"][k+"-half.admitted"], 0),
                   change(paired["primary"][k+"-half.admission_recall"])] if k.startswith("matched_")
                  else ["—","—"])] for k,name in GATES.items())),
        table(("Slice", "Half admitted", "Adaptive admitted", "Half recall", "Adaptive recall",
               "Half R@50", "Adaptive R@50"),
              ([s, *[num(gates[k][s]["admitted"], 0) for k in ("half","matched_count")],
                *[num(gates[k][s]["admission_recall"]) for k in ("half","matched_count")],
                *[num(quality[k][s]["r50"]) for k in ("half","adaptive")]] for s in CELLS)),
        "The next table is query-weighted including title controls. Changed counts queries "
        "with a different minimum from half.",
        table(("Distinct words", "Queries", "Changed", "Half admitted", "Adaptive admitted",
               "Half recall", "Adaptive recall"),
              ([k, row["queries"], row["matched_count"]["changed_from_half"],
                *[num(row[m]["admitted"], 0) for m in ("half","matched_count")],
                *[num(row[m]["admission_recall"]) for m in ("half","matched_count")]]
               for k,row in report["by_length"].items())),
        "## Languages and title collisions",
        "Same wiki measures agreement with the source of the task. Mixed measures lists "
        "showing both editions. Both, other and either count hits at 10 only among tasks "
        "with an independently resolved same-title alternative in the other wiki. "
        "A shared spelling does not establish a shared entity.",
        table(("Slice and order", "Same wiki at 1", "Same wiki share at 10", "Mixed at 10",
               "Both", "Other", "Either"),
              ([s+" "+NAMES[k], *[num(quality[k][s][m]) for m in
                ("same_wiki_at1","same_wiki10","mixed10","both10","alt10","either10")]]
               for s in (*CELLS, "all") for k in ("early","learned"))),
        "## Reproduction identifiers",
        "The [replay commands](../../docs/article-reproduction.md) define the ordering, "
        "padding and feature representation for each digest.",
        table(("Input", "SHA-256"),
              (["Panel", p["panel_sha256"]], ["L1 ID matrix", p["ids_sha256"]],
               ["Feature matrices", p["features_sha256"]],
               ["Reranked ID matrix", report["online_ids_sha256"]["learned"]]))]
    return "\n\n".join(result) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    print(render(json.loads(args.report.read_text())), end="")
