//! Shared article retrieval. Frequencies and IDF are global, even when a
//! filter admits just one wiki. Score ties use ascending original document ID.
use super::{
    ArticleIndex, ArticleModel, BlockWork, Coordinates, Field, Filters, Page, SearchAudit, Wiki,
    boolean_gate::{BooleanInspection, Gate, Mode},
    features::Context,
    filters::Predicate,
    inspection::{CANDIDATE_CAP, CandidateInspection, InspectedSearch, Inspection},
    invalid,
    reader::PostingList,
};
use super::{SessionHistory, SessionModel, SessionSummary};
use crate::{Term, tokenizer};
use serde::{Deserialize, Serialize};
use std::{
    cmp::{Ordering, Reverse},
    collections::{BinaryHeap, HashMap},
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
    /// Boosted reranking on the eligible early-position pool.
    Learned,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Quorum {
    #[default]
    Fixed,
    Half,
    Adaptive,
    /// Upper envelope of a bounded, query-specific Boolean score formula.
    Boolean,
    /// Retain only certified score-threshold cubes (may miss other matches).
    BooleanStrict,
    /// Exact numeric coverage threshold, for a reference comparison.
    BooleanExact,
    /// Formula over native coverage split predicates and weighted bit masks.
    BooleanNative,
    BooleanNativeStrict,
    /// Refine only unresolved predicate cubes with the exact numeric model.
    BooleanNativeHybrid,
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
    #[serde(default)]
    pub quorum: Quorum,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_threshold: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate_clauses: Option<usize>,
    #[serde(default)]
    pub snippets: super::SnippetMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionHistory>,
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
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<super::Snippet>,
}

#[derive(Debug, Default, Serialize)]
pub struct Stats {
    pub minimum_match: usize,
    pub postings: u64,
    /// Number admitted by the quorum and lossless filter prechecks.
    pub scored: u32,
    /// Admitted rows whose score upper bound lost to the current Kth.
    pub pruned: u32,
    pub forward_checked: u32,
    pub forward_reads: u32,
    pub lookup_ms: f64,
    pub scoring_ms: f64,
    pub forward_ms: f64,
    pub features_ms: f64,
    pub rerank_ms: f64,
    pub snippet_ms: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub match_counts: Vec<u32>,
    pub total_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub boolean: Option<BooleanInspection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub personalization: Option<SessionSummary>,
}

#[derive(Debug, Serialize)]
pub struct SearchResult {
    pub hits: Vec<Hit>,
    pub terms: Vec<Term>,
    pub stats: Stats,
}

pub(super) enum Source {
    Full(Arc<PostingList>),
    Blocks(Arc<super::blocks::List>),
}

pub(super) struct Word {
    pub text: Term,
    pub source: Source,
    pub idf: f64,
}

impl Word {
    pub fn df(&self) -> u32 {
        match &self.source {
            Source::Full(list) => list.df,
            Source::Blocks(list) => list.df,
        }
    }

    pub fn full(&self) -> io::Result<&Arc<PostingList>> {
        match &self.source {
            Source::Full(list) => Ok(list),
            Source::Blocks(_) => Err(invalid("this request requires a complete posting list")),
        }
    }
}

pub(super) struct Query {
    pub words: Vec<Word>,
    pub sequence: Vec<usize>,
    pub avg: [f64; 2],
    pub tuning: Tuning,
}

impl Query {
    fn new(index: &ArticleIndex, words: Vec<Term>, blocked: bool) -> io::Result<Self> {
        let n = f64::from(index.info.documents);
        let mut unique: Vec<Word> = Vec::new();
        let mut sequence = Vec::new();

        for term in words {
            if let Some(i) = unique.iter().position(|w| w.text == term) {
                sequence.push(i);
            } else {
                let mut word = Word {
                    source: if blocked
                        && let Some(list) = index.blocks.as_ref().and_then(|t| t.terms.get(&term))
                    {
                        Source::Blocks(Arc::clone(list))
                    } else {
                        Source::Full(Arc::new(index.lookup(&term)?))
                    },
                    text: term,
                    idf: 0.,
                };
                word.idf = ((n + 1.) / (f64::from(word.df()) + 0.5)).ln();
                sequence.push(unique.len());
                unique.push(word);
            }
        }

        Ok(Self {
            words: unique,
            sequence,
            avg: index.info.tokens.map(|v| (v as f64 / n).max(f64::EPSILON)),
            tuning: Tuning::default(),
        })
    }
}

/// Tunable only by the offline audit. Server defaults are unchanged.
#[derive(Clone, Copy)]
pub(super) struct Tuning {
    pub k: f64,
    pub title: f64,
    pub body: f64,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            k: 1.2,
            title: 0.35,
            body: 0.75,
        }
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

#[inline]
fn contribution(q: &Query, p: &Page, c: Coordinates, ranking: Ranking) -> f64 {
    let [t, b] = p.lengths;
    let [at, ab] = q.avg;
    let v = q.tuning;
    let (title, body) = (c.title.tf, c.body.tf);

    match ranking {
        Ranking::Bm25 => bm25(title + body, t + b, at + ab, v.k, v.body),
        _ => 2. * bm25(title, t, at, v.k, v.title) + bm25(body, b, ab, v.k, v.body),
    }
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

pub(super) struct Pool {
    limit: usize,
    best: BinaryHeap<Reverse<Scored>>,
    pending: Option<Vec<Scored>>,
    pub retained: Option<HashMap<u32, Vec<Coordinates>>>,
}

impl Pool {
    pub fn new(limit: usize, forward: bool, features: bool) -> Self {
        Self {
            limit,
            best: BinaryHeap::with_capacity(limit),
            pending: forward.then(Vec::new),
            retained: (features && !forward).then(|| HashMap::with_capacity(limit)),
        }
    }

    fn push(&mut self, s: Scored, mask: u32, hits: &[Coordinates]) {
        if let Some(all) = &mut self.pending {
            all.push(s);
            return;
        }

        let old = if self.best.len() < self.limit {
            self.best.push(Reverse(s));
            None
        } else if self.best.peek().is_some_and(|worst| s > worst.0) {
            let mut worst = self.best.peek_mut().unwrap();
            let row = worst.0.row;
            *worst = Reverse(s);
            Some(row)
        } else {
            return;
        };

        if let Some(saved) = &mut self.retained {
            let mut row = old.and_then(|key| saved.remove(&key)).unwrap_or_default();
            row.clear();
            row.extend(hits.iter().enumerate().map(|(i, &value)| {
                if mask & (1 << i) != 0 {
                    value
                } else {
                    Coordinates::default()
                }
            }));
            saved.insert(s.row, row);
        }
    }

    pub fn cutoff(&self) -> Option<f64> {
        (self.best.len() == self.limit).then(|| self.best.peek().unwrap().0.value)
    }

    pub fn finish(
        &mut self,
        index: &ArticleIndex,
        filter: &Predicate,
        stats: &mut Stats,
    ) -> io::Result<Vec<Scored>> {
        let Some(all) = self.pending.take() else {
            return Ok(std::mem::take(&mut self.best)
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
            if filter.accepts(
                index,
                &index.pages[s.row as usize - 1],
                &mut stats.forward_reads,
            )? {
                result.push(s);
                if result.len() == self.limit {
                    break;
                }
            }
        }

        Ok(result)
    }
}

/// A title-free page gets at most (k1 + 1) * idf from each BM25 term.
/// Give each potential early body bonus to one of its required words.
/// The sum stays an upper bound even for repeated pairs. Use one table
/// per mask byte to keep lookup constant-time without a 2^24 allocation.
struct BodyBounds([[f64; 256]; MAX_WORDS / 8]);

impl BodyBounds {
    fn new(q: &Query, pairs: &[(u32, usize, usize, f64)]) -> (Self, [f64; MAX_WORDS]) {
        let mut weights = [0.; MAX_WORDS];
        let mut pair_caps = [0.; MAX_WORDS];

        for (i, word) in q.words.iter().enumerate() {
            weights[i] = (q.tuning.k + 1.) * word.idf;
        }

        for &(_, i, j, weight) in pairs {
            let rarer = if q.words[i].idf > q.words[j].idf {
                i
            } else {
                j
            };
            weights[rarer] += 0.5 * weight;
            pair_caps[rarer] += 0.5 * weight;
        }

        let mut table = [[0.; 256]; MAX_WORDS / 8];
        for (block, values) in table.iter_mut().enumerate() {
            let count = q.words.len().saturating_sub(block * 8).min(8);
            for mask in 1usize..(1 << count) {
                let i = block * 8 + mask.trailing_zeros() as usize;
                values[mask] = weights[i] + values[mask & (mask - 1)];
            }
        }
        (Self(table), pair_caps)
    }

    #[inline]
    fn upper(&self, mask: u32) -> f64 {
        let [a, b, c, _] = mask.to_le_bytes();

        // Allow for different addition order. Keep ties for exact scoring.
        (self.0[0][a as usize] + self.0[1][b as usize] + self.0[2][c as usize]) * (1. + 1e-10)
    }
}

pub(super) struct Match<'a> {
    pub row: u32,
    pub mask: u32,
    pub in_title: bool,
    pub page: &'a Page,
    pub batch: &'a [Coordinates],
    pub slot: usize,
}

pub(super) struct Scorer<'a> {
    pub q: &'a Query,
    pub ranking: Ranking,
    pairs: Vec<(u32, usize, usize, f64)>,
    bounds: BodyBounds,
    pub pair_caps: [f64; MAX_WORDS],
}

impl<'a> Scorer<'a> {
    pub fn new(q: &'a Query, ranking: Ranking) -> Self {
        let pairs: Vec<_> = if ranking == Ranking::Early {
            q.sequence
                .windows(2)
                .map(|pair| {
                    let (i, j) = (pair[0], pair[1]);
                    (
                        (1u32 << i) | (1u32 << j),
                        i,
                        j,
                        q.words[i].idf.min(q.words[j].idf),
                    )
                })
                .collect()
        } else {
            Vec::new()
        };

        let (bounds, pair_caps) = BodyBounds::new(q, &pairs);
        Self {
            q,
            ranking,
            pairs,
            bounds,
            pair_caps,
        }
    }

    pub fn upper(&self, mask: u32) -> f64 {
        self.bounds.upper(mask)
    }

    pub fn pair_ceiling(&self, body: u32, title: u32) -> f64 {
        let mut value = 0.;
        for &(need, _, _, weight) in &self.pairs {
            if body & need == need {
                value += 0.5 * weight;
            }

            if title & need == need {
                value += weight;
            }
        }
        value
    }

    /// The same admission counter, row bound, floating addition order and
    /// tie-breaking heap for the exhaustive and block-at-a-time traversals.
    // The full-list loop still hits this for every admitted row, even
    // when the row bound immediately rules it out.
    #[inline(always)]
    pub fn admit(&self, doc: Match<'_>, results: &mut Pool, stats: &mut Stats) {
        let Match {
            row,
            mask,
            in_title,
            page: p,
            batch,
            slot,
        } = doc;
        let q = self.q;
        let matched = mask.count_ones();
        stats.scored += 1;

        if !stats.match_counts.is_empty() {
            stats.match_counts[matched as usize] += 1;
        }

        // With pending forward predicates the best heap stays
        // empty. A rejected article cannot establish a cutoff.
        if !in_title
            && results.best.len() == results.limit
            && self.bounds.upper(mask) < results.best.peek().unwrap().0.value
        {
            stats.pruned += 1;
            return;
        }

        // Most full-list admissions lose above. Do the coordinate
        // address calculation and bounds check only for survivors.
        let n = q.words.len();
        let hits = &batch[slot * n..(slot + 1) * n];
        let mut value = 0.;
        let mut remaining = mask;

        while remaining != 0 {
            let i = remaining.trailing_zeros() as usize;
            remaining &= remaining - 1;
            value += q.words[i].idf * contribution(q, p, hits[i], self.ranking);
        }

        let mut title = 0.;
        let mut body = 0.;

        for &(need, i, j, weight) in &self.pairs {
            if mask & need == need {
                let (l, r) = (hits[i], hits[j]);
                title += weight * early(l.title, r.title);
                body += weight * early(l.body, r.body);
            }
        }
        value += 0.5 * (2. * title + body);
        results.push(
            Scored {
                row,
                matched,
                value,
            },
            mask,
            hits,
        );
    }
}

impl ArticleIndex {
    pub(super) fn collect(
        &self,
        q: &Query,
        filter: &Predicate,
        request: &SearchRequest,
        results: &mut Pool,
        stats: &mut Stats,
        gate: Option<&mut Gate<'_>>,
    ) -> io::Result<Vec<Scored>> {
        // Compile separate ungated and gated scans so the existing route
        // does not construct membership matrices or branch per posting.
        if gate.is_some() {
            self.collect_impl::<true>(q, filter, request, results, stats, gate)
        } else {
            self.collect_impl::<false>(q, filter, request, results, stats, None)
        }
    }

    fn collect_impl<const BOOLEAN: bool>(
        &self,
        q: &Query,
        filter: &Predicate,
        request: &SearchRequest,
        results: &mut Pool,
        stats: &mut Stats,
        mut gate: Option<&mut Gate<'_>>,
    ) -> io::Result<Vec<Scored>> {
        if filter.contradictory() {
            return Ok(Vec::new());
        }

        let veto = filter
            .excluded_word()
            .and_then(|t| q.words.iter().position(|w| &w.text == t));
        let required = filter.requirements(|t| {
            if let Some(word) = q.words.iter().find(|w| w.text == *t) {
                Ok(Arc::clone(word.full()?))
            } else {
                self.lookup(t).map(Arc::new)
            }
        })?;
        let mut checks = filter.cursors(&required);
        let filtered = filter.active();
        let mut cursors: Vec<_> = q
            .words
            .iter()
            .map(|w| Ok(w.full()?.cursor()))
            .collect::<io::Result<_>>()?;
        // Accumulate one small range at a time. Each list advances linearly.
        // The mask avoids probing all the words for every matching article,
        // while visiting touched rows in order keeps the filter cursors monotone.
        const ROWS: usize = 256;
        let n = q.words.len();
        let mut heads: Vec<_> = cursors
            .iter_mut()
            .map(|c| {
                c.next()
                    .map(|yes| if yes { u64::from(c.row) } else { u64::MAX })
            })
            .collect::<io::Result<_>>()?;
        let scorer = Scorer::new(q, request.ranking);
        let mut coords = vec![Coordinates::default(); n * ROWS];
        let mut title_hits = [false; ROWS];
        let mut masks = [0u32; ROWS];

        loop {
            let start = *heads.iter().min().unwrap();
            if start == u64::MAX {
                break;
            }

            let end = start + ROWS as u64;
            let mut touched = [0u64; ROWS / 64];
            let mut member = [[0u64; MAX_WORDS]; ROWS / 64];
            let mut title_member = [[0u64; MAX_WORDS]; ROWS / 64];

            for (i, c) in cursors.iter_mut().enumerate() {
                let mut row = heads[i];
                while row < end {
                    let offset = (row - start) as usize;
                    touched[offset / 64] |= 1 << (offset % 64);

                    if BOOLEAN {
                        member[offset / 64][i] |= 1 << (offset % 64);
                        if c.hit.title.tf != 0 {
                            title_member[offset / 64][i] |= 1 << (offset % 64);
                        }
                    }
                    masks[offset] |= 1 << i;
                    title_hits[offset] |= c.hit.title.tf != 0;
                    coords[offset * n + i] = c.hit;
                    row = if c.next()? {
                        u64::from(c.row)
                    } else {
                        u64::MAX
                    };
                }
                heads[i] = row;
            }

            for (group, mut touched) in touched.into_iter().enumerate() {
                let eligible = if BOOLEAN {
                    gate.as_deref_mut().unwrap().lane(
                        &member[group][..n],
                        &title_member[group][..n],
                        touched,
                    )
                } else {
                    touched
                };

                while touched != 0 {
                    let offset = group * 64 + touched.trailing_zeros() as usize;
                    touched &= touched - 1;
                    let row = (start as usize + offset) as u32;
                    let mask = std::mem::take(&mut masks[offset]);
                    let in_title = std::mem::take(&mut title_hits[offset]);
                    let matched = mask.count_ones();
                    let p = self
                        .pages
                        .get(row as usize - 1)
                        .ok_or_else(|| invalid("row beyond page count"))?;
                    if eligible & (1 << (offset % 64)) == 0
                        || (matched as usize) < request.minimum_match
                        || (filtered
                            && (!filter.meta(p)
                                || veto.is_some_and(|i| {
                                    mask & (1 << i) != 0 && filter.veto(coords[offset * n + i])
                                })
                                || !filter.possible(row, &mut checks)?))
                    {
                        continue;
                    }
                    scorer.admit(
                        Match {
                            row,
                            mask,
                            in_title,
                            page: p,
                            batch: &coords,
                            slot: offset,
                        },
                        results,
                        stats,
                    );
                }
            }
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
            snippet: None,
        }
    }

    pub(super) fn prepare(
        &self,
        request: &SearchRequest,
        blocked: bool,
    ) -> io::Result<(Query, Predicate)> {
        if !(1..=100).contains(&request.limit) {
            return Err(bad("limit must be between 1 and 100"));
        }

        let filter = request.filters.prepare()?;
        let tokens = analyze_text(&request.query)?;
        let q = Query::new(self, tokens, blocked && !filter.exact())?;

        if !(1..=q.words.len()).contains(&request.minimum_match) {
            return Err(bad(
                "minimum_match must be between one and the distinct query word count",
            ));
        }

        Ok((q, filter))
    }

    pub fn search(&self, request: &SearchRequest) -> io::Result<SearchResult> {
        self.rank(request, None)
    }

    pub fn rank(
        &self,
        request: &SearchRequest,
        model: Option<&ArticleModel>,
    ) -> io::Result<SearchResult> {
        self.rank_with_session(request, model, None)
    }

    pub fn rank_with_session(
        &self,
        request: &SearchRequest,
        model: Option<&ArticleModel>,
        session: Option<&SessionModel>,
    ) -> io::Result<SearchResult> {
        self.run(request, model, Tuning::default(), None, None, session)
    }

    /// The same execution as rank(), with at most 50 pre-rerank candidates.
    /// The regular search path does not allocate an inspection.
    pub fn rank_inspected(
        &self,
        request: &SearchRequest,
        model: Option<&ArticleModel>,
    ) -> io::Result<InspectedSearch> {
        self.rank_inspected_with_session(request, model, None)
    }

    pub fn rank_inspected_with_session(
        &self,
        request: &SearchRequest,
        model: Option<&ArticleModel>,
        session: Option<&SessionModel>,
    ) -> io::Result<InspectedSearch> {
        let mut inspection = Inspection::new(&request.query, request.quorum);
        let result = self.run(
            request,
            model,
            Tuning::default(),
            None,
            Some(&mut inspection),
            session,
        )?;
        Ok(InspectedSearch { result, inspection })
    }

    /// Offline comparison only. Override lexical [k1, title b, body b]
    /// for bound tests without changing the model or the HTTP request.
    pub fn audit_rank(
        &self,
        request: &SearchRequest,
        model: Option<&ArticleModel>,
        bm25: Option<[f64; 3]>,
    ) -> io::Result<(SearchResult, SearchAudit)> {
        let mut audit = SearchAudit::default();
        let tuning = match bm25 {
            None => Tuning::default(),
            Some([k, title, body])
                if (0.0..=16.).contains(&k)
                    && (0.0..=1.).contains(&title)
                    && (0.0..=1.).contains(&body) =>
            {
                Tuning { k, title, body }
            }

            Some(_) => return Err(bad("expected k1 in [0,16] and b in [0,1]")),
        };

        let result = self.run(request, model, tuning, Some(&mut audit), None, None)?;
        Ok((result, audit))
    }

    fn run(
        &self,
        request: &SearchRequest,
        model: Option<&ArticleModel>,
        tuning: Tuning,
        audit: Option<&mut SearchAudit>,
        mut trace: Option<&mut Inspection>,
        session_model: Option<&SessionModel>,
    ) -> io::Result<SearchResult> {
        let start = Instant::now();
        if let Some(history) = &request.session {
            history.validate()?;
        }
        let mut req = request.clone();
        let required =
            || model.ok_or_else(|| bad("this ranking or quorum requires an article model"));
        let budget = if req.ranking == Ranking::Learned {
            let budget = required()?.budget();
            if req.limit > budget {
                return Err(bad(format!("learned ranking limit exceeds {budget}")));
            }
            req.ranking = Ranking::Early;
            budget
        } else {
            req.limit
        };

        let (mut q, filter) = self.prepare(&req, self.blocks.is_some())?;
        q.tuning = tuning;
        let now = || start.elapsed().as_secs_f64() * 1000.;

        if let Some(t) = trace.as_deref_mut() {
            t.stage("Analyze query & lookup postings", now());
        }

        if req.quorum != Quorum::Fixed && req.minimum_match != 1 {
            return Err(bad("use either minimum_match or a quorum policy"));
        }

        let mode = match req.quorum {
            Quorum::Boolean => Some(Mode::Upper),
            Quorum::BooleanStrict => Some(Mode::Strict),
            Quorum::BooleanExact => Some(Mode::Exact),
            Quorum::BooleanNative => Some(Mode::NativeUpper),
            Quorum::BooleanNativeStrict => Some(Mode::NativeStrict),
            Quorum::BooleanNativeHybrid => Some(Mode::NativeHybrid),
            _ => None,
        };

        if mode.is_none() && (req.gate_threshold.is_some() || req.gate_clauses.is_some()) {
            return Err(bad(
                "gate_threshold and gate_clauses require a Boolean policy",
            ));
        }

        let mut gate = mode
            .map(|mode| {
                required()?
                    .boolean_gate()?
                    .runtime(&q, req.gate_threshold, req.gate_clauses, mode)
            })
            .transpose()?;
        if gate.is_some()
            && let Some(t) = trace.as_deref_mut()
        {
            t.stage("Compile Boolean score gate", now());
        }

        let context = (req.quorum == Quorum::Adaptive || request.ranking == Ranking::Learned)
            .then(|| Context::new(self, &q))
            .transpose()?;
        if let Some(t) = trace.as_deref_mut() {
            if context.is_some() {
                t.stage("Build query context", now());
            }
        }
        req.minimum_match = match req.quorum {
            Quorum::Fixed => req.minimum_match,
            Quorum::Boolean
            | Quorum::BooleanStrict
            | Quorum::BooleanExact
            | Quorum::BooleanNative
            | Quorum::BooleanNativeStrict
            | Quorum::BooleanNativeHybrid => 1,
            Quorum::Half => q.words.len().div_ceil(2),
            Quorum::Adaptive => {
                let input = context.as_ref().unwrap().gate(&q, self.info.documents);
                let evaluation = required()?.evaluate_gate(&input, q.words.len())?;
                let minimum = evaluation.minimum;

                if let Some(t) = trace.as_deref_mut() {
                    t.quorum.adaptive(input, evaluation);
                }
                minimum
            }
        };

        let mut stats = Stats {
            minimum_match: req.minimum_match,
            postings: q.words.iter().map(|w| u64::from(w.df())).sum(),
            lookup_ms: start.elapsed().as_secs_f64() * 1000.,
            ..Default::default()
        };

        if let Some(t) = trace.as_deref_mut() {
            t.stage("Decide quorum", now());
            t.quorum.minimum = req.minimum_match;
            t.lexical_ranking = req.ranking;
            t.candidate_budget = budget;
            t.query(&q);
            t.stage("Inspect query", now());
        }

        let scoring = Instant::now();
        let mut pool = Pool::new(budget, filter.exact(), request.ranking == Ranking::Learned);
        let mut work = BlockWork::default();
        let mut rows = if q
            .words
            .iter()
            .any(|w| matches!(w.source, Source::Blocks(_)))
        {
            self.collect_blocks(
                &Scorer::new(&q, req.ranking),
                &filter,
                req.minimum_match,
                &mut pool,
                &mut stats,
                &mut work,
                gate.as_mut(),
            )?
        } else {
            self.collect(&q, &filter, &req, &mut pool, &mut stats, gate.as_mut())?
        };
        stats.boolean = gate.map(|g| g.inspection);
        stats.scoring_ms = scoring.elapsed().as_secs_f64() * 1000. - stats.forward_ms;

        if let Some(t) = trace.as_deref_mut() {
            t.collect_stages(now(), stats.forward_ms);
            t.retained = rows.len();
            t.candidates = rows
                .iter()
                .take(CANDIDATE_CAP)
                .enumerate()
                .map(|(i, &s)| CandidateInspection {
                    l1: self.hit(s),
                    l1_rank: i + 1,
                    l2_rank: None,
                    l2_score: None,
                    l2_margin: None,
                    l2_features: None,
                    final_rank: (request.ranking != Ranking::Learned).then_some(i + 1),
                })
                .collect();
            t.stage("Inspect L1 pool", now());
        }

        if let Some(audit) = audit {
            audit.blocks = work;
            audit.df = q.words.iter().map(Word::df).collect();
            audit.payload_bytes = q
                .words
                .iter()
                .map(|w| match &w.source {
                    Source::Full(list) => list.payload_bytes() as u64,
                    Source::Blocks(list) => u64::from(list.bytes()),
                })
                .sum();
            audit.lexical = rows
                .iter()
                .map(|s| (self.pages[s.row as usize - 1].id, s.value))
                .collect();
        } else if let Some(t) = trace.as_deref_mut() {
            if q.words
                .iter()
                .any(|w| matches!(w.source, Source::Blocks(_)))
            {
                t.blocks = Some(work);
            }
        }

        if request.ranking == Ranking::Learned {
            let start = Instant::now();
            let matrix = self.features(&q, context.as_ref().unwrap(), &rows, pool)?;
            stats.features_ms = start.elapsed().as_secs_f64() * 1000.;

            if let Some(t) = trace.as_deref_mut() {
                t.stage("L2 feature extraction", now());
            }

            let start = Instant::now();
            let mut margins = trace
                .as_ref()
                .map(|_| Vec::with_capacity(rows.len().min(CANDIDATE_CAP)));
            for (i, (s, candidate)) in rows.iter_mut().zip(&matrix).enumerate() {
                let (score, margin) = required()?.score_and_margin(&candidate.features)?;
                s.value = score;

                if let Some(ref mut margins) = margins {
                    if i < CANDIDATE_CAP {
                        margins.push((score, margin));
                    }
                }
            }
            rows.sort_unstable_by(|a, b| b.cmp(a));
            stats.rerank_ms = start.elapsed().as_secs_f64() * 1000.;

            if let Some(t) = trace.as_deref_mut() {
                t.stage("L2 scoring & sort", now());
                t.l2_weights = Some(required()?.weights());
                let ranks: HashMap<_, _> = rows
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (self.pages[s.row as usize - 1].id, i + 1))
                    .collect();
                for ((candidate, features), (score, margin)) in
                    t.candidates.iter_mut().zip(matrix).zip(margins.unwrap())
                {
                    let rank = ranks[&candidate.l1.id];
                    candidate.l2_rank = Some(rank);
                    candidate.l2_score = Some(score);
                    candidate.l2_margin = Some(margin);
                    candidate.l2_features = Some(features.features);
                    candidate.final_rank = (rank <= request.limit).then_some(rank);
                }
                t.stage("Inspect L2 pool", now());
            }
            // L3 is a stable reorder of the already eligible L2 pool. Keep
            // baseline Hit.score and L2 features intact; only final order moves.
            if let Some(history) = &request.session {
                let (summary, detail) = if let Some(session_model) = session_model {
                    session_model.rerank(
                        self,
                        &request.query,
                        history,
                        &mut rows,
                        trace.is_some(),
                    )?
                } else {
                    (
                        SessionSummary::baseline(history, rows.len(), "model_unavailable"),
                        None,
                    )
                };

                stats.personalization = Some(summary);

                if let Some(t) = trace.as_deref_mut() {
                    t.personalization = detail;
                    let ranks: HashMap<_, _> = rows
                        .iter()
                        .enumerate()
                        .map(|(i, s)| (self.pages[s.row as usize - 1].id, i + 1))
                        .collect();

                    for candidate in &mut t.candidates {
                        let rank = ranks[&candidate.l1.id];
                        candidate.final_rank = (rank <= request.limit).then_some(rank);
                    }
                    t.stage("Session personalization", now());
                }
            }

            rows.truncate(request.limit);
        } else if let Some(history) = &request.session {
            stats.personalization = Some(SessionSummary::baseline(
                history,
                rows.len(),
                "requires_learned_ranker",
            ));
        }

        let mut hits: Vec<_> = rows.into_iter().map(|s| self.hit(s)).collect();
        if request.snippets != super::SnippetMode::Off {
            let start = Instant::now();
            for hit in hits.iter_mut().take(10) {
                if let Ok(doc) = self.document(hit.id) {
                    hit.snippet = super::snippets::extract(
                        &request.query,
                        &doc,
                        request.snippets,
                        model.and_then(ArticleModel::snippet_model),
                    );
                }
            }
            stats.snippet_ms = start.elapsed().as_secs_f64() * 1000.;
            if let Some(t) = trace.as_deref_mut() {
                t.stage("Extract visible passages", now());
            }
        }
        let terms = q.words.into_iter().map(|w| w.text).collect();
        stats.total_ms = now();

        if let Some(t) = trace {
            t.stage("Materialize results", stats.total_ms);
        }

        Ok(SearchResult { hits, terms, stats })
    }
}
