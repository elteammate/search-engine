//! Check a bounded prefix against original forward records in a published snapshot.
//! Usage: cargo run --release -p engine --example article_filter_audit -- SNAPSHOT MODEL
use engine::{
    Document,
    article::{ArticleIndex, ArticleModel, Filters, Ranking, Scope, SearchRequest, Wiki},
    tokenizer,
};
use serde_json::json;
use std::{collections::BTreeSet, env, io, path::Path};

// Reconstruct eligibility directly, without page rows, frequencies or positions.
fn eligible(doc: &Document, filter: &Filters) -> bool {
    if let Some(wiki) = filter.wiki {
        let expected = match wiki {
            Wiki::En => "enwiki",
            Wiki::Fr => "frwiki",
        };
        if doc.metadata.source_wiki.as_deref() != Some(expected) {
            return false;
        }
    }
    let from = filter.edited_from.as_deref();
    let to = filter.edited_to.as_deref();
    if from.is_some() || to.is_some() {
        let date_matches = match &doc.metadata.last_edited_at {
            Some(stamp) => {
                let day = &stamp[..10];
                from.is_none_or(|a| day >= a) && to.is_none_or(|b| day <= b)
            }
            None => filter.include_missing_dates,
        };
        if !date_matches {
            return false;
        }
    }
    let title = tokenizer::tokenize(&doc.title).collect::<Vec<_>>();
    let body = tokenizer::tokenize(&doc.text).collect::<Vec<_>>();
    let contains = |phrase: &str| {
        let tokens = tokenizer::tokenize(phrase).collect::<Vec<_>>();
        (!matches!(filter.field, Scope::Body) && title.windows(tokens.len()).any(|w| w == tokens))
            || (!matches!(filter.field, Scope::Title)
                && body.windows(tokens.len()).any(|w| w == tokens))
    };
    filter.phrase.as_deref().is_none_or(contains)
        && !filter.exclude_phrase.as_deref().is_some_and(contains)
}

fn main() -> io::Result<()> {
    let args: Vec<_> = env::args().collect();
    assert_eq!(args.len(), 3, "expected SNAPSHOT and MODEL");
    let index = ArticleIndex::open(Path::new(&args[1]))?;
    let model = ArticleModel::open(Path::new(&args[2]))?;
    let k = model.budget();
    assert_eq!(k, 50);
    let mut report = Vec::new();
    for case in [
        json!({"query":"Marie Curie", "filters":{"field":"body", "phrase":"Marie Curie"}}),
        json!({"query":"tour Eiffel", "filters":{"phrase":"tour Eiffel","exclude_phrase":"Gustave Eiffel"}}),
        json!({"query":"Nelson Mandela", "filters":{"field":"body","exclude_phrase":"South Africa"}}),
        json!({"query":"mécanique quantique", "filters":{"field":"title","wiki":"frwiki",
            "phrase":"mécanique quantique","edited_from":"2024-01-01","edited_to":"2026-10-01"}}),
        json!({"query":"Apollo 11", "filters":{"wiki":"enwiki","edited_from":"2025-01-01"}}),
    ] {
        let mut req: SearchRequest = serde_json::from_value(case.clone())?;
        let mut plain = req.clone();
        plain.limit = 2 * k;
        plain.filters = Filters::default();
        let before = index.search(&plain)?;
        let mut expected = Vec::new();
        let mut top = BTreeSet::new();
        for (i, hit) in before.hits.iter().enumerate() {
            if i < k {
                top.insert(hit.id);
            }
            if eligible(&index.document(hit.id)?, &req.filters) {
                expected.push((hit.id, hit.score));
            }
        }

        req.limit = k;
        let after = index.search(&req)?;
        assert!(!after.hits.is_empty(), "no results for {case}");
        let n = expected.len().min(k);
        let observed: Vec<_> = after.hits.iter().map(|h| (h.id, h.score)).collect();
        assert_eq!(&observed[..n], &expected[..n], "{case}");
        if before.hits.len() < 2 * k {
            assert_eq!(observed.len(), n);
        }
        for hit in &after.hits[n..] {
            assert!(eligible(&index.document(hit.id)?, &req.filters));
            let boundary = before.hits.last().unwrap();
            assert!(
                hit.score < boundary.score || (hit.score == boundary.score && hit.id > boundary.id)
            );
        }

        req.ranking = Ranking::Learned;
        let reranked = index.rank(&req, Some(&model))?;
        let pool: BTreeSet<_> = after.hits.iter().map(|h| h.id).collect();
        assert_eq!(pool.len(), after.hits.len());
        assert_eq!(pool.len(), reranked.hits.len());
        assert_eq!(pool, reranked.hits.iter().map(|h| h.id).collect());
        report.push(json!({"case": case, "unfiltered_prefix": before.hits.len(),
            "eligible_in_prefix": expected.len(), "verified_order_prefix": n,
            "verified_eligible": pool.len(), "added_from_below_k": pool.difference(&top).count(),
            "checked": after.stats.forward_checked, "reads": after.stats.forward_reads}));
    }
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
