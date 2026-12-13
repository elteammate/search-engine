//! L0 postings. Term frequencies cover each entire analyzed field. Coordinates
//! are the first few **zero-based token offsets** in that field, never a phrase test.
use super::invalid;
use crate::{Document, Term, tokenizer};
use serde::Serialize;
use std::{collections::HashMap, io};

pub const POSITION_CAP: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Field {
    pub tf: u32,
    first: [u32; POSITION_CAP],
}

impl Field {
    fn record(&mut self, at: u32) {
        if let Some(p) = self.first.get_mut(self.tf as usize) {
            *p = at;
        }
        self.tf += 1;
    }

    pub fn positions(&self) -> &[u32] {
        &self.first[..(self.tf as usize).min(POSITION_CAP)]
    }

    fn encode(self, out: &mut Vec<u8>) {
        let mut previous = 0;
        for &p in self.positions() {
            put(out, p - previous);
            previous = p;
        }
    }

    #[inline(always)]
    fn decode(tf: u32, input: &mut &[u8]) -> io::Result<Self> {
        let mut field = Self {
            tf,
            ..Default::default()
        };
        let mut previous = 0u32;
        for (i, slot) in field.first.iter_mut().take(tf as usize).enumerate() {
            let delta = take_position(input)?;
            if i > 0 && delta == 0 {
                return Err(invalid("non-increasing coordinates"));
            }
            previous = previous
                .checked_add(delta)
                .ok_or_else(|| invalid("coordinate overflow"))?;
            *slot = previous;
        }
        Ok(field)
    }
}

impl Serialize for Field {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut f = s.serialize_struct("Field", 2)?;
        f.serialize_field("tf", &self.tf)?;
        f.serialize_field("first", self.positions())?;
        f.end()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Coordinates {
    pub title: Field,
    pub body: Field,
}

pub(super) fn analyze(document: &Document, terms: &mut HashMap<Term, Coordinates>) -> [u32; 2] {
    terms.clear();
    let mut lengths = [0; 2];
    for (f, text) in [&document.title, &document.text].into_iter().enumerate() {
        for term in tokenizer::tokenize(text) {
            let hit = terms.entry(term).or_default();
            let field = if f == 0 {
                &mut hit.title
            } else {
                &mut hit.body
            };
            field.record(lengths[f]);
            lengths[f] += 1;
        }
    }
    lengths
}

impl Coordinates {
    pub(super) fn encode(self, out: &mut Vec<u8>) {
        // Source records are bounded to 16 MiB. Even the body tf shifted
        // by one bit is safely inside u32.
        put(out, self.body.tf * 2 + u32::from(self.title.tf != 0));
        if self.title.tf != 0 {
            put(out, self.title.tf);
            self.title.encode(out);
        }
        self.body.encode(out);
    }

    #[inline(always)]
    pub(super) fn decode(input: &mut &[u8]) -> io::Result<Self> {
        let code = take(input)?;
        if code == 0 {
            return Err(invalid("empty coordinate posting"));
        }
        let title = if code & 1 == 0 {
            Field::default()
        } else {
            let tf = take(input)?;
            if tf == 0 {
                return Err(invalid("empty title frequency"));
            }
            Field::decode(tf, input)?
        };
        Ok(Self {
            title,
            body: Field::decode(code >> 1, input)?,
        })
    }
}

pub(super) fn put(out: &mut Vec<u8>, mut n: u32) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

// The first few token gaps are usually one or two bytes. If either
// byte ends the integer, consume exactly one or two without branching
// on the length. Fall back for longer gaps and the end of a list.
#[inline(always)]
fn take_position(input: &mut &[u8]) -> io::Result<u32> {
    if let [a, b, ..] = **input
        && a & b & 128 == 0
    {
        let more = a >> 7;
        *input = &input[1 + more as usize..];
        return Ok(u32::from(a & 127) | ((u32::from(b) * u32::from(more)) << 7));
    }
    take(input)
}

#[inline]
pub(super) fn take(input: &mut &[u8]) -> io::Result<u32> {
    let mut n = 0;
    for shift in [0, 7, 14, 21, 28] {
        let Some((&b, rest)) = input.split_first() else {
            return Err(invalid("truncated coordinate stream"));
        };
        *input = rest;
        if shift == 28 && b >= 16 {
            return Err(invalid("coordinate varint overflow"));
        }
        n |= u32::from(b & 127) << shift;
        if b < 128 {
            return Ok(n);
        }
    }
    Err(invalid("invalid coordinate varint"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_gap_decoder_preserves_every_two_byte_prefix_and_remainder() {
        for prefix in 0..=u16::MAX {
            let [a, b] = prefix.to_le_bytes();
            let bytes = [a, b, 0x81, 0x80, 0x0f, 42];
            for len in [1, 2, bytes.len()] {
                let mut slow = &bytes[..len];
                let mut fast = slow;
                assert_eq!(
                    take(&mut slow).map_err(|e| e.kind()),
                    take_position(&mut fast).map_err(|e| e.kind())
                );
                assert_eq!(slow, fast);
            }
        }
    }

    #[test]
    fn full_frequencies_and_early_positions_match_real_analyzer() {
        let d = Document {
            id: 9,
            title: "Cafe\u{301} x CAFÉ café café café".into(),
            text: format!(
                "１ Café x café {}{}",
                "y ".repeat(300),
                "café ".repeat(1000)
            ),
            url: String::new(),
            metadata: Default::default(),
        };
        let mut terms = HashMap::new();
        assert_eq!(analyze(&d, &mut terms), [6, 1304]);
        let hit = terms["café"];
        assert_eq!(hit.title.tf, 5);
        assert_eq!(hit.title.positions(), [0, 2, 3]);
        assert_eq!(hit.body.tf, 1002);
        assert_eq!(hit.body.positions(), [1, 3, 304]);
        for (term, hit) in &terms {
            let mut bytes = Vec::new();
            hit.encode(&mut bytes);
            let mut cursor = bytes.as_slice();
            assert_eq!(*hit, Coordinates::decode(&mut cursor).unwrap());
            assert!(cursor.is_empty());
            for (s, f) in [(&d.title, hit.title), (&d.text, hit.body)] {
                let positions: Vec<_> = tokenizer::tokenize(s)
                    .enumerate()
                    .filter(|(_, t)| t == term)
                    .map(|(p, _)| p as u32)
                    .collect();
                assert_eq!(f.tf as usize, positions.len());
                assert_eq!(
                    f.positions(),
                    &positions[..positions.len().min(POSITION_CAP)]
                );
            }
        }
    }

    #[test]
    fn rejects_damaged_coordinates() {
        for bad in [
            &[][..],
            &[0],
            &[1, 0],
            &[2, 128],
            &[4, 0, 0],
            &[2, 255, 255, 255, 255, 16],
        ] {
            assert!(Coordinates::decode(&mut &bad[..]).is_err(), "{bad:?}");
        }
        let mut bytes = Vec::new();
        for value in [0, 127, 128, 16384, u32::MAX] {
            put(&mut bytes, value);
        }
        let mut input = &bytes[..];
        for value in [0, 127, 128, 16384, u32::MAX] {
            assert_eq!(take(&mut input).unwrap(), value);
        }
        assert!(input.is_empty());
    }
}
