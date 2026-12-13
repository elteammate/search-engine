const fn d(value: u64) -> engine::core::DocId {
    assert!(value <= u32::MAX as u64);
    engine::core::DocId::new(value as u32).unwrap()
}
use engine::index::builder::DiskIndexWriter;
use engine::index::format::{BLOCK_SIZE, DOCS_PER_BLOCK};
use engine::index::{
    block::AdvanceDoc,
    cursor::CursorExt,
    ii::{PostingKind, PostingSource},
};
use std::{
    io,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = std::env::temp_dir().join(format!(
            "engine-disk-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir(&directory).unwrap();
        Self(directory.join("index.bin"))
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
    }
}
fn run(future: impl Future<Output = ()>) {
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()
        .unwrap()
        .block_on(future);
}

#[test]
fn roundtrip_boundaries_metadata_and_independent_dyn_cursors() {
    let path = Temp::new();
    run(async {
        let mut writer = DiskIndexWriter::create(&path.0).await.unwrap();
        for n in [0, 1, 1023, 1024, 1025, 3073] {
            writer
                .append(n.to_string(), (0..n).map(|i| d(i * 2 + 2)))
                .await
                .unwrap();
        }
        writer
            .append("café/数字", [d(1), d(u32::MAX as u64)])
            .await
            .unwrap();
        writer.finish().await.unwrap();
        let index = engine::index::loader::open(&path.0).await.unwrap();
        assert!(index.get("missing").is_none());
        for n in [0u64, 1, 1023, 1024, 1025, 3073] {
            let key = n.to_string();
            let metadata = index.get(key.as_str()).unwrap().metadata();
            assert_eq!(metadata.key, key);
            assert_eq!(metadata.num_docs, n);
            assert_eq!(metadata.num_blocks, n.div_ceil(DOCS_PER_BLOCK as u64));
            let PostingSource::DocId(source) =
                index.source(key.as_str(), PostingKind::DocId).unwrap();
            let mut cursor = source.cursor();
            let mut other = source.cursor();
            let mut actual = Vec::new();
            let mut buffer = [None; 77];
            loop {
                let count = cursor.next_n(&mut buffer).await.unwrap();
                if count == 0 {
                    break;
                }
                actual.extend(buffer[..count].iter().map(|v| v.unwrap()));
            }
            assert_eq!(actual, (0..n).map(|i| d(i * 2 + 2)).collect::<Vec<_>>());
            assert_eq!(other.next().await.unwrap(), (n > 0).then_some(d(2)));
            assert!(matches!(
                cursor.advance(d(1)).await.unwrap(),
                AdvanceDoc::End
            ));
        }
        let PostingSource::DocId(source) = index.source("café/数字", PostingKind::DocId).unwrap();
        let mut cursor = source.cursor();
        assert_eq!(cursor.next().await.unwrap(), Some(d(1)));
        assert_eq!(cursor.next().await.unwrap(), Some(d(u32::MAX as u64)));
        assert_eq!(cursor.next().await.unwrap(), None);
    });
}

#[test]
fn seeks_cross_blocks_and_batch_resumption_preserves_targets() {
    let path = Temp::new();
    run(async {
        let mut writer = DiskIndexWriter::create(&path.0).await.unwrap();
        writer
            .append("term", (0..1600).map(|i| d(i * 2 + 2)))
            .await
            .unwrap();
        writer.finish().await.unwrap();
        let index = engine::index::loader::open(&path.0).await.unwrap();
        let PostingSource::DocId(source) = index.source("term", PostingKind::DocId).unwrap();
        let mut cursor = source.cursor();
        let targets = [d(1023), d(1024), d(1), d(2400), d(9000), d(1)];
        let mut results = std::array::from_fn::<_, 6, _>(|_| None);
        let mut done = 0;
        while done < targets.len() {
            let count = cursor
                .advance_batch(&targets[done..], &mut results[done..])
                .await
                .unwrap();
            assert!(count > 0);
            done += count;
        }
        assert!(
            matches!(results[0], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(1024).get())
        );
        assert!(matches!(results[1], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(1024).get()));
        assert!(
            matches!(results[2], Some(AdvanceDoc::NotFound(doc0)) if doc0.get() == d(1024).get())
        );
        assert!(matches!(results[3], Some(AdvanceDoc::Found(doc0)) if doc0.get() == d(2400).get()));
        assert!(matches!(results[4], Some(AdvanceDoc::End)));
        assert!(matches!(results[5], Some(AdvanceDoc::End)));
        let mut cursor = source.cursor();
        assert!(matches!(
            cursor.advance(d(2400)).await.unwrap(),
            AdvanceDoc::Found(doc0) if doc0.get() == d(2400).get()));
        assert_eq!(cursor.next().await.unwrap(), Some(d(2400)));
    });
}

#[test]
fn layout_reserves_blocks_and_places_directory_at_end() {
    let path = Temp::new();
    run(async {
        let mut writer = DiskIndexWriter::create(&path.0).await.unwrap();
        writer.append("empty", []).await.unwrap();
        writer.append("one", [d(0x01020304)]).await.unwrap();
        writer.finish().await.unwrap();
    });
    let bytes = std::fs::read(&path.0).unwrap();
    assert_eq!(&bytes[..8], b"SEIDX001");
    let offset = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
    let length = u64::from_le_bytes(bytes[24..32].try_into().unwrap()) as usize;
    assert_eq!(offset, BLOCK_SIZE * 3);
    assert_eq!(offset + length, bytes.len());
    assert!(bytes[BLOCK_SIZE..2 * BLOCK_SIZE].iter().all(|&b| b == 0));
    assert_eq!(&bytes[2 * BLOCK_SIZE..2 * BLOCK_SIZE + 4], &[4, 3, 2, 1]);
}

#[test]
fn empty_index_and_writer_rejections() {
    let path = Temp::new();
    run(async {
        DiskIndexWriter::create(&path.0)
            .await
            .unwrap()
            .finish()
            .await
            .unwrap();
        assert!(
            engine::index::loader::open(&path.0)
                .await
                .unwrap()
                .get("anything")
                .is_none()
        );
        assert!(DiskIndexWriter::create(&path.0).await.is_err());
    });
    assert_eq!(std::fs::metadata(&path.0).unwrap().len(), BLOCK_SIZE as u64);
    let path = Temp::new();
    run(async {
        let mut writer = DiskIndexWriter::create(&path.0).await.unwrap();
        writer.append("one", [d(1)]).await.unwrap();
        assert!(writer.append("one", [d(2)]).await.is_err());
        assert!(writer.append("bad", [d(3), d(3)]).await.is_err());
        assert!(writer.append("later", [d(4)]).await.is_err());
        assert!(writer.finish().await.is_err());
        assert!(engine::index::loader::open(&path.0).await.is_err());
    });
}

#[test]
fn corrupt_headers_and_directories_are_rejected() {
    let original = Temp::new();
    run(async {
        let mut writer = DiskIndexWriter::create(&original.0).await.unwrap();
        writer.append("key", [d(1), d(3)]).await.unwrap();
        writer.finish().await.unwrap();
    });
    let bytes = std::fs::read(&original.0).unwrap();
    let directory = 2 * BLOCK_SIZE;
    for at in [
        0,
        8,
        12,
        16,
        24,
        32,
        40,
        48,
        56,
        directory,
        directory + 4,
        directory + 8,
        directory + 16,
        directory + 25,
        directory + 32,
        directory + 40,
        directory + 48,
    ] {
        let path = Temp::new();
        let mut corrupted = bytes.clone();
        corrupted[at] ^= 0x80;
        std::fs::write(&path.0, corrupted).unwrap();
        run(async {
            assert!(
                engine::index::loader::open(&path.0).await.is_err(),
                "accepted corruption at {at}"
            );
        });
    }
    for length in [0, BLOCK_SIZE - 1, bytes.len() - 1] {
        let path = Temp::new();
        std::fs::write(&path.0, &bytes[..length]).unwrap();
        run(async {
            assert!(engine::index::loader::open(&path.0).await.is_err());
        });
    }
}

#[test]
fn read_errors_propagate_through_dynamic_cursor_and_batches() {
    let path = Temp::new();
    run(async {
        let mut writer = DiskIndexWriter::create(&path.0).await.unwrap();
        writer.append("key", [d(1), d(3)]).await.unwrap();
        writer.finish().await.unwrap();
        let index = engine::index::loader::open(&path.0).await.unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path.0)
            .unwrap()
            .set_len(BLOCK_SIZE as u64)
            .unwrap();
        let PostingSource::DocId(source) = index.source("key", PostingKind::DocId).unwrap();
        let mut cursor = source.cursor();
        assert_eq!(
            cursor.next().await.unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            cursor.next_n(&mut [None; 2]).await.unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert!(cursor.advance(d(3)).await.is_err());
    });
}

#[test]
fn separate_maxima_ram_skips_jump_over_unread_blocks() {
    use engine::index::{
        source::{PostingIter, PostingSource as Source},
        storage::seq_docids::{IndexedSeqDocIdsSource, SeqDocIdsSource},
    };
    use std::{
        io::{Seek, Write},
        rc::Rc,
    };
    let path = Temp::new();
    run(async {
        let n = 40 * DOCS_PER_BLOCK as u64 + 3;
        let mut writer = DiskIndexWriter::create(&path.0).await.unwrap();
        writer.append("term", (1..=n).map(d)).await.unwrap();
        writer.finish().await.unwrap();
        // Corrupt an intervening block, leaving its maximum intact. A seek
        // must jump over it without reading that block.
        let mut corrupt = std::fs::OpenOptions::new()
            .write(true)
            .open(&path.0)
            .unwrap();
        corrupt
            .seek(std::io::SeekFrom::Start((2 * BLOCK_SIZE) as u64))
            .unwrap();
        corrupt.write_all(&u64::MAX.to_le_bytes()).unwrap();
        drop(corrupt);
        let loaded = engine::index::loader::open(&path.0).await.unwrap();
        let PostingSource::DocId(source) = loaded.source("term", PostingKind::DocId).unwrap();
        let mut loaded_cursor = source.cursor();
        assert!(
            matches!(loaded_cursor.advance(d(n)).await.unwrap(), AdvanceDoc::Found(id) if id==d(n))
        );
        drop(loaded_cursor);
        drop(loaded);
        let maxima = (1..=n.div_ceil(DOCS_PER_BLOCK as u64))
            .map(|b| d((b * DOCS_PER_BLOCK as u64).min(n)))
            .collect::<Vec<_>>();
        let src = IndexedSeqDocIdsSource::new(
            SeqDocIdsSource::new(
                Rc::new(monoio::fs::File::open(&path.0).await.unwrap()),
                BLOCK_SIZE as u64,
                n,
            )
            .unwrap(),
            maxima,
        )
        .unwrap();
        let mut cursor = src.posting_iter().into_cursor();
        let details = cursor.advance_details(d(n)).await.unwrap();
        assert_eq!(details.num_blocks_loaded, 1);
        assert_eq!(cursor.block_position(), 40);
        assert_eq!(cursor.next().await.unwrap(), Some(d(n)));
        assert!(matches!(
            cursor.advance(d(u32::MAX as u64)).await.unwrap(),
            AdvanceDoc::End
        ));

        drop(cursor);
        drop(src);
        // Unsupported versions are rejected rather than handled by a compatibility path.
        let mut bytes = std::fs::read(&path.0).unwrap();
        bytes[8..12].copy_from_slice(&1u32.to_le_bytes());
        std::fs::write(&path.0, bytes).unwrap();
        assert!(engine::index::loader::open(&path.0).await.is_err());
    });
}

#[test]
fn zero_is_rejected_in_skip_maxima_at_open() {
    use engine::index::format::{DirectoryEntry, ENTRY_SIZE, Header};
    let path = Temp::new();
    run(async {
        let mut writer = DiskIndexWriter::create(&path.0).await.unwrap();
        writer.append("term", (1..=1025).map(d)).await.unwrap();
        writer.finish().await.unwrap();
    });
    let original = std::fs::read(&path.0).unwrap();
    let header = Header::decode(&original[..BLOCK_SIZE]).unwrap();
    let directory = header.directory_offset as usize;
    let entry = DirectoryEntry::decode(&original[directory..directory + ENTRY_SIZE]).unwrap();
    let mut bytes = original;
    let maxima = (header.maxima_offset + entry.maxima_offset) as usize;
    bytes[maxima..maxima + 4].fill(0);
    std::fs::write(&path.0, bytes).unwrap();
    run(async {
        assert!(engine::index::loader::open(&path.0).await.is_err());
    });
}

#[test]
fn compressed_disk_layout_roundtrips_and_skips() {
    use engine::index::{
        format::{DirectoryEntry, ENTRY_SIZE, Header, SHORT_U32_CODEC},
        storage::learned::Codec,
    };
    for codec in [Codec::Learned, Codec::Delta] {
        let path = Temp::new();
        run(async {
            let mut writer = DiskIndexWriter::create_compressed(&path.0, codec)
                .await
                .unwrap();
            writer.append("empty", []).await.unwrap();
            writer.append("short", [d(2), d(7)]).await.unwrap();
            writer.append("short2", [d(9)]).await.unwrap();
            let mut value = 1;
            let mut seed = 123u64;
            let ids: Vec<_> = (0..100_000)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    value += 1 + (seed >> 32) % 10000;
                    d(value)
                })
                .collect();
            writer.append("long", ids.iter().copied()).await.unwrap();
            writer.append("tail", [d(8)]).await.unwrap();
            writer.finish().await.unwrap();
            let bytes = std::fs::read(&path.0).unwrap();
            let h = Header::decode(&bytes[..BLOCK_SIZE]).unwrap();
            assert!(h.maxima_len > 8);
            assert_eq!(h.maxima_offset + h.maxima_len, h.directory_offset);
            assert_eq!(
                h.directory_len,
                5 * ENTRY_SIZE as u64 + "emptyshortshort2longtail".len() as u64
            );
            let mut pos = h.directory_offset as usize;
            let mut last_short_end = BLOCK_SIZE as u64;
            for _ in 0..3 {
                let entry = DirectoryEntry::decode(&bytes[pos..pos + ENTRY_SIZE]).unwrap();
                assert_eq!(entry.codec, SHORT_U32_CODEC);
                assert_eq!(entry.offset, last_short_end);
                last_short_end = entry.offset + entry.bytes;
                pos += ENTRY_SIZE + entry.key_len as usize;
            }
            let long = DirectoryEntry::decode(&bytes[pos..pos + ENTRY_SIZE]).unwrap();
            assert_eq!(long.offset % BLOCK_SIZE as u64, 0);
            let index = engine::index::loader::open(&path.0).await.unwrap();
            let PostingSource::DocId(source) = index.source("long", PostingKind::DocId).unwrap();
            let mut cursor = source.cursor();
            let mut actual = Vec::new();
            let mut out = [None; 257];
            loop {
                let n = cursor.next_n(&mut out).await.unwrap();
                if n == 0 {
                    break;
                }
                actual.extend(out[..n].iter().map(|v| v.unwrap()));
            }
            assert_eq!(actual, ids);
            let mut cursor = source.cursor();
            for &target in ids.iter().step_by(997) {
                assert!(
                    matches!(cursor.advance(target).await.unwrap(),AdvanceDoc::Found(v) if v==target)
                );
                assert_eq!(cursor.peek().await.unwrap(), Some(target));
                assert_eq!(cursor.next().await.unwrap(), Some(target));
            }
            // Corrupt an early payload: a far seek must skip it through the RAM tree.
            use std::os::unix::fs::FileExt;
            let file = std::fs::OpenOptions::new()
                .write(true)
                .open(&path.0)
                .unwrap();
            file.write_all_at(b"BAD!", long.offset).unwrap();
            let mut cursor = source.cursor();
            assert!(cursor.next().await.unwrap().is_some()); // Page magic is trusted.
            let mut cursor = source.cursor();
            assert!(
                matches!(cursor.advance(*ids.last().unwrap()).await.unwrap(),AdvanceDoc::Found(v) if v==*ids.last().unwrap())
            );
            // A directory pointer cannot alias a different list's skip range.
            let mut damaged = bytes.clone();
            let max_pointer = pos + 48;
            damaged[max_pointer..max_pointer + 8].copy_from_slice(&8u64.to_le_bytes());
            std::fs::write(&path.0, damaged).unwrap();
            assert!(engine::index::loader::open(&path.0).await.is_err());
        });
    }
}
