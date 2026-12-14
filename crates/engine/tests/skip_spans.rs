const fn d(value: u64) -> engine::core::DocId {
    assert!(value <= u32::MAX as u64);
    engine::core::DocId::new(value as u32).unwrap()
}
use engine::index::builder::DiskIndexWriter;
use engine::index::format::BLOCK_SIZE;
use engine::index::{block::AdvanceDoc, storage::s_tree::STree};
use engine::{
    core::DocId,
    index::{
        source::{PostingIter, PostingIterSkipSpans, PostingSource, PostingSourceSkipSpans},
        storage::seq_docids::SeqDocIdsSource,
    },
};
use monoio::fs::File;
use std::sync::atomic::{AtomicU64, Ordering};
use std::{path::Path, rc::Rc};

struct Temp(std::path::PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "engine-disk-spans-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&dir).unwrap();
        Self(dir.join("index.bin"))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}

async fn source(path: &Path, docs: u64) -> SeqDocIdsSource {
    let mut writer = DiskIndexWriter::create(path).await.unwrap();
    writer
        .append("term", (1..=docs).map(d).collect::<Vec<_>>())
        .await
        .unwrap();
    writer.finish().await.unwrap();
    // Exercise the concrete source before type erasure, using the fixture's
    // known directory entry. The public opener is covered by integration tests.
    SeqDocIdsSource::new(
        Rc::new(File::open(path).await.unwrap()),
        BLOCK_SIZE as u64,
        docs,
    )
    .unwrap()
}

#[test]
fn spans_track_reads_skips_batches_and_exhaustion() {
    let path = Temp::new();
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()
        .unwrap()
        .block_on(async {
            let source = source(&path.0, 3073).await;
            assert_eq!(source.num_skip_spans(), 4);
            let mut iter = source.posting_iter();
            let mut independent = source.posting_iter();
            iter.skip_spans(0);
            assert_eq!((iter.block_position(), iter.span_position()), (0, 0));
            assert_eq!(
                iter.next_block().await.unwrap().unwrap().as_ref(),
                &(1..1025).map(d).collect::<Vec<_>>()
            );
            iter.skip_spans(1);
            assert_eq!((iter.block_position(), iter.span_position()), (2, 2));
            let mut blocks = [None, None, None];
            assert_eq!(
                iter.advance_in_span_batch(
                    &const { [d(u32::MAX as u64), d(1), d(1)] },
                    &mut blocks
                )
                .await
                .unwrap(),
                3
            );
            assert_eq!(
                blocks[0].as_ref().unwrap().as_ref(),
                &(2049..3073).map(d).collect::<Vec<_>>()
            );
            assert_eq!(blocks[1].as_ref().unwrap().as_ref(), &const { [d(3073)] });
            assert!(blocks[2].is_none());
            assert_eq!((iter.block_position(), iter.span_position()), (4, 4));
            iter.skip_spans(u64::MAX);
            assert!(iter.next_block().await.unwrap().is_none());
            assert!(iter.advance(d(1)).await.unwrap().is_none());
            assert_eq!(independent.next_block().await.unwrap().unwrap()[0], d(1));
            independent.skip_spans(u64::MAX);
            assert_eq!(independent.span_position(), 4);
        });
}

#[test]
fn empty_list_has_no_spans_and_skips_do_not_read_blocks() {
    let empty = Temp::new();
    let path = Temp::new();
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()
        .unwrap()
        .block_on(async {
            let empty = source(&empty.0, 0).await;
            assert_eq!(empty.num_skip_spans(), 0);
            let mut iter = empty.posting_iter();
            iter.skip_spans(u64::MAX);
            assert_eq!((iter.block_position(), iter.span_position()), (0, 0));
            assert!(iter.advance_in_span(d(1)).await.unwrap().is_none());

            let source = source(&path.0, 2049).await;
            // Corrupt only the first block. Query reads deliberately trust its duplicate IDs.
            use std::os::unix::fs::FileExt;
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&path.0)
                .unwrap();
            file.write_all_at(&1u32.to_le_bytes(), BLOCK_SIZE as u64 + 4)
                .unwrap();
            assert_eq!(
                source.posting_iter().next_block().await.unwrap().unwrap()[1],
                d(1)
            );
            let mut iter = source.posting_iter();
            iter.skip_spans(2);
            assert_eq!(
                iter.advance_in_span(d(u32::MAX as u64))
                    .await
                    .unwrap()
                    .unwrap()
                    .as_ref(),
                &const { [d(2049)] }
            );
            assert_eq!((iter.block_position(), iter.span_position()), (3, 3));
        });
}

#[test]
fn disk_source_composes_with_resident_maxima_and_source_cursor() {
    let path = Temp::new();
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()
        .unwrap()
        .block_on(async {
            let source = source(&path.0, 3073).await;
            let ends: &[DocId] = &const { [d(1024), d(2048), d(3072), d(3073)] };
            let storage = source
                .with_maxima(Some(STree::new(ends).unwrap().into()))
                .unwrap();
            let mut cursor = storage.posting_iter().into_cursor();
            assert_eq!(cursor.next().await.unwrap(), Some(d(1)));
            assert!(matches!(
                cursor.advance(d(2049)).await.unwrap(),
                AdvanceDoc::Found(doc0) if doc0.get() == d(2049).get()));
            assert_eq!(cursor.block_position(), 2);
            assert_eq!(cursor.next().await.unwrap(), Some(d(2049)));
            // Discard the buffered block and skip the last unread block.
            cursor.skip_spans(1);
            assert!(cursor.next().await.unwrap().is_none());
        });
}

#[test]
fn malformed_maxima_are_refused_before_traversal() {
    assert!(STree::new(&[d(2), d(1)]).is_err());
    assert!(STree::new(&[d(3), d(3)]).is_err());
    let path = Temp::new();
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()
        .unwrap()
        .block_on(async {
            let maxima = STree::new(&[d(1024)]).unwrap();
            let raw = source(&path.0, 1025).await;
            assert!(raw.with_maxima(Some(maxima.into())).is_err());
        });
}
