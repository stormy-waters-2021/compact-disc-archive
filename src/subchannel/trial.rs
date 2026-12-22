//! Compare equal-sized independent frames. Only temporary P-W buffers are used.
use super::q::Packing;
use anyhow::{Result, ensure};

#[derive(Default)]
pub(super) struct Trial {
    pub plain: u64,
    pub columns: u64,
    pub channels: u64,
    pub bytes: u64,
}

fn compress(bytes: &[u8]) -> Result<(u64, Vec<u8>)> {
    let stored = zstd::bulk::compress(bytes, crate::archive::COMPRESSION_LEVEL)?;
    Ok((
        stored.len() as u64,
        zstd::bulk::decompress(&stored, bytes.len())?,
    ))
}

impl Trial {
    // Group the same byte position across records. This works even when the
    // packing cannot be identified. No assumption about valid Q is needed.
    pub fn measure(&mut self, records: &[u8], packing: Option<Packing>) -> Result<()> {
        let rows = records.len() / 96;
        let (plain, decoded) = compress(records)?;
        ensure!(decoded == records, "P-W trial baseline differs");
        let mut sorted = vec![0; records.len()];
        for (row, record) in records.as_chunks::<96>().0.iter().enumerate() {
            for (column, byte) in record.iter().enumerate() {
                sorted[column * rows + row] = *byte;
            }
        }
        let (columns, decoded) = compress(&sorted)?;
        for (row, record) in records.as_chunks::<96>().0.iter().enumerate() {
            for (column, byte) in record.iter().enumerate() {
                ensure!(
                    decoded[column * rows + row] == *byte,
                    "P-W trial transpose differs"
                );
            }
        }
        if let Some(order) = packing {
            let ordered = channel_streams(records, order);
            let (size, decoded) = compress(&ordered)?;
            ensure!(
                restore(&decoded, order) == records,
                "Channel stream trial differs"
            );
            self.channels += size;
        }
        self.bytes += records.len() as u64;
        self.plain += plain;
        self.columns += columns;
        Ok(())
    }
}

// Compare the bit planes described by the AaruFormat CST appendix. A grouped
// SUB already has 12-byte channels, so only its record order needs changing.
fn channel_streams(records: &[u8], packing: Packing) -> Vec<u8> {
    let mut out = Vec::with_capacity(records.len());
    for channel in 0..8 {
        match packing {
            Packing::Channels => {
                for frame in records.as_chunks::<96>().0 {
                    out.extend_from_slice(&frame[channel * 12..][..12]);
                }
            }
            Packing::Symbols => {
                for symbols in records.as_chunks::<8>().0 {
                    let mut byte = 0;
                    for symbol in symbols {
                        byte = (byte << 1) | ((symbol >> (7 - channel)) & 1);
                    }
                    out.push(byte);
                }
            }
        }
    }
    out
}

fn restore(streams: &[u8], packing: Packing) -> Vec<u8> {
    let mut records = vec![0; streams.len()];
    for (channel, stream) in streams.chunks(streams.len() / 8).enumerate() {
        for (i, &byte) in stream.iter().enumerate() {
            match packing {
                Packing::Channels => records[(i / 12) * 96 + channel * 12 + i % 12] = byte,
                Packing::Symbols => {
                    for bit in 0..8 {
                        records[i * 8 + bit] |= ((byte >> (7 - bit)) & 1) << (7 - channel);
                    }
                }
            }
        }
    }
    records
}
