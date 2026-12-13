//! Explicit startup-only auxiliary preparation; no query builds these lists.
use super::Corpus;
use engine::query::{
    PostingProperties, QueryDraft, budget::ExecutionOptions, complement::ComplementOptions,
    plan::Catalog,
};
use serde::Serialize;
use std::{
    io,
    time::{Duration, Instant},
};

#[derive(Clone, Default)]
pub struct AuxConfig {
    pub terms: Vec<(String, engine::Term)>,
    pub max_bytes: usize,
    pub min_df: f64,
    pub timeout: Duration,
    pub max_work: u64,
}
#[derive(Clone, Default, Serialize)]
pub struct AuxiliaryInfo {
    pub enabled: bool,
    pub ready: bool,
    pub requested: Vec<String>,
    pub prepared: Vec<String>,
    pub skipped: usize,
    pub memory_limit_bytes: usize,
    pub retained_bytes: usize,
    pub prepare_ms: f64,
}
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
impl AuxConfig {
    pub fn from_env() -> io::Result<Self> {
        Self::parse(|name| std::env::var(name).ok())
    }
    fn parse(get: impl Fn(&str) -> Option<String>) -> io::Result<Self> {
        let Some(terms) = get("SEARCH_AUX_TERMS") else {
            return Ok(Self::default());
        };
        if terms.trim().is_empty() {
            return Err(invalid(
                "SEARCH_AUX_TERMS must name field:word entries, or be unset to disable auxiliaries",
            ));
        }
        let mut selected = Vec::new();
        for entry in terms.split(',') {
            let (field, word) = entry.trim().split_once(':').ok_or_else(|| {
                invalid("SEARCH_AUX_TERMS format: content:the,content:of (or title:word)")
            })?;
            if !matches!(field, "title" | "content") {
                return Err(invalid("auxiliary field must be title or content"));
            }
            selected.push((
                field.to_owned(),
                engine::tokenizer::query_term(word).map_err(invalid)?,
            ));
        }
        selected.sort();
        selected.dedup();
        if selected.len() > 32 {
            return Err(invalid("at most 32 auxiliary terms may be selected"));
        }
        let integer = |name: &str, default: u64| -> io::Result<u64> {
            get(name)
                .map(|v| {
                    v.parse()
                        .map_err(|_| invalid(format!("{name} must be a positive integer")))
                })
                .unwrap_or(Ok(default))
        };
        let mib = integer("SEARCH_AUX_MEMORY_MIB", 128)?;
        let timeout = integer("SEARCH_AUX_TIMEOUT_SECS", 120)?;
        let max_work = integer("SEARCH_AUX_MAX_WORK", 100_000_000)?;
        let min_df = get("SEARCH_AUX_MIN_DF")
            .unwrap_or_else(|| "0.9".into())
            .parse::<f64>()
            .map_err(|_| invalid("SEARCH_AUX_MIN_DF must be in [0,1]"))?;
        if !(1..=1024).contains(&mib) {
            return Err(invalid("SEARCH_AUX_MEMORY_MIB must be between 1 and 1024"));
        }
        if !(1..=3600).contains(&timeout) || max_work == 0 {
            return Err(invalid(
                "auxiliary timeout must be 1..3600 seconds and max work must be positive",
            ));
        }
        if !min_df.is_finite() || !(0.0..=1.0).contains(&min_df) {
            return Err(invalid("SEARCH_AUX_MIN_DF must be in [0,1]"));
        }
        Ok(Self {
            terms: selected,
            max_bytes: mib as usize * 1024 * 1024,
            min_df,
            timeout: Duration::from_secs(timeout),
            max_work,
        })
    }
}
impl Corpus {
    pub(super) async fn prepare_auxiliary(&mut self, config: &AuxConfig) -> io::Result<()> {
        if config.terms.is_empty() {
            return Ok(());
        }
        let started = Instant::now();
        eprintln!(
            "Preparing auxiliary lists for {} documents: {:?}; payload cap {} MiB",
            self.info.documents,
            config.terms,
            config.max_bytes / 1024 / 1024
        );
        let live = self.documents.live_ids(config.max_bytes)?;
        let draft = QueryDraft::new();
        let mut query = draft.empty().map_err(|e| invalid(e.to_string()))?;
        for (field, term) in &config.terms {
            query = query
                .or(&draft
                    .load(field.as_str(), term.clone(), PostingProperties::NONE)
                    .map_err(|e| invalid(e.to_string()))?)
                .map_err(|e| invalid(e.to_string()))?;
        }
        let query = query.finish();
        let title = self.title.resolve(&query, "title")?;
        let content = self.content.resolve(&query, "content")?;
        let mut catalog = Catalog::for_snapshot(self.snapshot);
        catalog.insert("title", self.title.index(&title));
        catalog.insert("content", self.content.index(&content));
        let report = catalog
            .prepare_complements(
                live,
                config
                    .terms
                    .iter()
                    .map(|(f, t)| (f.as_str().into(), t.clone())),
                ComplementOptions {
                    max_bytes: config.max_bytes,
                    max_terms: config.terms.len(),
                    min_document_frequency: config.min_df,
                    execution: ExecutionOptions {
                        timeout: config.timeout,
                        max_work: config.max_work,
                        ..ExecutionOptions::default()
                    },
                },
            )
            .await?;
        if report.terms_built == 0 {
            return Err(invalid(
                "auxiliary lists were requested but none qualified: check selected terms, SEARCH_AUX_MIN_DF and SEARCH_AUX_MEMORY_MIB",
            ));
        }
        let prepared = catalog.prepared_complements().unwrap();
        let mut names: Vec<_> = prepared
            .terms()
            .map(|(field, term)| format!("{}:{term}", field.as_str()))
            .collect();
        names.sort();
        self.info.auxiliary = AuxiliaryInfo {
            enabled: true,
            ready: true,
            requested: config
                .terms
                .iter()
                .map(|(f, t)| format!("{f}:{t}"))
                .collect(),
            prepared: names,
            skipped: report.terms_skipped,
            memory_limit_bytes: config.max_bytes,
            retained_bytes: report.retained_bytes,
            prepare_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        self.auxiliary = Some(prepared);
        eprintln!(
            "Auxiliary lists ready: {:?}; {} skipped; {} retained bytes; {:.0} ms",
            self.info.auxiliary.prepared,
            report.terms_skipped,
            report.retained_bytes,
            self.info.auxiliary.prepare_ms
        );
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_options_parse_and_reject_invalid_settings() {
        let parse = |terms: &str, memory: &str| {
            AuxConfig::parse(|name| match name {
                "SEARCH_AUX_TERMS" => Some(terms.into()),
                "SEARCH_AUX_MEMORY_MIB" => Some(memory.into()),
                _ => None,
            })
        };
        let config = parse("content:THE,content:the,title:café", "128").unwrap();
        assert_eq!(config.terms.len(), 2);
        assert_eq!(config.max_bytes, 128 * 1024 * 1024);
        for (terms, memory) in [
            ("content:the", "0"),
            ("content:the", "2048"),
            ("wrong:the", "128"),
            ("content:two words", "128"),
            ("", "128"),
        ] {
            assert!(parse(terms, memory).is_err());
        }
    }
}
