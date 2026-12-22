//! Test-only Q framing. CDLAP remains unchanged.
use super::{Backup, PIECE, STRIPE_BYTES, record_hash};
use sha2::Digest;

const MARKER: &[u8; 8] = b"Q-TRIAL!";

fn append(stream: &mut Vec<u8>, record: &Backup) {
    stream.extend_from_slice(MARKER);
    stream.extend_from_slice(&(record.stripe as u64).to_le_bytes());
    stream.extend_from_slice(&record.length.to_le_bytes());
    stream.extend_from_slice(record.hashes.as_flattened());
    stream.extend_from_slice(&record.q);
    stream.extend_from_slice(&record.checksum);
}

fn candidate<'a>(
    bytes: &'a [u8],
    archive_len: usize,
    expected: &[u8; 32],
) -> Option<(Backup, &'a [u8])> {
    let (number, body) = bytes.split_first_chunk::<8>()?;
    let stripe = usize::try_from(u64::from_le_bytes(*number)).ok()?;
    // Bound every slice using the archive size, even for a false marker.
    let start = stripe.checked_mul(STRIPE_BYTES)?;
    let length = archive_len.checked_sub(start)?.min(STRIPE_BYTES);
    let (stored, payload) = body.split_first_chunk::<8>()?;
    if length == 0 || u64::from_le_bytes(*stored) != length as u64 {
        return None;
    }
    let (hashes, parity) = payload.split_at_checked(length.div_ceil(PIECE) * 32)?;
    let (q, trailer) = parity.split_at_checked(length.min(PIECE))?;
    let (checksum, rest) = trailer.split_first_chunk::<32>()?;
    let digest = record_hash(b'Q', expected, stripe)
        .chain_update(stored)
        .chain_update(hashes)
        .chain_update(q)
        .finalize();
    if digest[..] != *checksum {
        return None;
    }
    let record = Backup {
        stripe,
        length: length as u64,
        hashes: hashes.as_chunks::<32>().0.to_vec(),
        q: q.to_vec(),
        checksum: *checksum,
    };
    Some((record, rest))
}

fn scan(mut bytes: &[u8], archive_len: usize, expected: &[u8; 32]) -> Vec<Backup> {
    let mut records = Vec::new();
    while let Some(pos) = bytes.windows(MARKER.len()).position(|w| w == MARKER) {
        let start = &bytes[pos..];
        if let Some((record, rest)) = candidate(&start[MARKER.len()..], archive_len, expected) {
            records.push(record);
            bytes = rest;
        } else {
            // A deletion can pull the next marker inside the rejected record.
            bytes = &start[1..];
        }
    }
    records
}

pub(super) fn check_shifted_records(
    backups: &[Backup],
    original: &[u8],
    expected: &[u8; 32],
    repair: impl Fn(&[Backup]) -> Option<Vec<u8>>,
) {
    let mut stream = Vec::new();
    append(&mut stream, &backups[0]);
    let middle = stream.len() + PIECE / 2;
    append(&mut stream, &backups[1]);
    append(&mut stream, &backups[2]);
    let read = |bytes: &[u8]| scan(bytes, original.len(), expected);
    assert_eq!(read(&stream).len(), 3);
    println!("Framed Q stream {} bytes", stream.len());

    for insert in [false, true] {
        let mut shifted = stream.clone();
        if insert {
            shifted.insert(middle, 0xff);
        } else {
            shifted.remove(middle);
        }
        let records = read(&shifted);
        assert_eq!(records.iter().map(|r| r.stripe).collect::<Vec<_>>(), [0, 2]);
        assert!(repair(&records).is_some_and(|bytes| bytes == original));
    }

    // Without the first Q record, the damaged XOR leaves no equation.
    stream.remove(PIECE / 2);
    let records = read(&stream);
    assert_eq!(records.iter().map(|r| r.stripe).collect::<Vec<_>>(), [1, 2]);
    assert!(repair(&records).is_none());
}

#[test]
fn false_markers_and_truncated_frames() {
    let expected = [7; 32];
    let mut record = Backup {
        stripe: 0,
        length: 8,
        hashes: vec![[1; 32]],
        q: MARKER.to_vec(),
        checksum: [0; 32],
    };
    record.checksum = record.digest(&expected);
    let mut frame = Vec::new();
    append(&mut frame, &record);
    for end in 0..frame.len() {
        assert!(scan(&frame[..end], 8, &expected).is_empty());
    }
    assert!(scan(&frame, 8, &[0; 32]).is_empty());

    let mut stream = MARKER.to_vec();
    stream.extend_from_slice(&u64::MAX.to_le_bytes());
    stream.extend_from_slice(&frame[..frame.len() - 1]);
    stream.extend_from_slice(&frame);
    let records = scan(&stream, 8, &expected);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].q, MARKER);
}
