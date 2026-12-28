"""Verify model export parity and archived candidate order through the actual Rust search CLI."""
import json,subprocess,hashlib
from pathlib import Path
import numpy as np
import catboost as cb
import train
D=train.D
if train.args.binary is None or train.args.index is None:
    train.parser.error('verification requires --binary and --index')
binary=train.args.binary.resolve()
selection=json.load(open(D/'selection.json'))
val=train.load('validation')
payload=[{'query_features':[0.]*13,'candidates':[r['features'] for r in rs]} for rs in val.values()]
def call(args,requests):
    p=subprocess.run([str(binary),*map(str,args)],input=''.join(json.dumps(x)+'\n' for x in requests),text=True,capture_output=True,check=True,timeout=180)
    return [json.loads(x) for x in p.stdout.splitlines()]
report={}
for name,choice in selection['best_by_scheme'].items():
    model=(cb.CatBoostRanker() if name=='pair' else cb.CatBoostRegressor()).load_model(str(D/(choice['name']+'.cbm')))
    model_dir=D/('model-'+name)
    obs=call(['predict',model_dir],payload)
    assert len(obs)==len(val)
    x=np.asarray([r['features'] for rs in val.values() for r in rs],np.float32)
    matches=np.concatenate([r['margins'] for r in obs])
    delta=float(np.max(np.abs(model.predict(x,thread_count=1)-matches)))
    assert delta<1e-9,(name,delta)
    report[name]={'model':choice['name'],'rows_compared':len(x),'max_absolute_margin_error':delta,'sha256':{p.name:hashlib.sha256(p.read_bytes()).hexdigest() for p in model_dir.iterdir()}}
    # Actual search, using archived validation query IDs only and original snapshot.
    chosen=list(val.items())[:8]
    req=[dict(query=rs[0]['query'],ranking='learned',limit=10) for _,rs in chosen]
    actual=call(['search',train.args.index.resolve(),'--model',model_dir],req)
    assert len(actual)==len(chosen)
    wanted={rs[0]['uid']:qid for qid,rs in chosen}
    archived={}
    for path in sorted((train.ARCH/'validation'/'pool').glob('*.jsonl')):
        for r in train.rows(path):
            if r['uid'] in wanted:archived[wanted[r['uid']]]=r
    checks=[]
    for (qid,rs),actual_row in zip(chosen,actual):
        x=[dict(doc_id=r['id'],features=r['features']) for r in archived[qid]['candidates']]
        ids=[r['doc_id'] for r in train.model_order(x,model,choice['blend'])[:10]]
        actual_ids=[h['id'] for h in actual_row['hits']]
        assert ids==actual_ids,(name,qid,ids,actual_ids)
        checks.append({'query_id':qid,'query':rs[0]['query'],'top10_ids':ids,'rerank_ms':actual_row['stats']['rerank_ms']})
    report[name]['actual_search_checks']=checks
train.write('parity.json',report)
print(json.dumps({k:{kk:vv for kk,vv in v.items() if kk!='actual_search_checks'}|{'search_queries':len(v['actual_search_checks'])} for k,v in report.items()},indent=2))
