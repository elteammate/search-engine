//! Crate-owned SIMD packing in 128-value tiles. Short tails are zero padded.
//! Residuals and decoded IDs use one u32 SIMD plane.
//! BitPacker4x dispatches at runtime and supports unaligned byte buffers.
use bitpacking::{BitPacker, BitPacker4x};
pub(super) const TILE: usize = BitPacker4x::BLOCK_LEN;

pub(super) fn width(value: u64) -> u8 {
    (64 - value.leading_zeros()) as u8
}

pub(super) fn bytes(count: usize, width: u8) -> usize {
    count.div_ceil(TILE) * tile_bytes(width)
}

fn tile_bytes(width: u8) -> usize {
    TILE * width as usize / 8
}

pub(super) fn pack(mut values: impl Iterator<Item = u64>, count: usize, width: u8) -> Vec<u8> {
    let mut packed = vec![0; bytes(count, width)];
    if width == 0 {
        return packed;
    }

    let packer = BitPacker4x::new();
    for tile in 0..count.div_ceil(TILE) {
        let mut low = [0; TILE];
        for i in 0..(count - tile * TILE).min(TILE) {
            let value = values.next().expect("missing residual");
            assert!(value < (1u64 << width));
            low[i] = value as u32;
        }

        let payload = &mut packed[tile * tile_bytes(width)..];
        packer.compress(&low, payload, width);
    }
    packed
}

/// Decode exactly one tile into caller-owned scratch; never allocates.
pub(super) fn unpack(data: &[u8], tile: usize, width: u8, out: &mut [u32; TILE]) {
    if width == 0 {
        out.fill(0);
        return;
    }

    let payload = &data[tile * tile_bytes(width)..];
    let packer = BitPacker4x::new();
    let mut low = [0; TILE];
    let _used = packer.decompress(payload, &mut low, width);
    out.copy_from_slice(&low);
}

/// The stored gap-minus-one sequence starts with zero. The crate integrates it
/// into relative IDs starting at zero. Only used when the live span fits u32.
pub(super) fn delta(data: &[u8], width: u8, base: u32, out: &mut [u32; TILE]) {
    let mut relative = [0; TILE];
    BitPacker4x::new().decompress_strictly_sorted(None, data, &mut relative, width);

    for (v, r) in out.iter_mut().zip(relative) {
        *v = base.wrapping_add(r); // Padded tail lanes are never exposed.
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_widths_and_tile_boundaries() {
        for width in 0..=32 {
            for count in [0, 1, 31, 32, 127, 128, 129, 255, 256, 257] {
                let mask = (1u64 << width) - 1;
                let values: Vec<_> = (0..count)
                    .map(|i| (i as u64).wrapping_mul(0x9e3779b97f4a7c15) & mask)
                    .collect();
                let packed = pack(values.iter().copied(), count, width);

                // Deliberately misalign input by one byte.
                let mut unaligned = vec![0];
                unaligned.extend_from_slice(&packed);

                for tile in 0..count.div_ceil(TILE) {
                    let mut out = [0; TILE];
                    unpack(&unaligned[1..], tile, width, &mut out);
                    let n = (count - tile * TILE).min(TILE);
                    assert_eq!(
                        out[..n].iter().map(|&v| v as u64).collect::<Vec<_>>(),
                        values[tile * TILE..tile * TILE + n]
                    );
                    assert!(out[n..].iter().all(|&v| v == 0));
                }
            }
        }
    }
}
