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

function request() {
  const opt = id => get(id).value.trim() || undefined;
  return {
    query: get('query').value.trim(), limit,
    ranking: get('ranker').value, quorum: get('gate').value,
    filters: {
      wiki: opt('wiki'), edited_from: opt('from'), edited_to: opt('to'),
      include_missing_dates: get('undated').checked,
      phrase: opt('phrase'), exclude_phrase: opt('exclude'), field: get('field').value,
    },
  };
}

function details() {
  const s = data.stats;
  const ms = t => t.toFixed(2) + ' ms';
  const stats = [
    ['Ranking', submitted.rank],
    ['Distinct query words', data.terms.length],
    ['Minimum matches', s.minimum_match],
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
  get('stats').replaceChildren(...stats.flatMap(([label,value]) => [
    element('dt', label), element('dd', value),
  ]));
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
  get('summary').textContent = count
    ? (first + 1) + '–' + (first + list.length) + ' of ' + top + ' for ' + query
    : 'Try fewer words or relax the filters for ' + query + '.';
  get('hits').start = first + 1;
  get('hits').replaceChildren(...list.map(hit => {
    const item = document.createElement('li');
    const title = link(hit.title, hit.url, 'title');
    title.lang = hit.wiki === 'enwiki' ? 'en' : 'fr';
    const row = element('div', '', 'byline');
    const source = link('Stored text ↗', '/api/articles/' + hit.id + '/source', 'source');
    source.setAttribute('aria-label', 'Stored text for ' + hit.title);
    row.append(
      element('span', title.lang.toUpperCase(), 'lang ' + hit.wiki),
      element('span', hit.edited_on ? 'Edited ' + hit.edited_on : 'Edit date unknown'),
      element('span', hit.matched_words + ' of ' + data.terms.length + ' words'),
      source,
    );
    item.append(title, row);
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
  if (!input.query) {
    get('query').focus();
    return error('Enter a search query.');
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
  get('welcome').hidden = get('results').hidden = true;
  working(true);
  dirty = false;
  try {
    const response = await fetch('/api/articles', {
      method: 'POST', headers: {'content-type':'application/json'}, body: JSON.stringify(input),
    });
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || 'Search failed.');
    data = result;
    page = 0;
    submitted = {query:input.query, rank};
    history.replaceState(null,'','/?' + params.toString());
    document.title = submitted.query + ' · Article search';
    if (compact.matches) controls.open = false;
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
  const {index, model_budget} = await response.json();
  get('index-total').textContent = format.format(index.documents) + (index.sampled ? ' sampled articles' : ' articles');
  get('collection').textContent = 'Search ' + format.format(index.enwiki) + ' English and ' +
    format.format(index.frwiki) + ' French articles together, or narrow your results by language, date and phrase.';
  if (model_budget) {
    get('ranker').add(new Option('Trained reranker', 'learned'), 0);
    get('gate').add(new Option('Learned minimum', 'adaptive'));
    defaultOrder = 'learned';
    limit = Math.min(50, model_budget);
  }
  get('ranker').value = defaultOrder;
  const params = new URLSearchParams(location.search);
  for (const el of form.elements) {
    if (!el.name || !params.has(el.name)) continue;
    const val = params.get(el.name);
    if (el.type === 'checkbox') el.checked = val === 'on';
    else if (!el.options || [...el.options].some(o => o.value === val)) el.value = val;
  }
  ready = true;
  working(false);
  if (get('query').value) await run();
}
init().catch(e => error(e.message));
