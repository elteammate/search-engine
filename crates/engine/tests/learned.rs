use engine::{
    core::DocId,
    index::{
        block::AdvanceDoc,
        cursor::{Cursor, CursorExt},
        dyn_source::DynPostingSource,
        operators::{AndStrategy, BatchedAnd},
        storage::learned::{Codec, EncodedList, MAX_ID},
    },
};
use std::{
    io,
    task::{Context, Poll, Waker},
};
fn d<T: TryInto<u32>>(v: T) -> DocId
where
    T::Error: std::fmt::Debug,
{
    DocId::new(v.try_into().unwrap()).unwrap()
}
fn drive<T>(f: impl Future<Output = io::Result<T>>) -> T {
    let mut f = std::pin::pin!(f);
    match f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(r) => r.unwrap(),
        Poll::Pending => panic!("resident source suspended"),
    }
}
fn collect(mut c: impl Cursor<D = DocId> + Unpin) -> Vec<DocId> {
    let mut result = Vec::new();
    let mut buf = [None; 37];
    loop {
        let n = drive(c.next_n(&mut buf));
        if n == 0 {
            break;
        }
        result.extend(buf[..n].iter().map(|v| v.unwrap()));
    }
    result
}
#[test]
fn roundtrip_seek_and_intersect() {
    for n in [0, 1, 32, 33, 127, 128, 129, 512, 4096, 100_000] {
        for irregular in [false, true] {
            let mut seed = 42u64;
            let mut value = 1;
            let ids: Vec<_> = (0..n)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    value += if irregular {
                        1 + (seed >> 32) % 10000
                    } else {
                        3
                    };
                    d(value)
                })
                .collect();
            for codec in [Codec::Learned, Codec::Delta] {
                let encoded = EncodedList::encode(&ids, codec).unwrap();
                let bytes = encoded.to_bytes();
                assert_eq!(bytes.len(), encoded.statistics().bytes);
                let loaded = EncodedList::from_bytes(&bytes).unwrap();
                assert_eq!(collect(loaded.cursor()), ids);
                let mut cursor = loaded.cursor();
                let mut pos = 0;
                for target in ids
                    .iter()
                    .step_by(97)
                    .flat_map(|v| [d(v.get() - 1), *v, d(1)])
                {
                    while pos < ids.len() && ids[pos] < target {
                        pos += 1;
                    }
                    let actual = drive(cursor.advance(target));
                    match (actual, ids.get(pos)) {
                        (AdvanceDoc::Found(v), Some(&expected)) => {
                            assert_eq!(v, expected);
                            assert_eq!(v, target);
                        }
                        (AdvanceDoc::NotFound(v), Some(&expected)) => {
                            assert_eq!(v, expected);
                            assert!(v > target);
                        }
                        (AdvanceDoc::End, None) => (),
                        _ => panic!("bad seek"),
                    }
                    assert_eq!(drive(cursor.peek()), ids.get(pos).copied());
                    assert_eq!(drive(cursor.peek()), ids.get(pos).copied());
                }
                let sparse: Vec<_> = ids.iter().step_by(13).copied().collect();
                let other = EncodedList::encode(&sparse, codec).unwrap();
                for strategy in [AndStrategy::LeftFirst, AndStrategy::RightFirst] {
                    assert_eq!(
                        collect(BatchedAnd::with_strategy(
                            loaded.cursor(),
                            other.cursor(),
                            strategy
                        )),
                        sparse
                    );
                }
            }
        }
    }
}
#[test]
fn bounds_and_corruption() {
    for codec in [Codec::Learned, Codec::Delta] {
        for ids in [vec![d(2), d(1)], vec![d(1), d(1)]] {
            assert!(EncodedList::encode(&ids, codec).is_err());
        }
        let ids: Vec<_> = (0..1000).map(|i| d(MAX_ID - 1000 + i)).collect();
        let bytes = EncodedList::encode(&ids, codec).unwrap().to_bytes();
        assert_eq!(
            collect(EncodedList::from_bytes(&bytes).unwrap().cursor()),
            ids
        );
        for len in [0, 8, 31, 32, 100, bytes.len() - 1] {
            assert!(EncodedList::from_bytes(&bytes[..len]).is_err());
        }
        for offset in 0..bytes.len() {
            let mut mutated = bytes.clone();
            mutated[offset] ^= 255;
            // Some mutations describe another valid list; none may panic.
            let _ = EncodedList::from_bytes(&mutated);
        }
    }
}
#[test]
fn dense_runs_have_zero_residuals_and_short_lists_share_space() {
    let ids: Vec<_> = (1..=100_000).map(d).collect();
    let list = EncodedList::encode(&ids, Codec::Learned).unwrap();
    assert_eq!(list.statistics().zero_bit_documents, ids.len());
    assert_eq!(list.statistics().pages, 1);
    assert_eq!(
        EncodedList::encode(&ids[..3], Codec::Learned)
            .unwrap()
            .to_bytes()
            .len(),
        32 + 3 * 4
    );
}

#[test]
fn wide_residuals_and_partial_cached_reads() {
    for gap_bits in [16, 20] {
        let mut value = 1;
        let mut seed = 123u64;
        let ids: Vec<_> = (0..2048)
            .map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                value += 1 + ((seed >> 16) & ((1u64 << gap_bits) - 1));
                d(value)
            })
            .collect();
        for codec in [Codec::Learned, Codec::Delta] {
            let bytes = EncodedList::encode(&ids, codec).unwrap().to_bytes();
            let list = EncodedList::from_bytes(&bytes).unwrap();
            assert_eq!(collect(list.cursor()), ids);
            let mut cursor = list.cursor();
            let mut position = 0;
            for size in [1, 127, 3, 128, 129, 256, 257] {
                position = (position + 11).min(ids.len() - 1);
                assert!(
                    matches!(drive(cursor.advance(ids[position])),AdvanceDoc::Found(v) if v==ids[position])
                );
                assert_eq!(drive(cursor.peek()), Some(ids[position]));
                let mut out = vec![Some(d(MAX_ID)); size];
                let n = drive(cursor.next_n(&mut out));
                assert_eq!(
                    out[..n].iter().map(|v| v.unwrap()).collect::<Vec<_>>(),
                    ids[position..position + n]
                );
                assert!(out[n..].iter().all(|&v| v == Some(d(MAX_ID))));
                position += n;
            }
            assert_eq!(collect(cursor), ids[position..]);
        }
    }
}

#[test]
fn compressed_batch_seeks_match_scalar_across_tiles_and_pages() {
    for codec in [Codec::Learned, Codec::Delta] {
        for count in [3, 33, 129, 9000] {
            let ids: Vec<_> = (1..=count).map(|i| d(i * i + i + 1)).collect();
            let list = EncodedList::encode(&ids, codec).unwrap();
            let targets: Vec<_> = ids
                .iter()
                .flat_map(|id| [d(id.get() - 1), *id, *id, d(1)])
                .chain([DocId::MAX, DocId::MIN])
                .collect();
            let mut scalar = list.cursor();
            let mut batch = list.cursor();
            for chunk in targets.chunks(257) {
                let mut out: Vec<_> = (0..chunk.len() + 1).map(|_| None).collect();
                let n = drive(batch.advance_batch(chunk, &mut out));
                assert_eq!(n, chunk.len());
                for (&target, actual) in chunk.iter().zip(&out) {
                    let key = |v: &AdvanceDoc<DocId>| match v {
                        AdvanceDoc::Found(id) => (0, Some(*id)),
                        AdvanceDoc::NotFound(id) => (1, Some(*id)),
                        AdvanceDoc::End => (2, None),
                    };
                    assert_eq!(
                        key(actual.as_ref().unwrap()),
                        key(&drive(scalar.advance(target)))
                    );
                }
                assert!(out[n].is_none());
                assert_eq!(drive(batch.peek()), drive(scalar.peek()));
            }
        }
    }
}

#[test]
fn full_u32_delta_lane_and_padded_tail() {
    let ids: Vec<_> = (1..=128).map(d).chain([DocId::MAX]).collect();
    for codec in [Codec::Learned, Codec::Delta] {
        let list = EncodedList::encode(&ids, codec).unwrap();
        let list = EncodedList::from_bytes(&list.to_bytes()).unwrap();
        assert_eq!(collect(list.cursor()), ids);
    }
}

#[test]
fn cached_seeks_report_exact_skips_and_leave_the_hit_unread() {
    use engine::index::{
        block::{PostingBlock, PostingBlockIter},
        source::{PostingIter, PostingSource},
    };

    let ids: Vec<_> = (1..=281).map(|i| d(3 * i + i % 2)).collect();
    for codec in [Codec::Learned, Codec::Delta] {
        let list = EncodedList::encode(&ids, codec).unwrap();
        let mut blocks = list.posting_iter();
        let block = drive(blocks.next_block()).unwrap();
        assert_eq!(block.len(), ids.len() as u64);
        let mut cursor = block.iter();
        let mut position = 0;
        for i in [0, 7, 126, 127, 128, 132, 254, 256, 280] {
            for target in [d(ids[i].get() - 1), ids[i], DocId::MIN] {
                let expected = position.max(ids.partition_point(|&id| id < target));
                let step = cursor.advance(target);
                assert_eq!(step.skipped, (expected - position) as u64);
                position = expected;
                assert_eq!(cursor.peek(), Some(ids[position]));
                assert_eq!(cursor.document_offset(), position as u64);
            }
        }
        let end = cursor.advance(DocId::MAX);
        assert_eq!(end.skipped, 1);
        assert!(matches!(end.result, AdvanceDoc::End));
        assert_eq!(cursor.advance(DocId::MIN).skipped, 0);
    }
}
