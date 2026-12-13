//! Shared text analysis. No stemming, stopword removal, or accent stripping.
use crate::Term;
use caseless::Caseless;
use unicode_normalization::UnicodeNormalization;
use unicode_segmentation::UnicodeSegmentation;

/// Persist this identity with text-derived indexes. A change requires rebuilding.
pub const ANALYZER_ID: &str = "uax29-17-nfkc-18-casefold-16-v1";

/// Compatibility normalization and full, locale-independent Unicode case folding.
/// Normalize before segmentation: compatibility characters can introduce boundaries.
pub fn normalize(text: &str) -> String {
    text.nfkc().default_case_fold().nfkc().collect()
}

/// Unicode word tokens in source order. Repetitions and word positions are retained.
/// This API does not return byte offsets into the original, unnormalized text.
pub fn tokenize(text: &str) -> impl Iterator<Item = Term> {
    let normalized = normalize(text);
    normalized
        .unicode_words()
        .map(Term::new)
        .collect::<Vec<_>>()
        .into_iter()
}

/// A `load` represents one analyzed word, never an implicit phrase or conjunction.
pub fn query_term(text: &str) -> Result<Term, &'static str> {
    let mut words = tokenize(text);
    let first = words
        .next()
        .ok_or("load requires exactly one Unicode word")?;
    if words.next().is_some() {
        return Err("load requires exactly one Unicode word; compose multiple loads with & or |");
    }
    Ok(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_normalization_and_boundaries() {
        let words: Vec<_> =
            tokenize("Straße STRASSE Cafe\u{301} CAFÉ ＲＵＳＴ can't 32.3 Ελληνικά 中文").collect();
        assert_eq!(
            &words[..8],
            &[
                "strasse",
                "strasse",
                "café",
                "café",
                "rust",
                "can't",
                "32.3",
                "ελληνικά"
            ]
        );
        assert!(words.len() > 8);
        for word in words {
            assert_eq!(query_term(&word).unwrap(), word);
        }
        assert_eq!(normalize("Σςσ"), "σσσ");
        assert!(query_term("two words").is_err());
        assert!(query_term("!!!").is_err());
    }
    #[test]
    fn keeps_repetitions_stopwords_and_accents() {
        assert_eq!(
            tokenize("the the café cafe").collect::<Vec<_>>(),
            ["the", "the", "café", "cafe"]
        );
    }
}
