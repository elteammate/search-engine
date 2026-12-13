//! Score-ordered upper bounds, document-ordered execution. One shallow
//! pass selects the necessary original byte spans for a batch. The deep
//! pass reads just those spans and feeds the shared scorer in row order.
use super::{Block, BlockWork, List, WIDTH};
use crate::article::{
    ArticleIndex, Coordinates, Page, Ranking, Stats, coordinate,
    filters::Predicate,
    invalid,
    search::{MAX_WORDS, Match, Pool, Scored, Scorer, Source, bm25},
};
use std::{fs::File, io, os::unix::fs::FileExt, time::Instant};

const LANES: usize = u64::BITS as usize;
const ROWS: usize = LANES * WIDTH;

#[derive(Default, Clone, Copy)]
struct Lane {
    // One membership word per query word. No coordinates here.
    hits: [u64; MAX_WORDS],
    in_title: [u64; MAX_WORDS],
    titles: u64,
    selected: u64,
    recount: u64,
}

impl Lane {
    fn quorum(&self, terms: usize, k: usize) -> u64 {
        if k == 1 {
            return self.hits[..terms].iter().fold(0, |a, b| a | b);
        }
        if k == terms {
            return self.hits[..terms].iter().fold(u64::MAX, |a, b| a & b);
        }
        // Bit j in at_least[t] means article j contains >= t distinct
        // terms processed so far. Descend so a term can count only once.
        let mut at_least = [0; MAX_WORDS + 1];
        at_least[0] = u64::MAX;
        for (i, &word) in self.hits[..terms].iter().enumerate() {
            for t in (1..=k.min(i + 1)).rev() {
                at_least[t] |= at_least[t - 1] & word;
            }
        }
        at_least[k]
    }

    // For any row, consider the *last* of its matched terms in this
    // permutation. Its score is bounded by the prefix through that term.
    // Retain all hits of every term whose prefix may reach the cutoff.
    fn screen(
        &mut self,
        plan: &Plan<'_>,
        lane: usize,
        cutoff: f64,
        stats: &mut Stats,
        known: &[Coordinates],
        masks: &mut [u32],
    ) {
        if self.selected == 0 || cutoff <= 0. {
            return;
        }
        let mut mask = 0;
        let mut title_bound = 0.;
        let mut candidates = 0;
        for &i in &plan.order {
            let hits = self.hits[i] & self.selected;
            if hits == 0 {
                continue;
            }
            mask |= 1 << i;
            if plan.scorer.upper(mask) >= cutoff {
                candidates |= hits & !self.titles;
            }
            if self.titles & self.selected != 0 {
                if title_bound < cutoff {
                    let tf = match &plan.scorer.q.words[i].source {
                        Source::Blocks(list) => list.blocks[lane].max_tf,
                        // Without metadata, assume unlimited field TF.
                        Source::Full(_) => [u16::MAX; 2],
                    };
                    title_bound += impact(plan.scorer, i, tf) * (1. + 1e-10);
                }
                if title_bound >= cutoff {
                    candidates |= hits & self.titles;
                }
            }
        }
        // A prefix assumes every lower-impact term could co-occur. For
        // survivors use their actual membership mask. The title bonus
        // can only use terms present in this particular title.
        let mut check = candidates;
        let n = plan.order.len();
        while check != 0 {
            let bit = 1u64 << check.trailing_zeros();
            check &= check - 1;
            let mask = |terms: &[u64]| {
                let mut m = 0u32;
                for (i, &set) in terms.iter().enumerate() {
                    m |= u32::from(set & bit != 0) << i;
                }
                m
            };
            let present = mask(&self.hits[..n]);
            let title = if bit & self.titles != 0 {
                mask(&self.in_title[..n])
            } else {
                0
            };
            let mut limit = plan.scorer.upper(present);
            if title != 0 && plan.scorer.ranking != Ranking::Bm25 {
                limit += 2. * plan.scorer.upper(title);
            }
            if limit < cutoff {
                candidates &= !bit;
            } else if present & plan.indexed != 0 {
                let row = bit.trailing_zeros() as usize;
                let slice = &known[row * n..(row + 1) * n];
                if plan.local(lane, row, present, title, slice) < cutoff {
                    candidates &= !bit;
                    if title == 0 {
                        // Tighter than the published row bound. That bound
                        // might lose later in this batch, so recheck only
                        // its count at this row's original heap position.
                        self.recount |= bit;
                        masks[row] = present;
                    }
                }
            }
        }
        let lost = self.selected & !candidates;
        // The original row predicate counts only title-free rows. Its
        // upper(mask) is monotone and the heap cutoff can only rise.
        stats.scored += lost.count_ones();
        stats.pruned += (lost & !self.titles & !self.recount).count_ones();
        self.selected = candidates;
    }
}

// BM25 is nondecreasing in tf and nonincreasing in length for all
// permitted parameters. Length zero and a saturated tf sentinel are
// conservative. Each stored ordered-pair gap is worth at most one. The
// scorer charges every pair (including repetitions) to one endpoint.
fn lexical(s: &Scorer<'_>, i: usize, [title, body]: [u32; 2], [lt, lb]: [u32; 2]) -> f64 {
    let t = s.q.tuning;
    let bound = |tf, len, avg, b| {
        if tf >= u32::from(u16::MAX) {
            t.k + 1.
        } else {
            bm25(tf, len, avg, t.k, b)
        }
    };
    let [at, ab] = s.q.avg;
    let lexical = if s.ranking == Ranking::Bm25 {
        bound(title.saturating_add(body), lt + lb, at + ab, t.body)
    } else {
        2. * bound(title, lt, at, t.title) + bound(body, lb, ab, t.body)
    };
    s.q.words[i].idf * lexical
}

fn impact(s: &Scorer<'_>, i: usize, [title, body]: [u16; 2]) -> f64 {
    let fields = 2. * f64::from(title != 0) + f64::from(body != 0);
    lexical(s, i, [title.into(), body.into()], [0, 0]) + fields * s.pair_caps[i]
}

struct Plan<'a> {
    scorer: &'a Scorer<'a>,
    order: Vec<usize>,
    pages: &'a [Page],
    indexed: u32,
}

impl Plan<'_> {
    /// Use actual lengths, already decoded sparse TFs and local TF maxima
    /// for the missing fields. A title-only hit need not have a body hit.
    fn local(
        &self,
        lane: usize,
        row: usize,
        present: u32,
        title: u32,
        known: &[Coordinates],
    ) -> f64 {
        let lengths = self.pages[lane * WIDTH + row].lengths;
        let mut rest = present;
        let mut body = 0;
        let mut bound = 0.;
        while rest != 0 {
            let i = rest.trailing_zeros() as usize;
            rest &= rest - 1;
            let tf = match &self.scorer.q.words[i].source {
                Source::Full(_) => [known[i].title.tf, known[i].body.tf],
                Source::Blocks(list) => {
                    let [t, b] = list.blocks[lane].max_tf;
                    [
                        if title & (1 << i) == 0 {
                            0
                        } else {
                            u32::from(t)
                        },
                        u32::from(b),
                    ]
                }
            };
            if tf[1] != 0 {
                body |= 1 << i;
            }
            bound += lexical(self.scorer, i, tf, lengths);
        }
        (bound + self.scorer.pair_ceiling(body, title)) * (1. + 1e-10)
    }
}

struct Batch {
    lanes: [Lane; LANES],
    masks: [u32; ROWS],
    hits: Vec<Coordinates>,
    buffer: Vec<u8>,
    n: usize,
}

impl Batch {
    fn new(n: usize) -> Self {
        Self {
            lanes: [Lane::default(); LANES],
            masks: [0; ROWS],
            hits: vec![Coordinates::default(); n * ROWS],
            buffer: Vec::new(),
            n,
        }
    }

    fn read(
        &mut self,
        list: &List,
        file: &File,
        base: usize,
        term: usize,
        work: &mut BlockWork,
    ) -> io::Result<()> {
        let first = base / WIDTH;
        let end = (first + LANES).min(list.blocks.len());
        let mut needed = 0u64;
        for (i, b) in list.blocks[first..end].iter().enumerate() {
            if b.present & self.lanes[i].selected != 0 {
                needed |= 1 << i;
            }
        }
        // One positional read for a contiguous run of selected blocks.
        work.read += u64::from(needed.count_ones());
        while needed != 0 {
            let start = needed.trailing_zeros() as usize;
            let stop = start + (needed >> start).trailing_ones() as usize;
            needed &= u64::MAX.checked_shl(stop as u32).unwrap_or(0);
            let from = if first + start == 0 {
                0
            } else {
                list.blocks[first + start - 1].end
            };
            let to = list.blocks[first + stop - 1].end;
            self.buffer.resize((to - from) as usize, 0);
            file.read_exact_at(&mut self.buffer, list.start + u64::from(from))?;
            work.read_runs += 1;
            work.bytes_read += u64::from(to - from);
            let mut bytes = &self.buffer[..];
            for j in start..stop {
                let Block { mut present, .. } = list.blocks[first + j];
                work.decoded += u64::from(present.count_ones());
                while present != 0 {
                    let pos = j * WIDTH + present.trailing_zeros() as usize;
                    present &= present - 1;
                    // The first delta refers to the previous (possibly
                    // skipped) block. The verified mask gives the exact row.
                    if coordinate::take(&mut bytes)? == 0 {
                        return Err(invalid("zero block row delta"));
                    }
                    self.masks[pos] |= 1 << term;
                    self.hits[pos * self.n + term] = Coordinates::decode(&mut bytes)?;
                }
            }
            if !bytes.is_empty() {
                return Err(invalid("inconsistent block end"));
            }
        }
        Ok(())
    }
}

impl ArticleIndex {
    pub(in crate::article) fn collect_blocks(
        &self,
        scorer: &Scorer<'_>,
        filter: &Predicate,
        minimum: usize,
        pool: &mut Pool,
        stats: &mut Stats,
        work: &mut BlockWork,
    ) -> io::Result<Vec<Scored>> {
        // No cutoff is valid before an unbounded forward check. Such
        // requests and diagnostic match histograms use the full lists.
        debug_assert!(!filter.exact() && stats.match_counts.is_empty());
        let words = &scorer.q.words;
        let mut plan = Plan {
            scorer,
            order: (0..words.len()).collect(),
            pages: &self.pages,
            indexed: 0,
        };
        plan.order.sort_unstable_by(|&i, &j| {
            scorer
                .upper(1 << i)
                .total_cmp(&scorer.upper(1 << j))
                .then(i.cmp(&j))
        });
        let mut sparse = Vec::new();
        let mut frequent = Vec::new();
        for (i, word) in words.iter().enumerate() {
            match &word.source {
                Source::Full(list) => {
                    let mut cursor = list.cursor();
                    let more = cursor.next()?;
                    sparse.push((i, cursor, more));
                }
                Source::Blocks(list) => {
                    plan.indexed |= 1 << i;
                    work.available += u64::from(list.nonempty);
                    work.postings += u64::from(list.df);
                    work.bytes += u64::from(list.bytes());
                    frequent.push((i, list));
                }
            }
        }
        let mut batch = Batch::new(words.len());
        let filtered = filter.active();
        for base in (0..self.pages.len()).step_by(ROWS) {
            let stop = self.pages.len().min(base + ROWS);
            let count = (stop - base).div_ceil(WIDTH);
            batch.lanes[..count].fill(Lane::default());
            batch.masks.fill(0);
            for (i, cursor, more) in &mut sparse {
                while *more && cursor.row as usize <= stop {
                    let pos = cursor.row as usize - 1 - base;
                    let bit = 1 << (pos % WIDTH);
                    let lane = &mut batch.lanes[pos / WIDTH];
                    lane.hits[*i] |= bit;
                    if cursor.hit.title.tf != 0 {
                        lane.titles |= bit;
                        lane.in_title[*i] |= bit;
                    }
                    batch.masks[pos] |= 1 << *i;
                    batch.hits[pos * batch.n + *i] = cursor.hit;
                    *more = cursor.next()?;
                }
            }
            for &(i, list) in &frequent {
                for (lane, b) in batch.lanes[..count]
                    .iter_mut()
                    .zip(&list.blocks[base / WIDTH..])
                {
                    lane.hits[i] = b.present;
                    lane.titles |= b.titles;
                    lane.in_title[i] = b.titles;
                }
            }
            let cutoff = pool.cutoff().unwrap_or(0.);
            let mut any = false;
            for (j, lane) in batch.lanes[..count].iter_mut().enumerate() {
                lane.selected = lane.quorum(batch.n, minimum);
                if filtered {
                    let mut bits = lane.selected;
                    while bits != 0 {
                        let row = base + j * WIDTH + bits.trailing_zeros() as usize;
                        if !filter.meta(&self.pages[row]) {
                            lane.selected &= bits - 1;
                        }
                        bits &= bits - 1;
                    }
                }
                let before = lane.selected.count_ones();
                lane.screen(
                    &plan,
                    base / WIDTH + j,
                    cutoff,
                    stats,
                    &batch.hits[j * WIDTH * batch.n..],
                    &mut batch.masks[j * WIDTH..],
                );
                work.rows_bypassed += before - lane.selected.count_ones();
                any |= lane.selected != 0;
            }
            if !any {
                continue;
            }
            for &(i, list) in &frequent {
                batch.read(list, &self.parts[list.part].file, base, i, work)?;
            }
            // The cutoff may have risen within the batch. The shared row
            // predicate tests again, keeping all original counters exact.
            for (j, lane) in batch.lanes[..count].iter().enumerate() {
                let mut bits = lane.selected | lane.recount;
                while bits != 0 {
                    let i = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let pos = j * WIDTH + i;
                    if lane.recount & (1 << i) != 0 {
                        if scorer.upper(batch.masks[pos]) < pool.cutoff().unwrap_or(0.) {
                            stats.pruned += 1;
                        }
                        continue;
                    }
                    let start = pos * batch.n;
                    let doc = Match {
                        row: (base + pos + 1) as u32,
                        mask: batch.masks[pos],
                        in_title: lane.titles & (1 << i) != 0,
                        page: &self.pages[base + pos],
                        hits: &batch.hits[start..start + batch.n],
                    };
                    scorer.admit(doc, pool, stats);
                }
            }
        }
        if sparse.iter().any(|(_, _, more)| *more) {
            return Err(invalid("row beyond page count"));
        }
        let before = Instant::now();
        let rows = pool.finish(self, filter, stats)?;
        stats.forward_ms = before.elapsed().as_secs_f64() * 1000.;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::article::search::{Query, Tuning, Word};

    #[test]
    fn membership_thresholds_match_individual_counts_including_bit_63() {
        let mut lane = Lane::default();
        let mut seed = 4123u64;
        for slot in &mut lane.hits {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            *slot = seed | 1 << 63;
        }
        for n in 1..=MAX_WORDS {
            for k in 1..=n {
                let mask = lane.quorum(n, k);
                for row in 0..WIDTH {
                    let count = lane.hits[..n]
                        .iter()
                        .filter(|&&w| w & (1 << row) != 0)
                        .count();
                    assert_eq!(mask & (1 << row) != 0, count >= k);
                }
            }
        }
    }

    #[test]
    fn strict_cutoff_and_repeated_self_pairs_include_both_fields() {
        let q = Query {
            words: vec![Word {
                text: "a".into(),
                idf: 2.,
                source: Source::Full(Default::default()),
            }],
            sequence: vec![0; 24],
            avg: [1., 1.],
            tuning: Tuning {
                k: 2.,
                title: 0.,
                body: 0.,
            },
        };
        let s = Scorer::new(&q, Ranking::Early);
        // The largest possible contribution is 3 times the single-field
        // (BM25 saturation + 23 bonuses) bound, even if TF overflows u16.
        assert_eq!(impact(&s, 0, [u16::MAX; 2]), 3. * (6. + 23.));
        assert_eq!(impact(&s, 0, [0, u16::MAX]), 6. + 23.);
        let plan = Plan {
            scorer: &s,
            order: vec![0],
            pages: &[],
            indexed: 0,
        };
        let mut lane = Lane {
            selected: u64::MAX,
            ..Lane::default()
        };
        lane.hits[0] = u64::MAX;
        let mut stats = Stats::default();
        lane.screen(&plan, 0, s.upper(1), &mut stats, &[], &mut []);
        assert_eq!(lane.selected, u64::MAX);
        lane.screen(&plan, 0, s.upper(1).next_up(), &mut stats, &[], &mut []);
        assert_eq!(lane.selected, 0);
        assert_eq!(stats.scored, 64);
        assert_eq!(stats.pruned, 64);
    }
}
