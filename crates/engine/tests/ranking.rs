use engine::{
    Document,
    ranking::{Config, Order, RankIndex},
};
use std::{fs, path::PathBuf};

fn doc(id: u32, title: &str, text: &str) -> Document {
    Document {
        id,
        title: title.into(),
        text: text.into(),
        url: String::new(),
        metadata: Default::default(),
    }
}

fn close(x: f64, y: f64) {
    assert!((x - y).abs() < 1e-10, "{x} != {y}");
}

#[test]
fn bm25_field_statistics_are_independent_and_ties_stable() {
    let index = RankIndex::build(vec![
        doc(31, "Alpha", "alpha alpha other"),
        doc(8, "", "alpha"),
        doc(1, "", "other other"),
    ])
    .unwrap();
    let config = Config {
        title_weight: 2.,
        ..Default::default()
    };
    let ranked = index.prepare("ALPHA alpha").unwrap().rank(&config).unwrap();
    let first = &ranked.hits[0];
    assert_eq!(first.id, 31);
    close(
        first.bm25[0],
        (1. + 2.5 / 1.5_f64).ln() * 2.2 / (1. + 1.2 * (0.25 + 0.75 * 3.)),
    );
    close(
        first.bm25[1],
        (1. + 1.5 / 2.5_f64).ln() * 4.4 / (2. + 1.2 * (0.25 + 0.75 * 1.5)),
    );
    close(first.score, 2. * first.bm25[0] + first.bm25[1]);
    assert_eq!(
        ranked,
        index.prepare("alpha").unwrap().rank(&config).unwrap()
    );
    let count = Config {
        order: Order::MatchedTerms,
        limit: 1,
        ..config
    };
    let result = index.prepare("alpha").unwrap().rank(&count).unwrap();
    assert_eq!((result.hits[0].id, result.admitted), (8, 2));
    assert!(
        index
            .prepare("!!!")
            .unwrap()
            .rank(&count)
            .unwrap()
            .hits
            .is_empty()
    );
    assert!(index.prepare(&"term ".repeat(65)).is_err());
    assert!(
        index
            .prepare("alpha")
            .unwrap()
            .rank(&Config {
                b: f64::NAN,
                ..count
            })
            .is_err()
    );
}

#[test]
fn fixed_quorum_counts_distinct_words_across_fields_and_includes_oov() {
    let index = RankIndex::build(vec![
        doc(1, "red", "red red"),
        doc(5, "Blue", "red"),
        doc(u32::MAX, "green", "blue red"),
    ])
    .unwrap();
    let query = index.prepare("red red green BLUE missing").unwrap();
    assert_eq!(query.distinct_terms(), 4);
    for (fraction, n) in [(0., 3), (0.5, 2), (0.51, 1), (1., 0)] {
        let result = query
            .rank(&Config {
                min_fraction: fraction,
                limit: 1,
                order: Order::MatchedTerms,
                ..Default::default()
            })
            .unwrap();
        assert_eq!((result.matched, result.admitted), (3, n));
        if n > 0 {
            assert_eq!(result.hits[0].id, u32::MAX);
        }
    }
}

#[test]
fn exact_phrase_and_smallest_multiset_window_respect_field_boundaries() {
    let index = RankIndex::build(vec![
        doc(1, "", "blue red red"),
        doc(2, "", "red x x red blue red"),
        doc(3, "", "red red blue"),
        doc(4, "red", "red blue"),
        doc(5, "", "red blue"),
        doc(6, "red red blue", ""),
        doc(7, "", "red x red blue"),
    ])
    .unwrap();
    let config = Config {
        phrase_weight: 2.,
        window_weight: 1.,
        title_weight: 2.,
        ..Default::default()
    };
    let ranked = index
        .prepare("RED red Blue")
        .unwrap()
        .rank(&config)
        .unwrap();
    for hit in ranked.hits {
        let expected = match hit.id {
            1 | 2 => 1.,
            3 => 3.,
            4 | 5 => 0.,
            6 => 6.,
            7 => 0.75,
            _ => unreachable!(),
        };
        close(hit.proximity_bonus, expected);
    }
}

struct Temp(PathBuf);
impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn deterministic_snapshot_reopens_and_rejects_damage() {
    let temp = Temp(std::env::temp_dir().join(format!("rank-roundtrip-{}", std::process::id())));
    fs::create_dir(&temp.0).unwrap();
    let path = temp.0.join("new.rank");
    let other = temp.0.join("reversed.rank");
    let mut input = vec![
        doc(u32::MAX, "Straße", "Café art"),
        doc(55, "", ""),
        doc(8, "Cafe\u{301}", "art café"),
    ];
    let index = RankIndex::build(input.clone()).unwrap();
    index.write_new(&path).unwrap();
    assert!(index.write_new(&path).is_err());
    input.reverse();
    RankIndex::build(input).unwrap().write_new(&other).unwrap();
    let mut bytes = fs::read(&path).unwrap();
    assert_eq!(bytes, fs::read(&other).unwrap());
    let reopened = RankIndex::open(&path).unwrap();
    let stats = reopened.stats();
    assert_eq!(stats.documents, 3);
    assert!(stats.encoded_posting_bytes < stats.reference_u32_bytes);
    assert_eq!(reopened.document(u32::MAX).unwrap().title, "Straße");
    let config = Config {
        window_weight: 2.,
        phrase_weight: 3.,
        ..Default::default()
    };
    for q in ["CAFÉ ART", "art café", "STRASSE", "ＡＲＴ", "missing"] {
        assert_eq!(
            index.prepare(q).unwrap().rank(&config).unwrap(),
            reopened.prepare(q).unwrap().rank(&config).unwrap()
        );
    }
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&path, &bytes).unwrap();
    assert!(RankIndex::open(&path).is_err());
    fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
    assert!(RankIndex::open(&path).is_err());
    assert!(RankIndex::build(vec![doc(0, "", "")]).is_err());
    assert!(RankIndex::build(vec![doc(7, "a", ""), doc(7, "", "")]).is_err());
}

#[test]
fn compressed_scores_match_direct_token_scan_with_duplicate_terms() {
    // A slow independent reference. Enumerate all windows instead of using
    // the scorer's gap stream and sliding window.
    let docs: Vec<_> = (1..=70)
        .map(|i| {
            let mut state = i * 137u32;
            let text = (0..(i % 17 + 1))
                .map(|_| {
                    state = state.wrapping_mul(1103515245).wrapping_add(12345);
                    ["blue", "red", "art", "one"][((state >> 19) % 4) as usize]
                })
                .collect::<Vec<_>>()
                .join(" ");
            doc(i * 37, "", &text)
        })
        .collect();
    let raw: Vec<_> = docs
        .iter()
        .map(|d| d.text.split_whitespace().collect::<Vec<_>>())
        .collect();
    let avg = raw.iter().map(Vec::len).sum::<usize>() as f64 / docs.len() as f64;
    let index = RankIndex::build(docs.clone()).unwrap();
    let config = Config {
        k1: 1.5,
        b: 0.5,
        phrase_weight: 2.,
        window_weight: 3.,
        limit: 13,
        ..Default::default()
    };
    for q in [
        "blue red",
        "blue blue",
        "blue red blue",
        "art one red",
        "red xxx",
    ] {
        let words = q.split_whitespace().collect::<Vec<_>>();
        let distinct = words
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        let mut expected = vec![];
        for (d, terms) in raw.iter().enumerate() {
            let mut score = 0.;
            for term in &distinct {
                let df = raw.iter().filter(|r| r.contains(term)).count() as f64;
                let tf = terms.iter().filter(|t| *t == term).count() as f64;
                let idf = (1. + (docs.len() as f64 - df + 0.5) / (df + 0.5)).ln();
                score += idf * tf * 2.5 / (tf + 1.5 * (0.5 + 0.5 * terms.len() as f64 / avg));
            }
            if score == 0. {
                continue;
            }
            if terms.windows(words.len()).any(|w| w == words) {
                score += 2.;
            }
            if let Some(span) = (words.len()..=terms.len()).find(|&width| {
                terms.windows(width).any(|w| {
                    distinct.iter().all(|x| {
                        w.iter().filter(|t| *t == x).count()
                            >= words.iter().filter(|t| *t == x).count()
                    })
                })
            }) {
                score += 3. * words.len() as f64 / span as f64;
            }
            expected.push((docs[d].id, score));
        }
        expected.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        expected.truncate(config.limit);
        let result = index.prepare(q).unwrap().rank(&config).unwrap();
        assert_eq!(result.hits.len(), expected.len());
        for (hit, (id, score)) in result.hits.iter().zip(expected) {
            assert_eq!(hit.id, id);
            close(hit.score, score);
        }
    }
}

#[test]
fn boosted_gate_is_applied_before_ordering_and_never_becomes_a_rank_score() {
    use engine::ranking::{GATE_FEATURES, Quorum};
    let temp = Temp(std::env::temp_dir().join(format!("quorum-{}", std::process::id())));
    fs::create_dir(&temp.0).unwrap();
    let file = temp.0.join("tree.json");
    let mut model = serde_json::json!({
        "schema": GATE_FEATURES, "scale": 1., "bias": 0.,
        "trees":[{"splits":[[1, 1.5]], "leaves":[-1.,1.]}]
    });
    fs::write(&file, model.to_string()).unwrap();
    let gate = Quorum::open(&file).unwrap();
    let index = RankIndex::build(vec![
        doc(1, "Red", "red red"),
        doc(2, "", "blue red"),
        doc(3, "red blue", "red blue"),
        doc(4, "", "green"),
    ])
    .unwrap();
    let query = index.prepare("red red blue").unwrap();
    assert!(query.gate_input(4).is_none());
    assert!(query.gate_input(100).is_none());
    assert_eq!(gate.margin(&query.gate_input(1).unwrap()), -1.);
    assert_eq!(gate.margin(&query.gate_input(3).unwrap()), 1.);
    let config = Config {
        quorum_margin: Some(1.),
        ..Default::default()
    };
    assert!(query.rank(&config).is_err());
    let learned = query.rank_with_gate(&config, Some(&gate)).unwrap();
    let fixed = query
        .rank(&Config {
            min_terms: 2,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(fixed, learned);
    assert_eq!(learned.hits[0].id, 3);
    assert_eq!(
        query.calibration(&gate, &[-1., 0., 1., 2.]).unwrap(),
        (vec![0, 1, 2], vec![3, 2, 2, 0])
    );
    assert!(query.calibration(&gate, &[1., 0.]).is_err());
    // With reversed margins, match the fixed count even though membership changes.
    model["trees"][0]["leaves"] = serde_json::json!([1., -1.]);
    fs::write(&file, model.to_string()).unwrap();
    let reversed = Quorum::open(&file).unwrap();
    let budget = Config {
        min_terms: 2,
        quorum_budget: true,
        ..Default::default()
    };
    let mut probes = Vec::new();
    let selected = query
        .rank_observing(&budget, Some(&reversed), |id| probes.push(id))
        .unwrap();
    assert_eq!(selected.admitted, fixed.admitted);
    assert_eq!(probes, [1, 2]);
    assert!(
        query
            .rank_with_gate(
                &Config {
                    quorum_margin: Some(0.),
                    ..budget
                },
                Some(&reversed)
            )
            .is_err()
    );
    model["trees"][0]["leaves"] = serde_json::json!([1.]);
    fs::write(&file, model.to_string()).unwrap();
    assert!(Quorum::open(&file).is_err());
    model["trees"][0]["leaves"] = serde_json::json!([1., 2.]);
    model["schema"][1] = serde_json::json!("irrelevant");
    fs::write(&file, model.to_string()).unwrap();
    assert!(Quorum::open(&file).is_err());
}

#[test]
fn reranking_has_one_row_per_candidate_and_uses_no_pool_position_hints() {
    use engine::ranking::{RERANK_FEATURES, Reranker};
    let index = RankIndex::build(vec![
        doc(1, "art blue", "red red x blue"),
        doc(4, "red blue", "red"),
        doc(5, "red", "red blue red"),
        doc(7, "", "other"),
    ])
    .unwrap();
    let config = Config::default();
    let query = index.prepare("red red blue").unwrap();
    let ids = [1, 4, 5, 7];
    let rows = query.rerank_features(&config, &ids).unwrap();
    assert_eq!(rows, query.rerank_features(&config, &[7, 5, 1, 4]).unwrap());
    assert!(query.rerank_features(&config, &[1, 1]).is_err());
    assert!(query.rerank_features(&config, &[1, 2]).is_err());
    let column = |name| RERANK_FEATURES.iter().position(|&f| f == name).unwrap();
    let value = |id, name| rows.iter().find(|r| r.id == id).unwrap().features[column(name)];
    assert_eq!(value(7, "l1_score"), 0.);
    assert_eq!(value(1, "title_hits"), 1.);
    assert_eq!(value(1, "body_tf"), 3.);
    assert_eq!(value(1, "position_body_pairs"), 0.5);
    assert_eq!(value(1, "position_body_near"), 1.);
    assert_eq!(value(1, "position_body_window"), 0.75);
    assert_eq!(value(4, "position_body_near"), 0.);
    assert_eq!(value(5, "position_body_window"), 1.);
    assert!(
        rows.iter()
            .all(|r| r.features.iter().all(|v| v.is_finite()))
    );
    let temp = Temp(std::env::temp_dir().join(format!("l2-{}", std::process::id())));
    fs::create_dir(&temp.0).unwrap();
    let file = temp.0.join("ranker.json");
    let model = serde_json::json!({
        "schema": RERANK_FEATURES, "scale": 1., "bias": 0.,
        "trees":[{"splits":[[column("position_body_window"), 0.8]], "leaves":[-1.,1.]}]
    });
    fs::write(&file, model.to_string()).unwrap();
    let reranker = Reranker::open(&file).unwrap();
    let ranked = reranker.rerank(&rows);
    let blend = reranker.blend(&rows, 0.2).unwrap();
    for hit in &blend {
        close(
            hit.score,
            f64::from(value(hit.id, "l1_relative")) + 0.2 * hit.margin,
        );
    }
    assert!(reranker.blend(&rows, f64::INFINITY).is_err());
    assert!(blend.windows(2).all(|w| w[0].score >= w[1].score));
    assert_eq!(
        ranked.iter().map(|s| s.id).collect::<Vec<_>>(),
        [5, 1, 4, 7]
    );
    assert!(
        index
            .prepare("")
            .unwrap()
            .rerank_features(&config, &ids)
            .unwrap()
            .iter()
            .all(|r| r.features.iter().all(|v| v.is_finite()))
    );
}

#[test]
fn dense_projection_is_bound_to_document_contents_and_row_order() {
    use engine::ranking::DenseIndex;
    let temp = Temp(std::env::temp_dir().join(format!("dense-{}", std::process::id())));
    fs::create_dir(&temp.0).unwrap();
    let file = temp.0.join("manual.dense");
    let docs = vec![
        doc(42, "Café", "blue"),
        doc(3, "red", "café"),
        doc(9, "red", "red"),
        doc(25, "", ""),
    ];
    let index = RankIndex::build(docs.clone()).unwrap();
    let mut matrix = vec![];
    index.write_term_matrix(&mut matrix).unwrap();
    let export: Vec<serde_json::Value> = std::str::from_utf8(&matrix)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(export[0]["rows"], 4);
    assert_eq!(
        export[2],
        serde_json::json!(["café", [[0, 0, 1], [3, 1, 0]]])
    );
    assert_eq!(
        export[3],
        serde_json::json!(["red", [[0, 1, 0], [1, 1, 1]]])
    );
    let mut bytes = b"SERDENS1".to_vec();
    bytes.extend(export[0]["identity"].as_u64().unwrap().to_le_bytes());
    for n in [2u32, 4, 2] {
        bytes.extend(n.to_le_bytes());
    }
    for (word, weights) in [("red", [1f32, 1., 0.]), ("café", [2., 0., 1.])] {
        bytes.extend((word.len() as u32).to_le_bytes());
        bytes.extend(word.as_bytes());
        for v in weights {
            bytes.extend(v.to_le_bytes());
        }
    }
    for v in [0.6f32, 0.8, 1., 0., 0., 0., 0., 1.] {
        bytes.extend(v.to_le_bytes());
    }
    fs::write(&file, &bytes).unwrap();
    let model = DenseIndex::open(&index, &file).unwrap();
    assert_eq!(model.dimensions(), 2);
    let hits = model.search("CAFÉ red", 100).unwrap();
    assert_eq!(hits.iter().map(|h| h.id).collect::<Vec<_>>(), [3, 42, 9]);
    assert!((hits[0].cosine - 2.2 / 5f32.sqrt()).abs() < 1e-6);
    assert_eq!(model.search("red red red café", 1).unwrap()[0].id, 3);
    assert!(model.search("unknown", 30).unwrap().is_empty());
    assert!(model.search("blue", 30).unwrap().is_empty());
    assert!(model.search("red", 0).is_err());
    assert!(model.search(&"red ".repeat(65), 10).is_err());
    let mut other = docs;
    other[0].text = "changed".to_string();
    assert!(DenseIndex::open(&RankIndex::build(other).unwrap(), &file).is_err());
    for offset in [0, 8, 16, 20, 24, bytes.len() - 1] {
        let mut bad = bytes.clone();
        bad[offset] ^= 0xff;
        fs::write(&file, bad).unwrap();
        assert!(DenseIndex::open(&index, &file).is_err());
    }
    fs::write(&file, &bytes[..bytes.len() - 1]).unwrap();
    assert!(DenseIndex::open(&index, &file).is_err());
    bytes.push(0);
    fs::write(&file, bytes).unwrap();
    assert!(DenseIndex::open(&index, &file).is_err());
}

#[test]
fn cached_gate_matches_independent_predictions_for_both_fields_and_slot_63() {
    use engine::ranking::{GATE_FEATURES, Quorum};
    let temp = Temp(std::env::temp_dir().join(format!("gate-cache-{}", std::process::id())));
    fs::create_dir(&temp.0).unwrap();
    let file = temp.0.join("model.json");
    let model = serde_json::json!({
        "schema": GATE_FEATURES, "scale": 1., "bias": 0.,
        "trees":[{"splits":[[8,0.5],[9,1.5],[1,1.5]], "leaves":[0.,1.,2.,3.,4.,5.,6.,7.]}]
    });
    fs::write(&file, model.to_string()).unwrap();
    let gate = Quorum::open(&file).unwrap();
    let index = RankIndex::build(vec![
        doc(1, "", "w0"),
        doc(2, "w63", "w0"),
        doc(3, "", "w0 w63"),
        doc(4, "w63 w63", "w0 w63"),
        doc(5, "w63", "w63 w0 w0"),
        doc(6, "", "w0 w0"),
    ])
    .unwrap();
    let text = (0..64)
        .map(|i| format!("w{i}"))
        .collect::<Vec<_>>()
        .join(" ");
    let query = index.prepare(&text).unwrap();
    assert_eq!(query.distinct_terms(), 64);
    let margins: Vec<_> = (1..=6)
        .map(|id| gate.margin(&query.gate_input(id).unwrap()))
        .collect();
    assert_eq!(margins, [0., 5., 6., 7., 7., 0.]);
    let cuts = [0., 1., 5., 6., 7., 8.];
    let (_, counts) = query.calibration(&gate, &cuts).unwrap();
    for (cut, n) in cuts.into_iter().zip(counts) {
        let mut ids = Vec::new();
        query
            .rank_observing(
                &Config {
                    quorum_margin: Some(cut),
                    ..Default::default()
                },
                Some(&gate),
                |id| ids.push(id),
            )
            .unwrap();
        let expected: Vec<_> = (1..=6)
            .filter(|&id| margins[id as usize - 1] >= cut)
            .collect();
        assert_eq!(ids, expected);
        assert_eq!(ids.len(), n);
    }
}

#[test]
fn top_k_partition_keeps_the_lowest_ids_at_the_cut() {
    let index =
        RankIndex::build((1..=4096).rev().map(|i| doc(i, "", "same score")).collect()).unwrap();
    let query = index.prepare("same").unwrap();
    for limit in [1, 10, 99, 100, 1000] {
        let hits = query
            .rank(&Config {
                limit,
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.admitted, 4096);
        assert!(hits.hits.iter().map(|h| h.id).eq(1..=limit as u32));
    }
}

#[test]
fn bilingual_bundle_runs_the_complete_pipeline_without_http_or_python() {
    use engine::ranking::{
        Admission, GATE_FEATURES, Language, Plan, RERANK_FEATURES, Rescore, SearchBundle, Source,
    };
    let temp = Temp(std::env::temp_dir().join(format!("bundle-{}", std::process::id())));
    fs::create_dir(&temp.0).unwrap();
    let dir = &temp.0;
    for (lang, term) in [("en", "red"), ("fr", "rouge")] {
        let mut docs = vec![
            doc(1, "blue", term),
            doc(2, term, term),
            doc(3, "", &format!("blue {term}")),
            doc(4, "unrelated", ""),
            doc(5, term, ""),
        ];
        docs.extend((6..=11).map(|id| doc(id, "other", "")));
        let index = RankIndex::build(docs).unwrap();
        index.write_new(dir.join(format!("{lang}.rank"))).unwrap();
        let mut matrix = vec![];
        index.write_term_matrix(&mut matrix).unwrap();
        let header: serde_json::Value =
            serde_json::from_slice(matrix.split(|&b| b == b'\n').next().unwrap()).unwrap();
        let mut bytes = b"SERDENS1".to_vec();
        bytes.extend(header["identity"].as_u64().unwrap().to_le_bytes());
        for n in [1u32, 11, 1, term.len() as u32] {
            bytes.extend(n.to_le_bytes());
        }
        bytes.extend(term.as_bytes());
        // One word, IDF and projection both one. Row 5 has no projection.
        // The remaining ten vectors span one full tile and a partial tile.
        for v in [
            1f32, 1., -1., -1., -1., 1., 0., -1., -1., -1., -1., -1., -1.,
        ] {
            bytes.extend(v.to_le_bytes());
        }
        fs::write(dir.join(format!("{lang}.dense")), bytes).unwrap();
    }
    for (file, schema, column) in [
        ("quorum.json", GATE_FEATURES.as_slice(), "title_words"),
        ("l2-full.json", RERANK_FEATURES.as_slice(), "body_hits"),
    ] {
        let feature = schema.iter().position(|&x| x == column).unwrap();
        let model = serde_json::json!({
            "schema":schema,"scale":1.,"bias":0.,
            "trees":[{"splits":[[feature,0.5]],"leaves":[-1.,1.]}]
        });
        fs::write(dir.join(file), model.to_string()).unwrap();
    }
    let config = dir.join("config.json");
    let mut settings =
        serde_json::json!({"lexical":{},"quorum_margin":0.,"recall_margin":-1.,"blend":0.2});
    fs::write(&config, settings.to_string()).unwrap();
    let bundle = SearchBundle::open(dir).unwrap();
    for (lang, term, other) in [
        (Language::En, "red", "rouge"),
        (Language::Fr, "rouge", "red"),
    ] {
        let mut plan = Plan {
            lang,
            source: Source::Lexical,
            admission: Admission::Half,
            rescore: Rescore::None,
        };
        let query = format!("{term} blue missing");
        assert_eq!(bundle.document_count(lang), 11);
        assert_eq!(bundle.document(lang, 2).unwrap().title, term);
        assert_eq!(bundle.dimensions(lang), 1);
        let half = bundle.search(&query, plan).unwrap();
        assert_eq!((half.matched, half.admitted), (Some(4), Some(2)));
        plan.admission = Admission::EqualCount;
        let exact = bundle.search(&query, plan).unwrap();
        assert_eq!(half.admitted, exact.admitted);
        plan.admission = Admission::Recall;
        assert_eq!(bundle.search(&query, plan).unwrap().admitted, Some(4));
        plan.admission = Admission::Boosted;
        plan.source = Source::Dense;
        assert!(bundle.search(&query, plan).is_err());
        plan.source = Source::Hybrid;
        plan.rescore = Rescore::Blend;
        let output = bundle.search(&query, plan).unwrap();
        assert_eq!(output.admitted, Some(3));
        assert_eq!(output.consumed, [3, 10]);
        assert_eq!(output.hits.len(), 11);
        let get = |id| output.hits.iter().find(|h| h.id == id).unwrap();
        assert_eq!(get(4).source_ranks, [None, Some(1)]);
        assert_eq!(get(4).relative, Some(0.));
        close(get(4).score, -0.2);
        assert!(get(5).cosine.is_none());
        assert_eq!(get(11).source_ranks, [None, Some(10)]);
        assert_eq!(get(3).margin, Some(1.));
        assert!(get(3).lexical.is_none());
        assert!(bundle.search(other, plan).unwrap().hits.is_empty());
    }
    settings["lexical"]["quorum_budget"] = serde_json::json!(true);
    fs::write(config, settings.to_string()).unwrap();
    assert!(SearchBundle::open(dir).is_err());
}
