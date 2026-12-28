//! Bounded read-ahead for fixed-size pages. The caller owns the logical
//! position and commits it only after decoding the requested page.
use crate::index::format::BLOCK_SIZE;
use monoio::{buf::IoBufMut, fs::File};
use std::io;

#[derive(Default)]
pub(super) struct PageWindow {
    pub demand: usize,
    pub bytes: Vec<u8>,
    start: u64,
    pub blocks: u64,
    #[cfg(test)]
    pub reads: usize,
}

impl PageWindow {
    pub async fn page(
        &mut self,
        file: &File,
        offset: u64,
        position: u64,
        total: u64,
        docs_per_block: usize,
    ) -> io::Result<&[u8]> {
        if position < self.start || position >= self.start + self.blocks {
            let count = self
                .demand
                .div_ceil(docs_per_block)
                .clamp(1, 16)
                .min((total - position) as usize);
            let len = count * BLOCK_SIZE;
            let mut bytes = std::mem::take(&mut self.bytes);
            bytes.resize(len, 0);

            // Cancellation or errors must invalidate the previous window.
            self.blocks = 0;
            #[cfg(test)]
            {
                self.reads += 1;
            }
            // Monoio uses capacity. Limit a reused buffer to this list's end.
            let (result, bytes) = file
                .read_exact_at(
                    bytes.slice_mut(..len),
                    offset + position * BLOCK_SIZE as u64,
                )
                .await;
            self.bytes = bytes.into_inner();
            result?;
            self.start = position;
            self.blocks = count as u64;
        }
        self.demand = 1;
        let begin = (position - self.start) as usize * BLOCK_SIZE;
        Ok(&self.bytes[begin..begin + BLOCK_SIZE])
    }
}
