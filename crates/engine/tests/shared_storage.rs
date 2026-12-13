use engine::core::DocId;

const fn d(value: u64) -> engine::core::DocId {
    assert!(value <= u32::MAX as u64);
    engine::core::DocId::new(value as u32).unwrap()
}
use engine::index::{
    builder::DiskIndexWriter,
    cursor::CursorExt,
    ii::{PostingKind, PostingSource},
    loader::{self, SharedShard},
};
use std::sync::{Arc, Barrier};

#[test]
fn immutable_directory_survives_runtime_and_path_replacement_with_independent_workers() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SharedShard>();
    let root = std::env::temp_dir().join(format!("shared-storage-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("index.bin");
    let shared = monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()
        .unwrap()
        .block_on(async {
            let mut writer = DiskIndexWriter::create(&path).await.unwrap();
            writer
                .append("even", (0..2000u64).map(|n| d(n * 2 + 2)))
                .await
                .unwrap();
            writer
                .append("empty", std::iter::empty::<DocId>())
                .await
                .unwrap();
            writer.finish().await.unwrap();
            loader::open_shared(&path).await.unwrap()
        });
    assert_eq!(shared.len(), 2);
    // Worker binds must use the retained inode, not reopen a replaced path.
    std::fs::rename(&path, root.join("original.bin")).unwrap();
    std::fs::write(&path, b"replacement is not an index").unwrap();
    let barrier = Arc::new(Barrier::new(4));
    let workers: Vec<_> = (0..4)
        .map(|worker| {
            let shared = shared.clone();
            let barrier = barrier.clone();
            std::thread::spawn(move || {
                monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
                    .build()
                    .unwrap()
                    .block_on(async {
                        let bound = shared.bind().unwrap();
                        assert!(bound.get("absent").unwrap().is_none());
                        let list = bound.get("even").unwrap().unwrap();
                        let PostingSource::DocId(source) = list.source(PostingKind::DocId).unwrap();
                        let mut a = source.cursor();
                        let mut b = source.cursor();
                        barrier.wait();
                        let target = 1024 + worker * 2;
                        a.advance(d(target)).await.unwrap();
                        assert_eq!(a.next().await.unwrap(), Some(d(target)));
                        assert_eq!(b.next().await.unwrap(), Some(d(2)));
                        let mut out = [None; 37];
                        let mut actual = vec![d(2)];
                        loop {
                            let n = b.next_n(&mut out).await.unwrap();
                            if n == 0 {
                                break;
                            }
                            actual.extend(out[..n].iter().map(|v| v.unwrap()));
                        }
                        assert_eq!(
                            actual,
                            (0..2000u64).map(|n| d(n * 2 + 2)).collect::<Vec<_>>()
                        );
                        let empty = bound.get("empty").unwrap().unwrap();
                        let PostingSource::DocId(source) =
                            empty.source(PostingKind::DocId).unwrap();
                        assert_eq!(source.cursor().next().await.unwrap(), None);
                    });
            })
        })
        .collect();
    for worker in workers {
        worker.join().unwrap();
    }
    drop(shared);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn compact_dictionary_handles_unsorted_unicode_and_prefix_keys() {
    let path = std::env::temp_dir().join(format!("compact-dictionary-{}.bin", std::process::id()));
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()
        .unwrap()
        .block_on(async {
            let keys = [
                "z",
                "éclair",
                "a",
                "alphabet",
                "alpha",
                "東京",
                "a very long term which exceeds inline storage",
            ];
            let mut writer = DiskIndexWriter::create(&path).await.unwrap();
            for (i, key) in keys.iter().enumerate() {
                writer.append(*key, [d(i as u64 + 1)]).await.unwrap();
            }
            writer.finish().await.unwrap();
            let shared = loader::open_shared(&path).await.unwrap();
            let bound = shared.bind().unwrap();
            let index = loader::open(&path).await.unwrap();
            assert_eq!(shared.len(), keys.len());
            for (i, key) in keys.iter().enumerate() {
                assert!(shared.contains_key(key));
                assert!(index.get(*key).is_some());
                let list = bound.get(key).unwrap().unwrap();
                assert_eq!(list.metadata().key.as_str(), *key);
                let PostingSource::DocId(source) = list.source(PostingKind::DocId).unwrap();
                assert_eq!(source.cursor().next().await.unwrap(), Some(d(i as u64 + 1)));
            }
            for missing in ["alph", "alphabets", "é", "missing"] {
                assert!(!shared.contains_key(missing));
                assert!(bound.get(missing).unwrap().is_none());
            }
        });
    std::fs::remove_file(path).unwrap();
}
