"""Fit graded relevance rerankers; validation-only selection, frozen test comparison."""
import json,sys,os,time,math,hashlib,shutil
from pathlib import Path
from collections import defaultdict,Counter
import numpy as np
import catboost as cb
import argparse
REPO=Path(__file__).resolve().parents[2]
parser=argparse.ArgumentParser(description=__doc__)
parser.add_argument('--output',type=Path,required=True,help='Fresh or empty output directory for training; existing for diagnostics')
parser.add_argument('--campaign',type=Path,required=True,help='Verified combined campaign evaluation directory')
parser.add_argument('--archive',type=Path,required=True,help='Archived full L1 candidate pools (final-retrieval)')
parser.add_argument('--previous-run',type=Path,required=True,help='Wave1 run with selection.json and native CatBoost checkpoints')
parser.add_argument('--old-model',type=Path,default=REPO/'experiments/article-v2/models')
parser.add_argument('--binary',type=Path,help='Rust article CLI for verify.py')
parser.add_argument('--index',type=Path,help='Bilingual index snapshot for verify.py')
args=parser.parse_args()
D=args.output.resolve()
DATA=args.campaign.resolve()/'combined-labels.jsonl'
PREVIOUS=args.previous_run.resolve()
ARCH=args.archive.resolve()
OLD=args.old_model.resolve()
SCHEMA=json.load(open(REPO/'experiments/article-v2/features.json'))['article']
sys.path.insert(0,str(REPO/'scripts'))
from ranking.trees import export
P=np.array([0.,.07,.14,.41,.61])
BASE=dict(learning_rate=.09,l2_leaf_reg=3.,border_count=64,random_strength=0.,random_seed=4123,bootstrap_type='No',thread_count=4,verbose=False,allow_writing_files=False,task_type='CPU')
SETTINGS=[(4,96),(6,160),(7,256)]
def write(name,obj):
    p=D/name; tmp=p.with_suffix(p.suffix+'.tmp');tmp.write_text(json.dumps(obj,indent=2,allow_nan=False)+'\n');tmp.replace(p)
def rows(path):
    with path.open() as f:
        for line in f:yield json.loads(line)
def load(split):
    out=defaultdict(list)
    for r in rows(DATA):
        if r['split']==split:out[r['query_id']].append(r)
    assert len(out)=={'train':9000,'validation':500,'test':500}[split]
    assert all(len(rs)==20 and len({r['doc_id'] for r in rs})==20 for rs in out.values())
    return dict(sorted(out.items()))
def numeric(g):return type(g) is int
def pfound(gs):
    val=0.; look=1.
    for g in gs:
        p=float(P[g]);val+=look*p;look*=.85*(1-p)
    return val
def dcg(gs):return sum((2**g-1)/math.log2(i+2) for i,g in enumerate(gs))
def ordered(rs,score):
    return sorted(rs,key=lambda r:(-score(r),r['doc_id']))
def model_order(rs,m,blend=0.):
    scores=m.predict(np.array([r['features'] for r in rs],np.float32),thread_count=1)
    d={r['doc_id']:float(s) for r,s in zip(rs,scores)}
    return ordered(rs,lambda r:d[r['doc_id']]+blend*float(np.float32(r['features'][1])))
def eligible(data):
    return {qid:rs for qid,rs in data.items() if all(numeric(r['grade']) for r in rs)}
def pool_metrics(data,order):
    vals=[]
    for qid,rs in data.items():
        top=order(rs)[:10]; gs=[r['grade'] for r in top]
        assert len(gs)==10 and all(numeric(g) for g in gs)
        ideal=dcg(sorted((r['grade'] for r in rs),reverse=True)[:10])
        vals.append(dict(query_id=qid,lang=rs[0]['lang'],kind=rs[0]['kind'],group=rs[0]['group'],pfound=pfound(gs),ndcg=dcg(gs)/ideal if ideal else None,doc_ids=[r['doc_id'] for r in top]))
    return vals
def average(rs):
    return dict(n=len(rs),pFound=float(np.mean([r['pfound'] for r in rs])),nDCG=float(np.mean([r['ndcg'] for r in rs if r['ndcg'] is not None])) if any(r['ndcg'] is not None for r in rs) else None)
def data_train(data,scheme):
    x=[]; y=[]; group=[]; sample=[]; pairs=[]; weights=[]
    for gi,rs in enumerate(data.values()):
        rs=[r for r in rs if numeric(r['grade'])]
        if not rs:continue
        start=len(x)
        for r in rs:x.append(r['features']);y.append(float(P[r['grade']]));group.append(gi);sample.append(1./len(rs))
        if scheme=='pair':
            selected=[(start+i,start+j,float(P[a['grade']]-P[b['grade']])) for i,a in enumerate(rs) for j,b in enumerate(rs) if a['grade']>b['grade']]
            total=sum(v for i,j,v in selected)
            for i,j,v in selected:pairs.append((i,j));weights.append(v/total)
    x=np.asarray(x,np.float32); y=np.asarray(y,np.float32)
    assert x.shape[1]==len(SCHEMA) and np.isfinite(x).all()
    if scheme=='pair':
        w=np.asarray(weights,np.float32);w/=w.mean()
        pool=cb.Pool(x,label=y,group_id=np.asarray(group),pairs=pairs,pairs_weight=w,feature_names=SCHEMA,thread_count=4)
    else:
        w=np.asarray(sample,np.float32);w/=w.mean()
        pool=cb.Pool(x,label=y,weight=w,feature_names=SCHEMA,thread_count=4)
    return pool,dict(rows=len(x),queries=len(set(group)),pairs=len(pairs))
def old_order(k):
    return lambda rs:sorted(rs,key=lambda r:r[k+'_rank'])
def bootstrap(a,b):
    groups=defaultdict(list)
    for x,y in zip(a,b,strict=True):
        assert x['query_id']==y['query_id']
        groups[x['group']].append(y['pfound']-x['pfound'])
    s=np.array([(sum(v),len(v)) for v in groups.values()])
    rng=np.random.default_rng(20261227); ix=rng.integers(len(s),size=(2000,len(s)))
    draws=s[ix].sum(axis=1);delta=draws[:,0]/draws[:,1]
    return [float(v) for v in np.quantile(delta,[.025,.975])]
def previous_models():
    prev=json.load(open(PREVIOUS/'selection.json'))['best_by_scheme']
    models={('wave1_'+k):(cb.CatBoostRanker() if k=='pair' else cb.CatBoostRegressor()).load_model(str(PREVIOUS/(r['name']+'.cbm'))) for k,r in prev.items()}
    blends={'wave1_'+k:r['blend'] for k,r in prev.items()}
    return models,blends
def comparison(data,models,blends):
    pm,pb=previous_models()
    models={**models,**pm};blends={**blends,**pb}
    base={k:pool_metrics(data,old_order(k)) for k in ('l1','l2')}
    for k,model in models.items():base[k]=pool_metrics(data,lambda rs:model_order(rs,model,blends[k]))
    out={}
    for name,rs in base.items():
        out[name]=average(rs)
        if name!='l2':
            out[name]['delta_vs_l2']=out[name]['pFound']-average(base['l2'])['pFound']
            out[name]['delta_vs_l2_ci95']=bootstrap(base['l2'],rs)
        out[name]['delta_vs_wave1_pair']=out[name]['pFound']-average(base['wave1_pair'])['pFound']
        out[name]['delta_vs_wave1_pair_ci95']=bootstrap(base['wave1_pair'],rs)
        out[name]['slices']={dim:{key:average([r for r in rs if r[dim]==key]) for key in sorted({r[dim] for r in rs})} for dim in ('lang','kind')}
    return out,base
def full_eval(split,data,m,blend):
    # Deployment-like extension to original L1 top 50; explicitly count unjudged newcomers.
    wanted={rs[0]['uid']:qid for qid,rs in data.items()}
    records={}
    for path in sorted((ARCH/split/'pool').glob('*.jsonl')):
        for r in rows(path):
            if r['uid'] in wanted:records[wanted[r['uid']]]=r
    assert set(records)==set(data)
    result=[]
    pm,pb=previous_models()
    for qid,rs in data.items():
        docs={r['doc_id']:r for r in rs}; raw=records[qid]['candidates']
        for d in raw:
            if d['id'] in docs:
                assert np.array_equal(np.asarray(d['features'],np.float32),np.asarray(docs[d['id']]['features'],np.float32))
        assert set(docs)<=set(d['id'] for d in raw)
        x=[dict(doc_id=d['id'],features=d['features']) for d in raw]
        new=model_order(x,m,blend)[:10]
        old=old_order('l2')(rs)[:10]
        plans={'new':[d['doc_id'] for d in new],'old_l2':[d['doc_id'] for d in old], 'wave1_pair':[d['doc_id'] for d in model_order(x,pm['wave1_pair'],pb['wave1_pair'])[:10]]}
        r={'qid':qid,'lang':rs[0]['lang'],'kind':rs[0]['kind'],'group':rs[0]['group']}
        for name,ids in plans.items():
            gs=[docs[id]['grade'] if id in docs else None for id in ids]
            r[name]=dict(ids=ids,absent=sum(g is None for g in gs),uncertain=sum(g=='U' for g in gs),numeric=sum(numeric(g) for g in gs),low=pfound([g if numeric(g) else 0 for g in gs]),high=pfound([g if numeric(g) else 4 for g in gs]),pfound=pfound(gs) if all(numeric(g) for g in gs) else None)
        result.append(r)
    def summarize(rr):
        out={}
        for name in ('old_l2','wave1_pair','new'):
            vals=[r[name] for r in rr]; n=len(vals)
            out[name]=dict(queries=n,missing_slots=sum(r['absent'] for r in vals),uncertain_slots=sum(r['uncertain'] for r in vals),numeric_coverage=sum(r['numeric'] for r in vals)/(10*n),numeric_queries=sum(r['pfound'] is not None for r in vals),bounds=[float(np.mean([r[k] for r in vals])) for k in ('low','high')])
        matched=[r for r in rr if all(r[k]['pfound'] is not None for k in out)]
        out['matched_queries']=len(matched)
        out['matched_means']={k:float(np.mean([r[k]['pfound'] for r in matched])) if matched else None for k in ('old_l2','wave1_pair','new')}
        out['conservative_delta_bounds']=[float(np.mean([r['new'][a]-r['old_l2'][b] for r in rr])) for a,b in [('low','high'),('high','low')]]
        return out
    write(f'{split}-full50-queries.json',result)
    return dict(overall=summarize(result),slices={k:{v:summarize([r for r in result if r[k]==v]) for v in sorted({r[k] for r in result})} for k in ('lang','kind')})
def main():
    if D.exists() and any(D.iterdir()):
        parser.error('output directory must be empty for training')
    D.mkdir(parents=True,exist_ok=True)
    assert json.load(open(DATA.parent/'verification.json'))['complete']
    assert json.load(open(DATA.parent/'combined-counts.json'))=={'train':180000,'validation':10000,'test':10000}
    train=load('train'); val=load('validation'); val_complete=eligible(val)
    assert not ({r[0]['group'] for r in train.values()}&{r[0]['group'] for r in val.values()})
    print('train queries',len(train),'validation fully numeric pools',len(val_complete),flush=True)
    validation_grid=[]; supervision={}
    for scheme in ('pair','regression'):
        pool,supervision[scheme]=data_train(train,scheme)
        for depth,iterations in SETTINGS:
            name=f'{scheme}-d{depth}-i{iterations}'
            print('FIT',name,supervision[scheme],flush=True)
            start=time.monotonic()
            model=(cb.CatBoostRanker(loss_function='PairLogit',**BASE,depth=depth,iterations=iterations) if scheme=='pair' else cb.CatBoostRegressor(loss_function='RMSE',**BASE,depth=depth,iterations=iterations))
            model.fit(pool)
            model.save_model(str(D/(name+'.cbm')))
            for blend in (0.,.03,.10,.30):
                vals=pool_metrics(val_complete,lambda rs:model_order(rs,model,blend))
                validation_grid.append(dict(name=name,scheme=scheme,depth=depth,iterations=iterations,blend=blend,**average(vals)))
            print('DONE',name,round(time.monotonic()-start,2),max((v for v in validation_grid if v['name']==name),key=lambda x:x['pFound']),flush=True)
            write('validation-grid.json',validation_grid)
    best={scheme:max((r for r in validation_grid if r['scheme']==scheme),key=lambda x:x['pFound']) for scheme in supervision}
    winner=max(best.values(),key=lambda x:x['pFound'])
    pm,pb=previous_models()
    incumbent_val=average(pool_metrics(val_complete,lambda rs:model_order(rs,pm['wave1_pair'],pb['wave1_pair'])))
    select_deployment='wave2_'+winner['scheme'] if winner['pFound']>incumbent_val['pFound'] else 'wave1_pair'
    write('selection.json',dict(incumbent_val=incumbent_val,validation_preferred=select_deployment,winner=winner,best_by_scheme=best,criterion='mean pFound@10 on the same fully numeric validation pools',supervision=supervision,base_params=BASE,settings=SETTINGS))
    models={scheme:(cb.CatBoostRanker() if scheme=='pair' else cb.CatBoostRegressor()).load_model(str(D/(r['name']+'.cbm'))) for scheme,r in best.items()}
    blends={k:r['blend'] for k,r in best.items()}
    # Frozen validation selection saved before test data is loaded.
    val_metrics,_=comparison(val_complete,models,blends)
    win=winner['scheme']; model=models[win]; blend=blends[win]
    for scheme,m in models.items():
        dest=D/('model-'+scheme);dest.mkdir()
        export(m,SCHEMA,dest/'ranker.json')
        cfg=json.load(open(OLD/'config.json'));cfg.update(lexical_weight=blends[scheme],model_weight=1.)
        (dest/'config.json').write_text(json.dumps(cfg,indent=2)+'\n')
        shutil.copyfile(OLD/'quorum.json',dest/'quorum.json')
    val_full=full_eval('validation',val,model,blend)
    test=load('test');test_complete=eligible(test)
    assert not ({r[0]['group'] for r in train.values()}&{r[0]['group'] for r in test.values()})
    assert not ({r[0]['group'] for r in val.values()}&{r[0]['group'] for r in test.values()})
    test_metrics,test_rows=comparison(test_complete,models,blends)
    test_full=full_eval('test',test,model,blend)
    write('frozen-test-judged20-queries.json',test_rows)
    write('results.json',dict(selection=winner,validation=val_metrics,test=test_metrics,validation_full50=val_full,test_full50=test_full,notes='Restricted judged20 metrics compare on fixed 20-document pools with no U. Full50 uses original L1 candidates and distinguishes unseen from U; no new labels. No test selection. Quorum unchanged.'))
    print('RESULT',json.dumps(dict(selection=winner,validation=val_metrics,test=test_metrics,full50=test_full['overall'])),flush=True)
    (D/'training.done').write_text('complete\n')
if __name__=='__main__':main()
