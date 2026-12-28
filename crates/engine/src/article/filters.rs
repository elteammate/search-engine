//! Metadata predicates and lossless frequency prechecks. Only a contiguous
//! token scan of the original field can accept or reject an exact phrase.
use super::{
    ArticleIndex, Coordinates, Page, Wiki, date,
    reader::{Cursor, PostingList},
    search::{analyze_text, bad},
};
use crate::{Term, tokenizer};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, io, sync::Arc};

#[derive(Clone, Copy, Default, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    #[default]
    Either,
    Title,
    Body,
}

#[derive(Clone, Default, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Filters {
    pub wiki: Option<Wiki>,
    /// UTC day of the latest revision present in this dump. Both bounds inclusive.
    pub edited_from: Option<String>,
    pub edited_to: Option<String>,
    /// Without a date bound undated records always participate.
    #[serde(default)]
    pub include_missing_dates: bool,
    pub phrase: Option<String>,
    pub exclude_phrase: Option<String>,
    #[serde(default)]
    pub field: Scope,
}

pub(super) struct Predicate {
    wiki: Option<Wiki>,
    from: u32,
    to: u32,
    undated: bool,
    include: Vec<Term>,
    exclude: Vec<Term>,
    field: Scope,
}

impl Filters {
    pub(super) fn prepare(&self) -> io::Result<Predicate> {
        let day = |s: &str| date::parse(s).map_err(|e| bad(e.to_string()));
        let from = self.edited_from.as_deref().map(day).transpose()?;
        let to = self.edited_to.as_deref().map(day).transpose()?;

        if matches!((from,to),(Some(a),Some(b)) if a>b) {
            return Err(bad("edited_from must be on or before edited_to"));
        }

        let tokens = |v: &Option<String>| {
            v.as_deref()
                .map(analyze_text)
                .transpose()
                .map(Option::unwrap_or_default)
        };

        Ok(Predicate {
            wiki: self.wiki,
            from: from.unwrap_or(1),
            to: to.unwrap_or(u32::MAX),
            undated: self.include_missing_dates || (from.is_none() && to.is_none()),
            include: tokens(&self.phrase)?,
            exclude: tokens(&self.exclude_phrase)?,
            field: self.field,
        })
    }
}

pub(super) struct Required {
    count: u32,
    list: Arc<PostingList>,
}

impl Predicate {
    pub fn active(&self) -> bool {
        self.wiki.is_some()
            || !self.undated
            || self.from != 1
            || self.to != u32::MAX
            || self.exact()
    }

    pub fn meta(&self, p: &Page) -> bool {
        self.wiki.is_none_or(|w| w == p.wiki)
            && if p.day == 0 {
                self.undated
            } else {
                (self.from..=self.to).contains(&p.day)
            }
    }

    pub fn exact(&self) -> bool {
        !self.include.is_empty() || !self.exclude.is_empty()
    }

    /// Both clauses have the same scope. An occurrence of the required
    /// phrase would itself satisfy the veto, even when the scope is Either.
    pub fn contradictory(&self) -> bool {
        !self.exclude.is_empty()
            && self
                .include
                .windows(self.exclude.len())
                .any(|w| w == self.exclude)
    }

    pub fn excluded_word(&self) -> Option<&Term> {
        match self.exclude.as_slice() {
            [word] => Some(word),
            _ => None,
        }
    }

    /// A single-word veto can use full per-field tf when the query already
    /// decoded the word. No inference about phrases from capped positions.
    pub fn veto(&self, hit: Coordinates) -> bool {
        match self.field {
            Scope::Title => hit.title.tf != 0,
            Scope::Body => hit.body.tf != 0,
            Scope::Either => true,
        }
    }

    pub fn requirements(
        &self,
        mut lookup: impl FnMut(&Term) -> io::Result<Arc<PostingList>>,
    ) -> io::Result<Vec<Required>> {
        let mut counts = HashMap::new();
        for t in &self.include {
            *counts.entry(t).or_default() += 1;
        }

        let mut rows = Vec::new();
        for (term, count) in counts {
            rows.push(Required {
                count,
                list: lookup(term)?,
            });
        }
        rows.sort_unstable_by_key(|r| r.list.df);
        Ok(rows)
    }

    pub fn cursors<'a>(&self, required: &'a [Required]) -> Vec<(u32, Cursor<'a>)> {
        required
            .iter()
            .map(|v| (v.count, v.list.cursor()))
            .collect()
    }

    pub fn possible(&self, row: u32, cursors: &mut [(u32, Cursor<'_>)]) -> io::Result<bool> {
        let mut title = !matches!(self.field, Scope::Body);
        let mut body = !matches!(self.field, Scope::Title);

        for (tf, c) in cursors {
            if !c.seek(row)? || c.row != row {
                return Ok(false);
            }
            title &= c.hit.title.tf >= *tf;
            body &= c.hit.body.tf >= *tf;

            if !title && !body {
                return Ok(false);
            }
        }

        Ok(true)
    }

    pub fn accepts(&self, index: &ArticleIndex, p: &Page, reads: &mut u32) -> io::Result<bool> {
        let matches = |text: &str| {
            let words: Vec<_> = tokenizer::tokenize(text).collect();
            let present = |phrase: &[Term]| {
                !phrase.is_empty() && words.windows(phrase.len()).any(|w| w == phrase)
            };
            (present(&self.include), present(&self.exclude))
        };

        let mut found = self.include.is_empty();

        // The forward page directory already has the entire original title.
        // An exclusion in the body can still veto a title match in Either.
        if !matches!(self.field, Scope::Body) {
            let (included, excluded) = matches(&p.title);
            if excluded {
                return Ok(false);
            }
            found |= included;
            if matches!(self.field, Scope::Title) || (found && self.exclude.is_empty()) {
                return Ok(found);
            }
        }
        *reads += 1;
        let (included, excluded) = matches(&index.document(p.id)?.text);
        Ok(!excluded && (found || included))
    }
}

/// Edition and UTC revision-date masks for a 64-row shallow block.
/// Construct once from the live v2 page table. No persistent filter cache.
#[derive(Default)]
pub(super) struct MetaBlock {
    english: u64,
    missing: u64,
    // A YYYYMMDD date through 99991231 fits in 27 bits.
    day_bits: [u64; 27],
}

impl MetaBlock {
    pub fn new(pages: &[Page]) -> Self {
        debug_assert!(pages.len() <= 64);
        let mut m = Self::default();

        for (i, page) in pages.iter().enumerate() {
            let bit = 1 << i;
            if page.wiki == Wiki::En {
                m.english |= bit;
            }

            let mut day = page.day;
            if day == 0 {
                m.missing |= bit;
            }

            while day != 0 {
                m.day_bits[day.trailing_zeros() as usize] |= bit;
                day &= day - 1;
            }
        }
        m
    }

    fn at_least(&self, bound: u32) -> u64 {
        // A more significant 1 beats any lower bits if the bound
        // has a 0 here. With a 1 in the bound we must both have a
        // 1 here and have matched or beaten the lower bits already.
        let mut keep = u64::MAX;
        for (i, &set) in self.day_bits.iter().enumerate() {
            if bound & (1 << i) == 0 {
                keep |= set;
            } else {
                keep &= set;
            }
        }
        keep
    }

    /// Callers intersect the result with live posting bits, including
    /// in the last partial block. Phrase predicates use the full scan.
    pub fn eligible(&self, p: &Predicate) -> u64 {
        let mut keep = if p.from == 1 {
            !self.missing
        } else {
            self.at_least(p.from)
        };

        if p.to != u32::MAX {
            keep &= !self.at_least(p.to + 1);
        }

        if p.undated {
            keep |= self.missing;
        }

        match p.wiki {
            None => keep,
            Some(Wiki::En) => keep & self.english,
            Some(Wiki::Fr) => keep & !self.english,
        }
    }
}

#[cfg(test)]
mod block_tests {
    use super::*;

    #[test]
    fn sliced_metadata_matches_scalar_filter_for_every_row() {
        let dates = [
            "0001-01-01",
            "1988-07-04",
            "2024-02-28",
            "2024-02-29",
            "2024-03-01",
            "9999-12-31",
        ];
        let pages = (0..64)
            .map(|i| Page {
                id: i + 1,
                wiki: if i % 2 == 0 { Wiki::Fr } else { Wiki::En },
                day: if i % 7 == 0 {
                    0
                } else {
                    date::parse(dates[i as usize % 7 - 1]).unwrap()
                },
                title: "a".into(),
                lengths: [1, 0],
                source_page_id: u64::from(i) + 1,
            })
            .collect::<Vec<_>>();
        let m = MetaBlock::new(&pages);
        for wiki in [Some(Wiki::En), Some(Wiki::Fr), None] {
            for from in dates.map(Some).into_iter().chain([None]) {
                for to in dates.map(Some).into_iter().chain([None]) {
                    if from.zip(to).is_some_and(|(a, b)| a > b) {
                        continue;
                    }

                    for include_missing_dates in [false, true] {
                        let pred = Filters {
                            wiki,
                            edited_from: from.map(str::to_owned),
                            edited_to: to.map(str::to_owned),
                            include_missing_dates,
                            ..Default::default()
                        }
                        .prepare()
                        .unwrap();
                        let got = m.eligible(&pred);

                        for (i, page) in pages.iter().enumerate() {
                            assert_eq!(got & (1 << i) != 0, pred.meta(page));
                        }
                    }
                }
            }
        }
    }
}
