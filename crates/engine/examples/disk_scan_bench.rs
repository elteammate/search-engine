//! Compare equal-sized cursor batches with/without storage demand hints.
//! cargo run --release -p engine --example disk_scan_bench -- NEW_FILE
//! Cached-file throughput only; never drops the machine's filesystem cache.
use engine::index::{
    builder::DiskIndexWriter,
    cursor::CursorExt,
    format::BLOCK_SIZE,
    source::{PostingIter, PostingSource},
    storage::seq_docids::{SeqDocIdsBlock, SeqDocIdsIter, SeqDocIdsSource},
};
use std::{io, rc::Rc, time::Instant};
struct Hints<'a> {
    inner: SeqDocIdsIter<'a>,
    enabled: bool,
}
impl<'a> PostingIter<'a> for Hints<'a> {
    type Block = SeqDocIdsBlock;
    fn block_position(&self) -> u64 {
        self.inner.block_position()
    }
    fn set_batch_hint(&mut self, n: usize) {
        if self.enabled {
            self.inner.set_batch_hint(n)
        }
    }
    async fn next_block(&mut self) -> io::Result<Option<Self::Block>> {
        self.inner.next_block().await
    }
    async fn advance(&mut self, id: engine::core::DocId) -> io::Result<Option<Self::Block>> {
        self.inner.advance(id).await
    }
}
fn main() -> io::Result<()> {
    let path = std::env::args().nth(1).expect("provide a new file path");
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()?
        .block_on(async {
            let n = 1_000_000u64;
            let mut writer = DiskIndexWriter::create(&path).await?;
            writer
                .append(
                    "term",
                    (1..=n)
                        .map(|id| engine::core::DocId::new(id.try_into().unwrap()).unwrap())
                        .collect::<Vec<_>>(),
                )
                .await?;
            writer.finish().await?;
            let source = SeqDocIdsSource::new(
                Rc::new(monoio::fs::File::open(&path).await?),
                BLOCK_SIZE as u64,
                n,
            )?;
            let mut times = [vec![], vec![]];
            for round in 0..8 {
                for enabled in [false, true] {
                    let mut cursor = Hints {
                        inner: source.posting_iter(),
                        enabled,
                    }
                    .into_cursor();
                    let mut out = [None; 4096];
                    let start = Instant::now();
                    let mut sum = 0u64;
                    loop {
                        let count = cursor.next_n(&mut out).await?;
                        if count == 0 {
                            break;
                        }
                        for doc in &out[..count] {
                            sum += std::hint::black_box(doc.unwrap().get() as u64);
                        }
                    }
                    assert_eq!(sum, n * (n + 1) / 2);
                    if round > 0 {
                        times[usize::from(enabled)].push(start.elapsed().as_secs_f64() * 1000.);
                    }
                }
            }
            for (label, mut samples) in ["one block per read", "demand-coalesced reads"]
                .into_iter()
                .zip(times)
            {
                samples.sort_by(f64::total_cmp);
                println!("{label}: {:.3} ms median, {samples:?}", samples[3]);
            }
            Ok(())
        })
}
