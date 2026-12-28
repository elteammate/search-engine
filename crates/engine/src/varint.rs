//! Unsigned LEB128 for passage and article postings.
use std::io;

pub(crate) fn put(out: &mut Vec<u8>, mut n: u32) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}

// Row gaps and frequencies are usually single bytes. Keep that case
// inline in the cursor without expanding the overflow checks there.
#[inline]
pub(crate) fn take(input: &mut &[u8]) -> io::Result<u32> {
    if let [byte @ 0..=127, rest @ ..] = *input {
        *input = rest;
        return Ok(u32::from(*byte));
    }
    decode(input)
}

fn decode(input: &mut &[u8]) -> io::Result<u32> {
    let mut n = 0;
    for shift in [0, 7, 14, 21, 28] {
        let Some((&b, rest)) = input.split_first() else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "short varint"));
        };
        *input = rest;

        if shift == 28 && b >= 16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "varint exceeds u32",
            ));
        }
        n |= u32::from(b & 127) << shift;
        if b < 128 {
            return Ok(n);
        }
    }
    unreachable!("the fifth byte must fit in four bits")
}
