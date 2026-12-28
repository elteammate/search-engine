"""Choose a simple L1 control on validation only. Keep each ablation."""
import argparse
from pathlib import Path

from common import LANGUAGES, engine, metrics, queries, summarize, write


def compare(root, configs):
    results = {name: {lang: [] for lang in LANGUAGES} for name in configs}
    for lang in LANGUAGES:
        with engine(root, lang) as rank:
            for q in queries(root, lang, "validation"):
                runs = rank(q["query"], runs=list(configs.values()))["results"]
                for key, run in zip(configs, runs, strict=True):
                    results[key][lang].append(metrics(q["labels"], run["ids"]))
    summary = {name: summarize(sets) for name, sets in results.items()}
    winner = max(configs, key=lambda name: summary[name]["macro"]["ndcg10"])
    print("Validation winner", winner, round(summary[winner]["macro"]["ndcg10"], 5), flush=True)
    return winner, summary


def tune(root):
    body = {"title_weight": 0.0}
    grid = {"untuned": body}
    for k1 in (0.6, 1.2, 1.8):
        for b in (0., 0.5, 0.75, 1.):
            if (k1, b) != (1.2, 0.75):
                grid[f"k{k1}-b{b}"] = dict(body, k1=k1, b=b)
    key, body_results = compare(root, grid)
    tuned = grid[key]
    fields = {f"title{w}": dict(tuned, title_weight=w) for w in (0.5, 1., 2., 4.)}
    key, field_results = compare(root, fields)
    weighted = fields[key]
    proximity = {f"phrase{p}-window{w}": dict(weighted, phrase_weight=p, window_weight=w)
                 for p, w in [(0., 0.), (1., 0.), (0., 1.), (1., 1.), (2., 2.), (4., 4.)]}
    key, prox_results = compare(root, proximity)
    baselines = {
        "count": {"order": "matched_terms"},
        "body": body,
        "body_tuned": tuned,
        "title": dict(tuned, body_weight=0., title_weight=1.),
        "fields": weighted,
        "phrase": proximity["phrase1.0-window0.0"],
        "window": proximity["phrase0.0-window1.0"],
        "lexical": proximity[key],
    }
    write(root / "lexical.json", {"configs": baselines, "body": body_results,
                                 "fields": field_results, "proximity": prox_results})
    print("Selected", baselines["lexical"])


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("root", type=Path)
    tune(cli.parse_args().root)
