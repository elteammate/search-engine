//! Compile the shallow coverage score test into a bounded OR of AND clauses.
//! All literals are query-word/title membership already available in L0.
//! The upper envelope never rejects an assignment with S(x) >= threshold.
//! Unresolved cubes can instead be omitted for an explicitly strict envelope.
use super::boolean_native::{NativeClause, NativeFormula};
use super::{
    invalid,
    search::{MAX_WORDS, Query},
};
use crate::ranking::trees::Ensemble;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::File,
    io::{self, Read},
    path::Path,
};

// Ordered model schema: keep this in sync with the numeric input vector.
pub const BOOLEAN_FEATURES: [&str; 9] = [
    // Query constants.
    "query_words",   // Distinct query words.
    "query_idf",     // Sum of their IDFs.
    "query_max_idf", // Largest query-word IDF.
    // Document membership: all values are computable from postings.
    "coverage_words",        // Distinct matched words in either field.
    "coverage_fraction",     // Matched words / query words.
    "coverage_idf_fraction", // Matched word IDF / total query IDF.
    "coverage_rarest",       // 1 if a maximum-IDF query word matches.
    "title_hits",            // Distinct query words present in title.
    "title_idf_fraction",    // Title-matched IDF / total query IDF.
];

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    threshold: f64,
    max_clauses: usize,
}

pub(super) struct BooleanModel {
    ensemble: Ensemble,
    settings: Settings,
}

impl BooleanModel {
    pub fn open(dir: &Path) -> io::Result<Option<Self>> {
        let file = match File::open(dir.join("boolean-settings.json")) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if dir.join("boolean-gate.json").exists() {
                    return Err(invalid("missing Boolean gate settings"));
                }

                return Ok(None);
            }

            Err(e) => return Err(e),
        };

        let settings: Settings = serde_json::from_reader(file.take(16384))?;

        if !settings.threshold.is_finite() || !(1..=128).contains(&settings.max_clauses) {
            return Err(invalid("invalid Boolean gate settings"));
        }

        let ensemble = Ensemble::open(dir.join("boolean-gate.json"), &BOOLEAN_FEATURES)?;

        // Bound compiler work even with a user-selected maximum clause cap.
        // The trained model has 64 depth-three trees; reject arbitrary large
        // rerankers mistakenly installed as a shallow gate.
        if !ensemble.bounded_shape(128, 4) {
            return Err(invalid(
                "Boolean gate supports at most 128 trees of depth four",
            ));
        }

        Ok(Some(Self { ensemble, settings }))
    }

    pub(super) fn defaults(&self) -> (f64, usize) {
        (self.settings.threshold, self.settings.max_clauses)
    }

    pub(super) fn runtime<'a>(
        &'a self,
        q: &Query,
        threshold: Option<f64>,
        limit: Option<usize>,
        mode: Mode,
    ) -> io::Result<Gate<'a>> {
        let threshold = threshold.unwrap_or(self.settings.threshold);
        let limit = limit.unwrap_or(self.settings.max_clauses);

        if !threshold.is_finite() || !(1..=128).contains(&limit) {
            return Err(super::search::bad(
                "Boolean gate threshold must be finite and clause limit in 1..=128",
            ));
        }

        Ok(Gate::new(self, Cover::new(q), threshold, limit, mode))
    }
}

/// Each query word has exactly three mutually exclusive shallow states:
/// absent, present without title, present in title (body presence irrelevant).
const ABSENT: u8 = 1;
const PRESENT: u8 = 2;
const TITLE: u8 = 4;
const ALL: u8 = ABSENT | PRESENT | TITLE;

#[derive(Clone, Debug)]
pub(super) struct Cover {
    pub(super) n: usize,
    pub(super) idf: [f64; MAX_WORDS],
    pub(super) total: f64,
    pub(super) max: f64,
    pub(super) order: Vec<usize>,
}

impl Cover {
    fn new(q: &Query) -> Self {
        let n = q.words.len();
        let mut idf = [0.; MAX_WORDS];
        let mut available = 0;

        for (i, w) in q.words.iter().enumerate() {
            idf[i] = w.idf;
            if w.df() != 0 {
                available |= 1 << i;
            }
        }

        let total = idf[..n].iter().sum();
        let max = idf[..n].iter().copied().fold(0., f64::max);
        let mut order: Vec<_> = (0..n).filter(|&i| available & (1 << i) != 0).collect();
        order.sort_unstable_by(|&a, &b| idf[b].total_cmp(&idf[a]).then(a.cmp(&b)));
        Self {
            n,
            idf,
            total,
            max,
            order,
        }
    }

    pub(super) fn weight_fraction(&self, mask: u32) -> f32 {
        let mut s = 0.;
        for (i, &w) in self.idf[..self.n].iter().enumerate() {
            if mask & (1 << i) != 0 {
                s += w;
            }
        }
        (s / self.total) as f32
    }

    pub(super) fn features(&self, any: u32, title: u32) -> [f32; BOOLEAN_FEATURES.len()] {
        let mut idf = 0.;
        let mut max = 0.0_f64;
        let mut title_idf = 0.;

        for (i, &w) in self.idf[..self.n].iter().enumerate() {
            if any & (1 << i) != 0 {
                idf += w;
                max = max.max(w);
            }

            if title & (1 << i) != 0 {
                title_idf += w;
            }
        }

        let hits = any.count_ones() as f64;
        let n = self.n as f64;
        [
            n,
            self.total,
            self.max,
            hits,
            hits / n,
            idf / self.total,
            f64::from(max == self.max),
            f64::from(title.count_ones()),
            title_idf / self.total,
        ]
        .map(|x| x as f32)
    }

    pub(super) fn global_bounds(
        &self,
    ) -> ([f32; BOOLEAN_FEATURES.len()], [f32; BOOLEAN_FEATURES.len()]) {
        let mut root = [ABSENT; MAX_WORDS];
        for &i in &self.order {
            root[i] = ALL;
        }

        let (mut lo, hi) = self.bounds(&root);
        if !self.order.is_empty() {
            // Every admitted row is in the lexical union.
            lo[3] = 1.;
            lo[4] = (1. / self.n as f64) as f32;
            let min = self
                .order
                .iter()
                .map(|&i| self.idf[i])
                .fold(f64::INFINITY, f64::min);
            lo[5] = (min / self.total) as f32;
        }
        (lo, hi)
    }

    fn bounds(
        &self,
        d: &[u8; MAX_WORDS],
    ) -> ([f32; BOOLEAN_FEATURES.len()], [f32; BOOLEAN_FEATURES.len()]) {
        let (mut any_lo, mut any_hi, mut title_lo, mut title_hi) = (0, 0, 0, 0);
        for (i, &v) in d[..self.n].iter().enumerate() {
            any_lo |= u32::from(v & ABSENT == 0) << i;
            any_hi |= u32::from(v & (PRESENT | TITLE) != 0) << i;
            title_lo |= u32::from(v == TITLE) << i;
            title_hi |= u32::from(v & TITLE != 0) << i;
        }

        // The numerical inputs are monotone in membership. Computation order
        // matches Context::features, including the cast to f32.
        (
            self.features(any_lo, title_lo),
            self.features(any_hi, title_hi),
        )
    }
}

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum Mode {
    Upper,
    Strict,
    Exact,
    NativeUpper,
    NativeStrict,
    NativeHybrid,
}

/// OR of clauses; within a clause all nonzero masks are conjunctions.
/// A title requirement implies a match. No body-only feature is assumed.
#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct BooleanClause {
    pub any: u32,
    pub absent: u32,
    pub title: u32,
    pub no_title: u32,
    pub certified: bool,
}

impl BooleanClause {
    fn from_domain(d: &[u8; MAX_WORDS], cover: &Cover, certified: bool) -> Self {
        let mut c = Self {
            any: 0,
            absent: 0,
            title: 0,
            no_title: 0,
            certified,
        };

        for &i in &cover.order {
            let bit = 1 << i;
            match d[i] {
                ABSENT => c.absent |= bit,
                PRESENT => {
                    c.any |= bit;
                    c.no_title |= bit;
                }
                TITLE => c.title |= bit,
                ALL => (),
                3 => c.no_title |= bit,
                6 => c.any |= bit,
                _ => unreachable!("invalid cube state"),
            }
        }
        c
    }

    fn lane(&self, hits: &[u64], titles: &[u64], valid: u64) -> u64 {
        let mut keep = valid;
        for (mut mask, sets, negate) in [
            (self.any, hits, false),
            (self.absent, hits, true),
            (self.title, titles, false),
            (self.no_title, titles, true),
        ] {
            while mask != 0 && keep != 0 {
                let i = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                keep &= if negate { !sets[i] } else { sets[i] };
            }
        }
        keep
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct BooleanInspection {
    pub mode: &'static str,
    pub threshold: f64,
    pub clause_limit: usize,
    pub clauses: Vec<BooleanClause>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub native_clauses: Vec<NativeClause>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_atoms: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weighted_boolean_atoms: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weighted_subclauses: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weighted_scalar_atoms: Option<usize>,
    pub unresolved_clauses: usize,
    pub compiler_nodes: usize,
    pub exact_formula: bool,
    pub compile_ms: f64,
    pub union_rows: u64,
    pub admitted_rows: u64,
    pub certified_rows: u64,
    pub exact_refined_rows: u64,
}

#[derive(Clone)]
struct Cube {
    domains: [u8; MAX_WORDS],
    lower: f64,
    upper: f64,
}

impl Cube {
    fn new(domains: [u8; MAX_WORDS], cover: &Cover, model: &Ensemble) -> Self {
        let (lo, hi) = cover.bounds(&domains);
        let (lower, upper) = model.margin_bounds(&lo, &hi);
        Self {
            domains,
            lower,
            upper,
        }
    }

    fn splits(&self, cover: &Cover) -> impl Iterator<Item = (usize, u8)> + '_ {
        // Probe both field and any-word comparisons. Title branches can
        // express a rare title hit without enumerating all other words.
        let candidates: Vec<_> = cover
            .order
            .iter()
            .flat_map(|&i| {
                [(i, TITLE), (i, ABSENT)]
                    .into_iter()
                    .filter(move |&(_, state)| {
                        self.domains[i] & state != 0 && self.domains[i] & !state != 0
                    })
            })
            .collect();
        candidates.into_iter()
    }
}

fn compile(
    model: &Ensemble,
    cover: &Cover,
    threshold: f64,
    limit: usize,
) -> (Vec<BooleanClause>, usize) {
    let mut root = [ABSENT; MAX_WORDS];
    for &i in &cover.order {
        root[i] = ALL;
    }

    let first = Cube::new(root, cover, model);
    let mut frontier = vec![];

    if first.upper >= threshold {
        frontier.push(first);
    }

    let mut nodes: usize = 1;
    let mut splits: usize = 0;

    // Bounding frontier means the maximum OR length is independent of
    // query length; bounding work prevents an expensive long-query compiler.
    while splits < limit.saturating_mul(4) && !frontier.is_empty() {
        // Breadth first: process broad unresolved cubes rather than greedily
        // completing one branch and leaving all others overly permissive.
        let Some(j) = frontier
            .iter()
            .enumerate()
            .filter(|(_, c)| c.lower < threshold && c.splits(cover).next().is_some())
            .min_by_key(|(_, c)| {
                cover
                    .order
                    .iter()
                    .map(|&i| 3 - c.domains[i].count_ones())
                    .sum::<u32>()
            })
            .map(|(j, _)| j)
        else {
            break;
        };

        let c = frontier[j].clone();
        let mut best: Option<(Vec<Cube>, f64)> = None;

        for (i, state) in c.splits(cover) {
            let mut keep = c.domains;
            keep[i] &= state;
            let mut rest = c.domains;
            rest[i] &= !state;
            let a = Cube::new(keep, cover, model);
            let b = Cube::new(rest, cover, model);
            nodes += 2;

            // Do not expand beyond the published clause cap unless one
            // child can be conclusively dropped.
            let mut kids = vec![];
            if a.upper >= threshold {
                kids.push(a);
            }

            if b.upper >= threshold {
                kids.push(b);
            }

            if frontier.len() - 1 + kids.len() > limit {
                continue;
            }

            let score = kids
                .iter()
                .map(|x| {
                    if x.lower >= threshold {
                        0.
                    } else {
                        (x.upper - x.lower).max(0.)
                    }
                })
                .sum::<f64>();
            if best.as_ref().is_none_or(|(old, prev)| {
                kids.len() < old.len() || (kids.len() == old.len() && score < *prev)
            }) {
                best = Some((kids, score));
            }
        }

        let Some((kids, _)) = best else {
            break;
        };
        frontier.swap_remove(j);
        frontier.extend(kids);
        splits += 1;
    }

    let clauses = frontier
        .iter()
        .map(|c| BooleanClause::from_domain(&c.domains, cover, c.lower >= threshold))
        .collect();
    (clauses, nodes)
}

pub(super) struct Gate<'a> {
    model: &'a Ensemble,
    cover: Cover,
    threshold: f64,
    mode: Mode,
    cache: HashMap<(u32, u32), bool>,
    native: Option<NativeFormula>,
    pub(super) inspection: BooleanInspection,
}

impl<'a> Gate<'a> {
    fn new(
        model: &'a BooleanModel,
        cover: Cover,
        threshold: f64,
        limit: usize,
        mode: Mode,
    ) -> Self {
        let start = std::time::Instant::now();
        let mut native = None;
        let (mut clauses, nodes) = match mode {
            Mode::Exact => (vec![], 0),
            Mode::NativeUpper | Mode::NativeStrict | Mode::NativeHybrid => {
                let f = NativeFormula::compile(
                    &model.ensemble,
                    &cover,
                    threshold,
                    limit,
                    mode == Mode::NativeStrict,
                );
                let nodes = f.nodes;
                native = Some(f);
                (vec![], nodes)
            }
            _ => compile(&model.ensemble, &cover, threshold, limit),
        };

        let unresolved = native.as_ref().map_or_else(
            || clauses.iter().filter(|c| !c.certified).count(),
            |f| f.unresolved,
        );
        if mode == Mode::Strict {
            clauses.retain(|c| c.certified);
        }

        let inspection = BooleanInspection {
            mode: match mode {
                Mode::Upper => "upper",
                Mode::Strict => "strict",
                Mode::Exact => "exact",
                Mode::NativeUpper => "native_upper",
                Mode::NativeStrict => "native_strict",
                Mode::NativeHybrid => "native_hybrid",
            },
            threshold,
            clause_limit: limit,
            clauses,
            native_clauses: native.as_ref().map_or_else(Vec::new, |f| f.clauses.clone()),
            native_atoms: native.as_ref().map(|f| f.atom_count()),
            weighted_boolean_atoms: native.as_ref().map(|f| f.weighted_boolean_count()),
            weighted_subclauses: native.as_ref().map(|f| f.weighted_clause_count()),
            weighted_scalar_atoms: native.as_ref().map(|f| f.weighted_scalar_count()),
            unresolved_clauses: unresolved,
            compiler_nodes: nodes,
            exact_formula: mode != Mode::Exact && unresolved == 0,
            compile_ms: start.elapsed().as_secs_f64() * 1000.,
            union_rows: 0,
            admitted_rows: 0,
            certified_rows: 0,
            exact_refined_rows: 0,
        };

        Self {
            model: &model.ensemble,
            cover,
            threshold,
            mode,
            cache: HashMap::new(),
            native,
            inspection,
        }
    }

    fn exact_lane(&mut self, hits: &[u64], titles: &[u64], valid: u64) -> u64 {
        self.inspection.exact_refined_rows += u64::from(valid.count_ones());
        let mut rest = valid;
        let mut selected = 0;

        while rest != 0 {
            let bit = 1 << rest.trailing_zeros();
            rest &= rest - 1;
            let mask = |sets: &[u64]| {
                sets.iter()
                    .enumerate()
                    .fold(0u32, |x, (i, &v)| x | (u32::from(v & bit != 0) << i))
            };

            let key = (mask(hits), mask(titles));
            let admit = if let Some(&v) = self.cache.get(&key) {
                v
            } else {
                let f = self.cover.features(key.0, key.1);
                let yes = self.model.margin(&f) >= self.threshold;

                if self.cache.len() < 65536 {
                    self.cache.insert(key, yes);
                }
                yes
            };

            if admit {
                selected |= bit;
            }
        }
        selected
    }

    pub(super) fn lane(&mut self, hits: &[u64], titles: &[u64], valid: u64) -> u64 {
        let valid = valid & hits.iter().fold(0, |a, b| a | b);
        self.inspection.union_rows += u64::from(valid.count_ones());
        let selected = if let Some(f) = self.native.as_mut() {
            let (upper, certified) = f.lane(&self.cover, hits, titles, valid);
            self.inspection.certified_rows += u64::from(certified.count_ones());

            if self.mode == Mode::NativeHybrid {
                certified | self.exact_lane(hits, titles, upper & !certified)
            } else {
                upper
            }
        } else if self.mode == Mode::Exact {
            self.exact_lane(hits, titles, valid)
        } else {
            let mut selected = 0;
            let mut certified = 0;

            // Word cubes are disjoint by construction.
            for clause in &self.inspection.clauses {
                let m = clause.lane(hits, titles, valid & !selected);
                selected |= m;

                if clause.certified {
                    certified |= m;
                }

                if selected == valid {
                    break;
                }
            }
            self.inspection.certified_rows += u64::from(certified.count_ones());
            selected
        };
        self.inspection.admitted_rows += u64::from(selected.count_ones());
        selected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn capped_or_envelopes_exhaustive_over_shallow_states() {
        let ensemble: Ensemble = serde_json::from_value(json!({
            "schema": BOOLEAN_FEATURES, "scale": 1.2, "bias": -0.1,
            "trees":[
                {"splits":[[5,0.4],[8,0.2]],"leaves":[-0.3,0.3,0.9,-0.4]},
                {"splits":[[3,1.5],[7,0.5],[6,0.5]],"leaves":[0.1,0.4,-0.5,0.8,-0.2,0.3,0.5,0.8]},
                {"splits":[[8,0.1],[8,0.8]],"leaves":[0.,-0.3,0.25,0.7]}
            ]
        }))
        .unwrap();
        let model = BooleanModel {
            ensemble,
            settings: Settings {
                threshold: 0.1,
                max_clauses: 16,
            },
        };

        // Last query word is absent from the index, but counts in IDF and
        // coverage denominators. Include duplicate IDF maxima and mixed signs.
        let mut idf = [0.; MAX_WORDS];
        idf[..6].copy_from_slice(&[0.2, 0.8, 1.8, 2.2, 2.2, 6.]);
        let cover = Cover {
            n: 6,
            idf,
            total: idf[..6].iter().sum(),
            max: 6.,
            order: vec![3, 4, 2, 1, 0],
        };

        for threshold in [-1., -0.1, 0.1, 0.5, 1.5, 10.] {
            for limit in [1, 4, 16, 128] {
                let mut up = Gate::new(&model, cover.clone(), threshold, limit, Mode::Upper);
                let mut strict = Gate::new(&model, cover.clone(), threshold, limit, Mode::Strict);
                let mut exact = Gate::new(&model, cover.clone(), threshold, limit, Mode::Exact);
                let mut native_up =
                    Gate::new(&model, cover.clone(), threshold, limit, Mode::NativeUpper);
                let mut native_strict =
                    Gate::new(&model, cover.clone(), threshold, limit, Mode::NativeStrict);
                let mut hybrid =
                    Gate::new(&model, cover.clone(), threshold, limit, Mode::NativeHybrid);
                assert!(native_up.inspection.native_clauses.len() <= limit);
                assert!(native_strict.inspection.native_clauses.len() <= limit);
                assert!(up.inspection.clauses.len() <= limit);
                assert!(strict.inspection.clauses.len() <= limit);
                let mut code = 0;

                while code < 3usize.pow(5) {
                    let mut hits = [0u64; 6];
                    let mut title = [0u64; 6];
                    let mut valid = 0;

                    for row in 0..64 {
                        if code >= 3usize.pow(5) {
                            break;
                        }

                        let mut digits = code;
                        code += 1;
                        valid |= 1u64 << row;

                        for i in 0..5 {
                            let state = digits % 3;
                            digits /= 3;

                            if state != 0 {
                                hits[i] |= 1u64 << row;
                            }

                            if state == 2 {
                                title[i] |= 1u64 << row;
                            }
                        }
                    }

                    let a = up.lane(&hits, &title, valid);
                    let b = strict.lane(&hits, &title, valid);
                    let c = exact.lane(&hits, &title, valid);
                    let d = native_up.lane(&hits, &title, valid);
                    let e = native_strict.lane(&hits, &title, valid);
                    assert_eq!(
                        hybrid.lane(&hits, &title, valid),
                        c,
                        "hybrid differs from direct score"
                    );
                    assert_eq!(c & !d, 0, "native upper missed a qualified row");
                    assert_eq!(e & !c, 0, "native strict admitted an unqualified row");

                    if native_up.inspection.exact_formula {
                        assert_eq!(d, c);
                        assert_eq!(e, c);
                    }
                    assert_eq!(c & !a, 0, "upper envelope missed a qualified row");
                    assert_eq!(b & !c, 0, "strict envelope admitted a below-threshold row");

                    if up.inspection.exact_formula {
                        assert_eq!(a, c);
                        assert_eq!(b, c);
                    }
                }
            }
        }
    }
}
