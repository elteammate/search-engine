//! Static cache-line B+ tree over sorted u32 keys, inspired by Algorithmica's
//! S+ tree. Sixteen child maxima per internal node; sixteen keys per leaf. Leaf
//! order preserves original ordinals, which identify posting blocks.
use crate::{
    core::DocId,
    index::block::{AdvanceDoc, AdvanceResult, PostingBlock, PostingBlockIter},
};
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
    pub fn new(keys: &[DocId]) -> Self {
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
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
        Self {
            levels,
            len: keys.len(),
            last: keys.last().map_or(0, |d| d.get()),
        }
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
pub struct Iter<'a> {
    tree: &'a STree,
    position: usize,
}
impl PostingBlock for STree {
    type D = DocId;
    type Iterator<'a> = Iter<'a>;
    fn iter(&self) -> Iter<'_> {
        Iter {
            tree: self,
            position: 0,
        }
    }
    fn len(&self) -> u64 {
        self.len as u64
    }
}
impl PostingBlockIter for Iter<'_> {
    type D = DocId;
    fn document_offset(&self) -> u64 {
        self.position as u64
    }
    fn peek(&mut self) -> Option<DocId> {
        self.tree.get(self.position)
    }
    fn next(&mut self) -> Option<DocId> {
        let d = self.peek()?;
        self.position += 1;
        Some(d)
    }
    fn skip(&mut self, n: u64) {
        self.position += n.min((self.tree.len - self.position) as u64) as usize;
    }
    fn advance(&mut self, target: DocId) -> AdvanceResult<DocId> {
        let before = self.position;
        if self.peek().is_some_and(|d| d < target) {
            self.position = self.tree.lower_bound(target.get()).max(self.position);
        }
        AdvanceResult {
            skipped: (self.position - before) as u64,
            result: match self.peek() {
                Some(d) if d == target => AdvanceDoc::Found(d),
                Some(d) => AdvanceDoc::NotFound(d),
                None => AdvanceDoc::End,
            },
        }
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
        let tree = STree::new(&keys);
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
            let tree = STree::new(&keys);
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
