//! Compile the exact boosted threshold over native coverage split predicates.
//! Each predicate is evaluated as a Boolean set of shallow posting rows.
//! The two weighted predicates compute exact f32 feature values; no
//! unindexed TF, position, rank, or title string enters the filter.
use super::boolean_gate::{BOOLEAN_FEATURES, Cover};
use super::search::MAX_WORDS;
use crate::ranking::trees::Ensemble;
use serde::Serialize;

const F: usize = BOOLEAN_FEATURES.len();

#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct NativeLiteral {
    pub feature: &'static str,
    pub threshold: f32,
    pub greater: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct NativeClause {
    pub tests: Vec<NativeLiteral>,
    pub certified: bool,
}

#[derive(Clone)]
struct BoxCube {
    lo: [f32; F],
    hi: [f32; F],
    // Retain only the most restrictive tests on each dimension.
    // Propagated bounds are implied by the real feature relations.
    gt: [Option<f32>; F],
    le: [Option<f32>; F],
    lower: f64,
    upper: f64,
}

impl BoxCube {
    fn new(lo: [f32; F], hi: [f32; F], model: &Ensemble) -> Self {
        let (lower, upper) = model.margin_bounds(&lo, &hi);
        Self {
            lo,
            hi,
            gt: [None; F],
            le: [None; F],
            lower,
            upper,
        }
    }

    fn restrict(
        &self,
        feature: usize,
        cut: f32,
        greater: bool,
        model: &Ensemble,
        cover: &Cover,
    ) -> Option<Self> {
        let mut c = self.clone();
        if greater {
            c.lo[feature] = c.lo[feature].max(cut.next_up());
            c.gt[feature] = Some(c.gt[feature].map_or(cut, |v| v.max(cut)));
        } else {
            c.hi[feature] = c.hi[feature].min(cut);
            c.le[feature] = Some(c.le[feature].map_or(cut, |v| v.min(cut)));
        }

        if !c.propagate(cover) {
            return None;
        }
        (c.lower, c.upper) = model.margin_bounds(&c.lo, &c.hi);
        Some(c)
    }

    fn propagate(&mut self, cover: &Cover) -> bool {
        // Counts are integers and count fraction is a deterministic monotone
        // function of count. Restrict both via the feasible integer set.
        // Title coverage is never larger than any-word coverage.
        let n = cover.n as u32;
        let mut k_lo = n + 1;
        let mut k_hi = 0;

        for k in 0..=n {
            let count = k as f32;
            let fraction = (k as f64 / n as f64) as f32;

            if self.lo[3] <= count
                && count <= self.hi[3]
                && self.lo[4] <= fraction
                && fraction <= self.hi[4]
                && self.lo[7] <= count
            {
                k_lo = k_lo.min(k);
                k_hi = k_hi.max(k);
            }
        }

        if k_lo > k_hi {
            return false;
        }
        self.lo[3] = k_lo as f32;
        self.hi[3] = k_hi as f32;
        self.lo[4] = (k_lo as f64 / n as f64) as f32;
        self.hi[4] = (k_hi as f64 / n as f64) as f32;
        self.lo[7] = self.lo[7].ceil();
        self.hi[7] = self.hi[7].floor().min(self.hi[3]);
        self.lo[5] = self.lo[5].max(self.lo[8]);
        self.hi[8] = self.hi[8].min(self.hi[5]);
        self.lo[6] = self.lo[6].ceil();
        self.hi[6] = self.hi[6].floor();

        // A zero title count means no title IDF; a positive title count
        // must have at least one indexed term. Quantities remain outward
        // rounded because both fractions are cast from f64 in Cover.
        if self.hi[7] == 0. {
            self.hi[8] = self.hi[8].min(0.);
        }

        if self.lo[8] > 0. {
            self.lo[7] = self.lo[7].max(1.);
        }

        if self.hi[5] == 0. {
            self.hi[3] = self.hi[3].min(0.);
        }
        self.lo.iter().zip(self.hi).all(|(a, b)| *a <= b)
    }

    fn clauses(&self, threshold: f64) -> NativeClause {
        let mut tests = vec![];
        for i in 0..F {
            if let Some(v) = self.gt[i] {
                tests.push(NativeLiteral {
                    feature: BOOLEAN_FEATURES[i],
                    threshold: v,
                    greater: true,
                });
            }

            if let Some(v) = self.le[i] {
                tests.push(NativeLiteral {
                    feature: BOOLEAN_FEATURES[i],
                    threshold: v,
                    greater: false,
                });
            }
        }
        NativeClause {
            tests,
            certified: self.lower >= threshold,
        }
    }

    fn possible_split(&self, feature: usize, cut: f32) -> bool {
        self.lo[feature] <= cut && cut < self.hi[feature]
    }
}

// Count-only gate: specialize the model to this query and evaluate each
// feasible (any count, title count, has-rarest) triple exactly. Convert the
// accepted cells to runs of title counts, coalesce identical adjacent runs
// across any counts, then merge clauses common to both rarest states.
// This is an exact Boolean formula whenever it fits the requested cap.
fn count_formula(
    model: &Ensemble,
    cover: &Cover,
    threshold: f64,
    limit: usize,
) -> Option<(Vec<NativeClause>, usize)> {
    if model
        .split_predicates()
        .iter()
        .any(|&(i, _)| i == 5 || i == 8)
    {
        return None;
    }

    let n = cover.order.len();
    if n == 0 {
        return Some((vec![], 0));
    }

    let rare = cover
        .order
        .iter()
        .filter(|&&i| cover.idf[i] == cover.max)
        .count();
    let common = n - rare;

    // (rarest, minimum any, maximum any, minimum title, maximum title).
    // A title maximum equal to the matched count is redundant.
    let mut by_rare = vec![vec![], vec![]];
    let mut evaluated = 0;

    for r in 0..=1usize {
        let mut ranges: Vec<(usize, usize, usize, Option<usize>)> = vec![];
        for c in 1..=n {
            if (r == 0 && c > common) || (r == 1 && rare == 0) {
                continue;
            }

            let mut runs = vec![];
            let mut start = None;

            for t in 0..=c {
                let mut f = cover.features(0, 0);
                f[3] = c as f32;
                f[4] = (c as f64 / cover.n as f64) as f32;
                f[6] = r as f32;
                f[7] = t as f32;
                let yes = model.margin(&f) >= threshold;
                evaluated += 1;

                if yes {
                    if start.is_none() {
                        start = Some(t);
                    }
                } else if let Some(a) = start.take() {
                    runs.push((a, Some(t - 1)));
                }
            }

            if let Some(a) = start.take() {
                runs.push((a, None));
            }

            for (tlo, thi) in runs {
                // Merge if the same title interval was admitted at c-1.
                if let Some(j) = ranges
                    .iter()
                    .rposition(|x| x.1 + 1 == c && x.2 == tlo && x.3 == thi)
                {
                    ranges[j].1 = c;
                } else {
                    ranges.push((c, c, tlo, thi));
                }
            }
        }
        by_rare[r] = ranges;
    }

    let mut merged = vec![];
    for x in std::mem::take(&mut by_rare[0]) {
        if let Some(j) = by_rare[1].iter().position(|&y| y == x) {
            by_rare[1].swap_remove(j);
            merged.push((x, None));
        } else {
            merged.push((x, if rare == 0 { None } else { Some(false) }));
        }
    }

    for &x in &by_rare[1] {
        merged.push((x, if common == 0 { None } else { Some(true) }));
    }

    if merged.len() > limit {
        return None;
    }

    let mut clauses = vec![];
    for ((clo, chi, tlo, thi), r) in merged {
        let mut tests = vec![];
        let mut add = |i: usize, cut: f32, greater: bool| {
            tests.push(NativeLiteral {
                feature: BOOLEAN_FEATURES[i],
                threshold: cut,
                greater,
            })
        };

        if clo > 1 {
            add(3, (clo - 1) as f32, true);
        }

        if chi < n {
            add(3, chi as f32, false);
        }

        if tlo > 0 {
            add(7, (tlo - 1) as f32, true);
        }

        if let Some(thi) = thi {
            add(7, thi as f32, false);
        }

        if let Some(r) = r {
            add(6, 0.5, r);
        }
        clauses.push(NativeClause {
            tests,
            certified: true,
        });
    }

    Some((clauses, evaluated))
}

fn build(
    model: &Ensemble,
    cover: &Cover,
    threshold: f64,
    limit: usize,
) -> (Vec<NativeClause>, usize) {
    if let Some(exact) = count_formula(model, cover, threshold, limit) {
        return exact;
    }

    let (lo, hi) = cover.global_bounds();
    let mut root = BoxCube::new(lo, hi, model);
    let predicates = model.split_predicates();
    let mut active = vec![];

    if root.propagate(cover) {
        (root.lower, root.upper) = model.margin_bounds(&root.lo, &root.hi);
        if root.upper >= threshold {
            active.push(root);
        }
    }

    let mut nodes = 1;

    // Frontier-space bound plus independent work bound. A branch that can be
    // safely removed can still be explored at the clause cap.
    for _ in 0..limit * 4 {
        if nodes >= 32768 {
            break;
        }

        let mut order: Vec<_> = (0..active.len())
            .filter(|&i| active[i].lower < threshold)
            .collect();
        order.sort_unstable_by(|&a, &b| {
            let depth = |i: usize| {
                active[i].gt.iter().filter(|x| x.is_some()).count()
                    + active[i].le.iter().filter(|x| x.is_some()).count()
            };
            depth(a).cmp(&depth(b)).then(a.cmp(&b))
        });
        let mut choice = None;

        for i in order {
            let c = &active[i];
            let mut best: Option<(Vec<BoxCube>, f64)> = None;

            for &(feature, cut) in &predicates {
                if nodes >= 32768 {
                    break;
                }

                if !c.possible_split(feature, cut) {
                    continue;
                }

                let mut kids = vec![];
                for greater in [false, true] {
                    nodes += 1;
                    if let Some(x) = c.restrict(feature, cut, greater, model, cover)
                        && x.upper >= threshold
                    {
                        kids.push(x);
                    }
                }

                if active.len() - 1 + kids.len() > limit {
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

            if let Some((kids, _)) = best {
                choice = Some((i, kids));
                break;
            }
        }

        let Some((i, kids)) = choice else {
            break;
        };
        active.swap_remove(i);
        active.extend(kids);
    }
    (active.iter().map(|x| x.clauses(threshold)).collect(), nodes)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Atom {
    AnyCount(usize),
    TitleCount(usize),
    AnyIdf(f32),
    TitleIdf(f32),
    Rarest,
    Always(bool),
}

fn atom(cover: &Cover, test: &NativeLiteral) -> Atom {
    let count = |fraction: bool| {
        // Map the exact f32 comparison to an integer threshold.
        (0..=cover.n)
            .find(|&k| {
                let f = if fraction {
                    (k as f64 / cover.n as f64) as f32
                } else {
                    k as f32
                };
                f > test.threshold
            })
            .unwrap_or(cover.n + 1)
    };

    match BOOLEAN_FEATURES
        .iter()
        .position(|&f| f == test.feature)
        .unwrap()
    {
        3 => Atom::AnyCount(count(false)),
        4 => Atom::AnyCount(count(true)),
        7 => Atom::TitleCount(count(false)),
        5 => Atom::AnyIdf(test.threshold),
        8 => Atom::TitleIdf(test.threshold),
        6 => {
            if test.threshold < 0. {
                Atom::Always(true)
            } else if test.threshold >= 1. {
                Atom::Always(false)
            } else {
                Atom::Rarest
            }
        }
        i => Atom::Always(cover.features(0, 0)[i] > test.threshold),
    }
}

// A weighted term-presence cutoff is itself a monotone Boolean function.
// Enumerate minimal winning subsets, stopping if the formula/work budget
// is exceeded. Use scalar evaluation only for the difficult predicates.
// This is not an approximation: every generated subformula is exact,
// including f32 split boundaries and words absent from the index.
fn weighted_dnf(cover: &Cover, cut: f32, max_clauses: usize) -> Option<Vec<u32>> {
    let mut suffix = vec![0u32; cover.order.len() + 1];
    for (i, &j) in cover.order.iter().enumerate().rev() {
        suffix[i] = suffix[i + 1] | (1 << j);
    }

    let mut stack = vec![(0, 0u32)];
    let mut out = vec![];
    let mut nodes = 0;
    let eval = |mask| cover.weight_fraction(mask) > cut;

    while let Some((i, mask)) = stack.pop() {
        nodes += 1;
        if nodes > 2048 {
            return None;
        }

        if eval(mask) {
            let mut x = mask;
            let mut minimal = true;

            while x != 0 {
                let b = 1u32 << x.trailing_zeros();
                x &= x - 1;

                if eval(mask & !b) {
                    minimal = false;
                    break;
                }
            }

            if minimal {
                out.push(mask);
                if out.len() > max_clauses || out.iter().map(|x| x.count_ones()).sum::<u32>() > 128
                {
                    return None;
                }
            }
            continue;
        }

        if i == cover.order.len() || !eval(mask | suffix[i]) {
            continue;
        }
        stack.push((i + 1, mask));
        stack.push((i + 1, mask | (1 << cover.order[i])));
    }
    out.sort_unstable_by_key(|m| (m.count_ones(), *m));
    Some(out)
}

struct FormulaClause {
    terms: Vec<(usize, bool)>,
    certified: bool,
}

pub(super) struct NativeFormula {
    pub(super) clauses: Vec<NativeClause>,
    pub(super) unresolved: usize,
    pub(super) nodes: usize,
    atoms: Vec<Atom>,
    weighted: Vec<Option<Vec<u32>>>,
    program: Vec<FormulaClause>,
    values: Vec<u64>,
    checked: Vec<u64>,
    any_k: usize,
    title_k: usize,
}

fn weighted_cut(a: Atom) -> Option<f32> {
    match a {
        Atom::AnyIdf(c) | Atom::TitleIdf(c) => Some(c),
        _ => None,
    }
}

impl NativeFormula {
    pub(super) fn atom_count(&self) -> usize {
        self.atoms.len()
    }

    pub(super) fn weighted_boolean_count(&self) -> usize {
        self.weighted.iter().filter(|x| x.is_some()).count()
    }

    pub(super) fn weighted_clause_count(&self) -> usize {
        self.weighted
            .iter()
            .filter_map(|x| x.as_ref())
            .map(Vec::len)
            .sum()
    }

    pub(super) fn weighted_scalar_count(&self) -> usize {
        self.atoms
            .iter()
            .zip(&self.weighted)
            .filter(|(a, d)| weighted_cut(**a).is_some() && d.is_none())
            .count()
    }

    pub(super) fn compile(
        model: &Ensemble,
        cover: &Cover,
        threshold: f64,
        limit: usize,
        strict: bool,
    ) -> Self {
        let (mut clauses, nodes) = build(model, cover, threshold, limit);
        let unresolved = clauses.iter().filter(|c| !c.certified).count();

        if strict {
            clauses.retain(|c| c.certified);
        }

        let mut atoms = vec![];
        let mut program = vec![];

        for c in &clauses {
            let mut terms = vec![];
            for t in &c.tests {
                let a = atom(cover, t);
                let i = atoms.iter().position(|v| v == &a).unwrap_or_else(|| {
                    atoms.push(a);
                    atoms.len() - 1
                });
                if !terms.contains(&(i, t.greater)) {
                    terms.push((i, t.greater));
                }
            }
            program.push(FormulaClause {
                terms,
                certified: c.certified,
            });
        }

        let any_k = atoms
            .iter()
            .filter_map(|a| match a {
                Atom::AnyCount(k) => Some(*k),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .min(cover.n);
        let title_k = atoms
            .iter()
            .filter_map(|a| match a {
                Atom::TitleCount(k) => Some(*k),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .min(cover.n);
        // Limit total expanded weighted subclauses independently of the
        // outer score-threshold OR cap. Non-expanded weighted atoms remain
        // exact and use a lazy numeric per-lane fallback.
        let mut budget = 128usize;
        let weighted: Vec<_> = atoms
            .iter()
            .map(|&a| {
                let cut = weighted_cut(a)?;
                if budget == 0 {
                    return None;
                }

                let terms = weighted_dnf(cover, cut, budget.min(32))?;
                budget -= terms.len();
                Some(terms)
            })
            .collect();
        let cost = |i: usize| match (atoms[i], &weighted[i]) {
            (Atom::AnyIdf(_) | Atom::TitleIdf(_), None) => 2,
            (Atom::AnyIdf(_) | Atom::TitleIdf(_), Some(_)) => 1,
            _ => 0,
        };

        for c in &mut program {
            c.terms.sort_by_key(|&(i, _)| cost(i));
        }
        program.sort_by_key(|c| {
            (
                !c.certified,
                c.terms.iter().map(|&(i, _)| cost(i)).sum::<usize>(),
                c.terms.len(),
            )
        });
        let values = vec![0; atoms.len()];
        let checked = vec![0; atoms.len()];
        Self {
            clauses,
            unresolved,
            nodes,
            atoms,
            weighted,
            program,
            values,
            checked,
            any_k,
            title_k,
        }
    }

    pub(super) fn lane(
        &mut self,
        cover: &Cover,
        hits: &[u64],
        titles: &[u64],
        valid: u64,
    ) -> (u64, u64) {
        if valid == 0 || self.program.is_empty() {
            return (0, 0);
        }

        if let Some(c) = self.program.iter().find(|c| c.terms.is_empty()) {
            return (valid, if c.certified { valid } else { 0 });
        }

        // Existing L0 bitsets directly support k-of-n predicates with a
        // bit-sliced count DP. Compute them once for all native atoms.
        fn counts(sets: &[u64], k: usize, valid: u64) -> [u64; MAX_WORDS + 1] {
            let mut at = [0; MAX_WORDS + 1];
            at[0] = valid;

            for (i, &set) in sets.iter().enumerate() {
                for t in (1..=k.min(i + 1)).rev() {
                    at[t] |= at[t - 1] & set;
                }
            }
            at
        }

        // Lazily compute exact fractions only for surviving rows that actually
        // require a weighted atom too complex to express as a bounded DNF.
        struct Weights {
            done: u64,
            values: [f32; 64],
        }

        impl Weights {
            fn new() -> Self {
                Self {
                    done: 0,
                    values: [0.; 64],
                }
            }
            fn mask(&mut self, cover: &Cover, sets: &[u64], valid: u64, cut: f32) -> u64 {
                let need = valid & !self.done;
                if need != 0 {
                    let mut sums = [0.; 64];
                    for (i, &set) in sets.iter().enumerate() {
                        let mut r = set & need;
                        while r != 0 {
                            let j = r.trailing_zeros() as usize;
                            r &= r - 1;
                            sums[j] += cover.idf[i];
                        }
                    }

                    let mut r = need;
                    while r != 0 {
                        let j = r.trailing_zeros() as usize;
                        r &= r - 1;
                        self.values[j] = (sums[j] / cover.total) as f32;
                    }
                    self.done |= need;
                }

                let mut output = 0;
                let mut r = valid;

                while r != 0 {
                    let j = r.trailing_zeros() as usize;
                    r &= r - 1;

                    if self.values[j] > cut {
                        output |= 1u64 << j;
                    }
                }
                output
            }
        }

        fn dnf(terms: &[u32], sets: &[u64], valid: u64) -> u64 {
            let mut selected = 0;
            for &term in terms {
                let mut t = term;
                let mut keep = valid & !selected;

                while t != 0 && keep != 0 {
                    let i = t.trailing_zeros() as usize;
                    t &= t - 1;
                    keep &= sets[i];
                }
                selected |= keep;
                if selected == valid {
                    break;
                }
            }
            selected
        }

        let any = counts(hits, self.any_k, valid);
        let title = counts(titles, self.title_k, valid);
        let rare = hits
            .iter()
            .enumerate()
            .filter(|&(i, _)| cover.idf[i] == cover.max)
            .fold(0, |a, (_, v)| a | v);
        self.checked.fill(0);
        self.values.fill(0);

        for (i, a) in self.atoms.iter().enumerate() {
            let cheap = match *a {
                Atom::AnyCount(k) => Some(any.get(k).copied().unwrap_or(0)),
                Atom::TitleCount(k) => Some(title.get(k).copied().unwrap_or(0)),
                Atom::Rarest => Some(rare),
                Atom::Always(b) => Some(if b { valid } else { 0 }),
                _ => None,
            };

            if let Some(v) = cheap {
                self.checked[i] = valid;
                self.values[i] = v & valid;
            }
        }

        let mut any_w = Weights::new();
        let mut title_w = Weights::new();
        let mut selected = 0;
        let mut certified = 0;

        for c in &self.program {
            let mut keep = valid & !selected;
            for &(i, greater) in &c.terms {
                let need = keep & !self.checked[i];
                if need != 0 {
                    let (sets, cache, cut) = match self.atoms[i] {
                        Atom::AnyIdf(c) => (hits, &mut any_w, c),
                        Atom::TitleIdf(c) => (titles, &mut title_w, c),
                        _ => unreachable!("cheap atoms are precomputed"),
                    };

                    let mask = if let Some(terms) = &self.weighted[i] {
                        dnf(terms, sets, need)
                    } else {
                        cache.mask(cover, sets, need, cut)
                    };
                    self.values[i] |= mask;
                    self.checked[i] |= need;
                }
                keep &= if greater {
                    self.values[i]
                } else {
                    !self.values[i]
                };

                if keep == 0 {
                    break;
                }
            }
            selected |= keep;
            if c.certified {
                certified |= keep;
            }

            if selected == valid {
                break;
            }
        }
        (selected, certified)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_weighted_subformulas_respect_oov_and_equality() {
        let mut idf = [0.; MAX_WORDS];
        idf[..7].copy_from_slice(&[0.12, 3.1, 2.2, 2.2, 0.8, 1.3, 7.]);
        let cover = Cover {
            n: 7,
            idf,
            total: idf[..7].iter().sum(),
            max: 7.,
            order: vec![1, 2, 3, 5, 4, 0],
        };

        for cut in [
            -0.01,
            0.,
            0.12,
            0.4,
            cover.weight_fraction(0b000011),
            0.6,
            1.1,
        ] {
            if let Some(formula) = weighted_dnf(&cover, cut, 64) {
                for mask in 0..64u32 {
                    assert_eq!(
                        formula.iter().any(|&clause| mask & clause == clause),
                        cover.weight_fraction(mask) > cut
                    );
                }
            }
        }
    }

    #[test]
    fn count_formula_matches_signed_nonmonotone_score_for_every_state() {
        let model: Ensemble = serde_json::from_value(serde_json::json!({
            "schema":BOOLEAN_FEATURES,
            "scale":1.,"bias":-0.2,
            "trees":[
              {"splits":[[3,1.5],[4,0.65],[7,1.5]],"leaves":[1.,-0.2,0.5,0.7,0.1,0.3,-0.4,0.8]},
              {"splits":[[6,0.5],[3,3.5],[7,0.5]],"leaves":[0.,0.8,-0.3,0.5,0.9,0.2,-0.1,0.3]},
              {"splits":[[0,4.5],[7,2.5]],"leaves":[0.,0.7,0.2,-0.5]}
            ]
        }))
        .unwrap();
        for n in [4, 6, 7] {
            let mut idf = [0.; MAX_WORDS];
            idf[..7].copy_from_slice(&[0.1, 1., 3., 2., 3., 0.7, 5.]);
            let available = n.min(6);
            let cover = Cover {
                n,
                idf,
                total: idf[..n].iter().sum(),
                max: idf[..n].iter().copied().fold(0., f64::max),
                order: (0..available).collect(),
            };

            for cut in [-1., 0., 0.25, 0.5, 0.8, 1., 2.] {
                let mut f = NativeFormula::compile(&model, &cover, cut, 128, false);
                assert_eq!(f.unresolved, 0);

                for code in 0..3usize.pow(available as u32) {
                    let mut d = code;
                    let mut a = 0u32;
                    let mut t = 0u32;
                    let mut aa = [0u64; MAX_WORDS];
                    let mut tt = [0u64; MAX_WORDS];

                    for i in 0..available {
                        let state = d % 3;
                        d /= 3;

                        if state != 0 {
                            a |= 1 << i;
                            aa[i] = 1;
                        }

                        if state == 2 {
                            t |= 1 << i;
                            tt[i] = 1;
                        }
                    }

                    let expected = u64::from(a != 0 && model.margin(&cover.features(a, t)) >= cut);
                    let (ad, cert) = f.lane(&cover, &aa[..n], &tt[..n], u64::from(a != 0));
                    assert_eq!(
                        (ad, cert),
                        (expected, expected),
                        "n={n} code={code} cut={cut}"
                    );
                }
            }
        }
    }
}
