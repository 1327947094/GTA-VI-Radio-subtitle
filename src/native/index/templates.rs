use super::{Catalog, RATE, Result};
use miniz_oxide::{
    DataFormat, MZFlush, MZStatus,
    inflate::stream::{InflateState, inflate},
};
use serde::Deserialize;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Deserialize)]
struct Meta {
    format: String,
    filter: String,
    rate: usize,
    resource_id: String,
    audio_revision: String,
    fingerprint: String,
    tracks: u32,
    max_track: u32,
    packet_bytes: u64,
}
pub(super) struct Templates {
    entries: File,
    base: u64,
    packets: File,
    meta: Meta,
    cached: Option<(i64, Vec<f64>)>,
}
impl Templates {
    pub fn open(path: &Path, catalog: &Catalog, signature: &str) -> Result<Self> {
        let meta: Meta = serde_json::from_reader(std::io::BufReader::new(File::open(path)?))?;
        let prefix = path
            .file_name()
            .and_then(|x| x.to_str())
            .and_then(|s| s.strip_suffix("templates.json"))
            .ok_or("invalid template filename")?;
        let (revision, _) =
            catalog.query(c"SELECT value,0 FROM meta WHERE key='audio_revision'", None)?;
        let (identity, _) = catalog.query(
            c"SELECT value,0 FROM meta WHERE key='reference_identity'",
            None,
        )?;
        let (count, max) = catalog.query(c"SELECT count(*),max(n) FROM tracks", None)?;
        if meta.format != "police-dct-templates-v1"
            || meta.filter != "butter4-300-3500-causal-emphasis09-v1"
            || meta.rate != RATE
            || meta.resource_id != "police_unified"
            || meta.audio_revision != revision
            || identity != "police-unified-source-variants-v1"
            || meta.fingerprint != signature
            || meta.tracks.to_string() != count
            || meta.max_track as f64 != max
        {
            return Err("incompatible police templates".into());
        }
        let mut entries = File::open(path.with_file_name(format!("{prefix}entries.npy")))?;
        let packets = File::open(path.with_file_name(format!("{prefix}packets.bin")))?;
        let mut head = [0; 10];
        entries.read_exact(&mut head)?;
        let mut desc = vec![0; u16::from_le_bytes([head[8], head[9]]) as usize];
        entries.read_exact(&mut desc)?;
        let base = entries.stream_position()?;
        let rows = u64::from(meta.max_track) + 1;
        let expected = format!(
            "{{'descr':[('offset','<u8'),('bytes','<u4')],'fortran_order':False,'shape':({rows},),}}"
        );
        if &head[..8] != b"\x93NUMPY\x01\x00"
            || std::str::from_utf8(&desc)?
                .split_whitespace()
                .collect::<String>()
                != expected
            || entries.metadata()?.len() != base + 12 * rows
            || packets.metadata()?.len() != meta.packet_bytes
        {
            return Err("invalid police template index".into());
        }
        Ok(Self {
            entries,
            packets,
            meta,
            base,
            cached: None,
        })
    }
    pub fn get(&mut self, track: i64, duration: f64) -> Result<&[f64]> {
        if !(1..=i64::from(self.meta.max_track)).contains(&track)
            || !duration.is_finite()
            || duration <= 0.
        {
            return Err("invalid police track".into());
        }
        if self.cached.as_ref().is_none_or(|(id, _)| *id != track) {
            self.entries
                .seek(SeekFrom::Start(self.base + 12 * track as u64))?;
            let mut entry = [0; 12];
            self.entries.read_exact(&mut entry)?;
            let offset = u64::from_le_bytes(entry[..8].try_into()?);
            let len = u32::from_le_bytes(entry[8..].try_into()?) as usize;
            if !(20..=1024 * 1024).contains(&len)
                || offset
                    .checked_add(len as u64)
                    .is_none_or(|n| n > self.meta.packet_bytes)
            {
                return Err("invalid police template offset".into());
            }
            self.packets.seek(SeekFrom::Start(offset))?;
            let mut packet = vec![0; len];
            self.packets.read_exact(&mut packet)?;
            self.cached = Some((
                track,
                decode(&packet, (duration * RATE as f64).ceil() as usize)?,
            ));
        }
        self.cached
            .as_ref()
            .map(|(_, pcm)| pcm.as_slice())
            .ok_or_else(|| "missing police template".into())
    }
}

fn half(bytes: &[u8]) -> Result<f64> {
    let x = u16::from_le_bytes([bytes[0], bytes[1]]);
    let exp = (x >> 10) & 31;
    let frac = f64::from(x & 1023);
    if exp == 31 || (x & 0x8000 != 0 && x != 0x8000) {
        return Err("invalid template scale".into());
    }
    Ok(if exp == 0 {
        frac * 2f64.powi(-24)
    } else {
        (1024. + frac) * 2f64.powi(i32::from(exp) - 25)
    })
}

fn decode(packet: &[u8], samples: usize) -> Result<Vec<f64>> {
    if packet.len() < 20 || &packet[..6] != b"WVT1\0\x04" {
        return Err("invalid waveform header".into());
    }
    let width = u16::from_le_bytes(packet[6..8].try_into()?) as usize;
    let n = u32::from_le_bytes(packet[8..12].try_into()?) as usize;
    let blocks = u32::from_le_bytes(packet[12..16].try_into()?) as usize;
    let keep = u16::from_le_bytes(packet[16..18].try_into()?) as usize;
    if n == 0
        || n > samples.saturating_add(RATE)
        || blocks > 16384
        || packet[18..20] != [4, 0]
        || (width, keep) != if n < 2 * RATE { (176, 176) } else { (352, 2) }
        || blocks != n.div_ceil(width)
    {
        return Err("invalid waveform dimensions".into());
    }
    let positions = if width == keep {
        0
    } else {
        (blocks * keep * 9).div_ceil(8)
    };
    let size = 4 * blocks + positions + blocks * keep / 2;
    let payload = inflate_exact(&packet[20..], size)?;
    decode_blocks(&payload, blocks, width, keep, positions, n)
}
pub(super) fn inflate_exact(data: &[u8], size: usize) -> Result<Vec<u8>> {
    let mut payload = vec![0; size + 1];
    let mut state = InflateState::new_boxed(DataFormat::Zlib);
    let r = inflate(&mut state, data, &mut payload, MZFlush::Finish);
    if r.status != Ok(MZStatus::StreamEnd)
        || r.bytes_written != size
        || r.bytes_consumed != data.len()
    {
        return Err("invalid compressed template payload".into());
    }
    payload.truncate(size);
    Ok(payload)
}
fn decode_blocks(
    payload: &[u8],
    blocks: usize,
    width: usize,
    keep: usize,
    positions: usize,
    n: usize,
) -> Result<Vec<f64>> {
    let mut coeff = vec![0.; blocks * width];
    for b in 0..blocks {
        half(&payload[2 * b..])?;
        let scale = half(&payload[2 * (blocks + b)..])?;
        let mut prev = None;
        for j in 0..keep {
            let i = b * keep + j;
            let k = if positions == 0 {
                j
            } else {
                let bit = 9 * i;
                let p = 4 * blocks + bit / 8;
                (usize::from(u16::from_le_bytes([payload[p], payload[p + 1]])) >> (bit % 8)) & 511
            };
            let q = (payload[4 * blocks + positions + i / 2] >> (4 * (i % 2))) & 15;
            if k >= width || prev.is_some_and(|v| k <= v) || q > 14 {
                return Err("invalid waveform coefficient".into());
            }
            coeff[b * width + k] = (f64::from(q) - 7.) * scale;
            prev = Some(k);
        }
    }
    let mut pcm = vec![0.; coeff.len()];
    // Both disjoint arrays have exactly blocks * width elements.
    if unsafe { crate::waveform::veyra_idct_v1(coeff.as_ptr(), blocks, width, pcm.as_mut_ptr()) }
        != 0
    {
        return Err("waveform decode failed".into());
    }
    pcm.truncate(n);
    Ok(pcm)
}

#[test]
fn bounded_packet_checks_dimensions_coefficients_and_trailing_data() {
    fn packet(q: u8) -> Vec<u8> {
        let mut bytes =
            b"WVT1\x00\x04\xb0\x00\xb0\x00\x00\x00\x01\x00\x00\x00\xb0\x00\x04\x00".to_vec();
        let mut data = vec![0x77; 92];
        data[..4].copy_from_slice(&[0, 0, 0, 0x3c]);
        data[4] = q;
        bytes.extend(miniz_oxide::deflate::compress_to_vec_zlib(&data, 6));
        bytes
    }
    let mut p = packet(0x78);
    let pcm = decode(&p, 176).unwrap();
    assert_eq!(pcm.len(), 176);
    assert!(pcm.iter().all(|x| (x - 1. / 176_f64.sqrt()).abs() < 1e-10));
    assert!(decode(&packet(0x7f), 176).is_err());
    assert!(decode(&p[..p.len() - 1], 176).is_err());
    p.push(0);
    assert!(decode(&p, 176).is_err());
    p[6] = 0;
    assert!(decode(&p, 176).is_err());
}
