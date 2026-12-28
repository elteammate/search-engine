use super::{
    Coordinates, POSITION_CAP, coordinate, date,
    format::*,
    invalid,
    reader::{Part, PostingList},
};
use crate::{Document, Term, core::DocId, corpus::Documents, tokenizer};
use fst::Streamer;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{self, BufReader, Read},
    path::Path,
};

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Wiki {
    #[serde(rename = "enwiki")]
    En = 0,
    #[serde(rename = "frwiki")]
    Fr = 1,
}

impl Wiki {
    pub(super) fn from_doc(doc: &Document) -> io::Result<Self> {
        match doc.metadata.source_wiki.as_deref() {
            Some("enwiki") => Ok(Self::En),
            Some("frwiki") => Ok(Self::Fr),
            _ => Err(invalid(format!(
                "unknown source wiki for document {}",
                doc.id
            ))),
        }
    }
}

impl Manifest {
    pub fn validate(&self, root: &Path) -> io::Result<()> {
        self.plan.check()?;
        if self.runs.len() != self.plan.runs as usize {
            return Err(invalid("incomplete page directory"));
        }

        let mut docs = 0u64;
        let mut bytes = 0u64;
        let mut postings = 0u64;
        let mut last_id = 0;

        for (i, r) in self.runs.iter().enumerate() {
            if r.number as usize != i
                || u64::from(r.first_row) != docs + 1
                || r.count == 0
                || r.first_id <= last_id
                || r.last_id < r.first_id
                || r.languages[0].checked_add(r.languages[1]) != Some(r.count)
                || r.undated > r.count
            {
                return Err(invalid("missing, duplicate or out-of-order page ranges"));
            }
            docs += u64::from(r.count);
            bytes += r.input_bytes;
            postings += r.postings;
            last_id = r.last_id;
            sized(&name(root, "pages", r.number, "bin"), r.pages_bytes)?;
        }

        if docs != u64::from(self.plan.documents) || bytes != self.plan.input_bytes {
            return Err(invalid("page coverage disagrees with build plan"));
        }

        let mut merged = 0u64;
        let mut previous = "";

        for (i, s) in self.segments.iter().enumerate() {
            if s.number as usize != i
                || s.terms == 0
                || s.first.as_str() <= previous
                || s.last < s.first
            {
                return Err(invalid("invalid term partition"));
            }
            previous = &s.last;
            merged += s.postings;
            sized(&name(root, "segments", s.number, "fst"), s.fst_bytes)?;
            let mut f = sized(&name(root, "segments", s.number, "bin"), s.data_bytes)?;
            magic(&mut f, POST)?;
        }

        if postings != merged {
            return Err(invalid("incomplete merged postings"));
        }

        Ok(())
    }
}

/// Internal row numbers are dense and one-based. The v5 document ID and
/// (wiki, page ID) survive sampling and are always returned to clients.
#[derive(Debug, Serialize)]
pub struct Page {
    pub id: u32,
    pub wiki: Wiki,
    pub source_page_id: u64,
    pub title: Term,
    #[serde(skip)]
    pub(super) day: u32,
    pub lengths: [u32; 2],
}

impl Page {
    pub fn edited_on(&self) -> Option<String> {
        date::format(self.day)
    }
}

fn read_pages(root: &Path, m: &Manifest) -> io::Result<Vec<Page>> {
    let mut pages: Vec<Page> = Vec::with_capacity(m.plan.documents as usize);
    let mut ids = Vec::with_capacity(m.plan.documents as usize);
    let mut buf = Vec::new();

    for r in &m.runs {
        let mut input = BufReader::with_capacity(
            MIB as usize,
            File::open(name(root, "pages", r.number, "bin"))?,
        );
        magic(&mut input, PAGES)?;
        let mut tokens = [0u64; 2];
        let mut langs = [0u32; 2];
        let mut undated = 0;

        for i in 0..r.count {
            let id = u32_in(&mut input)?;
            let mut raw = [0; 9];
            input.read_exact(&mut raw)?;
            let source_page_id = u64::from_le_bytes(raw[..8].try_into().unwrap());
            let wiki = match raw[8] {
                0 => Wiki::En,
                1 => Wiki::Fr,
                _ => return Err(invalid("unknown wiki")),
            };

            let day = u32_in(&mut input)?;
            let lengths = [u32_in(&mut input)?, u32_in(&mut input)?];
            let len = u32_in(&mut input)? as usize;

            if source_page_id == 0
                || len > MAX_TEXT
                || day > 99991231
                || pages.last().is_some_and(|p| p.id >= id)
                || (i == 0 && id != r.first_id)
                || (i + 1 == r.count && id != r.last_id)
            {
                return Err(invalid("bad page identity, order, date or title size"));
            }
            buf.resize(len, 0);
            input.read_exact(&mut buf)?;
            let title = Term::new(std::str::from_utf8(&buf).map_err(io::Error::other)?);
            pages.push(Page {
                id,
                wiki,
                source_page_id,
                title,
                day,
                lengths,
            });
            ids.push((wiki, source_page_id));
            tokens[0] += u64::from(lengths[0]);
            tokens[1] += u64::from(lengths[1]);
            langs[wiki as usize] += 1;
            undated += u32::from(day == 0);
        }

        if input.read(&mut [0; 1])? != 0
            || tokens != r.tokens
            || langs != r.languages
            || undated != r.undated
        {
            return Err(invalid("page run totals differ from manifest"));
        }
    }
    ids.sort_unstable();
    if ids.windows(2).any(|a| a[0] == a[1]) {
        return Err(invalid("duplicate (wiki, page ID) in article snapshot"));
    }

    Ok(pages)
}

#[derive(Debug, Serialize)]
pub struct Info {
    pub version: u32,
    pub analyzer: String,
    pub position_cap: usize,
    pub sampled: bool,
    pub documents: u32,
    pub enwiki: u32,
    pub frwiki: u32,
    pub missing_dates: u32,
    pub terms: u64,
    pub postings: u64,
    pub tokens: [u64; 2],
    pub data_bytes: u64,
    pub dictionary_bytes: u64,
    pub page_bytes: u64,
    pub input_bytes: u64,
}

pub struct ArticleIndex {
    pub(super) info: Info,
    pub(super) pages: Vec<Page>,
    pub(super) english_first: bool,
    pub(super) parts: Vec<Part>,
    pub(super) blocks: Option<super::blocks::Directory>,
    docs: Documents,
}

impl ArticleIndex {
    pub fn open(root: &Path) -> io::Result<Self> {
        let m: Manifest = read_json(&root.join("manifest.json"))?;
        m.validate(root)?;
        let pages = read_pages(root, &m)?;
        let info = Info {
            version: VERSION,
            analyzer: m.plan.source.analyzer.clone(),
            position_cap: POSITION_CAP,
            sampled: m.plan.sample_per_decile > 0,
            documents: m.plan.documents,
            enwiki: m.runs.iter().map(|r| r.languages[0]).sum(),
            frwiki: m.runs.iter().map(|r| r.languages[1]).sum(),
            missing_dates: m.runs.iter().map(|r| r.undated).sum(),
            terms: m.segments.iter().map(|s| u64::from(s.terms)).sum(),
            postings: m.segments.iter().map(|s| s.postings).sum(),
            tokens: std::array::from_fn(|i| m.runs.iter().map(|r| r.tokens[i]).sum()),
            data_bytes: m.segments.iter().map(|s| s.data_bytes).sum(),
            dictionary_bytes: m.segments.iter().map(|s| s.fst_bytes).sum(),
            page_bytes: m.runs.iter().map(|r| r.pages_bytes).sum(),
            input_bytes: m.plan.input_bytes,
        };

        let mut parts = Vec::new();

        for s in m.segments {
            let bytes = fs::read(name(root, "segments", s.number, "fst"))?;
            let lexicon = fst::Map::new(bytes).map_err(io::Error::other)?;
            lexicon.as_fst().verify().map_err(io::Error::other)?;

            if lexicon.len() != s.terms as usize
                || lexicon.get(&s.first) != Some(8)
                || lexicon.get(&s.last).is_none()
            {
                return Err(invalid("term directory does not match manifest"));
            }

            let file = File::open(name(root, "segments", s.number, "bin"))?;
            parts.push(Part {
                meta: s,
                file,
                lexicon,
            });
        }

        let docs = Documents::open(&m.plan.source.path, m.plan.source.count as usize)?;
        let english_first = pages.windows(2).all(|w| w[0].wiki <= w[1].wiki);
        Ok(Self {
            english_first,
            info,
            pages,
            parts,
            blocks: None,
            docs,
        })
    }

    pub fn info(&self) -> &Info {
        &self.info
    }

    pub fn pages(&self) -> &[Page] {
        &self.pages
    }

    pub fn page(&self, id: u32) -> io::Result<&Page> {
        let i = self
            .pages
            .binary_search_by_key(&id, |p| p.id)
            .map_err(|_| io::Error::from(io::ErrorKind::NotFound))?;
        Ok(&self.pages[i])
    }

    pub fn document(&self, id: u32) -> io::Result<Document> {
        let p = self.page(id)?;
        let doc = self
            .docs
            .get(DocId::new(id).ok_or_else(|| invalid("zero document ID"))?)?
            .into_owned();
        if doc.title != p.title
            || doc.metadata.source_page_id != Some(p.source_page_id)
            || Wiki::from_doc(&doc)? != p.wiki
            || date::from_revision(doc.metadata.last_edited_at.as_deref())? != p.day
        {
            return Err(invalid("page differs from bound forward record"));
        }

        Ok(doc)
    }

    pub(super) fn lookup(&self, term: &str) -> io::Result<PostingList> {
        let i = self.parts.partition_point(|s| s.meta.last.as_str() < term);
        if let Some(part) = self.parts.get(i)
            && let Some(offset) = part.lexicon.get(term)
        {
            return PostingList::at(part, offset, self.info.documents);
        }

        Ok(PostingList::default())
    }

    pub fn coordinates(&self, id: u32, word: &str) -> io::Result<Option<Coordinates>> {
        let word = tokenizer::query_term(word).map_err(invalid)?;
        self.term_coordinates(id, &word)
    }

    fn term_coordinates(&self, id: u32, word: &str) -> io::Result<Option<Coordinates>> {
        let row = self
            .pages
            .binary_search_by_key(&id, |p| p.id)
            .map_err(|_| io::Error::from(io::ErrorKind::NotFound))? as u32
            + 1;
        let list = self.lookup(word)?;
        let mut cur = list.cursor();
        Ok((cur.seek(row)? && cur.row == row).then_some(cur.hit))
    }

    /// Compare actual field lengths, frequencies and early positions against
    /// the original records, sampling across the entire row range.
    pub fn audit(&self, samples: usize) -> io::Result<usize> {
        let samples = samples.min(self.pages.len());
        let mut terms = HashMap::new();
        let mut checked = 0;

        for i in 0..samples {
            let page = &self.pages[(2 * i + 1) * self.pages.len() / (2 * samples)];
            let doc = self.document(page.id)?;

            if coordinate::analyze(&doc, &mut terms) != page.lengths {
                return Err(invalid("source field lengths differ"));
            }

            let mut sorted: Vec<_> = terms.iter().collect();
            sorted.sort_unstable_by(|a, b| {
                b.1.title
                    .tf
                    .cmp(&a.1.title.tf)
                    .then(b.1.body.tf.cmp(&a.1.body.tf))
                    .then(a.0.cmp(b.0))
            });
            for (term, expected) in sorted.iter().take(2).chain(sorted.iter().rev().take(1)) {
                if self.term_coordinates(page.id, term)? != Some(**expected) {
                    return Err(invalid(format!("bad coordinates for {} {term}", page.id)));
                }
                checked += 1;
            }
        }

        Ok(checked)
    }

    /// Independently walk all dictionaries, postings and skip tables. Compare
    /// summed term frequencies to the stored field lengths on *each* page.
    pub fn verify_all(&self) -> io::Result<()> {
        let mut totals = vec![[0u32; 2]; self.pages.len()];
        let mut list = PostingList::default();

        for part in &self.parts {
            let mut input = BufReader::with_capacity(4 * MIB as usize, part.file.try_clone()?);
            use std::io::Seek;
            input.rewind()?;
            magic(&mut input, POST)?;
            let mut offset = 8;
            let mut postings = 0u64;
            let mut keys = part.lexicon.stream();

            while let Some((_, at)) = keys.next() {
                if at != offset {
                    return Err(invalid("incorrect posting offset"));
                }
                offset += list.read(&mut input, self.info.documents)?;
                postings += u64::from(list.df);
                let mut cur = list.cursor();

                while cur.next()? {
                    cur.check_skip()?;
                    let i = cur.row as usize - 1;
                    let Some(p) = self.pages.get(i) else {
                        return Err(invalid("posting outside page range"));
                    };

                    for (j, field) in [cur.hit.title, cur.hit.body].into_iter().enumerate() {
                        if field.tf > p.lengths[j] - totals[i][j]
                            || field.positions().last().is_some_and(|&x| x >= p.lengths[j])
                        {
                            return Err(invalid("frequency or position outside field"));
                        }
                        totals[i][j] += field.tf;
                    }
                }
            }

            if postings != part.meta.postings || offset != part.meta.data_bytes {
                return Err(invalid("posting segment totals disagree"));
            }
        }

        if totals
            .iter()
            .zip(&self.pages)
            .any(|(tt, p)| *tt != p.lengths)
        {
            return Err(invalid("field frequencies do not sum to field length"));
        }

        Ok(())
    }
}
