//! Static cache-line B+ tree over sorted u32 keys, inspired by Algorithmica's
//! S+ tree. Sixteen child maxima per internal node; sixteen keys per leaf. Leaf
//! order preserves original ordinals, which identify posting blocks.
use crate::{core::DocId, index::source::PostingIterSkipSpans};
use std::io;

const FANOUT: usize = 16;

#[repr(align(64))]
#[derive(Clone)]
struct Node([u32; FANOUT]);

/// Immutable, shareable RAM skip index. Padding is never exposed as a key.
pub struct STree {
    levels: Vec<Vec<Node>>,
    len: usize,
    last: u32,
}

impl STree {
    pub fn new(keys: &[DocId]) -> io::Result<Self> {
        if keys.windows(2).any(|w| w[0] >= w[1]) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "unordered maxima",
            ));
        }

        let mut levels = Vec::new();
        if !keys.is_empty() {
            let leaves: Vec<Node> = keys
                .chunks(FANOUT)
                .map(|chunk| {
                    let mut node = Node([u32::MAX; FANOUT]);
                    for (slot, key) in node.0.iter_mut().zip(chunk) {
                        *slot = key.get();
                    }
                    node
                })
                .collect();
            levels.push(leaves);
            while levels.last().unwrap().len() > 1 {
                let parents = levels
                    .last()
                    .unwrap()
                    .chunks(FANOUT)
                    .map(|children| {
                        let mut node = Node([u32::MAX; FANOUT]);
                        for (slot, child) in node.0.iter_mut().zip(children) {
                            *slot = child.0[FANOUT - 1];
                        }
                        node
                    })
                    .collect();
                levels.push(parents);
            }
        }

        Ok(Self {
            levels,
            len: keys.len(),
            last: keys.last().map_or(0, |d| d.get()),
        })
    }

    /// Only skip spans ending before the target. Repeated and decreasing
    /// targets must never rewind an iterator that already consumed them.
    pub(super) fn skip_before<'a>(&self, iter: &mut impl PostingIterSkipSpans<'a>, target: DocId) {
        let span = self.lower_bound(target.get()) as u64;
        iter.skip_spans(span.saturating_sub(iter.span_position()));
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn get(&self, i: usize) -> Option<DocId> {
        if i >= self.len {
            None
        } else {
            DocId::new(self.levels[0][i / FANOUT].0[i % FANOUT])
        }
    }

    /// First ordinal with key >= target, or len. Handles the full unsigned range.
    pub fn lower_bound(&self, target: u32) -> usize {
        if target > self.last || self.len == 0 {
            return self.len;
        }

        #[cfg(target_arch = "x86_64")]
        if std::is_x86_feature_detected!("avx2") {
            // SAFETY: runtime feature detection; nodes own sixteen aligned u32s.
            return unsafe { self.search_avx2(target) };
        }
        self.search(target, |node, x| node.0.iter().filter(|&&v| v < x).count())
    }

    fn search(&self, target: u32, rank: impl Fn(&Node, u32) -> usize) -> usize {
        let mut node = 0;
        for level in self.levels.iter().rev() {
            node = node * FANOUT + rank(&level[node], target);
        }
        node.min(self.len)
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn search_avx2(&self, target: u32) -> usize {
        use std::arch::x86_64::*;
        let sign = _mm256_set1_epi32(i32::MIN);
        let x = _mm256_xor_si256(_mm256_set1_epi32(target as i32), sign);
        let mut node = 0;

        for level in self.levels.iter().rev() {
            let ptr = level[node].0.as_ptr();

            // SAFETY: Node is 64-byte aligned and holds exactly two 256-bit vectors.
            let (a, b) = unsafe {
                (
                    _mm256_load_si256(ptr.cast()),
                    _mm256_load_si256(ptr.add(8).cast()),
                )
            };

            let a = _mm256_cmpgt_epi32(x, _mm256_xor_si256(a, sign));
            let b = _mm256_cmpgt_epi32(x, _mm256_xor_si256(b, sign));
            let mask = _mm256_movemask_ps(_mm256_castsi256_ps(a))
                | (_mm256_movemask_ps(_mm256_castsi256_ps(b)) << 8);
            node = node * FANOUT + mask.count_ones() as usize;
        }
        node.min(self.len)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unsigned_keys_across_all_bits() {
        let mut seed = 17u32;
        let mut keys: Vec<_> = (0..10000)
            .map(|_| {
                seed = seed.wrapping_mul(1664525).wrapping_add(1);
                DocId::new(seed.max(1)).unwrap()
            })
            .collect();
        keys.sort_unstable();
        keys.dedup();
        let tree = STree::new(&keys).unwrap();
        assert_eq!(std::mem::size_of::<Node>(), 64);

        for _ in 0..20000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1);
            assert_eq!(
                tree.lower_bound(seed),
                keys.partition_point(|v| v.get() < seed)
            );
        }
    }

    #[test]
    fn lower_bounds_match_sorted_array() {
        for n in [0, 1, 7, 8, 9, 63, 64, 65, 511, 512, 513, 4096, 65537] {
            let mut keys: Vec<_> = (1..=n).map(|i| DocId::new(i as u32 * 3).unwrap()).collect();
            if n > 0 {
                *keys.last_mut().unwrap() = DocId::new(u32::MAX).unwrap();
            }

            let tree = STree::new(&keys).unwrap();
            for x in (0..n as u32 * 3 + 3).chain([i32::MAX as u32, 1 << 31, u32::MAX - 1, u32::MAX])
            {
                let expected = keys.partition_point(|d| d.get() < x);
                assert_eq!(tree.lower_bound(x), expected, "n={n}, x={x}");

                if n > 0 {
                    assert_eq!(
                        tree.search(x, |node, x| node.0.iter().filter(|&&v| v < x).count()),
                        expected
                    );
                }
            }

            for (i, &key) in keys.iter().enumerate() {
                assert_eq!(tree.get(i), Some(key));
            }
        }
    }
}

#[cfg(test)]
const fn d(value: u64) -> crate::core::DocId {
    assert!(value <= u32::MAX as u64);
    crate::core::DocId::new(value as u32).unwrap()
}

#[cfg(test)]
mod span_tests {
    use super::*;
    use crate::index::block::PostingBlock;
    use crate::index::source::{PostingIter, PostingSource, PostingSourceSkipSpans};
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
    };

    struct TestSource<'d> {
        blocks: Vec<&'d [DocId]>,
        span_ends: Vec<usize>,
        maxima: STree,
    }

    struct TestIter<'a, 'd> {
        source: &'a TestSource<'d>,
        position: usize,
    }

    impl<'d> PostingSource for TestSource<'d> {
        type D = DocId;

        type Iterator<'a>
            = TestIter<'a, 'd>
        where
            Self: 'a;

        fn posting_iter(&self) -> Self::Iterator<'_> {
            TestIter {
                source: self,
                position: 0,
            }
        }

        fn num_docs(&self) -> u64 {
            self.blocks.iter().map(|block| block.len()).sum()
        }

        fn num_blocks(&self) -> u64 {
            self.blocks.len() as u64
        }
    }

    impl<'a, 'd: 'a> PostingSourceSkipSpans<'a> for TestSource<'d> {
        fn num_skip_spans(&self) -> u64 {
            self.span_ends.len() as u64
        }
    }

    impl<'a, 'd: 'a> PostingIter<'a> for TestIter<'a, 'd> {
        type Block = &'a &'d [DocId];

        fn block_position(&self) -> u64 {
            self.position as u64
        }

        async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
            let Some(block) = self.source.blocks.get(self.position) else {
                return Ok(None);
            };
            self.position += 1;
            Ok(Some(block))
        }

        async fn advance(&mut self, target: DocId) -> io::Result<Option<Self::Block>> {
            self.source.maxima.skip_before(self, target);
            self.advance_in_span(target).await
        }
    }

    impl<'a, 'd: 'a> PostingIterSkipSpans<'a> for TestIter<'a, 'd> {
        fn span_position(&self) -> u64 {
            self.source
                .span_ends
                .partition_point(|&end| end <= self.position) as u64
        }

        fn skip_spans(&mut self, num: u64) {
            if num > 0 {
                let end = self
                    .span_position()
                    .saturating_add(num)
                    .min(self.source.span_ends.len() as u64);
                if end > 0 {
                    self.position = self.source.span_ends[end as usize - 1];
                }
            }
        }

        async fn advance_in_span(&mut self, target: DocId) -> io::Result<Option<Self::Block>> {
            let Some(&end) = self.source.span_ends.get(self.span_position() as usize) else {
                return Ok(None);
            };

            while self.position + 1 < end
                && PostingBlock::last(&self.source.blocks[self.position]) < target
            {
                self.position += 1;
            }
            self.next_block().await
        }
    }

    fn ready<T, F: Future<Output = io::Result<T>>>(future: F) -> T {
        match pin!(future)
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value.unwrap(),
            Poll::Pending => panic!("in-memory iterator should be ready immediately"),
        }
    }

    fn sample_source(span_ends: Vec<usize>) -> TestSource<'static> {
        let blocks: Vec<&[DocId]> = vec![
            &const { [d(1), d(3)] },
            &const { [d(5), d(7)] },
            &const { [d(10), d(13)] },
            &const { [d(16), d(18)] },
            &const { [d(20), d(23)] },
            &const { [d(27), d(29)] },
            &const { [d(32), d(35)] },
            &const { [d(39), d(41)] },
        ];
        let maxima: Vec<_> = span_ends
            .iter()
            .map(|&end| PostingBlock::last(&blocks[end - 1]))
            .collect();
        TestSource {
            blocks,
            span_ends,
            maxima: STree::new(&maxima).unwrap(),
        }
    }

    #[test]
    fn span_end_boundaries_work_after_sequential_reads_and_repeated_seeks() {
        // Both single-page spans and irregular spans with a partial tail.
        for spans in [vec![2, 3, 5, 6, 8], (1..=8).collect(), vec![3, 6, 8]] {
            let source = sample_source(spans);
            for prefix in 0..=source.blocks.len() {
                for target in 1..=44 {
                    let mut iter = source.posting_iter();
                    for _ in 0..prefix {
                        ready(iter.next_block()).unwrap();
                    }
                    // Repeat and decrease targets as well as moving forwards.
                    for target in [target, target, (target / 2).max(1), 44] {
                        let start = iter.block_position() as usize;
                        let expected = (start..source.blocks.len())
                            .find(|&i| PostingBlock::last(&source.blocks[i]) >= d(target));
                        let block = ready(iter.advance(d(target)));
                        assert_eq!(block.copied(), expected.map(|i| source.blocks[i]));
                        let position = expected.map_or(source.blocks.len(), |i| i + 1);
                        assert_eq!(iter.block_position(), position as u64);
                        assert_eq!(
                            iter.span_position(),
                            source.span_ends.partition_point(|&end| end <= position) as u64
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn positions_and_borrowed_blocks_survive_mixed_operations() {
        let source = sample_source(vec![2, 3, 5, 6, 8]);
        let returned = {
            let mut iter = source.posting_iter();
            let first = ready(iter.next_block()).unwrap();
            assert_eq!((iter.block_position(), iter.span_position()), (1, 0));
            iter.skip_spans(0);
            assert_eq!((iter.block_position(), iter.span_position()), (1, 0));
            iter.skip_spans(1);
            assert_eq!((iter.block_position(), iter.span_position()), (2, 1));
            let found = ready(iter.advance(d(18))).unwrap();
            assert_eq!(*found, &const { [d(16), d(18)] });
            assert_eq!((iter.block_position(), iter.span_position()), (4, 2));

            // Even a target beyond this span must return its final block.
            assert_eq!(
                *ready(iter.advance_in_span(d(100))).unwrap(),
                &const { [d(20), d(23)] }
            );
            assert_eq!((iter.block_position(), iter.span_position()), (5, 3));
            assert_eq!(
                *ready(iter.next_block()).unwrap(),
                &const { [d(27), d(29)] }
            );
            assert_eq!((iter.block_position(), iter.span_position()), (6, 4));
            assert_eq!(
                *ready(iter.advance(d(1))).unwrap(),
                &const { [d(32), d(35)] }
            );
            assert_eq!((iter.block_position(), iter.span_position()), (7, 4));
            iter.skip_spans(u64::MAX);
            assert_eq!((iter.block_position(), iter.span_position()), (8, 5));
            assert!(ready(iter.next_block()).is_none());
            assert!(ready(iter.advance(d(1))).is_none());
            assert!(ready(iter.advance_in_span(d(1))).is_none());
            assert_eq!((iter.block_position(), iter.span_position()), (8, 5));
            (first, found)
        };
        assert_eq!(*returned.0, &const { [d(1), d(3)] });
        assert_eq!(*returned.1, &const { [d(16), d(18)] });
    }

    #[test]
    fn empty_source_is_exhausted() {
        let source = TestSource {
            blocks: vec![],
            span_ends: vec![],
            maxima: STree::new(&[]).unwrap(),
        };

        let mut iter = source.posting_iter();
        assert!(ready(iter.advance(d(1))).is_none());
        assert!(ready(iter.next_block()).is_none());
        iter.skip_spans(u64::MAX);
        assert_eq!((iter.block_position(), iter.span_position()), (0, 0));
    }
}
