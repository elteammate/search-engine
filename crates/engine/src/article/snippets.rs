//! Bounded, extractive post-ranking snippets. The model is trained on
//! within-article MIRACL passage judgments, not on generated answers.
use crate::{Document, ranking::trees::Ensemble};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io,
    path::Path,
};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

pub const FEATURES: [&str; 30] = [
    // Query, intent and title matches.
    "bm25",
    "intent_bm25",
    "query_idf_coverage",
    "intent_idf_coverage",
    "title_coverage",
    "title_phrase",
    "query_proximity",
    "intent_proximity",
    // Adjacent selected passage context.
    "prev_query_coverage",
    "next_query_coverage",
    "prev_title_coverage",
    "next_title_coverage",
    // Passage length, position and surface cues.
    "log_words",
    "log_chars",
    "log_position",
    "position_fraction",
    "is_first",
    "has_number",
    "has_year",
    "number_token_fraction",
    "date_word",
    "proper_word_fraction",
    "starts_pronoun",
    // Query shape.
    "query_when",
    "query_where",
    "query_who",
    "query_what",
    "query_has_number",
    "intent_size",
    "log_title_words",
];

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SnippetMode {
    #[default]
    Off,
    Lexical,
    Learned,
}

#[derive(Debug, Serialize)]
pub struct Snippet {
    pub text: String,
    /// UTF-8 byte interval in the original stored wikitext revision.
    pub source_start: usize,
    pub source_end: usize,
    pub revision_id: Option<u64>,
    pub method: &'static str,
    pub score: f64,
    pub candidates: usize,
    pub truncated: bool,
}

#[derive(Deserialize)]
struct Config {
    schema: Vec<String>,
    selected_indices: Vec<usize>,
    n_training_sentences: usize,
    mean_training_content_words: f64,
    idf: HashMap<String, f64>,
}

pub(super) struct SnippetModel {
    config: Config,
    model: Ensemble,
}

impl SnippetModel {
    pub(super) fn open(dir: &Path) -> io::Result<Option<Self>> {
        let file = match File::open(dir.join("snippet_features.json")) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        if file.metadata()?.len() > 8 * 1024 * 1024 {
            return Err(super::invalid("snippet feature file too large"));
        }
        let config: Config = serde_json::from_reader(file)?;
        if config.schema != FEATURES
            || config.selected_indices != (0..FEATURES.len()).collect::<Vec<_>>()
            || config.n_training_sentences == 0
            || !config.mean_training_content_words.is_finite()
            || config.mean_training_content_words <= 0.
            || config.idf.values().any(|v| !v.is_finite() || *v <= 0.)
        {
            return Err(super::invalid("invalid snippet feature configuration"));
        }
        let model = Ensemble::open(dir.join("snippet_ranker.json"), &FEATURES)?;
        Ok(Some(Self { config, model }))
    }

    fn score(&self, query: &str, title: &str, texts: &[&str], positions: &[usize]) -> Vec<f64> {
        features(query, title, texts, positions, &self.config)
            .iter()
            .map(|x| self.model.margin(x))
            .collect()
    }
}

fn tokens(s: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut word = String::new();
    // Python NFKD(casefold) + remove combining marks, alphanumeric runs.
    for c in caseless::default_case_fold_str(s)
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
    {
        if c.is_alphanumeric() {
            word.push(c);
        } else if !word.is_empty() {
            result.push(std::mem::take(&mut word));
        }
    }
    if !word.is_empty() {
        result.push(word);
    }
    result
}

const STOP: &str = "a an the of to for from in on at by and or as with is was were are be been being have has had do does did which what who where when how whose whom that this these those it its he she they their his her de du des la le les un une et ou que qui est sont dans sur au aux par pour avec en ce cette ces il elle ils elles son sa ses a ont etait";
const MONTH: &str = "january february march april may june july august september october november december janvier fevrier mars avril mai juin juillet aout septembre octobre novembre decembre";
const PRONOUN: &str = "he she it they his her their its this these that those il elle ils elles son sa ses ce cette ces";
fn contains(list: &str, v: &str) -> bool {
    list.split_whitespace().any(|x| x == v)
}
fn content(ts: &[String]) -> Vec<String> {
    ts.iter()
        .filter(|t| !contains(STOP, t))
        .map(|t| {
            let n = t.chars().count();
            if t.ends_with("ies") && n > 5 {
                return format!("{}y", &t[..t.len() - 3]);
            }
            for suf in ["ing", "ed", "es", "s"] {
                if t.ends_with(suf) && n >= suf.len() + 4 {
                    return t[..t.len() - suf.len()].to_owned();
                }
            }
            t.clone()
        })
        .collect()
}
fn proximity(ts: &[String], q: &HashSet<&str>) -> f64 {
    if q.is_empty() {
        return 0.;
    }
    let m: Vec<_> = ts
        .iter()
        .enumerate()
        .filter(|(_, t)| q.contains(t.as_str()))
        .collect();
    let distinct = m
        .iter()
        .map(|(_, t)| t.as_str())
        .collect::<HashSet<_>>()
        .len();
    if distinct <= 1 {
        return distinct as f64 / q.len() as f64;
    }
    let mut counts = HashMap::new();
    let mut left = 0;
    let mut span = ts.len() + 1;

    for (j, t) in &m {
        *counts.entry(t.as_str()).or_insert(0usize) += 1;
        while counts.len() == distinct {
            span = span.min(j - m[left].0 + 1);
            let key = m[left].1.as_str();
            let count = counts.get_mut(key).unwrap();
            *count -= 1;
            if *count == 0 {
                counts.remove(key);
            }
            left += 1;
        }
    }
    distinct as f64 / q.len() as f64 * distinct as f64 / span as f64
}
fn features(
    query: &str,
    title: &str,
    texts: &[&str],
    positions: &[usize],
    cfg: &Config,
) -> Vec<[f32; 30]> {
    let rawq = tokens(query);
    let rawtitle = tokens(title);
    let qc = content(&rawq);
    let tc = content(&rawtitle);
    let q: HashSet<_> = qc.iter().map(String::as_str).collect();
    let titlewords: HashSet<_> = tc.iter().map(String::as_str).collect();
    let intent: HashSet<_> = q.difference(&titlewords).copied().collect();
    let unseen = (1. + (cfg.n_training_sentences as f64 + 0.5) / 0.5).ln();
    let w = |s: &str| cfg.idf.get(s).copied().unwrap_or(unseen);
    let cov = |ss: &HashSet<&str>, qs: &HashSet<&str>| {
        if qs.is_empty() {
            0.
        } else {
            qs.intersection(ss).map(|s| w(s)).sum::<f64>() / qs.iter().map(|s| w(s)).sum::<f64>()
        }
    };
    let raw: Vec<_> = texts.iter().map(|s| tokens(s)).collect();
    let parsed: Vec<_> = raw.iter().map(|s| content(s)).collect();
    let sets: Vec<HashSet<&str>> = parsed
        .iter()
        .map(|s| s.iter().map(String::as_str).collect())
        .collect();
    let empty = HashSet::new();
    let qi = |ws: &str| rawq.iter().any(|t| contains(ws, t));
    let num = |s: &str| s.chars().any(|c| c.is_numeric());
    texts
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let ts = &parsed[i];
            let ss = &sets[i];
            let pos = positions[i];
            let count = |key: &str| ts.iter().filter(|t| t.as_str() == key).count() as f64;
            let bm = |qs: &HashSet<&str>| {
                qs.iter()
                    .map(|k| {
                        let c = count(k);
                        w(k) * c * 2.2
                            / (c + 1.2
                                * (0.25
                                    + 0.75 * ts.len() as f64
                                        / cfg.mean_training_content_words.max(1.)))
                    })
                    .sum::<f64>()
            };
            let prev = if i > 0 && positions[i - 1] + 1 == pos {
                &sets[i - 1]
            } else {
                &empty
            };
            let next = if i + 1 < texts.len() && positions[i + 1] == pos + 1 {
                &sets[i + 1]
            } else {
                &empty
            };
            let words: Vec<_> = text
                .split(|c: char| !c.is_alphanumeric())
                .filter(|s| !s.is_empty())
                .collect();
            let capital = words
                .iter()
                .filter(|s| s.chars().next().is_some_and(char::is_uppercase))
                .count() as f64
                / words.len().max(1) as f64;
            let year = raw[i].iter().any(|s| {
                s.len() == 4 && s.parse::<u32>().is_ok_and(|v| (1000..=2099).contains(&v))
            });
            let phrase =
                !rawtitle.is_empty() && raw[i].windows(rawtitle.len()).any(|x| x == rawtitle);
            let b = |v: bool| if v { 1. } else { 0. };
            [
                bm(&q),
                bm(&intent),
                cov(ss, &q),
                cov(ss, &intent),
                cov(ss, &titlewords),
                b(phrase),
                proximity(ts, &q),
                proximity(ts, &intent),
                cov(prev, &q),
                cov(next, &q),
                cov(prev, &titlewords),
                cov(next, &titlewords),
                (raw[i].len() as f64).ln_1p(),
                (text.chars().count() as f64).ln_1p(),
                (pos as f64).ln_1p(),
                pos as f64 / positions.last().copied().unwrap_or(1).max(1) as f64,
                b(pos == 0),
                b(num(text)),
                b(year),
                raw[i].iter().filter(|s| num(s)).count() as f64 / raw[i].len().max(1) as f64,
                b(raw[i].iter().any(|s| contains(MONTH, s))),
                capital,
                b(raw[i].first().is_some_and(|s| contains(PRONOUN, s))),
                b(qi("when birthday date year quand datee")),
                b(qi("where location place ou lieu")),
                b(qi("who person qui")),
                b(qi("what which quoi quel quelle")),
                b(num(query)),
                intent.len() as f64,
                (rawtitle.len() as f64).ln_1p(),
            ]
            .map(|x| x as f32)
        })
        .collect()
}

// Remove only well-formed references and simple visible wiki link labels.
// Templates, tables, HTML, files and unbalanced syntax are not rendered.
fn visible(line: &str) -> Option<String> {
    let mut text = String::new();
    let mut tail = line;
    while !tail.is_empty() {
        if let Some(rest) = tail.strip_prefix("<ref") {
            let e = rest.find('>')?;
            if rest[..e].trim_end().ends_with('/') {
                tail = &rest[e + 1..];
            } else {
                let close = rest[e + 1..].find("</ref>")?;
                tail = &rest[e + 1 + close + 6..];
            }
        } else if let Some(rest) = tail.strip_prefix("[[") {
            let end = rest.find("]]")?;
            let link = &rest[..end];
            if link.contains(['[', ']', '{', '}', '<', '>'])
                || link.split('|').next()?.contains(':')
            {
                return None;
            }
            text.push_str(link.rsplit('|').next()?);
            tail = &rest[end + 2..];
        } else if tail.starts_with("''") {
            tail = tail.trim_start_matches('\'');
        } else {
            let c = tail.chars().next()?;
            if matches!(c, '{' | '}' | '[' | ']' | '<' | '>' | '|' | '&') {
                return None;
            }
            text.push(c);
            tail = &tail[c.len_utf8()..];
        }
    }
    let cleaned = text.split_whitespace().collect::<Vec<_>>().join(" ");
    (cleaned.chars().count() >= 35 && cleaned.split_whitespace().count() >= 7).then_some(cleaned)
}
struct Candidate {
    text: String,
    start: usize,
    end: usize,
    pos: usize,
    lex: f64,
}
// Split long visible paragraphs into contiguous sentence-sized passage windows.
// Each window still points at the complete containing raw source paragraph.
fn windows(mut text: &str) -> Vec<&str> {
    let mut result = Vec::new();
    // The 401st scalar begins immediately after the maximum 400-character
    // prefix. Only choose break points inside that prefix, never at a
    // punctuation mark whose UTF-8 end lies beyond the boundary.
    while let Some((boundary, _)) = text.char_indices().nth(400) {
        let prefix = &text[..boundary];
        let sentence_end = prefix.char_indices().rev().find_map(|(i, c)| {
            let end = i + c.len_utf8();
            (end > 100 && matches!(c, '.' | '!' | '?') && text[end..].starts_with(' '))
                .then_some(end)
        });
        let cut = sentence_end
            .or_else(|| prefix.rfind(' ').filter(|&i| i > 0))
            .unwrap_or(boundary);
        let window = text[..cut].trim();

        if !window.is_empty() {
            result.push(window);
        }

        text = text[cut..].trim_start();
    }

    if !text.trim().is_empty() {
        result.push(text.trim());
    }

    result
}

fn candidates(query: &str, title: &str, raw: &str) -> Vec<Candidate> {
    let titlewords: HashSet<_> = content(&tokens(title)).into_iter().collect();
    let q: HashSet<_> = content(&tokens(query)).into_iter().collect();
    let intent: HashSet<_> = q.difference(&titlewords).cloned().collect();
    let mut output = Vec::new();
    let mut offset = 0;
    let mut depth = 0i32;
    let mut comment = false;
    let mut block: Option<&str> = None;
    let mut pos = 0;
    // Never scan arbitrary large source bodies for snippets.
    for line in raw.split_inclusive('\n') {
        if offset >= 1024 * 1024 {
            break;
        }
        let start = offset;
        offset += line.len();
        let safe = depth == 0 && !comment && block.is_none();
        // A paragraph inside a multiline reference/HTML block is not visible
        // article prose, even when that line alone looks harmless.
        let lower = line.to_ascii_lowercase();
        if let Some(tag) = block {
            if lower.contains(&format!("</{tag}>")) {
                block = None;
            }
        } else {
            for tag in [
                "ref",
                "gallery",
                "math",
                "pre",
                "nowiki",
                "syntaxhighlight",
                "poem",
                "timeline",
                "table",
                "code",
                "score",
                "imagemap",
            ] {
                if let Some(i) = lower.find(&format!("<{tag}")) {
                    let suffix = &lower[i..];
                    let closes = suffix.contains(&format!("</{tag}>"))
                        || suffix
                            .split_once('>')
                            .is_some_and(|(head, _)| head.trim_end().ends_with('/'));
                    if !closes {
                        block = Some(tag);
                        break;
                    }
                }
            }
        }
        let bytes = line.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            let s = &bytes[i..];
            if comment {
                if s.starts_with(b"-->") {
                    comment = false;
                    i += 3;
                } else {
                    i += 1;
                }
                continue;
            }
            if s.starts_with(b"<!--") {
                comment = true;
                i += 4;
            } else if s.starts_with(b"{{") || s.starts_with(b"{|") {
                depth += 1;
                i += 2;
            } else if s.starts_with(b"}}") || s.starts_with(b"|}") {
                depth = (depth - 1).max(0);
                i += 2;
            } else {
                i += 1;
            }
        }
        let l = line.trim();
        if !safe
            || depth != 0
            || comment
            || block.is_some()
            || l.starts_with(['=', '*', '#', ':', ';', '|', '!', '{', '[', '<'])
            || l.len() > 24000
        {
            continue;
        }
        let Some(text) = visible(l) else { continue };
        // Pick short contiguous display spans; a long paragraph is represented
        // by its strongest sentence windows, not a fabricated combined answer.
        for chunk in windows(&text) {
            if chunk.chars().count() < 35 || chunk.split_whitespace().count() < 7 {
                continue;
            }
            let ts: HashSet<_> = content(&tokens(chunk)).into_iter().collect();
            let overlap = q.intersection(&ts).count() as f64;
            let specific = intent.intersection(&ts).count() as f64;
            let lex = overlap + 2. * specific + 0.15 / (1. + pos as f64);
            output.push(Candidate {
                text: chunk.to_owned(),
                start,
                end: offset,
                pos,
                lex,
            });
            pos += 1;
        }
        if output.len() > 1024 {
            break;
        }
    }
    // Preserve lead candidate and highest lexical windows, then source order.
    if output.len() > 64 {
        let lead = output.remove(0);
        output.sort_by(|a, b| b.lex.total_cmp(&a.lex).then(a.pos.cmp(&b.pos)));
        output.truncate(63);
        output.push(lead);
        output.sort_by_key(|a| a.pos);
    }
    output
}

pub(super) fn extract(
    query: &str,
    doc: &Document,
    mode: SnippetMode,
    model: Option<&SnippetModel>,
) -> Option<Snippet> {
    // The dump cannot establish current values. Avoid implying freshness for
    // queries that explicitly ask for present-day or latest facts.
    if tokens(query).iter().any(|t| {
        contains(
            "current currently latest today now actuellement aujourd'hui recent dernier derniere",
            t,
        )
    }) {
        return None;
    }
    let rows = candidates(query, &doc.title, &doc.text);
    if rows.is_empty() {
        return None;
    }
    let (scores, method) = if mode == SnippetMode::Learned {
        if let Some(m) = model {
            let texts: Vec<_> = rows.iter().map(|r| r.text.as_str()).collect();
            let pos: Vec<_> = rows.iter().map(|r| r.pos).collect();
            (m.score(query, &doc.title, &texts, &pos), "miracl_passage")
        } else {
            (rows.iter().map(|r| r.lex).collect(), "lexical")
        }
    } else {
        (rows.iter().map(|r| r.lex).collect(), "lexical")
    };
    let idx = (0..rows.len()).max_by(|&a, &b| scores[a].total_cmp(&scores[b]).then(b.cmp(&a)))?;
    let r = &rows[idx];
    let mut text = r.text.clone();
    let mut truncated = false;
    if let Some((i, _)) = text.char_indices().nth(400) {
        let cut = text[..i].rfind(' ').unwrap_or(i);
        text.truncate(cut);
        truncated = true;
    }
    Some(Snippet {
        text,
        source_start: r.start,
        source_end: r.end,
        revision_id: doc.metadata.revision_id,
        method,
        score: scores[idx],
        candidates: rows.len(),
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn visible_and_safe() {
        assert_eq!(
            visible("This is a reasonably long [[Paris|city]] in France.<ref>a</ref>"),
            Some("This is a reasonably long city in France.".into())
        );
        assert!(visible("The city had {{population}} people in 2022.").is_none());
        assert!(visible("The city [[File:bad.jpg|image]] is large.").is_none());
        let doc=Document{id:1,title:"City".into(),url:"".into(),text:"{{Infobox\n| hidden data that must never be displayed\n}}\nThis is a reasonably long city located in France.\nIt has another passage with several words.".into(),metadata:Default::default()};
        let s = extract("city France", &doc, SnippetMode::Lexical, None).unwrap();
        assert!(s.text.contains("France"));
        assert!(!s.text.contains("hidden"));
        assert!(doc.text[s.source_start..s.source_end].contains("France"));
    }
    #[test]
    fn python_feature_and_tree_parity() {
        let dir =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../experiments/article-snippets-v1");
        let m = SnippetModel::open(&dir).unwrap().unwrap();
        let fixture: serde_json::Value =
            serde_json::from_reader(File::open(dir.join("parity.json")).unwrap()).unwrap();
        for r in fixture.as_array().unwrap() {
            let texts: Vec<_> = r["texts"]
                .as_array()
                .unwrap()
                .iter()
                .map(|x| x.as_str().unwrap())
                .collect();
            let positions: Vec<_> = (0..texts.len()).collect();
            let query = r["query"].as_str().unwrap();
            let title = r["title"].as_str().unwrap();
            let f = features(query, title, &texts, &positions, &m.config);
            for (x, y) in f.iter().zip(r["features"].as_array().unwrap()) {
                for (i, (a, b)) in x.iter().zip(y.as_array().unwrap()).enumerate() {
                    assert!(
                        (*a as f64 - b.as_f64().unwrap()).abs() < 1e-5,
                        "feature {i}: {a} != {b}"
                    );
                }
            }
            for (a, b) in m
                .score(query, title, &texts, &positions)
                .iter()
                .zip(r["scores"].as_array().unwrap())
            {
                assert!((a - b.as_f64().unwrap()).abs() < 1e-9);
            }
        }
    }
}

#[cfg(test)]
mod window_boundary_tests {
    use super::windows;

    #[test]
    fn punctuation_at_the_401st_scalar_and_unicode_are_safe() {
        let text = format!("{}! {}", "a".repeat(400), "é".repeat(420));
        let pieces = windows(&text);
        assert!(!pieces.is_empty());
        assert!(
            pieces
                .iter()
                .all(|s| !s.is_empty() && s.chars().count() <= 400)
        );
        assert_eq!(
            pieces
                .concat()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
            text.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        );
    }

    #[test]
    fn split_preserves_visible_characters_at_sentence_boundaries() {
        let text = format!(
            "{} {}? {} {}",
            "mot ".repeat(70),
            "é".repeat(130),
            "a".repeat(400),
            "b".repeat(50)
        );
        let pieces = windows(&text);
        assert!(
            pieces
                .iter()
                .all(|s| !s.is_empty() && s.chars().count() <= 400)
        );
        assert_eq!(
            pieces
                .concat()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>(),
            text.chars()
                .filter(|c| !c.is_whitespace())
                .collect::<String>()
        );
    }
}
