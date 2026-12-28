"""Post-selection full50 diagnostic (not used in model choice); compare on shared unknown grades."""
import itertools,json
from statistics import mean
import numpy as np
import catboost as cb
import train
from pathlib import Path
D=train.D
sel=json.load(open(D/'selection.json'))
models,blends=train.previous_models()
for scheme,choice in sel['best_by_scheme'].items():
    name='wave2_'+scheme
    models[name]=(cb.CatBoostRanker() if scheme=='pair' else cb.CatBoostRegressor()).load_model(str(D/(choice['name']+'.cbm')))
    blends[name]=choice['blend']
def sharp(d,a,b):
    shared=[i for i in sorted(set(a)&set(b)) if not train.numeric(d.get(i))]
    lo=[];hi=[]
    for corners in itertools.product((0,4),repeat=len(shared)):
        assign=dict(zip(shared,corners))
        def g(ids,fill):return [d[i] if train.numeric(d.get(i)) else assign.get(i,fill) for i in ids]
        lo.append(train.pfound(g(b,0))-train.pfound(g(a,4)))
        hi.append(train.pfound(g(b,4))-train.pfound(g(a,0)))
    return min(lo),max(hi)
def evaluate(split):
    data=train.load(split)
    needed={rs[0]['uid']:qid for qid,rs in data.items()}
    records={}
    for path in sorted((train.ARCH/split/'pool').glob('*.jsonl')):
        for row in train.rows(path):
            if row['uid'] in needed:records[needed[row['uid']]]=row
    assert set(records)==set(data)
    result=[]
    compare=[('wave1_pair', 'wave2_pair'),('wave1_pair','wave2_regression'),('wave1_regression','wave2_regression'),('old_l2','wave2_pair'),('old_l2','wave2_regression')]
    for q,rs in data.items():
        d={r['doc_id']:r['grade'] for r in rs}; raw=records[q]['candidates']
        assert set(d)<=set(r['id'] for r in raw)
        x=[dict(doc_id=r['id'],features=r['features']) for r in raw]
        ids={k:[r['doc_id'] for r in train.model_order(x,m,blends[k])[:10]] for k,m in models.items()}
        ids['old_l2']=[r['doc_id'] for r in train.old_order('l2')(rs)[:10]]
        row={'query_id':q,'counts':{},'delta_bounds':{}}
        for k,order in ids.items():
            grades=[d.get(i) for i in order]
            assert len(order)==10
            row['counts'][k]={'absent':sum(g is None for g in grades), 'U':sum(g=='U' for g in grades), 'pfound':train.pfound(grades) if all(train.numeric(g) for g in grades) else None}
        for a,b in compare:
            row['delta_bounds'][b+'_vs_'+a]=sharp(d,ids[a],ids[b])
        result.append(row)
    summary={'queries':len(result),'models':{},'comparisons':{}}
    for k in result[0]['counts']:
        stats=[r['counts'][k] for r in result]; matched=[x['pfound'] for x in stats if x['pfound'] is not None]
        summary['models'][k]={'missing_slots':sum(x['absent'] for x in stats),'U_slots':sum(x['U'] for x in stats),'numeric_slot_coverage':1-sum(x['absent']+x['U'] for x in stats)/(10*len(stats)), 'numeric_queries':len(matched),'numeric_query_mean':mean(matched) if matched else None}
    for a,b in compare:
        k=b+'_vs_'+a; matched=[(r['counts'][a]['pfound'],r['counts'][b]['pfound']) for r in result if all(r['counts'][m]['pfound'] is not None for m in (a,b))]
        summary['comparisons'][k]={'matched_queries':len(matched),'matched_means':[mean(t[i] for t in matched) for i in (0,1)] if matched else None,'sharp_delta_bounds':[mean(r['delta_bounds'][k][i] for r in result) for i in (0,1)]}
    train.write(split+'-allmodels-full50-queries.json',result)
    return summary
train.write('allmodels-full50-summary.json',{s:evaluate(s) for s in ('validation','test')})
