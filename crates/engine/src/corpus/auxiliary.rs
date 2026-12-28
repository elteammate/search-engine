//! Explicit startup-only auxiliary preparation; no query builds these lists.
use super::Corpus;
use crate::{
    query::{budget::ExecutionOptions, complement::ComplementOptions},
    tokenizer,
};
use serde::Serialize;
use std::{
    io,
    time::{Duration, Instant},
};

/// Startup-only complement selection. The default prepares no auxiliary lists.
#[derive(Clone, Default)]
pub struct AuxConfig {
    pub terms: Vec<(String, crate::Term)>,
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

impl Corpus {
    pub(super) async fn prepare_auxiliary(&mut self, config: &AuxConfig) -> io::Result<()> {
        if config.terms.is_empty() {
            return Ok(());
        }

        // Keep the previous bound on explicit selections, including duplicates.
        if config.terms.len() > 127 {
            return Err(invalid("at most 127 auxiliary terms per corpus"));
        }

        let started = Instant::now();
        eprintln!(
            "Preparing auxiliary lists for {} documents: {:?}; payload cap {} MiB",
            self.info.documents,
            config.terms,
            config.max_bytes / 1024 / 1024
        );
        let live = self.documents.live_ids(config.max_bytes)?;
        let mut terms = config.terms.clone();

        for (_, term) in &mut terms {
            *term = tokenizer::query_term(term).map_err(invalid)?;
        }

        let mut local = Default::default();
        let mut catalog = self.catalog(&mut local, terms.iter().map(|(f, t)| (f.as_str(), t)))?;
        let report = catalog
            .prepare_complements(
                live,
                config.terms.iter().cloned(),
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
