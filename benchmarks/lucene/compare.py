#!/usr/bin/env python3
"""Run sequential warmed L0/Lucene trials, fail on differing ordered-ID digests."""
import argparse, datetime, hashlib, json, os, pathlib, platform, statistics, subprocess, time, resource
ROOT=pathlib.Path(__file__).resolve().parents[2]
p=argparse.ArgumentParser()
p.add_argument('--l0-index',type=pathlib.Path,required=True)
p.add_argument('--lucene-index',type=pathlib.Path,required=True)
p.add_argument('--bundle',type=pathlib.Path,default=ROOT/'data/lucene-portable')
p.add_argument('--output',type=pathlib.Path,required=True)
p.add_argument('--l0-memory-mib',type=int,default=None,help='Optional native L0 address-space cap; excludes JVM')
p.add_argument('--cpu',type=int,default=min(os.sched_getaffinity(0)))
p.add_argument('--warmup',type=int,default=500);p.add_argument('--rounds',type=int,default=100);p.add_argument('--trials',type=int,default=3)
a=p.parse_args()
if a.l0_memory_mib is not None and a.l0_memory_mib < 1:p.error('l0-memory-mib must be positive')
if a.cpu not in os.sched_getaffinity(0):p.error('CPU is outside the allowed affinity set')
if min(a.warmup,a.rounds,a.trials)<1:p.error('warmup, rounds and trials must be positive')
a.output.mkdir(parents=True,exist_ok=False)
queries=ROOT/'benchmarks/lucene/queries.tsv'
commands={
 'l0':[str(ROOT/'target/release/examples/lucene_bench'),'bench',str(a.l0_index.resolve()),str(queries),str(a.warmup),str(a.rounds)],
 'lucene':[str(a.bundle.resolve()/'lucene'),'bench',str(a.lucene_index.resolve()),str(queries),str(a.warmup),str(a.rounds)]}
commands={name:['taskset','-c',str(a.cpu),*cmd] for name,cmd in commands.items()}
metadata={'cpu_affinity':a.cpu,'utc':datetime.datetime.now(datetime.timezone.utc).isoformat(),'platform':platform.platform(),'cpu':next((s.split(':',1)[1].strip() for s in pathlib.Path('/proc/cpuinfo').read_text().splitlines() if s.startswith('model name')),''),'warmup':a.warmup,'rounds':a.rounds,'trials':a.trials,'commands':commands,'queries_sha256':hashlib.sha256(queries.read_bytes()).hexdigest(),'git_head':subprocess.check_output(['git','rev-parse','HEAD'],cwd=ROOT,text=True).strip(),'git_status':subprocess.check_output(['git','status','--short'],cwd=ROOT,text=True),'l0_posting_bytes':sum(f.stat().st_size for f in a.l0_index.iterdir() if f.suffix == '.bin' and f.name.startswith(('title-','content-'))),'lucene_index_bytes':sum(f.stat().st_size for f in a.lucene_index.iterdir() if f.is_file())}
metadata['l0_memory_limit_mib']=a.l0_memory_mib
all_results={'l0':[],'lucene':[]}
for trial in range(a.trials):
 for engine in (['l0','lucene'] if trial%2==0 else ['lucene','l0']):
  print(f'Trial {trial+1}/{a.trials}: {engine}',flush=True)
  start=time.monotonic()
  with (a.output/f'{engine}-{trial}.jsonl').open('w') as out,(a.output/f'{engine}-{trial}.log').open('w') as err:
   def limit_memory():
    resource.setrlimit(resource.RLIMIT_CORE,(0,0))
    cap=a.l0_memory_mib*1024**2
    resource.setrlimit(resource.RLIMIT_AS,(cap,cap))
   subprocess.run(commands[engine],stdout=out,stderr=err,check=True,preexec_fn=limit_memory if engine=='l0' and a.l0_memory_mib else None)
  rows=[json.loads(s) for s in (a.output/f'{engine}-{trial}.jsonl').read_text().splitlines()]
  current={r['name']:r for r in rows}
  if len(current)!=len(rows):raise SystemExit('Duplicate benchmark case names')
  for previous in [run for runs in all_results.values() for run in runs]:
   if previous.keys()!=current.keys():raise SystemExit('Benchmark case sets differ')
   for name,row in current.items():
    if (row['count'],row['hash'])!=(previous[name]['count'],previous[name]['hash']):raise SystemExit(f'RESULT MISMATCH: {name}; no timing report generated')
  all_results[engine].append(current)
  print(f'  finished in {time.monotonic()-start:.1f}s (includes open/warmup)',flush=True)
rows=[]
for name in all_results['l0'][0]:
 records=[r[name] for group in all_results.values() for r in group]
 if len({(r['count'],r['hash']) for r in records})!=1:raise SystemExit(f'RESULT MISMATCH: {name}')
 medians={engine:statistics.median(trial[name]['median_ns'] for trial in trials) for engine,trials in all_results.items()}
 rows.append({'name':name,'count':records[0]['count'],'hash':records[0]['hash'],**{engine+'_median_us':ns/1000 for engine,ns in medians.items()},'l0_over_lucene':medians['l0']/medians['lucene']})
report={'metadata':metadata,'results':rows}
(a.output/'report.json').write_text(json.dumps(report,indent=2)+'\n')
lines=['Warmed, single-threaded, unscored DocId enumeration; median of per-process medians.','All result counts and ordered 64-bit rolling hashes match.','',f'{"query":22} {"hits":>8} {"L0 us":>12} {"Lucene us":>12} {"L0/Lucene":>12}']
for r in rows:lines.append(f'{r["name"]:22} {r["count"]:8} {r["l0_median_us"]:12.2f} {r["lucene_median_us"]:12.2f} {r["l0_over_lucene"]:11.2f}x')
lines+=['',f'L0 postings: {metadata["l0_posting_bytes"]:,} bytes',f'Lucene index + external ID mapping: {metadata["lucene_index_bytes"]:,} bytes']
(a.output/'report.txt').write_text('\n'.join(lines)+'\n');print('\n'.join(lines))
