"""Export small review tables from the frozen quality run and a paired latency trial."""
import argparse
import csv
import gzip
import json
from collections import defaultdict
from pathlib import Path
from statistics import fmean

from ranking.common import LANGUAGES, checksum, output_directory, read
from ranking.prepare import digest

SLICES = ("macro", *LANGUAGES)


def table(path, records):
    rows = list(records)
    columns = list(dict.fromkeys(k for row in rows for k in row))
    with path.open("x", encoding="utf-8", newline="") as f:
        writer = csv.DictWriter(f, columns, delimiter="\t", lineterminator="\n", restval="NA")
        writer.writeheader()
        for row in rows:
            writer.writerow({k: format(v, ".9g") if isinstance(v, float) else v
                             for k, v in row.items() if v is not None})


def quality(root, dest):
    for split in ("validation", "test"):
        folder = root / f"assessment-{split}"
        stats = read(folder / "metrics.json")
        if checksum(folder / "orders.jsonl.gz") != stats["orders_sha256"]:
            raise ValueError("order file changed")
        table(dest / f"{split}.tsv", (dict(method=m, language=lang, **data[lang])
              for m, data in stats["methods"].items() for lang in SLICES))
    table(dest / "paired.tsv", (
        dict(a=v["a"], b=v["b"], metric=v["metric"], primary=int(v["primary"]), language=lang,
             delta=v[lang]["delta"], lo=v[lang]["ci95"][0], hi=v[lang]["ci95"][1],
             wins=v[lang]["wtl"][0], ties=v[lang]["wtl"][1], losses=v[lang]["wtl"][2],
             p=v.get("p") if lang == "macro" else None, holm_p=v.get("holm_p") if lang == "macro" else None)
        for v in stats["paired"] for lang in SLICES))
    table(dest / "length.tsv", (
        dict(language=lang, distinct_words=band, n=v["n"], method=method, **metrics)
        for lang, bands in stats["lengths"].items() for band, v in bands.items()
        for method, metrics in v.items() if method != "n"))
    titles = read(root / "assessment-test" / "known.json")
    table(dest / "known.tsv", (
        dict(language=lang, kind=kind, method=method, used=v["used"], eligible=v["eligible"],
             excluded_ambiguous=v["ambiguous"], **measures)
        for lang, tasks in titles.items() for kind, v in tasks.items() for method, measures in v["results"].items()))
    grid = read(root / "lexical.json")
    table(dest / "lexical-grid.tsv", (
        dict(stage=stage, candidate=name, **stats["macro"]) for stage in ("body", "fields", "proximity")
        for name, stats in grid[stage].items()))


def latency(root, timings, dest):
    versions = ("before", "cache", "prefix", "rows", "tiled")
    reports = {name: read(timings / f"metrics-{name}.json") for name in versions}
    final = reports["tiled"]
    if final["reference_binary"] != reports["before"]["binary"]:
        raise ValueError("wrong pre-optimization build")
    table(dest / "latency.tsv", (
        dict(build=v, language=lang, method=m, p50=t["client"][0], p95=t["client"][1],
             p99=t["client"][2], **{key+"_p50": times[0] for key, times in t.items() if key != "client"})
        for v, data in reports.items() for lang, group in data["metrics_ms"].items()
        for m, t in group.items()))
    table(dest / "latency-paired.tsv", (
        dict(contrast=name, percentile=key, delta=delta, lo=lo, hi=hi)
        for name, comparison in final["paired_client_ms"].items() for key, (delta, lo, hi) in comparison.items()))
    trial = read(timings / "pin-tiled.json")
    if trial["binary"] != read(root / "freeze.json")["protocol"]["web_ui"]:
        raise ValueError("timings must come from the frozen web-ui")
    # A retrospective, common service deadline on validation. It cannot be
    # used for selecting the frozen models. Missed deadlines get zero gain.
    scores, samples = {}, defaultdict(list)
    for row in trial["rows"]:
        key = row["lang"], row["qid"], row["method"]
        samples[key].append(row["client_ns"] / 1e6)
    with gzip.open(root / "assessment-validation" / "orders.jsonl.gz") as logs:
        for line in logs:
            q = json.loads(line)
            for m in trial["methods"]:
                key = q["lang"], q["qid"], m
                if key not in samples:
                    continue
                name = {"blend": "blend_full", "l2": "l2_full"}.get(m, m)
                run = q["runs"][name]
                stats = q["scores"][name]
                base = q["scores"][run.get("parent", name)]
                lexical = q["scores"]["lexical"]
                consumed, admitted, matched = [base["returned"], 0], base.get("admitted"), lexical["admitted"]
                if m == "dense":
                    consumed, matched = [0, base["returned"]], None
                if m.startswith("union"):
                    consumed = [base["lexical_used"], base["dense_used"]]
                    admitted = lexical["admitted"]
                results = list(zip(run["ids"][:10], run["scores"][:10], strict=True))
                sig = digest("latency-page-v1", results, stats["returned"], consumed, admitted, matched)
                if trial["signatures"]["/".join(key)] != sig:
                    raise ValueError(f"timed page differs from the offline run for {key}")
                scores[key] = stats["ndcg10"]
    rows = []
    for method in trial["methods"]:
        for ms in (5, 10):
            subset = {k: v for k, v in samples.items() if k[2] == method}
            if len(subset) != len(LANGUAGES) * trial["groups_per_language"]:
                raise ValueError("missing latency groups")
            if any(len(v) != trial["rounds"] for v in subset.values()):
                raise ValueError("missing repeats")
            rows.append(dict(method=method, deadline_ms=ms, queries=len(subset),
                             timely=fmean(t <= ms for times in subset.values() for t in times),
                             ndcg10=fmean(scores[k] for k in subset),
                             timed_ndcg10=fmean(scores[k] if t <= ms else 0.
                                                for k, times in subset.items() for t in times)))
    table(dest / "deadlines-validation.tsv", rows)


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("root", type=Path)
    cli.add_argument("timings", type=Path)
    cli.add_argument("output", type=Path)
    args = cli.parse_args()
    output_directory(args.output)
    quality(args.root, args.output)
    latency(args.root, args.timings, args.output)
