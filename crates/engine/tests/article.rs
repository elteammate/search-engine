//! Real v5 store -> resumable article sidecar -> v5 store, in an isolated dir.
use engine::{
    article::{ArticleIndex, BuildOptions, Wiki, build},
    core::DocId,
    corpus::{Corpus, build_index},
    tokenizer,
};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{BufWriter, Write},
    path::PathBuf,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("article-{label}-{}", std::process::id()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn index(&self, records: impl IntoIterator<Item = serde_json::Value>) -> PathBuf {
        let input = self.0.join("input.jsonl");
        let mut out = BufWriter::new(File::create(&input).unwrap());
        for d in records {
            writeln!(out, "{d}").unwrap();
        }
        out.flush().unwrap();
        let original = self.0.join("original");
        monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
            .build()
            .unwrap()
            .block_on(build_index(&input, &original))
            .unwrap();
        original
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn options() -> BuildOptions {
    BuildOptions {
        workers: 2,
        run_mib: 1,
        reserve_gib: 1,
        budget_gib: 3,
        ..Default::default()
    }
}

fn record(
    id: u32,
    wiki: &str,
    source: u64,
    title: &str,
    body: &str,
    date: Option<&str>,
) -> serde_json::Value {
    json!({"id":id,"title":title,"text":body,"url":"",
        "metadata":{"source_wiki":wiki,"source_page_id":source,"last_edited_at":date}})
}

#[test]
fn resumes_and_verifies_side_by_side_with_sparse_ids_and_shared_numeric_page_ids() {
    let root = Fixture::new("resume");
    let original = root.index((1..=7000).map(|i| {
        let lang = if i % 2 == 1 { "enwiki" } else { "frwiki" };
        record(
            3 * i,
            lang,
            u64::from(i.div_ceil(2)),
            "Été café",
            "a café a a a a b CAFÉ cafe\u{301} café café",
            (i % 2 == 0).then_some("2024-02-29T23:59:59Z"),
        )
    }));
    let before = fs::read(original.join("documents.idx")).unwrap();
    let dest = root.0.join("snapshot");
    let mut opts = options();
    opts.stop_after = Some(1);
    let a = build(&original, &dest, &opts).unwrap();
    assert!(!a.published && a.runs == 1 && a.runs_total > 1);
    assert!(ArticleIndex::open(&dest).is_err());
    let first = fs::metadata(dest.join("runs/00000.bin"))
        .unwrap()
        .modified()
        .unwrap();
    opts.stop_after = None;
    opts.stop_segments = Some(0);
    let b = build(&original, &dest, &opts).unwrap();
    assert!(!b.published && b.documents == 7000);
    opts.run_mib = 2;
    assert!(build(&original, &dest, &opts).is_err());
    opts = options();
    assert!(build(&original, &dest, &opts).unwrap().published);
    assert_eq!(
        first,
        fs::metadata(dest.join("runs/00000.bin"))
            .unwrap()
            .modified()
            .unwrap()
    );
    assert!(build(&original, &dest, &opts).unwrap().published);
    let idx = ArticleIndex::open(&dest).unwrap();
    assert_eq!(idx.info().enwiki, 3500);
    assert_eq!(idx.info().frwiki, 3500);
    assert_eq!(idx.info().missing_dates, 3500);
    assert_eq!(idx.page(21000).unwrap().wiki, Wiki::Fr);
    assert_eq!(idx.page(21000).unwrap().edited_on().unwrap(), "2024-02-29");
    assert_eq!(idx.page(3).unwrap().edited_on(), None);
    assert!(idx.page(4).is_err());
    assert!(idx.coordinates(3, "a b").is_err());
    assert!(idx.coordinates(3, "missing").unwrap().is_none());
    for id in [3, 123, 11451, 21000] {
        let doc = idx.document(id).unwrap();
        let hit = idx.coordinates(id, "CAFÉ").unwrap().unwrap();
        assert_eq!(hit.title.tf, 1);
        assert_eq!(hit.title.positions(), [1]);
        assert_eq!(hit.body.tf, 5);
        assert_eq!(hit.body.positions(), [1, 7, 8]);
        assert_eq!(
            idx.page(id).unwrap().lengths[1] as usize,
            tokenizer::tokenize(&doc.text).count()
        );
    }
    assert_eq!(idx.audit(10).unwrap(), 30);
    idx.verify_all().unwrap();
    assert_eq!(before, fs::read(original.join("documents.idx")).unwrap());
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()
        .unwrap()
        .block_on(async {
            let old = Corpus::open(&original, &Default::default()).await.unwrap();
            assert_eq!(
                old.documents()
                    .get(DocId::new(21000).unwrap())
                    .unwrap()
                    .title,
                "Été café"
            );
        });
    // Incomplete published data is never silently repaired or served.
    let file = dest.join("segments/00000.bin");
    File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_len(8)
        .unwrap();
    assert!(ArticleIndex::open(&dest).is_err());
    assert!(build(&original, &dest, &opts).is_err());
}

#[test]
fn rejects_foreign_directories_and_incompatible_data() {
    let root = Fixture::new("guard");
    let original = root.index([record(1, "frwiki", 7, "café", "café", None)]);
    let opts = options();
    assert!(build(&original, &original, &opts).is_err());
    assert!(build(&original, &original.join("child"), &opts).is_err());
    assert!(!original.join("child").exists());
    let dest = root.0.join("sidecar");
    fs::create_dir(&dest).unwrap();
    fs::write(dest.join("unrelated"), "preserve").unwrap();
    assert!(build(&original, &dest, &opts).is_err());
    assert_eq!(
        fs::read_to_string(dest.join("unrelated")).unwrap(),
        "preserve"
    );
    let dest = root.0.join("safe");
    assert!(
        build(
            &original,
            &dest,
            &BuildOptions {
                budget_gib: 1,
                ..opts.clone()
            }
        )
        .is_err()
    );
    assert!(!dest.join("manifest.json").exists());
    build(&original, &dest, &opts).unwrap();
    let path = dest.join("manifest.json");
    let mut meta: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let original_meta = meta.clone();
    meta["plan"]["position_cap"] = json!(2);
    fs::write(&path, meta.to_string()).unwrap();
    assert!(ArticleIndex::open(&dest).is_err());
    fs::write(&path, original_meta.to_string()).unwrap();
    assert!(ArticleIndex::open(&dest).is_ok());
    fs::write(original.join("manifest.json"), "{}").unwrap();
    assert!(ArticleIndex::open(&dest).is_err());
}
