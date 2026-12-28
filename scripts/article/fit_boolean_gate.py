"""Fit shallow Boolean gate candidates from a verified graded campaign.

This is separate from the full article reranker. No rank, TF/position, body-only,
or forward-title features enter the shallow gate. Choose a model by judged
validation recall before any test replay. The count-only variant is particularly
small to compile: query constants plus any-word count, title count and rarest.
"""
import argparse
from collections import Counter, defaultdict
import json
import math
from pathlib import Path
import sys
import time

import catboost as cb
import numpy as np

REPO = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO / "scripts"))
from ranking.trees import export
from quorum.polynomial import compare_coefficients, expand, native_terms, serialize, value

SCHEMA = [
    "query_words", "query_idf", "query_max_idf", "coverage_words",
    "coverage_fraction", "coverage_idf_fraction", "coverage_rarest",
    "title_hits", "title_idf_fraction",
]
P_REL = np.array([0., .07, .14, .41, .61])
BASE = dict(learning_rate=.12, l2_leaf_reg=3., border_count=24,
            random_strength=0., random_seed=4123, bootstrap_type="No",
            thread_count=2, verbose=False, allow_writing_files=False)
GRID = [
    ("full", {}, [(2,32),(3,32),(3,64),(4,64)]),
    ("mono", {"monotone_constraints":[0,0,0,1,1,1,1,1,1]}, [(2,32),(3,64),(4,64)]),
    ("count", {"ignored_features":[5,8]}, [(2,32),(3,64),(4,64)]),
    ("mono-count", {"ignored_features":[5,8],"monotone_constraints":[0,0,0,1,1,0,1,1,0]}, [(2,32),(3,64),(4,64)]),
]


def write(path, obj):
    with path.open("x") as f:
        json.dump(obj, f, indent=2, allow_nan=False)
        f.write("\n")


def load(path):
    names = json.load(open(REPO/"experiments/article-v2/features.json"))["article"]
    cols = [names.index(s) for s in SCHEMA]
    rows = defaultdict(lambda:([],[],[],set()))
    for line in path.open():
        r = json.loads(line)
        if r["split"] not in ("train","validation") or type(r["grade"]) is not int:
            continue
        x, y, q, groups = rows[r["split"]]
        x.append([r["features"][i] for i in cols])
        y.append(r["grade"]); q.append(r["query_id"]); groups.add(r["group"])
    assert not set(rows["train"][2]) & set(rows["validation"][2])
    assert not rows["train"][3] & rows["validation"][3]
    return {k:(np.asarray(x,np.float32), np.asarray(y), q)
            for k,(x,y,q,_) in rows.items()}


def evaluate(score, grade, cutoff):
    keep=score>=cutoff
    return dict(threshold=float(cutoff), retained=float(keep.mean()),
                grade2plus_recall=float(keep[grade>=2].mean()),
                grade4_recall=float(keep[grade==4].mean()))


def cutoff(score, grade):
    useful=np.sort(score[grade>=2]); essential=np.sort(score[grade==4])
    return min(useful[math.floor(.02*len(useful))], essential[math.floor(.01*len(essential))])


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument("--campaign", type=Path, required=True,
                   help="verified evaluation directory containing combined-labels.jsonl")
    p.add_argument("--output", type=Path, required=True, help="fresh output directory")
    p.add_argument("--threshold",type=float,help="override the judged-validation cutoff only after real-index validation")
    p.add_argument("--clauses",type=int,default=32)
    a=p.parse_args()
    if a.threshold is not None and not math.isfinite(a.threshold):
        p.error("expected a finite threshold")
    if not 1<=a.clauses<=128:p.error("clause count must be 1..128")
    verification=json.load(open(a.campaign/"verification.json"))
    assert verification["complete"]
    assert json.load(open(a.campaign/"combined-counts.json"))["train"]>0
    a.output.mkdir(exist_ok=False,parents=True)
    data=load(a.campaign/"combined-labels.jsonl")
    x,g,q=data["train"]; vx,vg,vq=data["validation"]
    counts=Counter(q);w=np.array([1/counts[i] for i in q]);w/=w.mean()
    pool=cb.Pool(x,label=P_REL[g],weight=w,feature_names=SCHEMA,thread_count=2)
    results=[]
    for scheme,kwargs,settings in GRID:
        for depth,iterations in settings:
            name=f"{scheme}-d{depth}-i{iterations}"
            start=time.monotonic()
            model=cb.CatBoostRegressor(depth=depth,iterations=iterations,**BASE,**kwargs)
            model.fit(pool)
            model.save_model(str(a.output/(name+".cbm")))
            score=model.predict(vx,thread_count=1)
            row=dict(name=name,depth=depth,iterations=iterations,
                     seconds=time.monotonic()-start,
                     **evaluate(score,vg,cutoff(score,vg)))
            results.append(row)
    winner=min(results,key=lambda r:(r["retained"],r["depth"]*r["iterations"],r["name"]))
    selected=a.threshold if a.threshold is not None else winner["threshold"]
    write(a.output/"validation.json",results)
    write(a.output/"selection.json",dict(winner=winner,installed_threshold=selected,
          clause_cap=a.clauses,training_labels=len(x),training_queries=len(set(q)),
          validation_labels=len(vx),validation_queries=len(set(vq)),
          criterion="minimize retained judged validation rows subject to >=98% grade >=2 recall and >=99% grade 4 recall; tie smaller tree count*depth."))
    model=cb.CatBoostRegressor().load_model(str(a.output/(winner["name"]+".cbm")))
    export(model,SCHEMA,a.output/"boolean-gate.json")
    write(a.output/"boolean-settings.json",dict(threshold=selected,max_clauses=a.clauses))
    tree=json.load(open(a.output/"boolean-gate.json"));poly=expand(tree)
    pred=model.predict(vx[:1000],thread_count=1)
    err=float(np.max(np.abs(pred-np.array([value(poly,f) for f in vx[:1000]]))))
    assert err<1e-9
    write(a.output/"monoforest.json",serialize(poly,SCHEMA))
    write(a.output/"parity.json",dict(max_prediction_delta=err,**compare_coefficients(native_terms(model),poly)))
    print(json.dumps(winner,indent=2))


if __name__=="__main__":
    main()
