"""Paired group-bootstrap for known judged L1 retention, separate from pFound bounds."""
import json,collections,pathlib,random,statistics,sys
R=pathlib.Path(sys.argv[1]);DATA=sys.argv[2]
rows=[json.loads(l) for l in (R/'replays.jsonl').open()];manifest=json.load(open(R/'manifest.json'))
assert len(rows)==len(manifest['selection'])
wanted={r['qid'] for r in rows};qrows=collections.defaultdict(list)
for line in open(DATA):
    r=json.loads(line)
    if r['query_id'] in wanted:qrows[r['query_id']].append(r)
group=collections.defaultdict(lambda:[0,0,0,0,0,0])
summary=collections.Counter();changes=collections.Counter();slices=collections.defaultdict(collections.Counter)
for r in rows:
    rr=qrows[r['qid']];assert len(rr)==20
    rel={v['doc_id'] for v in rr if type(v['grade']) is int and v['grade']>=2}
    positive={v['doc_id'] for v in rr if v['source_positive']}
    a=set(r['responses']['adaptive'][0]['lexical_ids']);b=set(r['responses']['hybrid32'][0]['lexical_ids'])
    useful_a=len(rel&a);useful_b=len(rel&b)
    source_a=len(positive&a);source_b=len(positive&b)
    c=group[rr[0]['group']]
    for i,v in enumerate([useful_a,useful_b,len(rel),source_a,source_b,len(positive)]):c[i]+=v
    changes.update(useful_recovered=len(rel&b-a),useful_lost=len(rel&a-b),positive_recovered=len(positive&b-a),positive_lost=len(positive&a-b))
    for key in [('lang',rr[0]['lang']),('kind',rr[0]['kind']),('length',rr[0]['length_bin'])]:
        slices[str(key)].update(queries=1,useful_a=useful_a,useful_b=useful_b,useful=len(rel),source_a=source_a,source_b=source_b,source=len(positive))
    for name in r['responses']:
        st=r['responses'][name][0]['stats']
        summary[name+'_postings']+=st['postings'];summary[name+'_admitted']+=st['scored'];summary[name+'_not_pruned']+=st['scored']-st['pruned']
s=list(group.values());N=len(s);rng=random.Random(92271)
def ratio(v,i,j,k):return (v[j]-v[i])/v[k] if v[k] else 0
tot=[sum(v[i] for v in s) for i in range(6)];d1=[];d2=[]
for _ in range(2000):
    t=[0]*6
    for j in (rng.randrange(N) for _ in range(N)):
        for i in range(6):t[i]+=s[j][i]
    d1.append(ratio(t,0,1,2));d2.append(ratio(t,3,4,5))
def ci(x):
    x=sorted(x);return [x[math] for math in [int(.025*len(x)),int(.975*len(x))-1]]
out={'queries':len(rows),'independent_groups':N,'known_useful_total':tot[2],'known_useful_adaptive':tot[0],'known_useful_hybrid':tot[1],'known_useful_delta':ratio(tot,0,1,2),'group_bootstrap_ci95':ci(d1),'source_positive_total':tot[5],'source_positive_adaptive':tot[3],'source_positive_hybrid':tot[4],'source_positive_delta':ratio(tot,3,4,5),'source_bootstrap_ci95':ci(d2),'changes':dict(changes),'slices':{k:dict(v) for k,v in slices.items()},'work':dict(summary),'note':'Known judged useful rows in original 20-document archive pool only. Paired group bootstrap conditional on the frozen synthetic/LLM-labeled evaluation population; not corpus-wide recall or human accuracy.'}
(R/'quality-diagnostics.json').write_text(json.dumps(out,indent=2)+'\n')
print(json.dumps(out,indent=2))
