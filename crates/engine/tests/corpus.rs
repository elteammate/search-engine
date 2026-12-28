//! End-to-end corpus tests using only the public engine API.
use engine::{
    core::DocId,
    corpus::{AuxConfig, Corpus, QueryRequest, build_index},
    tracing::{NoopTracer, RecordingTracer},
};
use std::{
    fs::{self, File},
    io::Write,
    path::PathBuf,
    time::Duration,
};

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("engine-corpus-{name}-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn on_runtime(test: impl Future<Output = ()>) {
    monoio::RuntimeBuilder::<monoio::FusionDriver>::new()
        .build()
        .unwrap()
        .block_on(test);
}

#[test]
fn validates_limits_before_execution() {
    for (limit, batch) in [(0, 1), (1_000_001, 1), (1, 0), (1, 4097), (usize::MAX, 1)] {
        assert!(QueryRequest::new("empty()", limit, batch).is_err());
    }
    assert!(QueryRequest::new(" ".repeat(256 * 1024), 1_000_000, 4096).is_ok());
    assert!(QueryRequest::new("é".repeat(128 * 1024 + 1), 1, 1).is_err());
}

#[test]
fn disk_corpus_survives_reopen_without_source_and_keeps_ids_exact() {
    let root = Fixture::new("zstd");
    let source = root.0.join("input.jsonl.zst");
    let directory = root.0.join("index");
    let mut out = zstd::stream::write::Encoder::new(File::create(&source).unwrap(), 3).unwrap();
    for id in [u32::MAX, 2, 1] {
        let extra = if id == 2 { "rare" } else { "" };
        let doc = serde_json::json!({
            "id": id, "title": "Rust", "url": "https://en.wikipedia.org/wiki/Rust",
            "text": format!("search search systems Straße cafe\u{0301} ＲＵＳＴ {extra}"),
        });
        writeln!(out, "{doc}").unwrap();
    }
    out.finish().unwrap();
    on_runtime(async {
        build_index(&source, &directory).await.unwrap();
        fs::remove_file(&source).unwrap();
        let corpus = Corpus::open(&directory, &AuxConfig::default())
            .await
            .unwrap();
        assert_eq!(corpus.info().documents, 3);
        let trace = RecordingTracer::new();
        let request = QueryRequest::new(r#"load(CONTENT,"search",NONE)"#, 10, 2).unwrap();
        let result = corpus.run(&request, &trace).await;
        assert!(result.error.is_none());
        assert_eq!(
            result.results,
            [1, 2, u32::MAX].map(|id| DocId::new(id).unwrap())
        );
        assert!(trace.finish().is_complete());

        let script = r#"load(CONTENT,"STRASSE",NONE) & load(CONTENT,"CAFÉ",NONE) & load(CONTENT,"rust",NONE)"#;
        let normalized = corpus
            .run(&QueryRequest::new(script, 10, 2).unwrap(), &NoopTracer)
            .await;
        assert!(normalized.error.is_none());
        assert_eq!(normalized.results, result.results);
        drop(corpus);

        let aux = AuxConfig {
            terms: vec![("content".into(), "ＲＡＲＥ".into())],
            max_bytes: 1024 * 1024,
            min_df: 0.3,
            timeout: Duration::from_secs(5),
            max_work: 10_000,
        };
        let corpus = Corpus::open(&directory, &aux).await.unwrap();
        assert!(corpus.info().auxiliary.ready);
        assert_eq!(corpus.info().auxiliary.prepared, ["content:rare"]);
        let script = r#"load(CONTENT,"rust",NONE).and_not(load(CONTENT,"rare",NONE))"#;
        let request = QueryRequest::new(script, 10, 2).unwrap();
        for _ in 0..3 {
            let result = corpus.run(&request, &NoopTracer).await;
            assert!(result.error.is_none());
            assert!(result.plan_text.contains("[complement]"));
            assert_eq!(
                result.results,
                [1, u32::MAX].map(|id| DocId::new(id).unwrap())
            );
        }
        assert_eq!(
            build_index(&source, &directory).await.unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
    });
}

const ARTICLES: &str = r#"
{"id":42,"title":"Science","text":"red blue red","url":"https://en.wikipedia.org/wiki/Science"}
{"id":1,"title":"Art","text":"red","url":"https://en.wikipedia.org/wiki/Art"}
{"id":11,"title":"Science Café","text":"blue","url":"https://fr.wikipedia.org/wiki/Science_Café","metadata":{"source_wiki":"frwiki","source_page_id":77}}
{"id":71,"title":"Art","text":"green","url":"https://fr.wikipedia.org/wiki/Art"}
{"id":3,"title":"History","text":"red green","url":"https://en.wikipedia.org/wiki/History"}
"#;

#[test]
fn ram_and_disk_agree_on_boolean_semantics_and_the_extra_hit() {
    let root = Fixture::new("boolean");
    let source = root.0.join("source.jsonl");
    let directory = root.0.join("index");
    fs::write(&source, ARTICLES).unwrap();
    on_runtime(async {
        build_index(&source, &directory).await.unwrap();
        let ram = Corpus::open(&source, &AuxConfig::default()).await.unwrap();
        let disk = Corpus::open(&directory, &AuxConfig::default())
            .await
            .unwrap();
        assert_eq!(disk.info().wiki, "enwiki+frwiki");
        assert!(disk.documents().classic_index().is_none());
        let docs = ram.documents();
        let classic = docs.classic_index().unwrap();
        assert_eq!(
            classic
                .search("art", 5)
                .iter()
                .map(|hit| hit.document.id)
                .collect::<Vec<_>>(),
            [1, 71]
        );
        for corpus in [&ram, &disk] {
            assert_eq!(corpus.info().documents, 5);
            let docs = corpus.documents();
            let doc = docs.get(DocId::new(11).unwrap()).unwrap();
            assert_eq!(doc.metadata.source_page_id, Some(77));
            assert_eq!(doc.metadata.source_wiki.as_deref(), Some("frwiki"));
            assert_eq!(
                docs.text(DocId::new(7).unwrap()).unwrap_err().kind(),
                std::io::ErrorKind::NotFound
            );
        }
        let prefix = r#"let t=load(TITLE,"science",NONE); let r=load(CONTENT,"red",NONE); let b=load(CONTENT,"blue",NONE);"#;
        let cases: &[(&str, usize, &[u32], bool)] = &[
            ("r", 3, &[1, 3, 42], false),
            ("r", 2, &[1, 3], true),
            ("r.limit(2)", 2, &[1, 3], false),
            ("r.limit(2)", 1, &[1], true),
            ("r.limit(0)", 2, &[], false),
            ("t & r", 4, &[42], false),
            ("t | r | r", 4, &[1, 3, 11, 42], false),
            ("(t | r).and_not(b)", 4, &[1, 3], false),
            ("(r & !b) | (b & !r)", 4, &[1, 3, 11], false),
            ("r & !r", 1, &[], false),
            (
                r#"load(TITLE,"missing",NONE) | load(TITLE,"CAFÉ",NONE)"#,
                1,
                &[11],
                false,
            ),
        ];
        for &(expr, cap, expected, truncated) in cases {
            for batch in [1, 2, 4096] {
                let request = QueryRequest::new(format!("{prefix} {expr}"), cap, batch).unwrap();
                let a = ram.run(&request, &NoopTracer).await;
                let b = disk.run(&request, &NoopTracer).await;
                assert!(
                    a.error.is_none() && b.error.is_none(),
                    "{expr}: {a:?} {b:?}"
                );
                assert_eq!(a.plan, b.plan, "{expr}");
                assert_eq!(a.results, b.results, "{expr}");
                assert_eq!(
                    a.results.iter().map(|id| id.get()).collect::<Vec<_>>(),
                    expected,
                    "{expr}"
                );
                assert_eq!((a.truncated, b.truncated), (truncated, truncated), "{expr}");
            }
        }
    });
}

#[test]
fn failures_keep_their_stage_and_document_reads_stay_separate() {
    use engine::corpus::QueryStage;
    let root = Fixture::new("errors");
    let source = root.0.join("source.jsonl");
    let directory = root.0.join("index");
    fs::write(&source, ARTICLES).unwrap();
    on_runtime(async {
        build_index(&source, &directory).await.unwrap();
        // Damage the first zstd frame in this disposable fixture, leaving its
        // directory intact. Planning and execution must not touch the frame.
        let store = directory.join("documents.zst");
        let mut bytes = fs::read(&store).unwrap();
        bytes[8] ^= 1;
        fs::write(store, bytes).unwrap();
        let corpus = Corpus::open(&directory, &AuxConfig::default())
            .await
            .unwrap();
        assert!(corpus.documents().get(DocId::new(1).unwrap()).is_err());
        let request = QueryRequest::new(r#"load(CONTENT,"red",NONE)"#, 10, 1).unwrap();
        let trace = RecordingTracer::with_record_limit(1);
        let result = corpus.run(&request, &trace).await;
        assert!(result.error.is_none());
        assert_eq!(result.results.len(), 3);
        let recording = trace.finish();
        assert!(!recording.is_complete() && !recording.is_replayable());

        for (script, stage) in [
            ("let =", QueryStage::Language),
            (r#"load(TITLE,"a b",NONE)"#, QueryStage::Language),
            (r#"load(TITLE,"missing",POSITIONS)"#, QueryStage::Planner),
            (
                r#"load(TITLE,"art",NONE).limit(1) | empty()"#,
                QueryStage::Planner,
            ),
        ] {
            let request = QueryRequest::new(script, 3, 1).unwrap();
            let result = corpus.run(&request, &NoopTracer).await;
            assert_eq!(result.error.unwrap().stage, stage);
            assert!(result.plan.is_none() && result.results.is_empty() && !result.truncated);
        }

        // Simulate a short read after binding the fixture's posting directory.
        File::create(directory.join("content-0.bin")).unwrap();
        let result = corpus.run(&request, &NoopTracer).await;
        assert_eq!(result.error.unwrap().stage, QueryStage::Executor);
        assert!(result.plan.is_some() && result.results.is_empty() && !result.truncated);
    });
}

#[test]
fn invalid_inputs_fail_without_publishing_a_manifest() {
    let root = Fixture::new("invalid");
    let source = root.0.join("input.jsonl");
    on_runtime(async {
        for (case, input) in [
            ("malformed", "\nnot-json".to_string()),
            ("duplicate", ARTICLES.repeat(2)),
            ("zero", ARTICLES.replace("\"id\":42", "\"id\":0")),
        ] {
            let destination = root.0.join(case);
            fs::write(&source, input).unwrap();
            let error = Corpus::open(&source, &AuxConfig::default())
                .await
                .err()
                .unwrap();
            if case == "malformed" {
                assert!(error.to_string().contains("line 2"));
            }
            assert!(build_index(&source, &destination).await.is_err());
            assert!(!destination.join("manifest.json").exists());
            assert!(
                Corpus::open(&destination, &AuxConfig::default())
                    .await
                    .is_err()
            );
        }
    });
}

#[test]
fn published_indexes_are_not_build_workspaces() {
    use engine::{Document, index::builder::DiskIndexWriter, ranking::RankIndex};

    let root = Fixture::new("isolation");
    let input = root.0.join("doc.jsonl");
    let doc = r#"{"id":1,"title":"Earth","text":"world","url":""}"#;
    fs::write(&input, doc).unwrap();
    let index = root.0.join("v5");
    let alias = root.0.join("alias");
    on_runtime(async {
        build_index(&input, &index).await.unwrap();
        std::os::unix::fs::symlink(&index, &alias).unwrap();
        let target = alias.join("unrelated");
        assert!(build_index(&input, &target).await.is_err());
        assert!(DiskIndexWriter::create(&target).await.is_err());
        let passage = serde_json::from_str::<Document>(doc).unwrap();
        let rank = RankIndex::build(vec![passage]).unwrap();
        assert!(rank.write_new(&target).is_err());
        assert!(!target.exists());
    });
}

#[test]
fn recovery_checks_inputs_and_preserves_the_saved_runs() {
    use engine::corpus::resume_index;
    let root = Fixture::new("resume");
    let source = root.0.join("source.jsonl");
    let complete = root.0.join("complete");
    let recovery = root.0.join("recovery");
    let plan = root.0.join("plan.json");
    fs::write(
        &source,
        r#"{"id":9,"title":"Nine","text":"nine lives","url":""}"#,
    )
    .unwrap();
    on_runtime(async {
        build_index(&source, &complete).await.unwrap();
        fs::create_dir(&recovery).unwrap();
        for file in ["documents.zst", "documents.idx"] {
            fs::copy(complete.join(file), recovery.join(file)).unwrap();
        }
        let mut inputs = serde_json::json!({
            "source": source, "wiki": "unknown", "documents": 1,
            "analyzer": engine::tokenizer::ANALYZER_ID,
            "title": ["title-source-0.run"], "content": ["../content-source-0.run"],
        });
        for (name, run) in [
            ("title-source-0.run", "nine\t9\n"),
            ("content-source-0.run", "lives\t9\nnine\t9\n"),
        ] {
            fs::write(root.0.join(name), run).unwrap();
            fs::hard_link(root.0.join(name), recovery.join(name)).unwrap();
        }
        fs::write(&plan, inputs.to_string()).unwrap();
        let error = resume_index(&recovery, &plan).await.unwrap_err();
        assert!(error.to_string().contains("unsafe"));
        assert!(recovery.join("title-source-0.run").is_file());
        assert!(!recovery.join("manifest.json").exists());

        inputs["content"][0] = "content-source-0.run".into();
        fs::write(&plan, inputs.to_string()).unwrap();
        fs::remove_file(&source).unwrap();
        resume_index(&recovery, &plan).await.unwrap();
        assert!(resume_index(&recovery, &plan).await.is_err());
        for name in ["title-source-0.run", "content-source-0.run"] {
            assert!(root.0.join(name).is_file());
            assert_eq!(
                fs::read(recovery.join(name)).unwrap(),
                fs::read(root.0.join(name)).unwrap()
            );
        }
        for name in [
            "manifest.json",
            "title-0.bin",
            "content-0.bin",
            "documents.zst",
            "documents.idx",
        ] {
            assert_eq!(
                fs::read(complete.join(name)).unwrap(),
                fs::read(recovery.join(name)).unwrap()
            );
        }
        let corpus = Corpus::open(&recovery, &AuxConfig::default())
            .await
            .unwrap();
        let request = QueryRequest::new(r#"load(CONTENT,"lives",NONE)"#, 1, 1).unwrap();
        assert_eq!(
            corpus.run(&request, &NoopTracer).await.results,
            [DocId::new(9).unwrap()]
        );
    });
}

#[test]
fn recovery_leaves_inputs_and_existing_outputs_intact_on_failure() {
    use engine::corpus::resume_index;
    use std::os::unix::fs::symlink;
    let root = Fixture::new("bad-recovery");
    let source = root.0.join("source.jsonl");
    let complete = root.0.join("complete");
    let plan = root.0.join("plan.json");
    fs::write(
        &source,
        r#"{"id":9,"title":"Nine","text":"nine lives","url":""}"#,
    )
    .unwrap();
    let inputs = serde_json::json!({
        "source": source, "wiki": "unknown", "documents": 1,
        "analyzer": engine::tokenizer::ANALYZER_ID,
        "title": ["title-source-0.run"], "content": ["content-source-0.run"],
    });
    fs::write(&plan, inputs.to_string()).unwrap();
    on_runtime(async {
        build_index(&source, &complete).await.unwrap();
        let published = fs::read(complete.join("manifest.json")).unwrap();
        for (case, contents) in [
            ("missing-id", "lives\t2\n"),
            ("truncated", "nine\t9"),
            ("unordered", "nine\t9\nlives\t9\n"),
            ("linked-input", "nine\t9\n"),
            ("manifest.json.part", "nine\t9\n"),
            ("content-0.bin", "nine\t9\n"),
        ] {
            let recovery = root.0.join(case);
            fs::create_dir(&recovery).unwrap();
            for file in ["documents.zst", "documents.idx"] {
                fs::copy(complete.join(file), recovery.join(file)).unwrap();
            }
            let titles = recovery.join("title-source-0.run");
            let postings = recovery.join("content-source-0.run");
            fs::write(&titles, "nine\t9\n").unwrap();
            if case == "linked-input" {
                symlink(&titles, &postings).unwrap();
            } else {
                fs::write(&postings, contents).unwrap();
            }
            if case == "manifest.json.part" || case == "content-0.bin" {
                symlink(complete.join("manifest.json"), recovery.join(case)).unwrap();
            }
            assert!(resume_index(&recovery, &plan).await.is_err(), "{case}");
            assert_eq!(fs::read_to_string(&titles).unwrap(), "nine\t9\n");
            assert_eq!(fs::read_to_string(&postings).unwrap(), contents);
            assert_eq!(fs::read(complete.join("manifest.json")).unwrap(), published);
            assert!(!recovery.join("manifest.json").exists());
        }
    });
}
