"""Sharp fixed-list pFound bounds, same unknown grade in both lists."""
import json,itertools,collections
import train
from statistics import mean
from pathlib import Path
D=train.DATA
pools=collections.defaultdict(dict)
for line in open(D):
 r=json.loads(line)
 if r['split']!='train':pools[r['query_id']][r['doc_id']]=r['grade']
def pf(gs):
 p=[0,.07,.14,.41,.61];v=0.;look=1.
 for g in gs:v+=look*p[g];look*=.85*(1-p[g])
 return v
def calculate(ref):
 result={}
 for sp in ('validation','test'):
  vals=[]
  rows=json.load(open(train.D/(sp+'-full50-queries.json')))
  for r in rows:
   d=pools[r['qid']];a=r[ref]['ids'];b=r['new']['ids']
   shared=sorted(set(a)&set(b));u=[i for i in shared if type(d.get(i)) is not int]
   lo=[];hi=[]
   for bits in itertools.product((0,4),repeat=len(u)):
    assign=dict(zip(u,bits))
    def grades(order,fill):
     return [d[i] if type(d.get(i)) is int else assign.get(i,fill) for i in order]
    lo.append(pf(grades(b,0))-pf(grades(a,4)))
    hi.append(pf(grades(b,4))-pf(grades(a,0)))
   vals.append((min(lo),max(hi)))
  result[sp]={'queries':len(vals),'delta_bounds':[mean(a for a,b in vals),mean(b for a,b in vals)],'missing_new_top10_pairs':sum(r['new']['absent'] for r in rows)}
 return result
result={ref:calculate(ref) for ref in ('old_l2','wave1_pair')}
result['note']='For each query, pFound difference is multiaffine in unknown relevance probabilities, so extrema occur at endpoints. New-only unknowns minimized at 0, old-only at 4, reverse for max; shared unknowns enumerated consistently rather than assigned contradictory values. These are deterministic bounds for fixed archived rankings, not confidence intervals or evidence of human validity.'
(train.D/'shared-consistent-bounds.json').write_text(json.dumps(result,indent=2)+'\n')
print(json.dumps(result,indent=2))
