//! Offline gate timing. No model publication. See scripts/quorum/prune.py.
use engine::article::{
    ArticleIndex, ArticleModel, QUORUM_FEATURES, Quorum, Ranking, SearchRequest,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    env,
    fs::File,
    hint::black_box,
    io::{self, BufReader},
    path::Path,
    time::Instant,
};

#[derive(Deserialize)]
struct Term {
    tests: Vec<(usize, f32)>,
    coefficient: f64,
}

#[derive(Deserialize)]
struct Polynomial {
    schema: Vec<String>,
    terms: Vec<Term>,
    intercept: f64,
}

#[derive(Deserialize)]
struct Policy {
    name: String,
    polynomial: Option<Polynomial>,
    offset: f64,
}

#[derive(Deserialize)]
struct Row {
    query: String,
    features: [f32; QUORUM_FEATURES.len()],
    k: [usize; 3],
    admitted: [u32; 3],
    stock: Vec<(u32, u64)>,
}

#[derive(Deserialize)]
struct Input {
    policies: [Policy; 3],
    rows: Vec<Row>,
}

impl Policy {
    fn decide(&self, model: &ArticleModel, row: &Row) -> io::Result<usize> {
        let x = &row.features;
        let prediction = match &self.polynomial {
            None => model.gate(x)?,
            Some(p) => {
                let mut s = p.intercept;
                for t in &p.terms {
                    if t.tests.iter().all(|&(i, b)| x[i] > b) {
                        s += t.coefficient;
                    }
                }
                s
            }
        };
        let n = f64::from(x[0]);
        Ok(((prediction + self.offset) * n + 0.5).floor().clamp(1., n) as usize)
    }
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args_os().collect();
    assert_eq!(args.len(), 4, "quorum_cost SNAPSHOT MODEL timing.json");
    let model = ArticleModel::open(Path::new(&args[2]))?;
    let Input { policies, rows } = serde_json::from_reader(BufReader::new(File::open(&args[3])?))?;
    assert_eq!(
        policies.each_ref().map(|p| p.name.as_str()),
        ["tree", "p100", "p50_matched"]
    );
    assert!(policies[0].polynomial.is_none() && !rows.is_empty());
    for policy in &policies[1..] {
        let poly = policy.polynomial.as_ref().unwrap();
        assert_eq!(poly.schema, QUORUM_FEATURES);
        assert!(
            poly.terms
                .iter()
                .all(|t| t.tests.iter().all(|&(i, _)| i < QUORUM_FEATURES.len()))
        );
    }
    for row in &rows {
        for (j, policy) in policies.iter().enumerate() {
            assert_eq!(
                policy.decide(&model, row)?,
                row.k[j],
                "prediction drift for {}",
                policy.name
            );
        }
    }
    // Whole-split per-call averages. Rotate order. Run outside retrieval.
    for round in 0..15 {
        let mut ns = [0.; 3];
        for j in (round..round + 3).map(|i| i % 3) {
            let start = Instant::now();
            for row in &rows {
                black_box(policies[j].decide(black_box(&model), black_box(row))?);
            }
            ns[j] = start.elapsed().as_secs_f64() * 1e9 / rows.len() as f64;
        }
        println!("{}", json!({"gate_ns": ns}));
    }
    // Both arms use the same cached query-level input. Run real search,
    // including index lookup, scoring, the 50-place heap and hit construction.
    let index = ArticleIndex::open(Path::new(&args[1]))?;
    for (i, row) in rows.iter().enumerate() {
        let mut req = SearchRequest {
            query: row.query.clone(),
            limit: 50,
            filters: Default::default(),
            ranking: Ranking::Early,
            quorum: Quorum::Fixed,
            minimum_match: 1,
            gate_threshold: None,
            gate_clauses: None,
            snippets: engine::article::SnippetMode::Off,
            session: None,
        };
        let mut ms = [[0.; 2]; 2];
        // Warm each query once using the published adaptive policy, then
        // ABBA/BAAB. Verify every tree result and every actual work count.
        for (step, j) in [0, 0, 2, 2, 0].into_iter().enumerate() {
            let j = if step != 0 && i % 2 == 1 { 2 - j } else { j };
            let start = Instant::now();
            req.minimum_match = policies[j].decide(&model, row)?;
            let result = index.search(&req)?;
            let elapsed = start.elapsed().as_secs_f64() * 1000.;
            assert_eq!(result.stats.minimum_match, row.k[j]);
            assert_eq!(result.stats.scored, row.admitted[j]);
            if j == 0 || row.k[j] == row.k[0] {
                assert!(
                    result
                        .hits
                        .iter()
                        .map(|h| (h.id, h.score.to_bits()))
                        .eq(row.stock.iter().copied()),
                    "stock lexical result mismatch at row {i}"
                );
            }
            if step > 0 {
                ms[j / 2][(step - 1) / 2] = elapsed;
            }
        }
        println!("{}", json!({"row":i, "search_ms":ms}));
    }
    Ok(())
}
