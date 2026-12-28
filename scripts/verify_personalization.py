#!/usr/bin/env python3
"""Offline parity of actual inspected features/margins against the original pilots.

Pass saved real-query inspection JSON directory (baseline, request, history,
query_only, categories). The prior target clicks in this fixture are synthetic
test inputs only; the browser never derives clicks from result/target labels.
"""
import argparse, collections, json, math, pathlib, re, sys, unicodedata
import numpy as np
from catboost import CatBoostRanker

ap = argparse.ArgumentParser(description=__doc__)
ap.add_argument('verification', type=pathlib.Path)
ap.add_argument('--query-pilot', type=pathlib.Path, required=True)
ap.add_argument('--category-pilot', type=pathlib.Path, required=True)
args = ap.parse_args()
sys.path.insert(0, str(args.category_pilot))
from category_profile import Profile

read = lambda name: json.loads((args.verification / (name+'.json')).read_text())
base, history, request = read('baseline'),read('history'),read('request')
needed = {h['id'] for h in base['hits']} | {c['doc_id'] for c in history['clicks']}
catmap = {}
for f in args.category_pilot.glob('categories-*.jsonl'):
    for line in f.open():
        item = json.loads(line)
        if item['id'] in needed: catmap[item['id']] = item['categories']
assert catmap.keys() == needed
df = json.loads((args.category_pilot/'category-df.json').read_text())

def tok(t):
    return set(re.findall(r'[^\W_]+',unicodedata.normalize('NFKC',t).casefold()))
def overlap(a,b): return len(a&b)/max(1,len(a|b))
FR=set('le la les des du de en pour avec dans un une quel quels quelle quelles pourquoi comment est sont au aux et sur qui quoi où quand'.split())
EN=set('the of in for with what who where when why how is are and on to a an from was were'.split())
def lang(q):
    a,b=len(q&EN),len(q&FR)
    return (a-b)/(1+a+b)
q = tok(request['query'])
prior = sorted(history['queries'],key=lambda p:-p['age_seconds'])
p=collections.Counter(); qweights=[]; lw=wtotal=0.
for prev in prior:
    w=math.exp(-prev['age_seconds']/180); qt=tok(prev['query'])
    for t in qt:p[t]+=w/max(1,len(qt))
    qweights.append((overlap(q,qt),w)); lw+=w*lang(qt); wtotal+=w
lastq=tok(prior[-1]['query'])
delay=math.log1p(prior[-1]['age_seconds'])
cont=sum(x*w for x,w in qweights)/max(wtotal,1e-9)
overlapmax=max(x for x,w in qweights)
profile=Profile(lambda c:min(8.,math.log1p(df['train_docs']/(1+df['df'].get(c,0)))))
for c in sorted(history['clicks'],key=lambda c:-c['age_seconds']):
    profile.click(catmap[c['doc_id']],-c['age_seconds'])
sim=lambda terms:sum(p.get(t,0) for t in terms)/max(1e-9,sum(p.values()))
rows=[]
for rank,h in enumerate(base['hits'],1):
    t=tok(h['title']); le=1 if h['wiki']=='enwiki' else -1
    rows.append([h['score'],1/rank,rank/50,h['matched_words'],overlap(q,t),len(q&t)/max(1,len(q)),float(q==t),len(t),float(le==1),lang(q),
    cont,overlapmax,sim(t),overlap(lastq,t),le*lw/max(wtotal,1e-9),delay,len(prior),len(q-set(p))/max(1,len(q)),sim(t)-overlap(q,t)]+profile.features(catmap[h['id']],0))
X=np.asarray(rows,np.float32)
for label, n, file in [('query_only',19,args.query_pilot/'history_queries.cbm'),('categories',28,args.category_pilot/'history_plus_categories.cbm')]:
    report=read(label)
    trace=sorted(report['inspection']['personalization']['candidates'], key=lambda c:c['l2_rank'])
    assert [c['id'] for c in trace]==[h['id'] for h in base['hits']]
    actual=np.asarray([c['features'] for c in trace],np.float32)
    np.testing.assert_allclose(actual,X[:,:n],rtol=1e-6,atol=1e-7)
    model=CatBoostRanker().load_model(str(file))
    pred=model.predict(X[:,:n])
    np.testing.assert_allclose(pred,[c['score'] for c in trace],rtol=1e-10,atol=1e-10)
    order=np.argsort(-pred,kind='stable')
    assert [trace[j]['id'] for j in order]==[h['id'] for h in report['result']['hits']]
    print(label, 'rows',len(trace),'max feature error',float(np.max(np.abs(actual-X[:,:n]))),'max margin error',float(np.max(np.abs(pred-[c['score'] for c in trace]))))
