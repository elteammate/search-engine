#!/usr/bin/env python3
"""Integration check against known IDs, including Unicode and unsigned 64-bit IDs."""
import json, pathlib, subprocess, tempfile, os, random
ROOT=pathlib.Path(__file__).resolve().parents[2]
L0=ROOT/'target/release/examples/lucene_bench';LUCENE=ROOT/'data/lucene-portable/lucene'
BIG=2**63+1
with tempfile.TemporaryDirectory(prefix='lucene-l0-') as tmp:
 root=pathlib.Path(tmp);source=root/'docs.jsonl'
 docs=[(1,'Anarchism','science art café CAFÉ İ'),(7,'History','science history'),(1000,'Art','art'),(BIG,'Science','science')]
 source.write_text(''.join(json.dumps(dict(id=i,title=t,text=s,url=''))+'\n' for i,t,s in docs))
 queries=[('unicode',0,'content:café',[1]),('lowercase_expansion',0,'content:i\u0307',[1]),('unsigned',0,'content:science',[1,7,BIG]),('intersection',0,'content:science content:art &',[1]),('union',0,'content:science content:art |',[1,7,1000,BIG]),('limit',2,'content:science content:art |',[1,7]),('missing',0,'content:absent',[])]
 path=root/'queries.tsv';path.write_text(''.join(f'{n}\t{cap}\t{q}\n' for n,cap,q,_ in queries))
 subprocess.run([L0,'export',source,root/'tokens.bin'],check=True)
 subprocess.run([LUCENE,'index',root/'tokens.bin',root/'lucene'],check=True)
 subprocess.run([ROOT/'target/release/web-ui','--build-index',source,root/'l0'],check=True)
 for engine,index in [(L0,root/'l0'),(LUCENE,root/'lucene')]:
  rows=[json.loads(s) for s in subprocess.check_output([engine,'bench',index,path,'2','3'],text=True).splitlines()]
  assert len(rows)==len(queries)
  for row,(name,_,_,ids) in zip(rows,queries):
   h=0
   for i in ids:h=(h*31+i)%(2**64)
   assert (row['name'],row['count'],row['hash'])==(name,len(ids),str(h)),row
 # Exercise the shared-reader/threaded path with independent shuffled schedules.
 cpus=sorted(os.sched_getaffinity(0))[:2]
 go=root/'go';go.write_text('go')
 for worker in range(len(cpus)):
  rng=random.Random(worker);order=[]
  for _ in range(5):
   one=list(range(len(queries)));rng.shuffle(one);order.extend(one)
  (root/f'order-{worker}.txt').write_text(' '.join(map(str,order)))
 for label,engine,index in [('l0',L0,root/'l0'),('lucene',LUCENE,root/'lucene')]:
  prefix=root/label
  env=os.environ.copy();env['BENCH_AFFINITY']=str(ROOT/'data/lucene-portable/libbench-affinity.so')
  subprocess.run([engine,'threads',index,path,'2','3',','.join(map(str,cpus)),prefix,root,go],env=env,check=True)
  for worker in range(len(cpus)):
   rows=[json.loads(s) for s in pathlib.Path(str(prefix)+f'-w{worker}.jsonl').read_text().splitlines()]
   for row,(name,_,_,ids) in zip(rows,queries):
    h=0
    for i in ids:h=(h*31+i)%(2**64)
    assert (row['name'],row['count'],row['hash'])==(name,len(ids),str(h)),row
    assert len(row['samples_ns'])==3
   metrics=json.loads(pathlib.Path(str(prefix)+f'-w{worker}.metrics.json').read_text())
   assert metrics['requests']==3*len(queries)
 print('PASS: both engines match all known IDs across Unicode, u64 IDs, AND/OR, limits and empty results.')
