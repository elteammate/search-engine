//! Wikipedia corpus, Boolean retrieval and classic in-memory search.
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead};

pub mod article;
pub mod core;
pub mod corpus;
pub mod index;
pub mod publication;
pub mod query;
pub mod ranking;
pub mod tokenizer;
pub mod tracing;
mod varint;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Document {
    pub id: u32,
    pub title: String,
    pub url: String,
    pub text: String,
    #[serde(default)]
    pub metadata: DocumentMetadata,
}

/// Metadata of the latest revision in the source dump, not the live page.
/// Missing or unavailable fields remain `None`; creation time is not supplied.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct DocumentMetadata {
    pub source_wiki: Option<String>,
    pub source_page_id: Option<u64>,
    /// ISO 8601 UTC timestamp from the revision's XML timestamp element.
    pub last_edited_at: Option<String>,
    pub revision_id: Option<u64>,
    pub parent_revision_id: Option<u64>,
    pub content_model: Option<String>,
    pub content_format: Option<String>,
    /// MediaWiki's base-36 SHA-1 representation of the revision text.
    pub text_sha1: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SearchHit<'a> {
    pub document: &'a Document,
    pub score: f64,
}

#[derive(Default)]
struct Frequencies {
    title: u32,
    content: u32,
}

#[derive(Default)]
pub struct Index {
    documents: Vec<Document>,
    postings: HashMap<Term, Vec<(usize, Frequencies)>>,
}

impl Index {
    /// Read one JSON document per line. Malformed records report their line number.
    pub fn from_jsonl(reader: impl BufRead) -> io::Result<Self> {
        let mut index = Self::default();
        for (line_number, line) in reader.lines().enumerate() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }

            let document = serde_json::from_str(&line).map_err(|error| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("line {}: {error}", line_number + 1),
                )
            })?;
            index.insert(document);
        }

        Ok(index)
    }

    pub fn insert(&mut self, document: Document) {
        let position = self.documents.len();
        let mut frequencies = HashMap::<_, Frequencies>::new();

        for token in tokenizer::tokenize(&document.text) {
            frequencies.entry(token).or_default().content += 1;
        }

        for token in tokenizer::tokenize(&document.title) {
            frequencies.entry(token).or_default().title += 1;
        }

        for (token, frequency) in frequencies {
            self.postings
                .entry(token)
                .or_default()
                .push((position, frequency));
        }
        self.documents.push(document);
    }

    pub fn len(&self) -> usize {
        self.documents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.documents.is_empty()
    }

    /// OR matching with logarithmic term frequency, inverse document frequency,
    /// and title boosting. Repeated query words do not change ranking.
    pub fn search(&self, query: &str, limit: usize) -> Vec<SearchHit<'_>> {
        let mut scores: HashMap<usize, f64> = HashMap::new();
        let mut seen = HashSet::new();

        for token in tokenizer::tokenize(query) {
            if !seen.insert(token.clone()) {
                continue;
            }

            if let Some(postings) = self.postings.get(&token) {
                // Each posting names a distinct document, even if other terms overlap.
                scores.reserve(postings.len().saturating_sub(scores.len()));
                let idf = (1.0 + self.len() as f64 / postings.len() as f64).ln();

                for (position, counts) in postings {
                    let frequency = counts.content + 5 * counts.title;
                    *scores.entry(*position).or_default() +=
                        (1.0 + f64::from(frequency).ln()) * idf;
                }
            }
        }

        let mut scores: Vec<_> = scores.into_iter().collect();
        scores.sort_unstable_by(|(a, x), (b, y)| y.total_cmp(x).then(a.cmp(b)));
        scores
            .into_iter()
            .take(limit)
            .map(|(position, score)| SearchHit {
                document: &self.documents[position],
                score,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_title_matches_and_handles_unicode_and_empty_queries() {
        let mut index = Index::default();
        for (id, title, text) in [
            (1, "Other", "Rust café Straße cafe\u{301}"),
            (2, "Rust", "A language"),
        ] {
            index.insert(Document {
                id,
                title: title.into(),
                text: text.into(),
                url: String::new(),
                metadata: DocumentMetadata::default(),
            });
        }
        assert_eq!(index.search("RUST!", 10)[0].document.id, 2);
        assert_eq!(index.search("CAFÉ", 10)[0].document.id, 1);
        assert_eq!(index.search("STRASSE", 10)[0].document.id, 1);
        assert_eq!(index.search("ＲＵＳＴ", 10)[0].document.id, 2);
        assert_eq!(
            index.search("rust rust", 10)[0].score,
            index.search("rust", 10)[0].score
        );
        assert_eq!(index.search("rust", 1).len(), 1);
        assert!(index.search("", 10).is_empty());
        assert!(index.search("missing", 10).is_empty());
        assert!(index.search("rust", 0).is_empty());
    }

    #[test]
    fn metadata_survives_ingestion_and_legacy_documents_still_load() {
        let jsonl = r#"{"id":1,"title":"April","url":"","text":"month","metadata":{"last_edited_at":"2026-05-18T12:42:53Z","revision_id":101,"parent_revision_id":99}}
{"id":2,"title":"May","url":"","text":"month"}"#;
        let index = Index::from_jsonl(jsonl.as_bytes()).unwrap();
        let hits = index.search("April", 1);
        let metadata = &hits[0].document.metadata;
        assert_eq!(
            metadata.last_edited_at.as_deref(),
            Some("2026-05-18T12:42:53Z")
        );
        assert_eq!(metadata.revision_id, Some(101));
        assert_eq!(metadata.parent_revision_id, Some(99));
        assert!(
            index.search("May", 1)[0]
                .document
                .metadata
                .last_edited_at
                .is_none()
        );
        let value = serde_json::to_value(hits[0].document).unwrap();
        assert_eq!(value["metadata"]["revision_id"], 101);
    }

    #[test]
    fn jsonl_reports_bad_line() {
        let error = Index::from_jsonl(&b"\nnot json\n"[..]).err().unwrap();
        assert!(error.to_string().contains("line 2"));
    }
}

/// Owned immutable term, with short strings stored inline.
pub use smol_str::SmolStr as Term;
