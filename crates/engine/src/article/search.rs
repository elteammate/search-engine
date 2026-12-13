//! Shared article retrieval. Frequencies and IDF are global, even when a
//! filter admits just one wiki. Score ties use ascending original document ID.
use super::{
    ArticleIndex, Coordinates, Field, Filters, Page, Wiki, filters::Predicate, invalid,
    reader::PostingList,
};
use crate::{Term, tokenizer};
use serde::{Deserialize, Serialize};
use std::{
    cmp::{Ordering, Reverse},
    collections::BinaryHeap,
    io,
    sync::Arc,
    time::Instant,
};

pub(super) const MAX_WORDS: usize = 24;
pub(super) fn bad(s: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s.into())
}

pub(super) fn analyze_text(text: &str) -> io::Result<Vec<Term>> {
    if text.len() > 2048 {
        return Err(bad("query and each phrase are limited to 2048 bytes"));
    }
    let tokens: Vec<_> = tokenizer::tokenize(text).collect();
    if !(1..=MAX_WORDS).contains(&tokens.len()) {
        return Err(bad(format!(
            "expected 1 to {MAX_WORDS} analyzed words in each query or phrase"
        )));
    }
    Ok(tokens)
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Ranking {
    /// One BM25 field with title and body concatenated.
    Bm25,
    /// Separate title and body saturation and length normalization.
    Fields,
    /// Fields and a bounded early-position signal.
    #[default]
    Early,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SearchRequest {
    pub query: String,
    #[serde(default = "default_limit")]
    pub limit: usize,
    #[serde(default)]
    pub filters: Filters,
    #[serde(default)]
    pub ranking: Ranking,
    #[serde(default = "default_min")]
    pub minimum_match: usize,
}
fn default_limit() -> usize {
    10
}
fn default_min() -> usize {
    1
}

#[derive(Debug, Serialize)]
pub struct Hit {
    pub id: u32,
    pub wiki: Wiki,
    pub source_page_id: u64,
    pub title: Term,
    pub url: String,
    pub edited_on: Option<String>,
    pub score: f64,
    pub matched_words: u32,
}

#[derive(Debug, Default, Serialize)]
pub struct Stats {
    pub postings: u64,
    pub scored: u32,
    pub forward_checked: u32,
    pub lookup_ms: f64,
    pub scoring_ms: f64,
    pub forward_ms: f64,
    pub total_ms: f64,
}

#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub hits: Vec<Hit>,
    pub terms: Vec<Term>,
    pub stats: Stats,
}

pub(super) struct Word {
    pub text: Term,
    pub list: Arc<PostingList>,
    pub idf: f64,
}

pub(super) struct Query {
    pub words: Vec<Word>,
    pub sequence: Vec<usize>,
    pub avg: [f64; 2],
}

impl Query {
    fn new(index: &ArticleIndex, words: Vec<Term>) -> io::Result<Self> {
        let n = f64::from(index.info.documents);
        let mut unique: Vec<Word> = Vec::new();
        let mut sequence = Vec::new();
        for term in words {
            if let Some(i) = unique.iter().position(|w| w.text == term) {
                sequence.push(i);
            } else {
                let list = Arc::new(index.lookup(&term)?);
                let idf = ((n + 1.) / (f64::from(list.df) + 0.5)).ln();
                sequence.push(unique.len());
                unique.push(Word {
                    text: term,
                    idf,
                    list,
                });
            }
        }
        Ok(Self {
            words: unique,
            sequence,
            avg: index.info.tokens.map(|v| (v as f64 / n).max(f64::EPSILON)),
        })
    }
}

#[inline]
pub(super) fn bm25(tf: u32, len: u32, avg: f64, k: f64, b: f64) -> f64 {
    if tf == 0 {
        return 0.;
    }
    let tf = f64::from(tf);
    tf * (k + 1.) / (tf + k * (1. - b + b * f64::from(len) / avg))
}

/// Strongest forward-ordered adjacent-query-pair evidence among the *stored* offsets.
pub(super) fn early(a: Field, b: Field) -> f64 {
    let mut gap = u32::MAX;
    for &left in a.positions() {
        for &right in b.positions() {
            if right > left {
                gap = gap.min(right - left);
            }
        }
    }
    if gap == u32::MAX {
        0.
    } else {
        1. / f64::from(gap)
    }
}

pub(super) fn early_pairs(q: &Query, coords: &[Coordinates]) -> [f64; 2] {
    let mut result = [0., 0.];
    for pair in q.sequence.windows(2) {
        let (l, r) = (pair[0], pair[1]);
        let (a, b) = (coords[l], coords[r]);
        let w = q.words[l].idf.min(q.words[r].idf);
        result[0] += w * early(a.title, b.title);
        result[1] += w * early(a.body, b.body);
    }
    result
}

pub(super) fn score(q: &Query, p: &Page, coords: &[Coordinates], ranking: Ranking) -> f64 {
    let [t, b] = p.lengths;
    let [at, ab] = q.avg;
    let mut sum = 0.;
    for (word, c) in q.words.iter().zip(coords) {
        let (title, body) = (c.title.tf, c.body.tf);
        if title + body == 0 {
            continue;
        }
        sum += word.idf
            * match ranking {
                Ranking::Bm25 => bm25(title + body, t + b, at + ab, 1.2, 0.75),
                _ => 2. * bm25(title, t, at, 1.2, 0.35) + bm25(body, b, ab, 1.2, 0.75),
            };
    }
    if ranking == Ranking::Early {
        let [title, body] = early_pairs(q, coords);
        sum += 0.5 * (2. * title + body);
    }
    sum
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Scored {
    pub row: u32,
    pub matched: u32,
    pub value: f64,
}

impl Ord for Scored {
    fn cmp(&self, b: &Self) -> Ordering {
        self.value.total_cmp(&b.value).then(b.row.cmp(&self.row))
    }
}
impl PartialOrd for Scored {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Scored {
    fn eq(&self, b: &Self) -> bool {
        self.cmp(b) == Ordering::Equal
    }
}
impl Eq for Scored {}

struct Pool {
    limit: usize,
    best: BinaryHeap<Reverse<Scored>>,
    pending: Option<Vec<Scored>>,
}

impl Pool {
    fn new(limit: usize, forward: bool) -> Self {
        Self {
            limit,
            best: BinaryHeap::with_capacity(limit),
            pending: forward.then(Vec::new),
        }
    }

    fn push(&mut self, s: Scored) {
        if let Some(all) = &mut self.pending {
            all.push(s);
        } else if self.best.len() < self.limit {
            self.best.push(Reverse(s));
        } else if self.best.peek().is_some_and(|worst| s > worst.0) {
            *self.best.peek_mut().unwrap() = Reverse(s);
        }
    }

    fn finish(
        self,
        index: &ArticleIndex,
        filter: &Predicate,
        stats: &mut Stats,
    ) -> io::Result<Vec<Scored>> {
        let Some(all) = self.pending else {
            return Ok(self
                .best
                .into_sorted_vec()
                .into_iter()
                .map(|s| s.0)
                .collect());
        };
        // The predicate is not monotonic in score. Keep every possible row
        // until the forward index confirms enough eligible results.
        let mut heap = BinaryHeap::from(all);
        let mut result = Vec::with_capacity(self.limit);
        while let Some(s) = heap.pop() {
            stats.forward_checked += 1;
            if filter.accepts(index, &index.pages[s.row as usize - 1])? {
                result.push(s);
                if result.len() == self.limit {
                    break;
                }
            }
        }
        Ok(result)
    }
}

impl ArticleIndex {
    fn collect(
        &self,
        q: &Query,
        filter: &Predicate,
        request: &SearchRequest,
        limit: usize,
        stats: &mut Stats,
    ) -> io::Result<Vec<Scored>> {
        let required = filter.requirements(|t| {
            if let Some(word) = q.words.iter().find(|w| w.text == *t) {
                Ok(word.list.clone())
            } else {
                self.lookup(t).map(Arc::new)
            }
        })?;
        let mut checks = filter.cursors(&required);
        let mut cursors: Vec<_> = q.words.iter().map(|w| w.list.cursor()).collect();
        let mut heads = [0; MAX_WORDS];
        for (i, c) in cursors.iter_mut().enumerate() {
            if c.next()? {
                heads[i] = c.row;
            }
        }
        let mut results = Pool::new(limit, filter.exact());
        let mut coords = [Coordinates::default(); MAX_WORDS];
        let n = q.words.len();
        while let Some(row) = heads[..n].iter().copied().filter(|&r| r != 0).min() {
            let page = self
                .pages
                .get(row as usize - 1)
                .ok_or_else(|| invalid("row beyond page count"))?;
            let mut matched = 0;
            for (i, c) in cursors.iter_mut().enumerate() {
                if heads[i] == row {
                    matched += 1;
                    coords[i] = c.hit;
                    heads[i] = if c.next()? { c.row } else { 0 };
                } else {
                    coords[i] = Coordinates::default();
                }
            }
            if matched < request.minimum_match
                || !filter.meta(page)
                || !filter.possible(row, &mut checks)?
            {
                continue;
            }
            stats.scored += 1;
            let value = score(q, page, &coords[..n], request.ranking);
            results.push(Scored {
                row,
                matched: matched as u32,
                value,
            });
        }
        let before = Instant::now();
        let rows = results.finish(self, filter, stats)?;
        stats.forward_ms = before.elapsed().as_secs_f64() * 1000.;
        Ok(rows)
    }

    fn hit(&self, s: Scored) -> Hit {
        let p = &self.pages[s.row as usize - 1];
        let lang = match p.wiki {
            Wiki::En => "en",
            Wiki::Fr => "fr",
        };
        Hit {
            id: p.id,
            wiki: p.wiki,
            source_page_id: p.source_page_id,
            title: p.title.clone(),
            url: format!("https://{lang}.wikipedia.org/?curid={}", p.source_page_id),
            edited_on: p.edited_on(),
            score: s.value,
            matched_words: s.matched,
        }
    }

    pub fn search(&self, request: &SearchRequest) -> io::Result<SearchResult> {
        let start = Instant::now();
        if !(1..=100).contains(&request.limit) {
            return Err(bad("limit must be between 1 and 100"));
        }
        let filter = request.filters.prepare()?;
        let tokens = analyze_text(&request.query)?;
        let q = Query::new(self, tokens)?;
        if !(1..=q.words.len()).contains(&request.minimum_match) {
            return Err(bad(
                "minimum_match must be between one and the distinct query word count",
            ));
        }
        let mut stats = Stats {
            postings: q.words.iter().map(|w| u64::from(w.list.df)).sum(),
            lookup_ms: start.elapsed().as_secs_f64() * 1000.,
            ..Default::default()
        };
        let scoring = Instant::now();
        let rows = self.collect(&q, &filter, request, request.limit, &mut stats)?;
        stats.scoring_ms = scoring.elapsed().as_secs_f64() * 1000. - stats.forward_ms;
        let hits = rows.into_iter().map(|s| self.hit(s)).collect();
        let terms = q.words.into_iter().map(|w| w.text).collect();
        stats.total_ms = start.elapsed().as_secs_f64() * 1000.;
        Ok(SearchResult { hits, terms, stats })
    }
}
