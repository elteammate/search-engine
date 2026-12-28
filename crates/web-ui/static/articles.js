'use strict';

const get = id => document.getElementById(id);
const form = get('form');
const controls = get('controls');
const compact = window.matchMedia('(max-width: 700px)');
const format = new Intl.NumberFormat('en-US');
const size = 10;
let ready = false;
let running = false;
let defaultOrder = 'early';
let limit = 50;
let data;
let page;
let submitted;
let dirty = false;
let inspection;

// Deliberately not localStorage, URL state, cookies, or server-side session state.
let sessionAvailable = false;
let sessionGeneration = 0;
let sessionQueries = [];
let sessionClicks = [];
const sessionEnabled = () => sessionAvailable && get('personalize').checked;
const recent = (events, now) => events.filter(e => now - e.time <= 1800000).slice(-16);

function sessionPayload(now = Date.now()) {
  if (!sessionEnabled()) return undefined;
  sessionQueries = recent(sessionQueries, now);
  sessionClicks = recent(sessionClicks, now);
  let bytes = 0;
  const queries = [];
  for (const event of [...sessionQueries].reverse()) {
    bytes += new TextEncoder().encode(event.query).length;
    if (bytes > 8192) break;
    queries.unshift({query: event.query, age_seconds: (now-event.time)/1000});
  }
  return {queries, clicks:sessionClicks.map(e=>({doc_id:e.doc_id,age_seconds:(now-e.time)/1000}))};
}
function sessionStatus() {
  const payload = sessionPayload();
  get('session-history-count').textContent = payload ?
    payload.queries.length+' searches · '+payload.clicks.length+' clicks' : 'Off · no history';
}
function resetSession() {
  sessionGeneration++;
  sessionQueries = [];
  sessionClicks = [];
  sessionStatus();
}
function recordSessionClick(id) {
  if (!sessionEnabled()) return;
  sessionClicks = [...recent(sessionClicks,Date.now()),{doc_id:id,time:Date.now()}].slice(-16);
  sessionStatus();
}
get('personalize').addEventListener('change', () => { resetSession(); changed(); });
get('session-reset').addEventListener('click', () => { resetSession(); changed(); });

function responsive() {
  controls.open = !compact.matches;
  get('query').placeholder = compact.matches ? 'Search articles' : 'Search English and French Wikipedia';
}
responsive();
compact.addEventListener('change', responsive);

function element(tag, text, cls) {
  const el = document.createElement(tag);
  if (cls) el.className = cls;
  el.textContent = text;
  return el;
}

function link(text, url, cls) {
  const a = element('a', text, cls);
  a.href = url;
  a.target = '_blank';
  a.rel = 'noopener noreferrer';
  return a;
}

function error(message) {
  get('error').textContent = message;
  get('error').hidden = !message;
}

function working(value) {
  running = value;
  get('status').textContent = running ? 'Searching the collection…' : '';
  get('submit').disabled = get('apply').disabled = !ready || running;
  for (const button of document.querySelectorAll('.samples button')) button.disabled = !ready || running;
}

function minimumVisibility() {
  const custom = get('gate').value === 'custom';
  get('minimum-row').hidden = get('minimum').disabled = !custom;
  const boolean = get('gate').value.startsWith('boolean');
  get('boolean-row').hidden = get('gate-threshold').disabled = !boolean;
  get('gate-clauses').disabled = !boolean || get('gate').value === 'boolean_exact';
}
get('gate').addEventListener('change', minimumVisibility);

function request() {
  const opt = id => get(id).value.trim() || undefined;
  const custom = get('gate').value === 'custom';
  return {
    query: get('query').value.trim(), limit,
    snippets: get('snippets').value,
    session: sessionPayload(),
    ranking: get('ranker').value, quorum: custom ? 'fixed' : get('gate').value,
    minimum_match: custom ? get('minimum').valueAsNumber : undefined,
    gate_threshold: !get('gate-threshold').disabled && get('gate-threshold').value !== '' ? get('gate-threshold').valueAsNumber : undefined,
    gate_clauses: !get('gate-clauses').disabled && get('gate-clauses').value !== '' ? get('gate-clauses').valueAsNumber : undefined,
    filters: {
      wiki: opt('wiki'), edited_from: opt('from'), edited_to: opt('to'),
      include_missing_dates: get('undated').checked,
      phrase: opt('phrase'), exclude_phrase: opt('exclude'), field: get('field').value,
    },
  };
}

function appliedOptions(input, minimum) {
  const f = input.filters;
  const labels = [];
  if (f.wiki) labels.push(f.wiki === 'enwiki' ? 'English' : 'Français');
  const start = f.edited_from;
  const end = f.edited_to;
  if (start && end) labels.push(start === end ? 'Edited ' + start : 'Edited ' + start + ' to ' + end);
  else if (start) labels.push('Edited from ' + start);
  else if (end) labels.push('Edited through ' + end);
  if ((start || end) && f.include_missing_dates) labels.push('Including undated pages');
  const field = {title:'Title', body:'Body', either:'Title or body'}[f.field];
  if (f.phrase) labels.push(field + ' includes “' + f.phrase + '”');
  if (f.exclude_phrase) {
    const scope = f.field === 'either' ? 'Neither field includes ' : field + ' excludes ';
    labels.push(scope + '“' + f.exclude_phrase + '”');
  }
  if (input.quorum.startsWith('boolean')) {
    labels.push({boolean:'Boolean upper envelope',boolean_strict:'Boolean certified only',boolean_exact:'Exact coverage threshold',boolean_native:'Boolean coverage predicates',boolean_native_strict:'Boolean predicate certified only',boolean_native_hybrid:'Boolean with exact refinement'}[input.quorum]);
  } else if (input.quorum !== 'fixed' || input.minimum_match) {
    labels.push('At least ' + minimum + (minimum === 1 ? ' word' : ' words'));
  }
  return labels.join(' · ');
}

function details() {
  const s = data.stats;
  const ms = t => t.toFixed(2) + ' ms';
  const stats = [
    ['Ranking', submitted.rank],
    ['Distinct query words', data.terms.length],
    [s.boolean ? 'Coverage threshold' : 'Minimum matches', s.boolean ? metric(s.boolean.threshold) : s.minimum_match],
    ['Postings', format.format(s.postings)],
    ['Pages admitted', format.format(s.scored)],
    ['Skipped by score bound', format.format(s.pruned)],
    ['Candidates checked for phrases', format.format(s.forward_checked)],
    ['Stored bodies read', format.format(s.forward_reads)],
    ['Lookup and query analysis', ms(s.lookup_ms)],
    ['First-stage scoring', ms(s.scoring_ms)],
    ['Final eligibility', ms(s.forward_ms)],
    ['Article features', ms(s.features_ms)],
    ['Reranking', ms(s.rerank_ms)],
  ];
  if (s.boolean) {
    stats.push(['Boolean clauses', (s.boolean.native_clauses || s.boolean.clauses).length+' / '+s.boolean.clause_limit],
      ['Before score threshold',format.format(s.boolean.union_rows)],
      ['After score threshold',format.format(s.boolean.admitted_rows)],
      ['Formula compiler',ms(s.boolean.compile_ms)]);
  }
  get('stats').replaceChildren(...stats.flatMap(([label,value]) => [
    element('dt', label), element('dd', value),
  ]));
}

const metric = n => Number(n).toLocaleString('en-US', {maximumFractionDigits: 5});
const elapsed = n => n.toFixed(n < 0.1 ? 3 : 2) + ' ms';
function table(node, headings, rows) {
  const head = document.createElement('thead');
  const tr = document.createElement('tr');
  for (const heading of headings) {
    const th = element('th', heading);
    th.scope = 'col';
    tr.append(th);
  }
  head.append(tr);
  const body = document.createElement('tbody');
  for (const row of rows) {
    const line = document.createElement('tr');
    for (const v of row) {
      const td = document.createElement('td');
      if (typeof v === 'string') td.textContent = v;
      else td.append(v);
      line.append(td);
    }
    body.append(line);
  }
  node.replaceChildren(head,body);
}
function featureGrid(node, names, values) {
  node.replaceChildren(...names.map((name,i) => {
    const box = element('div','','inspect-feature');
    box.append(element('span',name),element('strong',metric(values[i])));
    return box;
  }));
}
function flowStep(title, value, caption) {
  const box = element('div','','pipeline-step');
  box.append(element('div',title,'step-label'),element('strong',value),element('div',caption,'step-caption'));
  return box;
}
function timeline(stages, total) {
  get('inspect-timeline').replaceChildren(...stages.map(stage => {
    const duration = Math.max(0,stage.end_ms-stage.start_ms);
    const row = element('div','','timeline-row');
    const label = element('span',stage.name,'timeline-label');
    const track = element('div','','timeline-track');
    const bar = element('div','',stage.name.startsWith('Inspect') ? 'timeline-bar trace-overhead' : 'timeline-bar');
    bar.style.left = total > 0 ? 100*stage.start_ms/total + '%' : '0%';
    bar.style.width = total > 0 ? 100*duration/total + '%' : '0%';
    bar.title = elapsed(stage.start_ms) + ' → ' + elapsed(stage.end_ms);
    track.append(bar);
    row.append(label, track, element('span',elapsed(duration),'timeline-value'));
    return row;
  }));
}
function candidateFeatures(candidate) {
  const pane = get('candidate-feature-details');
  const selected = candidate && candidate.l2_features;
  pane.hidden = !selected;
  if (!selected) return;
  get('candidate-feature-title').textContent = 'Features · ' + candidate.l1.title;
  const [lexical, margin] = inspection.l2_weights;
  get('candidate-feature-score').textContent =
    'L1 relative × ' + metric(lexical) + ' + model margin ' + metric(candidate.l2_margin) +
    ' × ' + metric(margin) + ' = ' + metric(candidate.l2_score);
  featureGrid(get('candidate-features'),inspection.l2_feature_names,candidate.l2_features);
  pane.open = true;
}
function renderCandidates() {
  const hasModel = inspection.l2_weights !== null;
  const candidates = [...inspection.candidates];
  if (hasModel && get('inspect-order').value === 'l2') {
    candidates.sort((a,b) => a.l2_rank-b.l2_rank);
  }
  const headers = hasModel ?
    ['L1 rank','L2 rank','Change','Article','L1 score','L2 score','Returned'] :
    ['L1 rank','Article','L1 score','Returned'];
  const rows = candidates.map(c => {
    const article = hasModel ? element('button',c.l1.title,'candidate-link') : element('span',c.l1.title);
    if (hasModel) {
      article.type = 'button';
      article.addEventListener('click', () => {
        candidateFeatures(c);
        get('candidate-feature-details').scrollIntoView({block:'nearest'});
      });
    }
    const title = element('div','','candidate-title');
    title.append(article,element('span',c.l1.wiki === 'enwiki' ? 'EN' : 'FR','lang '+c.l1.wiki));
    const end = c.final_rank === null ? '—' : '#' + c.final_rank;
    if (!hasModel) return [String(c.l1_rank),title,metric(c.l1.score),end];
    const change=c.l1_rank-c.l2_rank;
    const sign = change === 0 ? '—' : (change > 0 ? '↑ ' : '↓ ') + Math.abs(change);
    return [String(c.l1_rank),String(c.l2_rank),sign,title,metric(c.l1.score),metric(c.l2_score),end];
  });
  table(get('inspect-candidates'),headers,rows);
  if (!rows.length) {
    const body=get('inspect-candidates').querySelector('tbody');
    const tr=document.createElement('tr'), td=element('td','No eligible candidates.');
    td.colSpan=headers.length; tr.append(td); body.append(tr);
  }
}
get('inspect-order').addEventListener('change',renderCandidates);
function sessionLabel(s) {
  const modes = {baseline:'Baseline order',query_history:'Recent searches',history_plus_categories:'Searches + clicked categories'};
  const reasons = {
    no_history:'No prior queries', candidate_pool_not_compatible:'Pool outside model size range',
    no_article_clicks:'No opened articles', category_cold_read_budget:'Category lookup budget exceeded',
    clicked_articles_have_no_explicit_categories:'Opened articles have no explicit categories',
    complete_category_memberships:'All needed category memberships available',
    category_membership_unavailable:'Some category memberships unavailable',
    requires_learned_ranker:'Requires learned L2', model_unavailable:'Model unavailable',
  };
  return (modes[s.mode] || s.mode)+' · '+(reasons[s.reason] || s.reason);
}
function renderSessionInspector(s, detail, baseline) {
  const box = get('session-inspection');
  box.hidden = !s;
  if (!s) return;
  get('session-inspection-summary').textContent =
    sessionLabel(s)+' · '+s.prior_queries+' prior searches, '+s.prior_clicks+' clicks · '+elapsed(s.elapsed_ms)+
    (s.category_documents_needed ? ' · '+s.category_cache_hits+'/'+s.category_documents_needed+' memberships cached, '+s.category_cold_reads+' read' : '')+
    (s.lambda != null ? ' · rank blend λ='+metric(s.lambda) : '');
  get('session-feature-details').hidden = true;
  get('session-profile').replaceChildren();
  get('session-candidates').replaceChildren();
  if (!detail) return;
  get('session-profile').replaceChildren(element('p', detail.top_categories.length ?
    'Click profile: '+detail.top_categories.map(c=>c.category+' ('+metric(c.weight)+')').join(' · ') :
    'No category profile used.', 'note'));
  const titles = new Map(baseline.map(c=>[c.l1.id,c.l1.title]));
  const rows = [...detail.candidates].sort((a,b)=>a.final_rank-b.final_rank).map(c=>{
    const button = element('button', titles.get(c.id)||String(c.id),'candidate-link');
    button.type = 'button';
    button.addEventListener('click', ()=>{
      get('session-feature-title').textContent = 'Session features · '+button.textContent;
      get('session-category-matches').textContent = c.matching_categories.length ?
        'Matched profile categories: '+c.matching_categories.map(w=>w.category+' ('+metric(w.weight)+')').join(' · ') : 'No matched profile categories.';
      featureGrid(get('session-feature-grid'),detail.feature_names,c.features);
      get('session-feature-details').hidden=false;
      get('session-feature-details').open=true;
    });
    return [button,String(c.l2_rank),String(c.model_rank),String(c.final_rank),metric(c.score)];
  });
  table(get('session-candidates'),['Article','L2 rank','Session rank','Final rank','Session margin'],rows);
}
function renderPipeline() {
  get('pipeline-inspector').hidden = !inspection;
  if (!inspection) return;
  const t=inspection, s=data.stats, hasModel=t.l2_weights !== null;
  get('inspect-total').textContent=elapsed(s.total_ms);
  const flow = [
    flowStep('Query',format.format(t.tokens.length)+' tokens',format.format(t.terms.length)+' distinct'),
    flowStep('L0 · gate',s.boolean ? (s.boolean.mode === 'exact' ? 'Exact score test' : (s.boolean.native_clauses || s.boolean.clauses).length+' clauses') : '≥ '+t.quorum.minimum+' matched',
      s.boolean ? format.format(s.boolean.admitted_rows)+' admitted' : {fixed:'Fixed',half:'Half',adaptive:'Learned'}[t.quorum.policy]),
    flowStep('L1 · retrieval',format.format(t.retained)+' retained',format.format(s.scored)+' admitted · '+format.format(s.pruned)+' pruned'),
    flowStep('L2 · rerank',hasModel ? format.format(t.retained)+' scored' : 'Skipped',hasModel ? t.l2_feature_names.length+' features' : 'Lexical order'),
    flowStep('Results',format.format(data.hits.length)+' returned',t.lexical_ranking+(hasModel?' → learned':''))
  ];
  if (s.personalization) flow.splice(4,0,flowStep('L3 · Session',
    s.personalization.mode === 'baseline' ? 'Skipped' : 'Reordered',elapsed(s.personalization.elapsed_ms)));
  get('inspect-flow').replaceChildren(...flow);
  renderSessionInspector(s.personalization,t.personalization,t.candidates);
  timeline(t.stages,s.total_ms);
  get('inspect-query').replaceChildren(element('p',t.query,'inspect-query-text'),
    element('div','', 'inspect-tokens'));
  const chips=get('inspect-query').lastElementChild;
  chips.append(...t.tokens.map(token=>element('span',token,'inspect-token')));
  table(get('inspect-terms'),['Term','Document frequency','IDF','Payload bytes','Lookup'],
    t.terms.map(w => [w.term,format.format(w.df),metric(w.idf),format.format(w.payload_bytes),w.source]));
  const gate=t.quorum, evalGate=gate.evaluation;
  const qinfo = [
    element('p','Require ' + gate.minimum + ' of ' + t.terms.length + ' distinct terms.','inspect-query-text'),
  ];
  if (s.boolean) {
    const b=s.boolean;
    qinfo.splice(0,qinfo.length, element('p','Coverage score ≥ '+metric(b.threshold),'inspect-query-text'));
    qinfo.push(element('p',format.format(b.admitted_rows)+' / '+format.format(b.union_rows)+' union-matched pages admitted.','note'));
    if (b.mode === 'exact') qinfo.push(element('p','Exact numeric coverage test; no formula approximation.','note'));
    else {
      qinfo.push(element('p',(b.native_clauses || b.clauses).length+' / '+b.clause_limit+' OR clauses; '+b.unresolved_clauses+' unresolved cubes. '+
        ((b.mode === 'strict' || b.mode === 'native_strict') ? 'Unresolved cubes excluded; may lose score-qualified pages.' :
          b.mode === 'native_hybrid' ? 'Unresolved matches checked with the exact score; no threshold approximation.' :
          b.exact_formula ? 'Every score-qualified match represented.' : 'Unresolved cubes included conservatively; may admit below-threshold pages.'),'note'));
      const rows=(b.native_clauses || b.clauses).map((clause,i)=>{
        if (clause.tests) {
          const tests=clause.tests.map(test=>{
            if (test.feature === 'coverage_words' || test.feature === 'title_hits') {
              const field=test.feature === 'title_hits' ? 'title words' : 'query words';
              return (test.greater?'≥ '+(Math.floor(test.threshold)+1):'≤ '+Math.floor(test.threshold))+' '+field;
            }
            if (test.feature==='coverage_rarest' && test.threshold===0.5) {
              const max=Math.max(...t.terms.map(w=>w.idf));
              const rare=t.terms.filter(w=>w.idf===max).map(w=>w.term).join(' OR ');
              return (test.greater?'RAREST: ':'NOT RAREST: ')+rare;
            }
            return test.feature.replaceAll('_',' ')+' '+(test.greater?'>':'≤')+' '+metric(test.threshold);
          });
          return [String(i+1),tests.join(' AND ') || 'Any matched word',clause.certified?'Certified':'Conservative'];
        }
        const literals=[];
        for (const [field,kind] of [['any',''],['absent','NOT '],['title','TITLE:'],['no_title','NOT TITLE:']]) {
          t.terms.forEach((term,j)=>{if ((clause[field] & (1<<j))!==0) literals.push(kind+term.term);});
        }
        return [String(i+1),literals.join(' AND ') || 'Any matched word',clause.certified?'Certified':'Conservative'];
      });
      const formula=element('div','','inspect-formula');
      table(formula,['OR clause','Required literals','Status'],rows);
      qinfo.push(formula);
    }
    if (b.mode === 'native_hybrid') qinfo.push(element('p',format.format(b.certified_rows)+' certified above threshold; '+format.format(b.exact_refined_rows)+' exactly refined.','note'));
    if (b.native_atoms !== undefined && b.native_atoms !== null) {
      qinfo.push(element('p',b.native_atoms+' unique threshold predicates; '+b.weighted_boolean_atoms+' weighted predicates expanded to '+b.weighted_subclauses+' Boolean subclauses; '+b.weighted_scalar_atoms+' use exact weighted-sum fallback.','note'));
    }
    qinfo.push(element('p','This gate uses shallow match and title coverage, not the full L2 ranker. Formula compilation: '+elapsed(b.compile_ms)+'.','note'));
  } else if (evalGate) {
    qinfo.push(element('p','Raw fraction '+metric(evalGate.raw_fraction)+' + offset '+metric(evalGate.offset)+' = '+metric(evalGate.adjusted_fraction),'note'));
    qinfo.push(element('p','× '+t.terms.length+' words = '+metric(evalGate.unrounded_count)+'; round and clamp to [1, '+t.terms.length+'] → '+evalGate.minimum,'note'));
  } else {
    qinfo.push(element('p',gate.policy === 'half' ? 'Ceiling of half the distinct query words. No learned quorum evaluated.' : 'Fixed minimum requested. No learned quorum evaluated.','note'));
  }
  get('inspect-quorum').replaceChildren(...qinfo);
  const gateDetails=get('gate-input-details');
  gateDetails.hidden=!gate.input;
  gateDetails.open=false;
  if (gate.input) featureGrid(get('inspect-gate-inputs'),gate.input.names,gate.input.values);
  let text = format.format(s.postings)+' logical postings · '+format.format(s.scored)+' admitted by quorum and filter prechecks · '+format.format(s.pruned)+' pruned by score bounds · '+format.format(Math.max(0,s.scored-s.pruned))+' not score-pruned.';
  text += ' '+format.format(s.forward_checked)+' exact eligibility checks, '+format.format(s.forward_reads)+' body reads. Pool budget '+t.candidate_budget+'.';
  if (t.blocks) text += ' Block payload: '+format.format(t.blocks.bytes_read)+' bytes read of '+format.format(t.blocks.bytes)+' available.';
  if(t.retained>t.candidates.length) text += ' Showing the first '+t.candidates.length+' L1 candidates only.';
  if(hasModel)text += ' Select an article to inspect its L2 input features.';
  get('inspect-pool-note').textContent=text;
  get('inspect-order').disabled=!hasModel;
  get('inspect-order').value='l1';
  candidateFeatures(null);
  renderCandidates();
}
function render() {
  const first = page * size;
  const pages = Math.ceil(data.hits.length / size);
  const list = data.hits.slice(first, first + size);
  get('results').hidden = false;
  get('results-title').textContent = list.length ? 'Articles' : 'No matching articles';
  get('duration').textContent = data.stats.total_ms.toFixed(1) + ' ms';
  const query = '“' + submitted.query + '”';
  const count = data.hits.length;
  const top = count === limit ? 'the top ' + count : count;
  const shown = count === 1 ? '1 result' : (first + 1) + '–' + (first + list.length) + ' of ' + top;
  get('summary').textContent = count ? shown + ' for ' + query : 'Try fewer words or relax the filters for ' + query + '.';
  get('applied').textContent = submitted.options;
  get('applied').hidden = !submitted.options;
  get('session-summary').hidden = !data.stats.personalization;
  if (data.stats.personalization) get('session-summary').textContent = sessionLabel(data.stats.personalization);
  get('hits').start = first + 1;
  get('hits').replaceChildren(...list.map(hit => {
    const item = document.createElement('li');
    const title = link(hit.title, hit.url, 'title');
    title.lang = hit.wiki === 'enwiki' ? 'en' : 'fr';
    const row = element('div', '', 'byline');
    const source = link('Stored text ↗', '/api/articles/' + hit.id + '/source', 'source');
    source.setAttribute('aria-label', 'Stored text for ' + hit.title);
    for (const a of [title,source]) {
      a.addEventListener('click',()=>recordSessionClick(hit.id));
      a.addEventListener('auxclick',e=>{if(e.button===1)recordSessionClick(hit.id);});
    }
    row.append(
      element('span', title.lang.toUpperCase(), 'lang ' + hit.wiki),
      element('span', hit.edited_on ? 'Edited ' + hit.edited_on : 'Edit date unknown'),
      element('span', hit.matched_words + ' of ' + data.terms.length + (data.terms.length === 1 ? ' word' : ' words')),
      source,
    );
    item.append(title);
    if (hit.snippet && hit.snippet.text) {
      const passage = element('p', hit.snippet.text + (hit.snippet.truncated ? '…' : ''), 'article-passage');
      passage.lang = title.lang;
      item.append(passage);
    }
    item.append(row);
    return item;
  }));
  document.querySelector('nav').hidden = pages < 2;
  get('page').textContent = 'Page ' + (page + 1) + ' of ' + pages;
  get('prev').disabled = page === 0;
  get('next').disabled = page + 1 >= pages;
  details();
  get('results-title').focus({preventScroll:true});
  if (get('results-title').getBoundingClientRect().top < 0) {
    get('results-title').scrollIntoView({block:'start'});
  }
}

async function run() {
  if (!ready || running) return;
  error('');
  const input = request();
  const generation = sessionGeneration;
  if (!input.query) {
    get('query').focus();
    return error('Enter a search query.');
  }
  if (!get('minimum').checkValidity()) {
    controls.open = true;
    get('minimum').reportValidity();
    return;
  }
  for (const id of ['gate-threshold','gate-clauses']) {
    if (!get(id).disabled && !get(id).checkValidity()) {
      controls.open=true;get(id).reportValidity();return;
    }
  }
  if (input.filters.edited_from && input.filters.edited_to &&
      input.filters.edited_from > input.filters.edited_to) {
    controls.open = true;
    get('from').focus();
    return error('The start date must be on or before the end date.');
  }
  const params = new URLSearchParams();
  for (const [key, value] of new FormData(form)) {
    if (value) params.set(key, value);
  }
  const rank = get('ranker').selectedOptions[0].textContent;
  const inspect = get('inspect').checked;
  get('welcome').hidden = get('results').hidden = true;
  working(true);
  dirty = false;
  try {
    const response = await fetch(inspect ? '/api/articles/inspect' : '/api/articles', {
      method: 'POST', headers: {'content-type':'application/json'}, body: JSON.stringify(input),
    });
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || 'Search failed.');
    data = inspect ? result.result : result;
    inspection = inspect ? result.inspection : undefined;
    if (input.session && generation===sessionGeneration && sessionEnabled()) {
      sessionQueries = [...recent(sessionQueries,Date.now()),{query:input.query,time:Date.now()}].slice(-16);
      sessionStatus();
    }
    page = 0;
    submitted = {query:input.query, rank, options:appliedOptions(input, data.stats.minimum_match)};
    history.replaceState(null,'','/?' + params.toString());
    document.title = submitted.query + ' · Article search';
    if (compact.matches) controls.open = false;
    renderPipeline();
    render();
  } catch (err) {
    error(err.message);
  } finally {
    working(false);
    if (dirty) changed();
  }
}

function changed() {
  dirty = true;
  if (!running && !get('results').hidden) {
    get('status').textContent = 'Run the search again to apply your changes.';
  }
}
form.addEventListener('submit', e => {e.preventDefault(); run();});
form.addEventListener('input', changed);
get('prev').addEventListener('click', () => {page--; render();});
get('next').addEventListener('click', () => {page++; render();});
get('clear').addEventListener('click', () => {
  const query = get('query').value;
  form.reset();
  resetSession();
  minimumVisibility();
  get('query').value = query;
  get('ranker').value = defaultOrder;
  error('');
  changed();
});
for (const button of document.querySelectorAll('.samples button')) {
  button.addEventListener('click', () => {
    get('query').value = button.textContent;
    run();
  });
}

async function init() {
  working(false);
  const response = await fetch('/api/articles');
  if (!response.ok) throw new Error('The collection is unavailable.');
  const {index, model_budget, model_label, model_boolean_gate, boolean_gate_defaults, model_snippets, personalization} = await response.json();
  if (!model_snippets) {
    get('snippets').querySelector('option[value="learned"]').disabled = true;
    get('snippets').value = 'lexical';
  }
  get('index-total').textContent = format.format(index.documents) + (index.sampled ? ' sampled articles' : ' articles');
  get('collection').textContent = 'Search ' + format.format(index.enwiki) + ' English and ' +
    format.format(index.frwiki) + ' French articles together, or narrow your results by language, date and phrase.';
  if (model_budget) {
    get('ranker').add(new Option(model_label || 'Trained reranker', 'learned'), 0);
    get('gate').add(new Option('Learned minimum', 'adaptive'));
    if (model_boolean_gate) {
      get('gate').add(new Option('Boolean score gate (exact)', 'boolean_native_hybrid'));
      get('gate').add(new Option('Boolean score gate (bounded)', 'boolean_native'));
      if (boolean_gate_defaults) {
        get('gate-threshold').placeholder = String(boolean_gate_defaults.threshold);
        get('gate-clauses').placeholder = String(boolean_gate_defaults.max_clauses);
      }
    }
    defaultOrder = 'learned';
    limit = Math.min(50, model_budget);
  }
  sessionAvailable = !!personalization?.available;
  get('session-controls').hidden = !sessionAvailable;
  get('personalize').checked = false;
  sessionStatus();
  get('ranker').value = defaultOrder;
  const params = new URLSearchParams(location.search);
  for (const el of form.elements) {
    if (!el.name || !params.has(el.name)) continue;
    const val = params.get(el.name);
    if (el.type === 'checkbox') el.checked = val === 'on';
    else if (!el.options || [...el.options].some(o => o.value === val)) el.value = val;
  }
  minimumVisibility();
  ready = true;
  working(false);
  if (get('query').value) await run();
}
init().catch(e => error(e.message));
