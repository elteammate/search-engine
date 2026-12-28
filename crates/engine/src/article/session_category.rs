//! Exact explicit category memberships, not template expansion. The compact
//! pilot cache is bound to the same manifest. Cold local article reads are
//! bounded; an unavailable category is not silently represented by an empty set.
use super::{ArticleIndex, Wiki, invalid};
use caseless::Caseless;
use serde::Deserialize;
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::Path,
    sync::{Arc, Mutex},
};
use unicode_normalization::UnicodeNormalization;

pub(super) type Categories = Arc<[Arc<str>]>;
pub(super) const COLD_READ_LIMIT: usize = 12;
const CACHE_LIMIT: usize = 2048;
const MAX_COLD_BYTES: usize = 4 << 20;
const MAX_CATEGORIES: usize = 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entities {
    names: HashMap<String, String>,
    numeric: HashMap<u32, String>,
    invalid: HashSet<u32>,
}

impl Entities {
    fn decode(&self, text: &str) -> String {
        let mut out = String::new();
        let mut s = text;

        while let Some(i) = s.find('&') {
            out.push_str(&s[..i]);
            s = &s[i + 1..];
            if let Some(rest) = s.strip_prefix('#') {
                let hex = rest.starts_with(['x', 'X']);
                let rest = if hex { &rest[1..] } else { rest };
                let radix = if hex { 16 } else { 10 };
                let end = rest
                    .bytes()
                    .take_while(|c| {
                        if hex {
                            c.is_ascii_hexdigit()
                        } else {
                            c.is_ascii_digit()
                        }
                    })
                    .count();

                if end > 0 {
                    let value = u32::from_str_radix(&rest[..end], radix).unwrap_or(u32::MAX);
                    if let Some(mapped) = self.numeric.get(&value) {
                        out.push_str(mapped);
                    } else if !self.invalid.contains(&value) {
                        out.push(char::from_u32(value).unwrap_or('\u{fffd}'));
                    }
                    s = &rest[end..];
                    s = s.strip_prefix(';').unwrap_or(s);
                    continue;
                }
            } else {
                let mut end = 0;
                let mut boundaries = Vec::new();
                for (i, c) in s.char_indices().take(32) {
                    if matches!(c, '\t' | '\n' | '\x0c' | ' ' | '<' | '&' | '#' | ';') {
                        break;
                    }
                    end = i + c.len_utf8();
                    boundaries.push(end);
                }

                if end != 0 {
                    if s[end..].starts_with(';') {
                        end += 1;
                        boundaries.push(end);
                    }
                    if let Some((n, value)) = boundaries
                        .into_iter()
                        .rev()
                        .find_map(|n| self.names.get(&s[..n]).map(|v| (n, v)))
                    {
                        out.push_str(value);
                        s = &s[n..];
                        continue;
                    }
                }
            }

            // The pilot leaves an unrecognized reference literal.
            out.push('&');
        }
        out.push_str(s);
        out
    }
}

fn word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn maintenance(s: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "all articles",
        "articles with",
        "articles containing",
        "articles needing",
        "articles lacking",
        "articles requiring",
        "articles wishing",
        "articles using",
        "wikipedia",
        "pages with",
        "pages using",
        "pages containing",
        "pages needing",
        "pages lacking",
        "cs1",
        "webarchive template",
        "commons category",
        "use dmy",
        "use mdy",
        "use american",
        "use british",
        "article avec",
        "article sans",
        "article contenant",
        "article à",
        "article de qualité",
        "article manquant",
        "article utilisant",
        "wikipédia",
        "page avec",
        "page sans",
        "page utilisant",
        "page contenant",
        "page à",
        "catégorie cachée",
    ];
    PREFIXES.iter().any(|p| {
        s.strip_prefix(p)
            .is_some_and(|r| !r.chars().next().is_some_and(word))
    })
}

fn ignore_regions(text: &str) -> String {
    // Byte indices remain valid because ASCII lowercasing does not expand UTF-8.
    let lower = text.to_ascii_lowercase();
    let mut out = String::new();
    let mut pos = 0;

    while let Some(delta) = lower[pos..].find('<') {
        let i = pos + delta;
        out.push_str(&text[pos..i]);
        let rest = &lower[i..];
        if let Some(comment) = rest.strip_prefix("<!--") {
            pos = comment
                .find("-->")
                .map_or(text.len(), |end| i + 4 + end + 3);
            continue;
        }

        let tag = ["nowiki", "pre"].into_iter().find(|tag| {
            rest.strip_prefix('<')
                .and_then(|r| r.strip_prefix(*tag))
                .is_some_and(|r| !r.chars().next().is_some_and(word))
        });

        if let Some(tag) = tag
            && let Some(end) = rest.find('>')
        {
            let start = i + end + 1;
            let close = format!("</{tag}");
            let found = lower[start..]
                .match_indices(&close)
                .find_map(|(offset, _)| {
                    let a = start + offset + close.len();
                    let ws = lower[a..].len() - lower[a..].trim_start().len();
                    lower[a + ws..].starts_with('>').then_some(a + ws + 1)
                });
            pos = found.unwrap_or(text.len());
            continue;
        }

        out.push('<');
        pos = i + 1;
    }
    out.push_str(&text[pos..]);
    out
}

fn extract(wiki: Wiki, text: &str, entities: &Entities) -> BTreeSet<String> {
    let clean = ignore_regions(text);
    let mut found = BTreeSet::new();
    let mut pos = 0;
    let prefix = if wiki == Wiki::En {
        "enwiki:"
    } else {
        "frwiki:"
    };

    while let Some(delta) = clean[pos..].find("[[") {
        let start = pos + delta + 2;
        pos = start;
        let tail = &clean[start..];
        let Some(first_bracket) = tail.find(['[', ']']) else {
            break;
        };
        let body = &tail[..first_bracket];
        if !tail[first_bracket..].starts_with("]]") {
            continue;
        }

        let Some((namespace, value)) = body.split_once(':') else {
            continue;
        };
        let namespace = namespace.trim().to_lowercase();
        if !matches!(namespace.as_str(), "category" | "catégorie" | "categorie") {
            continue;
        }

        let value = value.trim_start();
        let label = value.split_once('|').map_or(value, |(label, _)| label);
        if label.is_empty() || label.contains('#') || value.contains('\n') {
            continue;
        }

        // Exactly the pilot normalization order: HTML unescape, NFKC,
        // underscore → space, whitespace collapse, then full case folding.
        let normalized: String = entities.decode(label).nfkc().collect();
        let spaced = normalized.replace('_', " ");
        let collapsed = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
        let name: String = collapsed.chars().default_case_fold().collect();
        if !name.is_empty() && !maintenance(&name) {
            found.insert(format!("{prefix}{name}"));
        }
        pos = start + first_bracket + 2;
    }
    found
}

struct Cache {
    entries: HashMap<u32, Categories>,
    fifo: VecDeque<u32>,
}

pub(super) struct CategoryStore {
    base: HashMap<u32, Categories>,
    idf: HashMap<Arc<str>, f64>,
    entities: Entities,
    cold: Mutex<Cache>,
    unknown_idf: f64,
}

fn u16_in(reader: &mut impl Read) -> io::Result<u16> {
    let mut bytes = [0; 2];
    reader.read_exact(&mut bytes)?;
    Ok(u16::from_le_bytes(bytes))
}

fn u32_in(reader: &mut impl Read) -> io::Result<u32> {
    let mut bytes = [0; 4];
    reader.read_exact(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

impl CategoryStore {
    pub(super) fn open(
        dir: &Path,
        index: &ArticleIndex,
        train_docs: u32,
        expected: u32,
    ) -> io::Result<Self> {
        let dict = File::open(dir.join("categories-dictionary.jsonl"))?;
        if dict.metadata()?.len() > 80 << 20 || expected > 1_000_000 || train_docs == 0 {
            return Err(invalid("category bundle exceeds serving bounds"));
        }

        let mut strings: Vec<Arc<str>> = Vec::new();
        let mut idf = HashMap::new();
        let mut prev = String::new();

        for line in BufReader::new(dict).lines() {
            let (name, df): (String, u32) = serde_json::from_str(&line?)?;
            if name <= prev
                || name.len() > 4096
                || df > train_docs
                || !(name.starts_with("enwiki:") || name.starts_with("frwiki:"))
            {
                return Err(invalid("malformed category dictionary"));
            }
            prev = name.clone();
            let name: Arc<str> = name.into();
            strings.push(name.clone());
            idf.insert(
                name,
                (f64::from(train_docs) / (1. + f64::from(df)))
                    .ln_1p()
                    .min(8.),
            );
        }

        let mut input = BufReader::new(File::open(dir.join("category-docs.bin"))?);
        let mut magic = [0; 8];
        input.read_exact(&mut magic)?;
        if &magic != b"SCATV1\0\0" || u32_in(&mut input)? != expected {
            return Err(invalid("wrong category sidecar header"));
        }

        let mut base = HashMap::with_capacity(expected as usize);
        for _ in 0..expected {
            let id = u32_in(&mut input)?;
            let mut byte = [0; 1];
            input.read_exact(&mut byte)?;
            let wiki = match byte[0] {
                0 => Wiki::En,
                1 => Wiki::Fr,
                _ => return Err(invalid("invalid category edition")),
            };
            let prefix = if wiki == Wiki::En {
                "enwiki:"
            } else {
                "frwiki:"
            };
            if index.page(id)?.wiki != wiki {
                return Err(invalid("category document edition mismatch"));
            }
            let n = u16_in(&mut input)? as usize;
            if n > MAX_CATEGORIES {
                return Err(invalid("too many indexed categories"));
            }

            let mut cats = Vec::with_capacity(n);
            let mut last = None;
            for _ in 0..n {
                let id = u32_in(&mut input)? as usize;
                let value = strings
                    .get(id)
                    .ok_or_else(|| invalid("unknown category ID"))?;
                if last.is_some_and(|prior| prior >= id) || !value.starts_with(prefix) {
                    return Err(invalid("invalid ordered category membership"));
                }
                last = Some(id);
                cats.push(value.clone());
            }
            if base.insert(id, cats.into()).is_some() {
                return Err(invalid("duplicate category document"));
            }
        }

        if input.read(&mut [0])? != 0 {
            return Err(invalid("trailing category sidecar bytes"));
        }

        let file = dir.join("html-entities.json");
        if fs::metadata(&file)?.len() > 1 << 20 {
            return Err(invalid("entity dictionary exceeds bound"));
        }
        let entities = serde_json::from_reader(File::open(file)?)?;

        Ok(Self {
            base,
            idf,
            entities,
            cold: Mutex::new(Cache {
                entries: HashMap::new(),
                fifo: VecDeque::new(),
            }),
            unknown_idf: f64::from(train_docs).ln_1p().min(8.),
        })
    }

    pub(super) fn weight(&self, name: &str) -> f64 {
        self.idf.get(name).copied().unwrap_or(self.unknown_idf)
    }

    pub(super) fn has(&self, id: u32) -> bool {
        self.base.contains_key(&id) || self.cold.lock().is_ok_and(|c| c.entries.contains_key(&id))
    }

    pub(super) fn get(&self, index: &ArticleIndex, id: u32) -> io::Result<(Categories, bool)> {
        if let Some(value) = self.base.get(&id) {
            return Ok((value.clone(), false));
        }
        if let Some(value) = self
            .cold
            .lock()
            .map_err(|_| invalid("category cache unavailable"))?
            .entries
            .get(&id)
        {
            return Ok((value.clone(), false));
        }

        let doc = index.document(id)?;
        if doc.text.len() > MAX_COLD_BYTES {
            return Err(invalid("article exceeds bounded category extraction size"));
        }

        let wiki = index.page(id)?.wiki;
        let names = extract(wiki, &doc.text, &self.entities);
        if names.len() > MAX_CATEGORIES || names.iter().any(|n| n.len() > 4096) {
            return Err(invalid("article exceeds category membership bounds"));
        }

        let value: Categories = names
            .into_iter()
            .map(|name| {
                self.idf
                    .get_key_value(name.as_str())
                    .map_or_else(|| Arc::<str>::from(name), |(key, _)| key.clone())
            })
            .collect::<Vec<_>>()
            .into();

        let mut cache = self
            .cold
            .lock()
            .map_err(|_| invalid("category cache unavailable"))?;
        if !cache.entries.contains_key(&id) {
            if cache.entries.len() >= CACHE_LIMIT
                && let Some(old) = cache.fifo.pop_front()
            {
                cache.entries.remove(&old);
            }
            cache.fifo.push_back(id);
            cache.entries.insert(id, value.clone());
        }
        Ok((value, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_category_membership_only_and_normalization() {
        let entities = Entities {
            names: [("amp;".into(), "&".into()), ("eacute;".into(), "é".into())].into(),
            numeric: HashMap::new(),
            invalid: HashSet::new(),
        };
        let text = "[[Category:Machine_learning|A]] [[:Category:Link]] <!--[[Category:Hidden]]--> [[Category:Articles with dead links]] [[Category:AI]] <nowiki>[[Category:Literal]]</nowiki> [[Category:Rock &amp; Roll]] [[Category:Caf&eacute;]] [[Category:&#x43;afÉ]]";
        let cats: Vec<_> = extract(Wiki::En, text, &entities).into_iter().collect();
        assert_eq!(
            cats,
            [
                "enwiki:ai",
                "enwiki:café",
                "enwiki:machine learning",
                "enwiki:rock & roll"
            ]
        );
        let cats: Vec<_> = extract(
            Wiki::Fr,
            "[[CATÉGORIE:Chimie]] [[Catégorie:Article sans source]] <pre>[[Catégorie:Faux]]</pre>",
            &entities,
        )
        .into_iter()
        .collect();
        assert_eq!(cats, ["frwiki:chimie"]);
    }
}
