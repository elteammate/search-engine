"""Replay real, frozen L1+L2 retrieval with Boolean gate variants. No fresh judgments."""
import argparse,collections,itertools,json,pathlib,random,statistics,subprocess,time,struct,sys
REPO=pathlib.Path(__file__).resolve().parents[2]
P=argparse.ArgumentParser(description=__doc__)
P.add_argument("split",choices=["validation","test"])
P.add_argument("out",type=pathlib.Path)
P.add_argument("--data",type=pathlib.Path,required=True,help="combined-labels.jsonl")
P.add_argument("--archive",type=pathlib.Path,required=True,help="final-retrieval directory")
P.add_argument("--index",type=pathlib.Path,required=True)
P.add_argument("--article",type=pathlib.Path,required=True,help="built article executable")
P.add_argument("--model-dir",type=pathlib.Path,required=True)
P.add_argument("--policies",type=pathlib.Path,required=True)
P.add_argument("--exclude-selection",type=pathlib.Path,help="prior replay manifest with selection array")
P.add_argument("--stratum-size",type=int,default=6)
P.add_argument("--repeats",type=int,default=1)
a=P.parse_args()
DATA=a.data;ROOT=a.archive;INDEX=str(a.index);ART=str(a.article)

out=a.out.resolve();out.mkdir(exist_ok=False)
names=json.load(open(a.policies));assert 'fixed' in names and 'adaptive' in names
threshold=json.load(open(a.model_dir/'boolean-settings.json'))['threshold']
groups=collections.defaultdict(list)
excluded=set(json.load(open(a.exclude_selection))['selection']) if a.exclude_selection else set()
for line in DATA.open():
    r=json.loads(line)
    if r['split']==a.split and r['query_id'] not in excluded:groups[r['query_id']].append(r)
strata=collections.defaultdict(list)
for qid,rs in groups.items():strata[(rs[0]['lang'],rs[0]['length_bin'])].append(qid)
rng=random.Random(60123 if a.split=='validation' else 80712)
selected=[]
for key,ids in sorted(strata.items()):
    rng.shuffle(ids); by=collections.defaultdict(list)
    for qid in ids:by[groups[qid][0]['kind']].append(qid)
    seq=[q for rr in itertools.zip_longest(*[by[k] for k in sorted(by)]) for q in rr if q is not None]
    selected+=seq[:a.stratum_size]
rng.shuffle(selected)
wanted={groups[q][0]['uid']:q for q in selected};archive={}
for path in sorted((ROOT/a.split/'pool').glob('*.jsonl')):
    for line in path.open():
        r=json.loads(line)
        if r['uid'] in wanted:archive[wanted[r['uid']]]=r['candidates']
assert set(archive)==set(selected)
manifest={'selection':selected,'seed':60123 if a.split=='validation' else 80712,'split':a.split,'strata':{str(k):len(v) for k,v in strata.items()},'policies':names,'model_dir':str(a.model_dir),'default_threshold':threshold,'repeats':a.repeats,'note':'Selection by language and query length, round robin kinds, no grade/score used; old 24 test excluded if requested.'}
(out/'manifest.json').write_text(json.dumps(manifest,indent=2)+'\n')
model=json.load(open(a.model_dir/'boolean-gate.json'));feat=json.load(open(REPO/'experiments/article-v2/features.json'))['article'];idx=[feat.index(f) for f in model['schema']]
f32=lambda x:struct.unpack('f',struct.pack('f',x))[0]
def margin(fs):
    x=[f32(fs[i]) for i in idx]
    return model['bias']+model['scale']*sum(t['leaves'][sum((x[i]>f32(c))<<b for b,(i,c) in enumerate(t['splits']))] for t in model['trees'])
def request(q,name):return {'query':q,'ranking':'learned','limit':10,**names[name]}
def compact(r):
    st=r['result']['stats'];b=st.get('boolean')
    if b:
        b['clause_count']=len(b.get('native_clauses',b.get('clauses',[])))
        # Keep formula detail for first query in each stratum separately.
        b.pop('native_clauses',None);b.pop('clauses',None)
    return {'ids':[h['id'] for h in r['result']['hits']],'lexical_ids':[i for i,s in r['audit']['lexical']],'stats':st}
with (out/'stderr.log').open('w') as err, (out/'replays.jsonl').open('x') as file:
    p=subprocess.Popen([ART,'audit-search',INDEX,'--model',str(a.model_dir)],stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=err,text=True,bufsize=1)
    try:
        def run(q,name):
            start=time.monotonic();p.stdin.write(json.dumps(request(q,name))+'\n');p.stdin.flush();ln=p.stdout.readline()
            if not ln:raise RuntimeError('article search exited; see stderr.log')
            r=compact(json.loads(ln));r['wall_ms']=(time.monotonic()-start)*1000;return r
        for i,qid in enumerate(selected):
            q=groups[qid][0]['query'];run(q,'fixed')
            order=list(names);rng.shuffle(order);responses=collections.defaultdict(list)
            for repeat in range(a.repeats):
                for name in (order if repeat%2==0 else order[::-1]):responses[name].append(run(q,name))
            for name,rs in responses.items():
                assert all(rs[0]['ids']==v['ids'] and rs[0]['lexical_ids']==v['lexical_ids'] and rs[0]['stats']['scored']==v['stats']['scored'] for v in rs)
            b=responses['fixed'][0]['lexical_ids'];arch=[d['id'] for d in archive[qid]]
            same=b==arch
            parity=[]
            if same:
                byid={d['id']:margin(d['features']) for d in archive[qid]}
                for name,spec in names.items():
                    if spec['quorum'] not in ('boolean_exact','boolean_native_hybrid'):continue
                    cut=spec.get('gate_threshold',threshold)
                    kept=set(responses[name][0]['lexical_ids'])
                    # A surviving top-50 document cannot be displaced by
                    # other candidates after filtering the same L1 order.
                    errors=[(doc,sc,doc in kept) for doc,sc in byid.items() if abs(sc-cut)>1e-10 and ((doc in kept)!=(sc>=cut))]
                    parity.append({'name':name,'checked':sum(abs(sc-cut)>1e-10 for sc in byid.values()),'errors':errors})
                    assert not errors,(qid,name,errors)
            for name,spec in names.items():
                if spec['quorum'] not in ('boolean','boolean_native','boolean_native_strict','boolean_strict','boolean_native_hybrid'):continue
                for ref,refspec in names.items():
                    if refspec['quorum']!='boolean_exact' or refspec.get('gate_threshold',threshold)!=spec.get('gate_threshold',threshold):continue
                    actual=responses[name][0]['stats']['boolean']['admitted_rows'];expected=responses[ref][0]['stats']['boolean']['admitted_rows']
                    if spec['quorum']=='boolean_native_hybrid' or responses[name][0]['stats']['boolean']['exact_formula']:assert actual==expected,(qid,name,actual,expected)
                    elif 'strict' in spec['quorum']:assert actual<=expected,(qid,name,actual,expected)
                    else:assert actual>=expected,(qid,name,actual,expected)
            print(i+1,len(selected),qid,'archive parity',same,'ms',{k:round(statistics.median(t['stats']['total_ms'] for t in v),1) for k,v in responses.items()},flush=True)
            file.write(json.dumps({'qid':qid,'query':q,'archived_pool_parity':same,'margin_parity':parity,'responses':responses})+'\n');file.flush()
    finally:
        p.stdin.close();p.wait(timeout=30);assert p.returncode==0,p.returncode
