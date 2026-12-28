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
fn restart_does_not_claim_a_file_without_a_checkpoint() {
    let root = Fixture::new("occupied");
    let original = root.index([record(1, "frwiki", 7, "été", "café", None)]);
    let dest = root.0.join("sidecar");
    let paused = BuildOptions {
        stop_after: Some(0),
        ..options()
    };
    assert!(!build(&original, &dest, &paused).unwrap().published);
    let pages = dest.join("pages/00000.bin");
    fs::write(&pages, b"keep this file").unwrap();
    assert!(build(&original, &dest, &options()).is_err());
    assert_eq!(fs::read(&pages).unwrap(), b"keep this file");
    assert!(!dest.join("manifest.json").exists());

    // Resume in a clean workspace with just the valid checkpoint state.
    let copy = root.0.join("copy");
    fs::create_dir(&copy).unwrap();
    for name in ["plan.json", "build.lock"] {
        fs::copy(dest.join(name), copy.join(name)).unwrap();
    }
    assert!(build(&original, &copy, &options()).unwrap().published);
    ArticleIndex::open(&copy).unwrap().verify_all().unwrap();
    assert_eq!(fs::read(&pages).unwrap(), b"keep this file");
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

fn query(data: serde_json::Value) -> engine::article::SearchRequest {
    serde_json::from_value(data).unwrap()
}

#[test]
fn unified_top_k_inclusive_dates_and_uncapped_exact_backfill() {
    let root = Fixture::new("search");
    let original = root.index([
        record(
            7,
            "enwiki",
            44,
            "Rocket rocket",
            "rocket red separated blue rocket",
            Some("2023-12-31T23:59:59Z"),
        ),
        record(
            8,
            "frwiki",
            44,
            "Rocket rocket",
            "rocket red separated blue rocket",
            Some("2024-01-01T00:00:00Z"),
        ),
        record(
            20,
            "frwiki",
            24,
            "Rocket",
            "red x red x red x blue blue blue red blue rocket",
            Some("2024-02-29T23:59:59Z"),
        ),
        record(45, "enwiki", 25, "Lower", "rocket blue red blue", None),
        record(
            50,
            "enwiki",
            26,
            "Rocket red",
            "blue rocket",
            Some("2024-03-01T00:00:00Z"),
        ),
        record(
            99,
            "enwiki",
            27,
            "Red blue",
            "rocket",
            Some("2024-03-02T00:00:00Z"),
        ),
    ]);
    let dest = root.0.join("v2");
    build(&original, &dest, &options()).unwrap();
    let idx = ArticleIndex::open(&dest).unwrap();
    let run = |n, filters| {
        idx.search(&query(
            json!({"query":"ROCKET","limit":n,"filters":filters}),
        ))
        .unwrap()
    };
    let ids = |n, filters| {
        run(n, filters)
            .hits
            .into_iter()
            .map(|h| h.id)
            .collect::<Vec<_>>()
    };
    let first = run(2, json!({}));
    assert_eq!(first.hits.iter().map(|h| h.id).collect::<Vec<_>>(), [7, 8]);
    assert_eq!(first.hits[0].source_page_id, first.hits[1].source_page_id);
    assert_ne!(first.hits[0].wiki, first.hits[1].wiki);
    assert_eq!(first.hits[0].score, first.hits[1].score);
    assert_eq!(ids(10, json!({"wiki":"frwiki"})), [8, 20]);
    assert_eq!(
        ids(
            10,
            json!({"edited_from":"2024-01-01","edited_to":"2024-02-29"})
        ),
        [8, 20]
    );
    assert_eq!(
        ids(
            10,
            json!({"edited_from":"2024-01-01","edited_to":"2024-02-29","include_missing_dates":true})
        ),
        [8, 20, 45]
    );
    assert_eq!(ids(10, json!({"edited_to":"2023-12-31"})), [7]);
    assert_eq!(ids(10, json!({"edited_from":"2024-03-02"})), [99]);
    assert_eq!(ids(10, json!({})).len(), 6);
    let filtered = run(2, json!({"phrase":"red BLUE","field":"body"}));
    assert_eq!(
        filtered.hits.iter().map(|h| h.id).collect::<Vec<_>>(),
        [20, 45]
    );
    assert_eq!(filtered.stats.forward_checked, 4);
    assert_eq!(filtered.stats.forward_reads, 4);
    assert_eq!(ids(10, json!({"phrase":"red blue","field":"title"})), [99]);
    let title = run(10, json!({"phrase":"red blue","field":"title"}));
    assert!(title.stats.forward_checked > 0);
    assert_eq!(title.stats.forward_reads, 0);
    // The title includes the desired phrase but the body vetoes it.
    assert!(ids(10, json!({"phrase":"red blue","exclude_phrase":"rocket"})).is_empty());
    // The word veto is evaluated with the full tf for the relevant
    // field. A query hit in just the other field does not disqualify it.
    let vetoed = run(10, json!({"exclude_phrase":"ROCKET"}));
    assert_eq!(vetoed.stats.forward_reads, 0);
    assert_eq!(vetoed.stats.scored, 0);
    assert!(vetoed.hits.is_empty());
    assert_eq!(
        ids(10, json!({"exclude_phrase":"rocket", "field":"title"})),
        [99, 45]
    );
    let body = idx
        .search(&query(json!({
            "query":"RED", "filters":{"exclude_phrase":"red","field":"body"}
        })))
        .unwrap();
    assert_eq!(body.stats.forward_reads, 2);
    assert_eq!(body.hits.iter().map(|h| h.id).collect::<Vec<_>>(), [50, 99]);
    let contradiction = run(
        10,
        json!({"phrase":"blue RED blue","exclude_phrase":"red, blue"}),
    );
    assert!(contradiction.hits.is_empty());
    assert_eq!(contradiction.stats.scored, 0);
    assert_eq!(contradiction.stats.forward_reads, 0);
    assert_eq!(
        ids(
            10,
            json!({"phrase":"red blue","exclude_phrase":"rocket","field":"title"})
        ),
        [99]
    );
    let both = ids(10, json!({"phrase":"red blue","exclude_phrase":"blue red"}));
    assert_eq!(both, [99]); // doc 50 must not match across the title/body boundary
    assert_eq!(ids(10, json!({"phrase":"red red"})), Vec::<u32>::new());
    assert_eq!(
        ids(
            10,
            json!({"exclude_phrase":"red separated","wiki":"frwiki"})
        ),
        [20]
    );
    assert_eq!(
        ids(10, json!({"phrase":"thistermisabsent"})),
        Vec::<u32>::new()
    );
    let repeated = idx
        .search(&query(
            json!({"query":"rocket rocket unknownword","minimum_match":2}),
        ))
        .unwrap();
    assert_eq!(repeated.terms.len(), 2);
    assert!(repeated.hits.is_empty());
    for req in [
        json!({"query":""}),
        json!({"query":"🚀"}),
        json!({"query":"rocket","limit":0}),
        json!({"query":"rocket","limit":101}),
        json!({"query":"rocket","minimum_match":2}),
        json!({"query":"rocket","filters":{"edited_to":"2022-02-29"}}),
        json!({"query":"rocket","filters":{"edited_from":"2025-01-02","edited_to":"2025-01-01"}}),
        json!({"query":"rocket","filters":{"phrase":"!!!"}}),
    ] {
        assert_eq!(
            idx.search(&query(req)).unwrap_err().kind(),
            std::io::ErrorKind::InvalidInput
        );
    }
    assert!(
        serde_json::from_value::<engine::article::SearchRequest>(
            json!({"query":"rocket","filters":{"date":"2024"}})
        )
        .is_err()
    );
}

#[test]
fn bm25_uses_combined_df_and_proximity_only_uses_stored_offsets() {
    let root = Fixture::new("rank");
    let original = root.index([
        record(10, "enwiki", 1, "X", "red x blue", None),
        record(12, "frwiki", 1, "Y", "red blue x", None),
        record(22, "frwiki", 2, "Z", "red x y", None),
    ]);
    let dest = root.0.join("articles");
    build(&original, &dest, &options()).unwrap();
    let idx = ArticleIndex::open(&dest).unwrap();
    let bm = idx
        .search(&query(json!({"query":"red blue","ranking":"bm25"})))
        .unwrap();
    assert_eq!(bm.hits[0].id, 10);
    let expected = (4.0_f64 / 3.5).ln() + (4.0_f64 / 2.5).ln();
    assert!((bm.hits[0].score - expected).abs() < 1e-9);
    let early = idx
        .search(&query(
            json!({"query":"red blue","ranking":"early","minimum_match":2}),
        ))
        .unwrap();
    assert_eq!(
        early.hits.iter().map(|h| h.id).collect::<Vec<_>>(),
        [12, 10]
    );
    let fr = idx
        .search(&query(
            json!({"query":"red blue","ranking":"bm25","filters":{"wiki":"frwiki"}}),
        ))
        .unwrap();
    assert_eq!(fr.hits[0].score, bm.hits[0].score);
}

#[test]
fn ranked_blocks_match_independent_token_scan_over_sparse_rows_and_repeats() {
    let root = Fixture::new("rank-oracle");
    let terms = ["red", "blue", "green", "café"];
    let mut expected = Vec::new();
    let v5 = root.index((1..=1049).map(|i: u32| {
        let field = |n: u32, salt: u32| {
            (0..n)
                .map(|j| {
                    let z = (i * 71 + salt + j * (i % 43 + 1)) % 101;
                    match z {
                        0..=2 => "red",
                        3..=17 => "blue",
                        18..=36 => "green",
                        37..=42 => "café",
                        _ => "unused",
                    }
                })
                .collect::<Vec<_>>()
        };
        let title = field((i + 1) % 6, 51);
        let text = field(i % 19 + 1, 23);
        let d = record(
            i * 5,
            if i % 3 == 1 { "enwiki" } else { "frwiki" },
            u64::from(i),
            &title.join(" "),
            &text.join(" "),
            match i % 4 {
                0 => Some("2024-03-01T00:00:00Z"),
                1 | 2 => Some("2024-02-29T23:59:59Z"),
                _ => None,
            },
        );
        expected.push([title, text]);
        d
    }));
    let dest = root.0.join("articles");
    build(&v5, &dest, &options()).unwrap();
    let idx = ArticleIndex::open(&dest).unwrap();
    let n = expected.len() as f64;
    let avg = |f: usize| expected.iter().map(|d| d[f].len()).sum::<usize>() as f64 / n;
    let idfs = terms.map(|term| {
        let df = expected
            .iter()
            .filter(|d| d[0].contains(&term) || d[1].contains(&term))
            .count();
        ((n + 1.) / (df as f64 + 0.5)).ln()
    });
    let sat = |tf: f64, len: f64, average: f64, b: f64| {
        tf * 2.2 / (tf + 1.2 * (1. - b + b * len / average))
    };
    for mode in ["bm25", "fields", "early"] {
        for minimum in [1, 2, 3] {
            let req = query(
                json!({"query":"red blue blue green CAFÉ","ranking":mode,"minimum_match":minimum,"limit":79}),
            );
            let mut oracle = Vec::new();
            for (i, d) in expected.iter().enumerate() {
                let mut matches = 0;
                let mut score = 0.;
                for (j, term) in terms.iter().enumerate() {
                    let tf = |f: usize| d[f].iter().filter(|w| w == &term).count() as f64;
                    let len = |f: usize| d[f].len() as f64;
                    if tf(0) + tf(1) == 0. {
                        continue;
                    }
                    matches += 1;
                    score += idfs[j]
                        * if mode == "bm25" {
                            sat(tf(0) + tf(1), len(0) + len(1), avg(0) + avg(1), 0.75)
                        } else {
                            2. * sat(tf(0), len(0), avg(0), 0.35) + sat(tf(1), len(1), avg(1), 0.75)
                        };
                }
                if matches < minimum {
                    continue;
                }
                if mode == "early" {
                    let pair_sum = |words: &[&str]| {
                        let positions = |t: usize| {
                            words
                                .iter()
                                .enumerate()
                                .filter_map(move |(i, &word)| (word == terms[t]).then_some(i))
                                .take(3)
                                .collect::<Vec<_>>()
                        };
                        let mut sum = 0.;
                        for (a, b) in [(0, 1), (1, 1), (1, 2), (2, 3)] {
                            let mut best = 0.0_f64;
                            for left in positions(a) {
                                for right in positions(b) {
                                    if right > left {
                                        best = best.max(1. / (right - left) as f64);
                                    }
                                }
                            }
                            sum += idfs[a].min(idfs[b]) * best;
                        }
                        sum
                    };
                    score += 0.5 * (2. * pair_sum(&d[0]) + pair_sum(&d[1]));
                }
                oracle.push(((i as u32 + 1) * 5, score));
            }
            oracle.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
            if minimum == 1 {
                // Filter the complete ordering directly on the input words.
                // A word missing from this row may have occupied the same
                // scratch slot in an earlier block.
                for (field, fields) in [
                    ("body", &[1][..]),
                    ("title", &[0][..]),
                    ("either", &[0, 1][..]),
                ] {
                    let mut filtered = req.clone();
                    filtered.limit = 12;
                    let missing = field == "either";
                    filtered.filters = serde_json::from_value(json!({
                        "wiki":"frwiki", "edited_from":"2024-02-29","edited_to":"2024-02-29",
                        "include_missing_dates":missing, "phrase":"unused GREEN",
                        "exclude_phrase":"blue", "field":field
                    }))
                    .unwrap();
                    let ids: Vec<_> = oracle
                        .iter()
                        .filter_map(|&(id, _)| {
                            let i = id / 5;
                            let d = &expected[(i - 1) as usize];
                            (i % 3 != 1
                                && (matches!(i % 4, 1 | 2) || (missing && i % 4 == 3))
                                && fields
                                    .iter()
                                    .any(|&f| d[f].windows(2).any(|x| x == ["unused", "green"]))
                                && fields.iter().all(|&f| !d[f].contains(&"blue")))
                            .then_some(id)
                        })
                        .take(filtered.limit)
                        .collect();
                    assert!(!ids.is_empty());
                    let response = idx.search(&filtered).unwrap();
                    assert_eq!(response.hits.iter().map(|h| h.id).collect::<Vec<_>>(), ids);
                }
            }
            let actual = idx.search(&req).unwrap().hits;
            assert_eq!(actual.len(), 79.min(oracle.len()));
            for (hit, (id, score)) in actual.iter().zip(oracle) {
                assert_eq!(hit.id, id, "{mode} {minimum}");
                assert!((hit.score - score).abs() < 1e-10);
            }
        }
    }
}

#[test]
fn article_l2_respects_fixed_pool_filter_order_and_diagnostic_separation() {
    use engine::article::{ARTICLE_FEATURES, ArticleModel, QUORUM_FEATURES};
    let root = Fixture::new("model");
    let source = root.index([
        record(
            1,
            "enwiki",
            5,
            "Rose rose rose",
            "rose water cold warm",
            None,
        ),
        record(2, "frwiki", 5, "Rose rose", "rose water cold warm", None),
        record(3, "enwiki", 8, "Rose", "rose water warm cold", None),
        record(4, "frwiki", 8, "Other", "rose water warm cold", None),
        record(5, "enwiki", 9, "Other", "rose water warm cold", None),
    ]);
    let dest = root.0.join("snapshot");
    build(&source, &dest, &options()).unwrap();
    let idx = ArticleIndex::open(&dest).unwrap();
    let base = query(json!({"query":"rose","limit":2}));
    let pool = idx.candidate_pool(&base, &[4, 5]).unwrap();
    let no_labels = idx.candidate_pool(&base, &[]).unwrap();
    assert_eq!(pool.probe_counts, [1, 1]);
    assert_eq!(pool.stats.match_counts, [0, 5]);
    assert_eq!(pool.query_features.len(), QUORUM_FEATURES.len());
    assert_eq!(pool.candidates.len(), 2);
    for (r, (a, b)) in pool.candidates.iter().zip(no_labels.candidates).enumerate() {
        assert_eq!(a.id, b.id);
        assert_eq!(a.features, b.features);
        assert_eq!(a.features.len(), ARTICLE_FEATURES.len());
        assert!(a.features.iter().all(|x| x.is_finite()));
        assert_eq!(a.features[2], 1. / (r + 1) as f32);
    }
    let folder = root.0.join("model");
    fs::create_dir(&folder).unwrap();
    fs::write(
        folder.join("config.json"),
        json!({"version":1,"candidate_budget":2,
        "lexical_weight":0.,"model_weight":1.,"quorum_offset":0.})
        .to_string(),
    )
    .unwrap();
    let rank = json!({"schema":&ARTICLE_FEATURES[..],"scale":1.,"bias":0.,
        "trees":[{"splits":[[2,0.75]],"leaves":[2.,-1.]}]});
    fs::write(folder.join("ranker.json"), rank.to_string()).unwrap();
    fs::write(
        folder.join("quorum.json"),
        json!({"schema":QUORUM_FEATURES,"scale":1.,"bias":0.,
        "trees":[{"splits":[],"leaves":[1.]}]})
        .to_string(),
    )
    .unwrap();
    let model = ArticleModel::open(&folder).unwrap();
    assert_eq!(
        idx.rank(
            &query(json!({"query":"rose","quorum":"boolean_native_hybrid"})),
            Some(&model)
        )
        .unwrap_err()
        .kind(),
        std::io::ErrorKind::InvalidInput
    );
    let req = query(json!({"query":"rose","limit":1,"ranking":"learned"}));
    assert!(idx.search(&req).is_err());
    let result = idx.rank(&req, Some(&model)).unwrap();
    assert_eq!(result.hits[0].id, pool.candidates[1].id);
    let observed = idx.rank_inspected(&req, Some(&model)).unwrap();
    let a = serde_json::to_value(&observed.result.hits).unwrap();
    assert_eq!(a, serde_json::to_value(&result.hits).unwrap());
    let t = &observed.inspection;
    assert_eq!(t.tokens[0], "rose");
    assert_eq!(t.terms[0].df, 5);
    assert_eq!(t.quorum.minimum, 1);
    assert!(t.quorum.evaluation.is_none());
    assert!(t.quorum.input.is_none());
    assert_eq!(t.candidate_budget, 2);
    assert_eq!(t.retained, 2);
    assert_eq!(t.l2_weights, Some([0., 1.]));
    assert_eq!(t.candidates[0].l1_rank, 1);
    assert_eq!(t.candidates[0].l2_rank, Some(2));
    assert_eq!(t.candidates[0].final_rank, None);
    assert_eq!(t.candidates[1].l2_rank, Some(1));
    assert_eq!(t.candidates[1].final_rank, Some(1));
    assert_eq!(t.candidates[1].l2_score, Some(result.hits[0].score));
    assert_eq!(t.candidates[1].l2_margin, t.candidates[1].l2_score);
    assert_eq!(
        t.candidates[1].l2_features.as_ref().unwrap(),
        &pool.candidates[1].features
    );
    assert_eq!(t.stages[0].start_ms, 0.);
    for pair in t.stages.windows(2) {
        assert!(pair[0].start_ms <= pair[0].end_ms);
        assert_eq!(pair[0].end_ms, pair[1].start_ms);
    }
    assert_eq!(
        t.stages.last().unwrap().end_ms,
        observed.result.stats.total_ms
    );
    assert!(
        t.stages
            .iter()
            .any(|stage| stage.name == "L2 scoring & sort")
    );
    assert!(idx.rank_inspected(&req, None).is_err());
    let exact = query(
        json!({"query":"rose","limit":1,"ranking":"learned","filters":{"phrase":"warm cold"}}),
    );
    let result = idx.rank(&exact, Some(&model)).unwrap();
    assert_eq!(result.stats.forward_checked, 4);
    assert_eq!(result.hits[0].id, 4);
    let adaptive = query(json!({"query":"rose water missing","limit":2,"quorum":"adaptive"}));
    let result = idx.rank(&adaptive, Some(&model)).unwrap();
    assert_eq!(result.stats.minimum_match, 3);
    assert!(result.hits.is_empty());
    let observed = idx.rank_inspected(&adaptive, Some(&model)).unwrap();
    assert!(observed.result.hits.is_empty());
    assert!(observed.inspection.candidates.is_empty());
    let gate = &observed.inspection.quorum;
    assert_eq!(gate.input.as_ref().unwrap().names, &QUORUM_FEATURES[..]);
    assert_eq!(
        gate.input.as_ref().unwrap().values.len(),
        QUORUM_FEATURES.len()
    );
    let evaluation = gate.evaluation.as_ref().unwrap();
    assert_eq!(evaluation.raw_fraction, 1.);
    assert_eq!(evaluation.offset, 0.);
    assert_eq!(evaluation.minimum, 3);
    assert_eq!(gate.minimum, 3);
    let half = query(json!({"query":"rose water missing","limit":2,"quorum":"half"}));
    assert_eq!(idx.search(&half).unwrap().stats.minimum_match, 2);
    let lexical = idx.rank_inspected(&half, None).unwrap();
    assert_eq!(lexical.inspection.quorum.minimum, 2);
    assert!(lexical.inspection.quorum.input.is_none());
    assert!(lexical.inspection.l2_weights.is_none());
    assert!(
        lexical
            .inspection
            .candidates
            .iter()
            .all(|c| c.l2_features.is_none())
    );
    assert!(
        !lexical
            .inspection
            .stages
            .iter()
            .any(|stage| stage.name.starts_with("L2 "))
    );
    let repeated = query(json!({"query":"rose rose water","limit":2}));
    let repeat = idx.rank_inspected(&repeated, None).unwrap();
    assert_eq!(repeat.inspection.tokens.len(), 3);
    assert_eq!(repeat.inspection.terms.len(), 2);
    assert_eq!(repeat.inspection.tokens[0], repeat.inspection.tokens[1]);
    assert!(
        idx.rank(
            &query(json!({"query":"rose","limit":3,"ranking":"learned"})),
            Some(&model)
        )
        .is_err()
    );
    fs::write(folder.join("quorum.json"), rank.to_string()).unwrap();
    assert!(ArticleModel::open(&folder).is_err());
}

#[test]
fn full_mask_bound_preserves_top_k_admissions_and_all_ties() {
    // A never-matching exclusion forces exact-predicate collection, which
    // keeps every admitted article until the forward check. This is a
    // pruning-free control for sparse, repeated and maximum-length queries.
    let root = Fixture::new("bounds");
    let words: Vec<_> = (0..24).map(|n| format!("q{n}")).collect();
    let all = words.join(" ");
    let original = root.index((1..=1000).map(|i| {
        let title = if i <= 15 { &all[..] } else { "other" };
        let body = match i % 8 {
            0 => "q0 q0 q8 q16 q23",
            1 => "q16 q8",
            2 if i < 150 => &all,
            _ => "q0",
        };
        record(i * 2, "frwiki", u64::from(i), title, body, None)
    }));
    let dest = root.0.join("snapshot");
    build(&original, &dest, &options()).unwrap();
    let idx = ArticleIndex::open(&dest).unwrap();
    for text in [&all[..], "q0 q0 q8 q8 q16 q23", "q0 unknown q23 q23"] {
        for ranking in ["bm25", "fields", "early"] {
            let mut req = query(json!({"query":text,"limit":10,"ranking":ranking}));
            let bounded = idx.search(&req).unwrap();
            req.filters.exclude_phrase = Some("neverpresent".into());
            let control = idx.search(&req).unwrap();
            assert_eq!(bounded.stats.scored, control.stats.scored);
            assert_eq!(control.stats.pruned, 0);
            assert!(bounded.stats.pruned > 0);
            assert_eq!(
                serde_json::to_value(bounded.hits).unwrap(),
                serde_json::to_value(control.hits).unwrap()
            );
        }
    }
}

#[test]
fn block_directory_is_optional_checksummed_and_bound_to_the_open_segments() {
    let root = Fixture::new("block-store");
    let original = root.index((1..=131).map(|i| {
        let wiki = if i % 3 == 0 { "frwiki" } else { "enwiki" };
        let text = if (65..=128).contains(&i) {
            "ici"
        } else {
            "ici là"
        };
        record(3 * i, wiki, i.into(), "Ici", text, None)
    }));
    let dest = root.0.join("snapshot");
    build(&original, &dest, &options()).unwrap();
    let path = root.0.join("blocks");
    let mut index = ArticleIndex::open(&dest).unwrap();
    let request = query(json!({"query":"ici là"}));
    let expected = index.search(&request).unwrap().hits;
    let alias = root.0.join("alias");
    std::os::unix::fs::symlink(dest.join("segments"), &alias).unwrap();
    for dir in [&original, &dest, &alias] {
        let output = dir.join("new");
        assert!(index.build_blocks(&output).is_err());
        assert!(build(&original, &output, &options()).is_err());
        assert!(!output.exists());
    }
    let info = index.build_blocks(&path).unwrap();
    assert_eq!(info.terms, 2);
    assert_eq!(info.postings, 131 + 67);
    assert_eq!(info.table_bytes, 2 * 3 * 24);
    let bytes = fs::read(&path).unwrap();
    assert!(index.build_blocks(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), bytes);
    let loaded = index.enable_blocks(&path).unwrap();
    assert_eq!(loaded.original_payload_bytes, info.original_payload_bytes);
    let damaged = root.0.join("damaged");
    let mut wrong = bytes.clone();
    *wrong.last_mut().unwrap() ^= 0x80;
    for payload in [&bytes[..bytes.len() / 2], &wrong[..], b"ARTBLK00"] {
        fs::write(&damaged, payload).unwrap();
        assert!(index.enable_blocks(&damaged).is_err());
    }
    // A second generation with exactly the same documents and term spans.
    let other = root.0.join("other");
    build(&original, &other, &options()).unwrap();
    let mut replacement = ArticleIndex::open(&other).unwrap();
    assert!(replacement.enable_blocks(&path).is_err());
    for engine in [&index, &replacement] {
        let actual = engine.search(&request).unwrap();
        assert_eq!(
            serde_json::to_value(actual.hits).unwrap(),
            serde_json::to_value(&expected).unwrap()
        );
    }
}

#[test]
fn skipping_preserves_every_pool_position_score_and_counter_with_retuned_bm25() {
    use engine::article::{ArticleModel, SearchResult};
    use std::path::Path;
    fn observable(r: &SearchResult) -> serde_json::Value {
        let mut r = serde_json::to_value(r).unwrap();
        r["stats"]
            .as_object_mut()
            .unwrap()
            .retain(|name, _| !name.ends_with("_ms"));
        r
    }
    let root = Fixture::new("block-skip");
    let phrase = (0..24)
        .map(|n| format!("q{n}"))
        .collect::<Vec<_>>()
        .join(" ");
    // More than two batches. Sparse document IDs, interleaved editions,
    // partial last block, missing dates, equal scores and late replacements.
    let original = root.index((1..=8453u32).map(|i| {
        let title = if i <= 100 || i % 809 == 0 {
            &phrase
        } else if i % 7 == 1 {
            "q0"
        } else {
            "ailleurs"
        };
        let mut body = match i % 11 {
            1 => "q0 q1 q1 q2 q3".to_owned(),
            4 => "q1 q2 q0".to_owned(),
            6 => "q0 q3 q3 q3 q3 q4".to_owned(),
            _ => "q0".to_owned(),
        };
        if i % 97 == 0 {
            body.push_str(" rare");
        }
        if i % 809 == 0 {
            body.push_str(&format!(" {phrase}"));
        }
        if i == 8448 {
            body = "q1 ".repeat(65539);
        } // saturated block maximum
        let lang = if i % 2 == 0 { "enwiki" } else { "frwiki" };
        let date = match i % 3 {
            0 => Some("2023-06-11T00:00:00Z"),
            1 => Some("2024-04-01T00:00:00Z"),
            _ => None,
        };
        record(i * 5, lang, i.into(), title, &body, date)
    }));
    let dest = root.0.join("snapshot");
    build(&original, &dest, &options()).unwrap();
    let stock = ArticleIndex::open(&dest).unwrap();
    let mut fast = ArticleIndex::open(&dest).unwrap();
    let path = root.0.join("blocks");
    stock.build_blocks(&path).unwrap();
    fast.enable_blocks(&path).unwrap();
    let model_dir =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../experiments/article-v2/models");
    let model = ArticleModel::open(&model_dir).unwrap();
    let mut skipped = 0;
    let mut checked = 0;
    for tuning in [
        None,
        Some([0., 1., 1.]),
        Some([3.7, 0.05, 0.99]),
        Some([16., 1., 0.]),
    ] {
        for rank in ["early", "bm25", "fields", "learned"] {
            for mut req in [
                query(json!({"query":phrase, "limit":5})),
                query(json!({"query":"q1 q0 q1 q0 rare q4 q4","limit":17,"minimum_match":2})),
                query(json!({"query":"q0 q1 q3 q4 q8 q23 absent","quorum":"adaptive","limit":10})),
                query(json!({"query":"q0 q1 rare", "quorum":"half","limit":4,
                             "filters":{"wiki":"enwiki","edited_from":"2024-04-01",
                                        "edited_to":"2024-04-01","include_missing_dates":true}})),
                query(json!({"query":"q0","limit":50})),
            ] {
                req.ranking = serde_json::from_value(json!(rank)).unwrap();
                let (a, original) = stock.audit_rank(&req, Some(&model), tuning).unwrap();
                let (b, actual) = fast.audit_rank(&req, Some(&model), tuning).unwrap();
                assert_eq!(original.df, actual.df);
                assert_eq!(original.payload_bytes, actual.payload_bytes);
                assert_eq!(observable(&a), observable(&b), "{req:?} {tuning:?}");
                assert_eq!(original.lexical, actual.lexical);
                let w = actual.blocks;
                assert!(w.available > 0 && w.read <= w.available);
                assert!(
                    w.read_runs <= w.read && w.decoded <= w.postings && w.bytes_read <= w.bytes
                );
                if w.read < w.available {
                    assert!(w.decoded < w.postings && w.bytes_read < w.bytes);
                    skipped += 1;
                }
                // A no-op forward veto forces exhaustive evaluation with no
                // row or block pruning. All checks visit just the title.
                req.filters.exclude_phrase = Some("neverpresent".into());
                req.filters.field = engine::article::Scope::Title;
                let (truth, unpruned) = fast.audit_rank(&req, Some(&model), tuning).unwrap();
                assert_eq!(truth.stats.pruned, 0);
                assert_eq!(truth.stats.scored, a.stats.scored);
                assert_eq!(unpruned.blocks.available, 0);
                assert_eq!(unpruned.lexical, actual.lexical);
                assert_eq!(
                    serde_json::to_value(truth.hits).unwrap(),
                    serde_json::to_value(b.hits).unwrap()
                );
                checked += 1;
            }
        }
    }
    assert_eq!(checked, 80);
    assert!(skipped >= 20);
    // All rows tie at the BM25 saturation bound. Equality must be read.
    let ties = query(json!({"query":"q0","ranking":"bm25","limit":10}));
    let (r, trace) = fast.audit_rank(&ties, None, Some([0., 0., 0.])).unwrap();
    assert_eq!(trace.blocks.read, trace.blocks.available);
    assert_eq!(
        r.hits.iter().map(|h| h.id).collect::<Vec<_>>(),
        (1..=10).map(|i| i * 5).collect::<Vec<_>>()
    );
    for bad in [[-1., 0., 0.], [1., 0., 1.1], [1., f64::NAN, 0.]] {
        assert!(fast.audit_rank(&ties, None, Some(bad)).is_err());
    }
    // The complete OR histogram and probe counts always use full lists.
    let pa = stock.candidate_pool(&ties, &[5, 8453 * 5]).unwrap();
    let pb = fast.candidate_pool(&ties, &[5, 8453 * 5]).unwrap();
    assert_eq!(pa.stats.match_counts, pb.stats.match_counts);
    assert_eq!(pa.probe_counts, pb.probe_counts);
    assert_eq!(pa.query_features, pb.query_features);
}

#[test]
fn a_later_heap_change_still_counts_a_locally_skipped_body_row() {
    let root = Fixture::new("recount");
    let source = root.index((1..=8192).map(|i| {
        let (title, body) = match i {
            1 => ("other", "common common"),
            4097 => ("rare", "other"),
            _ => ("other", "common"),
        };
        record(i, "enwiki", i.into(), title, body, None)
    }));
    let dest = root.0.join("snapshot");
    build(&source, &dest, &options()).unwrap();
    let stock = ArticleIndex::open(&dest).unwrap();
    let mut fast = ArticleIndex::open(&dest).unwrap();
    let path = root.0.join("blocks");
    stock.build_blocks(&path).unwrap();
    fast.enable_blocks(&path).unwrap();
    // tf=2 establishes a cutoff above tf=1 but below the saturation
    // bound. All second-batch common hits lose by local TF. Only in the
    // second query does the rare title raise the cutoff above saturation.
    for (text, winner, pruned) in [("common", 1, 0), ("common rare", 4097, 4095)] {
        let req = query(json!({"query":text,"ranking":"fields","limit":1}));
        let params = Some([1.2, 0., 0.]);
        let (a, original) = stock.audit_rank(&req, None, params).unwrap();
        let (b, actual) = fast.audit_rank(&req, None, params).unwrap();
        assert_eq!(b.hits[0].id, winner);
        assert_eq!(a.stats.pruned, pruned);
        assert_eq!(b.stats.pruned, pruned);
        assert_eq!(a.stats.scored, b.stats.scored);
        assert_eq!(original.lexical, actual.lexical);
        assert_eq!(actual.blocks.available, 128);
        assert_eq!(actual.blocks.read, 64);
    }
}

#[test]
fn boolean_gate_real_search_and_block_path_agree() {
    use engine::article::{ARTICLE_FEATURES, ArticleModel, BOOLEAN_FEATURES, QUORUM_FEATURES};
    let root = Fixture::new("boolean-gate");
    let source = root.index((1..=4251u32).map(|i| {
        let body = match i % 5 {
            0 => "rose water",
            1 => "rose",
            2 => "water",
            3 => "rose cold",
            _ => "cold",
        };
        let title = if i % 9 == 0 {
            "rose"
        } else if i % 13 == 0 {
            "water"
        } else {
            "other"
        };
        record(
            i,
            if i % 2 == 0 { "enwiki" } else { "frwiki" },
            i.into(),
            title,
            body,
            None,
        )
    }));
    let dest = root.0.join("snapshot");
    build(&source, &dest, &options()).unwrap();
    let stock = ArticleIndex::open(&dest).unwrap();
    let mut fast = ArticleIndex::open(&dest).unwrap();
    let path = root.0.join("blocks");
    stock.build_blocks(&path).unwrap();
    fast.enable_blocks(&path).unwrap();
    let folder = root.0.join("model");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("config.json"),json!({"version":1,"candidate_budget":50,"lexical_weight":0.03,"model_weight":1.,"quorum_offset":0.}).to_string()).unwrap();
    fs::write(folder.join("ranker.json"),json!({"schema":&ARTICLE_FEATURES[..],"scale":1.,"bias":0.,"trees":[{"splits":[[13,0.5]],"leaves":[0.,1.]}]}).to_string()).unwrap();
    fs::write(folder.join("quorum.json"),json!({"schema":QUORUM_FEATURES,"scale":1.,"bias":0.,"trees":[{"splits":[],"leaves":[0.5]}]}).to_string()).unwrap();
    fs::write(
        folder.join("boolean-settings.json"),
        json!({"threshold":0.5,"max_clauses":32}).to_string(),
    )
    .unwrap();
    // Admit title hit OR at least two matched words. Multiple trainable
    // trees could encode far more complex signed interactions.
    fs::write(folder.join("boolean-gate.json"),json!({"schema":BOOLEAN_FEATURES,"scale":1.,"bias":0.,"trees":[{"splits":[[7,0.5],[3,1.5]],"leaves":[0.,1.,1.,1.]}]}).to_string()).unwrap();
    let m = ArticleModel::open(&folder).unwrap();
    assert!(m.has_boolean_gate());
    for filter in [
        json!({}),
        json!({"wiki":"frwiki"}),
        json!({"phrase":"rose water"}),
    ] {
        for rank in ["early", "learned"] {
            let req = |q, policy, clauses| {
                query(
                    json!({"query":q,"quorum":policy,"gate_clauses":clauses,"ranking":rank,"limit":10,"filters":filter.clone()}),
                )
            };
            for q in ["rose water missing", "rose rose water", "cold"] {
                let exact = stock.rank(&req(q, "boolean_exact", 128), Some(&m)).unwrap();
                let upper = stock.rank(&req(q, "boolean", 128), Some(&m)).unwrap();
                let strict = stock
                    .rank(&req(q, "boolean_strict", 128), Some(&m))
                    .unwrap();
                assert_eq!(
                    serde_json::to_value(&upper.hits).unwrap(),
                    serde_json::to_value(&exact.hits).unwrap()
                );
                assert_eq!(
                    serde_json::to_value(&strict.hits).unwrap(),
                    serde_json::to_value(&exact.hits).unwrap()
                );
                assert_eq!(
                    upper.stats.boolean.as_ref().unwrap().admitted_rows,
                    exact.stats.boolean.as_ref().unwrap().admitted_rows
                );
                let small = stock.rank(&req(q, "boolean", 1), Some(&m)).unwrap();
                assert!(
                    small.stats.boolean.as_ref().unwrap().admitted_rows
                        >= exact.stats.boolean.as_ref().unwrap().admitted_rows
                );
                let native = stock
                    .rank(&req(q, "boolean_native", 128), Some(&m))
                    .unwrap();
                let nstrict = stock
                    .rank(&req(q, "boolean_native_strict", 128), Some(&m))
                    .unwrap();
                assert_eq!(
                    serde_json::to_value(&native.hits).unwrap(),
                    serde_json::to_value(&exact.hits).unwrap()
                );
                assert_eq!(
                    serde_json::to_value(&nstrict.hits).unwrap(),
                    serde_json::to_value(&exact.hits).unwrap()
                );
                for policy in [
                    "boolean",
                    "boolean_strict",
                    "boolean_exact",
                    "boolean_native",
                    "boolean_native_strict",
                    "boolean_native_hybrid",
                ] {
                    let a = stock.rank(&req(q, policy, 32), Some(&m)).unwrap();
                    let b = fast.rank(&req(q, policy, 32), Some(&m)).unwrap();
                    assert_eq!(
                        serde_json::to_value(a.hits).unwrap(),
                        serde_json::to_value(b.hits).unwrap()
                    );
                    let a = a.stats.boolean.unwrap();
                    let b = b.stats.boolean.unwrap();
                    assert_eq!(a.union_rows, b.union_rows);
                    assert_eq!(a.admitted_rows, b.admitted_rows);
                }
            }
        }
    }
    assert!(
        stock
            .rank(
                &query(json!({"query":"rose","quorum":"boolean","gate_clauses":129})),
                Some(&m)
            )
            .is_err()
    );
    assert!(
        stock
            .rank(
                &query(json!({"query":"rose","gate_threshold":0.1})),
                Some(&m)
            )
            .is_err()
    );
    let err = stock
        .rank(
            &query(json!({"query":"rose","quorum":"boolean_native","gate_clauses":129})),
            Some(&m),
        )
        .unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}
