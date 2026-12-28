//! Parse opt-in complement settings for the web process.
use engine::corpus::AuxConfig;
use std::{io, time::Duration};

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

pub fn from_env() -> io::Result<AuxConfig> {
    parse(|name| std::env::var(name).ok())
}

fn parse(get: impl Fn(&str) -> Option<String>) -> io::Result<AuxConfig> {
    let Some(terms) = get("SEARCH_AUX_TERMS") else {
        return Ok(AuxConfig::default());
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

    Ok(AuxConfig {
        terms: selected,
        max_bytes: mib as usize * 1024 * 1024,
        min_df,
        timeout: Duration::from_secs(timeout),
        max_work,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_options_parse_and_reject_invalid_settings() {
        let parse = |terms: &str, memory: &str| {
            parse(|name| match name {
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
