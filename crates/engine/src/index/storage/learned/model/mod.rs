//! Anchored slope-envelope heuristic, not optimal free-intercept segmentation.
//! For each error budget, intersect fixed-point slope intervals in one pass.
//! Choose by descriptor + padded payload bytes per document; shift the final
//! intercept by the smallest residual to pack unsigned residuals.
use super::{DESCRIPTOR, DocId, FRACTION_BITS, packing};

pub(super) struct Candidate {
    pub count: usize,
    pub slope: u64,
    pub intercept: i64,
    pub width: u8,
    pub delta: bool,
}

impl Candidate {
    pub fn cost(&self) -> usize {
        DESCRIPTOR + packing::bytes(self.count, self.width)
    }

    pub fn values<'a>(&'a self, ids: &'a [DocId]) -> impl Iterator<Item = u64> + 'a {
        ids[..self.count].iter().enumerate().map(|(i, id)| {
            if self.delta {
                if i == 0 {
                    0
                } else {
                    (id.get() as u64) - (ids[i - 1].get() as u64) - 1
                }
            } else {
                ((id.get() as u64) as i64
                    - self.intercept
                    - ((self.slope * i as u64) >> FRACTION_BITS) as i64) as u64
            }
        })
    }
}

pub(super) fn delta(ids: &[DocId], budget: usize) -> Candidate {
    let mut candidate = Candidate {
        count: 1,
        slope: 0,
        intercept: (ids[0].get() as u64) as i64,
        width: 0,
        delta: true,
    };

    for i in 1..ids.len().min(128) {
        let width = candidate.width.max(packing::width(
            (ids[i].get() as u64) - (ids[i - 1].get() as u64) - 1,
        ));
        if DESCRIPTOR + packing::bytes(i + 1, width) > budget {
            break;
        }
        candidate.count = i + 1;
        candidate.width = width;
    }
    candidate
}

pub(super) fn choose(ids: &[DocId], budget: usize) -> Candidate {
    let mut best = delta(ids, budget);
    let ids = &ids[..ids.len().min(16_384)];
    let base = ids[0].get() as u64;

    for error in [
        0u64,
        1,
        3,
        7,
        15,
        31,
        63,
        127,
        255,
        1023,
        4095,
        65535,
        (1 << 24) - 1,
        (1 << 40) - 1,
        (1 << 47) - 1,
    ] {
        let bound_width = packing::width(error * 2);
        let (mut lo, mut hi, mut count) = (0u64, u64::MAX, 1usize);

        for (i, id) in ids.iter().enumerate().skip(1) {
            if DESCRIPTOR + packing::bytes(i + 1, bound_width) > budget {
                break;
            }

            let dy = (id.get() as u64) - base;
            let lower = ((dy.saturating_sub(error) as u128) << FRACTION_BITS).div_ceil(i as u128);
            let upper = ((((dy as u128 + error as u128 + 1) << FRACTION_BITS) - 1) / i as u128)
                .min(u64::MAX as u128);
            let next_lo = lo.max(lower as u64);
            let next_hi = hi.min(upper as u64);

            if next_lo > next_hi {
                break;
            }
            lo = next_lo;
            hi = next_hi;
            count = i + 1;
        }

        // Endpoint slope avoids excessive extrapolation; clamp to the feasible interval.
        let slope = if count == 1 {
            0
        } else {
            ((((ids[count - 1].get() as u64) - base) << FRACTION_BITS) / (count as u64 - 1))
                .clamp(lo, hi)
        };

        let (mut min, mut max) = (0i64, 0i64);

        for (i, id) in ids[..count].iter().enumerate() {
            let predicted = ((slope as u128 * i as u128) >> FRACTION_BITS) as i64;
            let residual = (id.get() as u64) as i64 - base as i64 - predicted;
            min = min.min(residual);
            max = max.max(residual);
        }

        // Checked once at construction; the hot decoder can multiply in u64.
        if slope.checked_mul(count as u64 - 1).is_none() {
            continue;
        }

        let candidate = Candidate {
            count,
            slope,
            intercept: base as i64 + min,
            width: packing::width((max - min) as u64),
            delta: false,
        };

        if candidate.width <= 32
            && candidate.cost() <= budget
            && candidate.cost() * best.count < best.cost() * candidate.count
        {
            best = candidate;
        }
    }
    best
}
