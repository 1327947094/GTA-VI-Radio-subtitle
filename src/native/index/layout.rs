//! Validate the two NPY tables in lockstep without materializing either table.
use super::{Path, Result, SLOTS, array};
use std::io::{BufReader, Read};

const RUNS: usize = 128;
const EDGES: usize = RUNS + 1;
const _: () = assert!(SLOTS.is_multiple_of(RUNS));

// Keep common blocks inline to avoid one heap allocation per 128 hashes.
// Duplicate the end edge so a lookup never touches a second block.
#[allow(clippy::large_enum_variant)]
enum Block {
    Relative { base: u64, edges: [u16; EDGES] },
    Wide(Box<[u64; EDGES]>),
}

impl Block {
    fn validated(offsets: &[u64; EDGES]) -> Self {
        let base = offsets[0];
        if offsets[RUNS] - base <= u64::from(u16::MAX) {
            Self::Relative {
                base,
                edges: offsets.map(|v| (v - base) as u16),
            }
        } else {
            Self::Wide(Box::new(*offsets))
        }
    }

    fn run(&self, i: usize) -> (u64, usize) {
        match self {
            Self::Relative { base, edges } => (
                base + u64::from(edges[i]),
                usize::from(edges[i + 1] - edges[i]),
            ),
            Self::Wide(v) => (v[i], (v[i + 1] - v[i]) as usize),
        }
    }
}

pub(super) struct Layout(Vec<Block>);

impl Layout {
    pub(super) fn open(counts: &Path, offsets: &Path, cap: usize, rows: u64) -> Result<Self> {
        let (counts, cw) = array(counts, SLOTS as u64, &[2, 4])?;
        let (offsets, ow) = array(offsets, SLOTS as u64 + 1, &[4, 8])?;
        Self::read(
            BufReader::new(counts),
            cw,
            BufReader::new(offsets),
            ow,
            cap,
            rows,
            SLOTS / RUNS,
        )
    }

    fn read(
        mut counts: impl Read,
        cw: usize,
        mut offsets: impl Read,
        ow: usize,
        cap: usize,
        rows: u64,
        blocks: usize,
    ) -> Result<Self> {
        let mut first = [0; 8];
        offsets.read_exact(&mut first[..ow])?;
        if first != [0; 8] {
            return Err("invalid first posting offset".into());
        }
        let mut layout = Vec::with_capacity(blocks);
        let mut sizes = [0; RUNS * 4];
        let mut ends = [0; RUNS * 8];
        let mut edges = [0u64; EDGES];
        for _ in 0..blocks {
            counts.read_exact(&mut sizes[..RUNS * cw])?;
            offsets.read_exact(&mut ends[..RUNS * ow])?;
            for i in 0..RUNS {
                let mut size = [0; 4];
                size[..cw].copy_from_slice(&sizes[i * cw..(i + 1) * cw]);
                let count = u32::from_le_bytes(size);
                let mut end = [0; 8];
                end[..ow].copy_from_slice(&ends[i * ow..(i + 1) * ow]);
                let next = u64::from_le_bytes(end);
                let omitted = count as usize > cap && next == edges[i];
                if !omitted && edges[i].checked_add(u64::from(count)) != Some(next) {
                    return Err("invalid posting offsets".into());
                }
                edges[i + 1] = next;
            }
            layout.push(Block::validated(&edges));
            edges[0] = edges[RUNS];
        }
        if edges[RUNS] != rows {
            return Err("invalid final posting offset".into());
        }
        Ok(Self(layout))
    }

    pub(super) fn run(&self, h: usize) -> (u64, usize) {
        self.0[h / RUNS].run(h % RUNS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_runs_preserve_omitted_and_wide_offsets() {
        for cw in [2, 4] {
            for ow in [4, 8] {
                let mut counts = Vec::new();
                let mut offsets = vec![0; ow];
                let mut expected = Vec::new();
                let mut start = 0u64;
                for i in 0..RUNS * 3 {
                    let count: u32 = match i {
                        0 | RUNS => 65535,
                        129 => 1,
                        130..=255 => 0,
                        1..=127 => 999, // omitted
                        _ => (i % 11) as u32,
                    };
                    let size = if count == 999 { 0 } else { count };
                    counts.extend_from_slice(&count.to_le_bytes()[..cw]);
                    expected.push((start, size as usize));
                    start += u64::from(size);
                    offsets.extend_from_slice(&start.to_le_bytes()[..ow]);
                }
                let parse =
                    |bytes: &[u8], total| Layout::read(&counts[..], cw, bytes, ow, 240, total, 3);
                let layout = parse(&offsets, start).unwrap();
                assert!(matches!(layout.0[0], Block::Relative { .. }));
                assert!(matches!(layout.0[1], Block::Wide(_)));
                for (i, run) in expected.into_iter().enumerate() {
                    assert_eq!(layout.run(i), run);
                }
                assert!(parse(&offsets, start + 1).is_err());
                assert!(parse(&offsets[1..], start).is_err());
                offsets[ow * RUNS] ^= 1;
                assert!(parse(&offsets, start).is_err());
            }
        }
        let edges = std::array::from_fn(|i| (1u64 << 32) + i as u64);
        assert_eq!(Block::validated(&edges).run(127), ((1u64 << 32) + 127, 1));
    }
}
