import json,collections,itertools,statistics,pathlib,sys
D=pathlib.Path(sys.argv[1]);manifest=json.load(open(D/'manifest.json'));DATA=sys.argv[2]
qrows=collections.defaultdict(dict);positives=collections.defaultdict(set)
for line in open(DATA):
    r=json.loads(line)
    if r['split']==manifest['split']:
        qrows[r['query_id']][r['doc_id']]=r['grade']
        if r['source_positive']:positives[r['query_id']].add(r['doc_id'])
rows=[json.loads(l) for l in (D/'replays.jsonl').open()]
assert len(rows)==len(manifest['selection'])
def pf(gs):
    p=[0,.07,.14,.41,.61];v=0.;look=1.
    for g in gs:v+=look*p[g];look*=.85*(1-p[g])
    return v
def numeric(d):return type(d) is int
def bounds(d,a,b):
    shared=sorted(set(a)&set(b));u=[i for i in shared if not numeric(d.get(i))]
    lo=[];hi=[]
    for bits in itertools.product((0,4),repeat=len(u)):
        ass=dict(zip(u,bits))
        def grades(order,fill):return [d[i] if numeric(d.get(i)) else ass.get(i,fill) for i in order]
        lo.append(pf(grades(b,0))-pf(grades(a,4)))
        hi.append(pf(grades(b,4))-pf(grades(a,0)))
    return min(lo),max(hi)
def stats(xs):
    return {'mean':statistics.mean(xs),'median':statistics.median(xs),'p95':sorted(xs)[int(.95*(len(xs)-1))]}
summary={'n':len(rows),'archived_pool_parity':sum(r['archived_pool_parity'] for r in rows),'exact_cutoff_comparisons':sum(p['checked'] for r in rows for p in r['margin_parity']),'note':'Fixed-list pFound bounds use consistent shared unknown probabilities, endpoint grades 0/4. Unknowns do not receive zero point estimates. Source-positive/known-useful recall pertains only to judged archived pools.'}
for name in rows[0]['responses']:
    rs=[(r,r['responses'][name]) for r in rows]
    times=[statistics.median(v['stats']['total_ms'] for v in rr) for _,rr in rs]
    base=[statistics.median(v['stats']['total_ms'] for v in r['responses']['fixed']) for r,_ in rs]
    admitted=[rr[0]['stats']['scored'] for _,rr in rs];baseline=[r['responses']['fixed'][0]['stats']['scored'] for r,_ in rs]
    comp=collections.defaultdict(list);matched=collections.defaultdict(list); cov=0;slots=0;unchanged=0; lexical_recall=[];hits_recall=[]; empty=0; bstats=[]
    known_useful=known_kept=src=src_kept=0
    for r,rr in rs:
        x=rr[0];old=r['responses']['fixed'][0];d=qrows[r['qid']];b=x['ids'];l=set(x['lexical_ids'])
        cov+=sum(numeric(d.get(i)) for i in b);slots+=len(b);empty+=not b;unchanged+=old['ids']==b
        for ref in ('fixed','adaptive'):
            a=r['responses'][ref][0]['ids'];comp[ref].append(bounds(d,a,b))
            if all(numeric(d.get(i)) for i in a+b):matched[ref].append((pf([d[i] for i in a]),pf([d[i] for i in b])))
        lexical_recall.append(len(set(old['lexical_ids'])&l)/len(old['lexical_ids']))
        hits_recall.append(len(set(old['ids'])&set(b))/len(old['ids']))
        relevant={i for i,g in d.items() if numeric(g) and g>=2}
        known_useful+=len(relevant);known_kept+=len(relevant&l)
        pos=positives[r['qid']];src+=len(pos);src_kept+=len(pos&l)
        if x['stats'].get('boolean'):bstats.append(x['stats']['boolean'])
    rec={'ms':stats(times),'paired_ms_ratio':stats([b/a for a,b in zip(base,times,strict=True)]),'scored':stats(admitted),'total_scored_ratio':sum(admitted)/sum(baseline),'lexical_top50_recall':statistics.mean(lexical_recall),'fixed_final_top10_recall':statistics.mean(hits_recall),'unchanged_top10_queries':unchanged,'known_useful_recall_at50':known_kept/known_useful,'source_positive_recall_at50':src_kept/src if src else None,'empty_queries':empty,'numeric_slot_coverage':cov/slots if slots else None,'slots':slots,'comparisons':{}}
    for ref in ('fixed','adaptive'):
        m=matched[ref];c=comp[ref]
        rec['comparisons'][ref]={'matched_complete_queries':len(m),'matched_pfound':{'base':statistics.mean(a for a,b in m),'policy':statistics.mean(b for a,b in m)} if m else None,'pfound_delta_bounds':[statistics.mean(a for a,b in c),statistics.mean(b for a,b in c)]}
    if bstats:
        rec['boolean']={'union_rows':sum(r['union_rows'] for r in bstats),'admitted_rows':sum(r['admitted_rows'] for r in bstats),'admitted_fraction':sum(r['admitted_rows'] for r in bstats)/sum(r['union_rows'] for r in bstats),'exact_formulas':sum(r['exact_formula'] for r in bstats),'clauses':stats([r['clause_count'] for r in bstats]),'unresolved':stats([r['unresolved_clauses'] for r in bstats]),'compile_ms':stats([r['compile_ms'] for r in bstats]),'certified_rows':sum(r.get('certified_rows',0) for r in bstats),'exact_refined_rows':sum(r.get('exact_refined_rows',0) for r in bstats),'weighted_boolean_atoms':stats([r.get('weighted_boolean_atoms') or 0 for r in bstats]),'weighted_scalar_atoms':stats([r.get('weighted_scalar_atoms') or 0 for r in bstats]),'weighted_subclauses':stats([r.get('weighted_subclauses') or 0 for r in bstats])}
    summary[name]=rec
(D/'summary.json').write_text(json.dumps(summary,indent=2)+'\n')
print(json.dumps(summary,indent=2))
