use super::{Candidate, Catalog, Config, Index, Match, RATE, Result, templates::inflate_exact};
use serde::Deserialize;
use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::Path,
    sync::OnceLock,
};

const SR: f64 = RATE as f64;
const WIDTH: usize = 176;
const GRID: usize = 22;
const HOP: usize = 220;
const STEP: usize = HOP / GRID;
const GUARD: usize = 12;
type Bands = [f64; 16];
#[derive(Deserialize)]
struct Meta {
    format: String,
    rate: usize,
    resource_id: String,
    audio_revision: String,
    fingerprint: String,
    tracks: usize,
    packet_bytes: u64,
}
pub(super) struct Bank {
    entries: Vec<[u32; 3]>,
    packets: File,
}
impl Bank {
    pub fn open(path: &Path, db: &Catalog, signature: &str) -> Result<Self> {
        let meta: Meta = serde_json::from_reader(std::io::BufReader::new(File::open(path)?))?;
        let prefix = path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| s.strip_suffix("templates.json"))
            .ok_or("bad spectral filename")?;
        let (revision, _) =
            db.query(c"SELECT value,0 FROM meta WHERE key='audio_revision'", None)?;
        let (count, _) = db.query(
            c"SELECT count(*),0 FROM tracks WHERE duration>0 AND duration<2",
            None,
        )?;
        if meta.format != "police-short-binary-spectrum-v1"
            || meta.rate != RATE
            || meta.resource_id != "police_unified"
            || meta.audio_revision != revision
            || meta.fingerprint != signature
            || meta.tracks.to_string() != count
            || meta.tracks > 2_000_000
        {
            return Err("incompatible spectral bank".into());
        }
        let packets = File::open(path.with_file_name(format!("{prefix}packets.bin")))?;
        let mut table = File::open(path.with_file_name(format!("{prefix}entries.npy")))?;
        let mut head = [0; 10];
        table.read_exact(&mut head)?;
        let mut desc = vec![0; u16::from_le_bytes([head[8], head[9]]) as usize];
        table.read_exact(&mut desc)?;
        let expected = format!(
            "{{'descr':[('track','<u4'),('offset','<u4'),('bytes','<u4')],'fortran_order':False,'shape':({},),}}",
            meta.tracks
        );
        if &head[..8] != b"\x93NUMPY\x01\x00"
            || std::str::from_utf8(&desc)?
                .split_whitespace()
                .collect::<String>()
                != expected
            || table.metadata()?.len() != table.stream_position()? + 12 * meta.tracks as u64
            || packets.metadata()?.len() != meta.packet_bytes
        {
            return Err("invalid spectral bank size or type".into());
        }
        let mut data = vec![0; 12 * meta.tracks];
        table.read_exact(&mut data)?;
        let mut entries = Vec::with_capacity(meta.tracks);
        let (mut prev, mut end) = (0, 0u64);
        for row in data.as_chunks::<12>().0 {
            let id = u32::from_le_bytes(row[..4].try_into()?);
            let offset = u32::from_le_bytes(row[4..8].try_into()?);
            let len = u32::from_le_bytes(row[8..].try_into()?);
            if id <= prev || offset as u64 != end || !(9..=4096).contains(&len) {
                return Err("invalid spectral entry".into());
            }
            entries.push([id, offset, len]);
            prev = id;
            end += len as u64;
        }
        if end != meta.packet_bytes {
            return Err("incomplete spectral packets".into());
        }
        Ok(Self { entries, packets })
    }
    fn get(&mut self, track: i64) -> Result<Reference> {
        let i = self
            .entries
            .binary_search_by_key(&track, |e| i64::from(e[0]))
            .map_err(|_| "missing short spectral track")?;
        let [_, offset, len] = self.entries[i];
        self.packets.seek(SeekFrom::Start(offset as u64))?;
        let mut packet = vec![0; len as usize];
        self.packets.read_exact(&mut packet)?;
        decode(&packet)
    }
}
impl Index {
    pub(in crate::native) fn spectral(
        &mut self,
        pcm: &[f32],
        seed: &Candidate,
        age: f64,
        c: &Config,
    ) -> Result<Option<Match>> {
        let Some(bank) = &mut self.spectral else {
            return Ok(None);
        };
        let (_, duration) = self.catalog.track(seed.track, true)?;
        let pos = seed.position + age;
        let limit = duration + c.fresh.min(0.35);
        if duration <= 0. || duration >= 2. || pos > limit {
            return Ok(None);
        }
        let reference = bank.get(seed.track)?;
        let Some((position, score, evidence_age)) = verify(pcm, &reference, pos, age)? else {
            return Ok(None);
        };
        if !(0.0..=limit).contains(&position) || evidence_age > c.fresh {
            return Ok(None);
        }
        Ok(Some(Match {
            candidate: Candidate {
                position,
                votes: 0,
                ..seed.clone()
            },
            runner_up: 0,
            duration,
            evidence_age,
            confidence: ((score * 2.).min(1.) * 10000.).round_ties_even() / 10000.,
        }))
    }
}
#[derive(Default, Clone)]
struct Frame {
    shape: Bands,
    motion: Bands,
    active: bool,
}
struct Reference {
    samples: usize,
    frames: Vec<Frame>,
}
fn decode(packet: &[u8]) -> Result<Reference> {
    if packet.len() < 9 || &packet[..4] != b"SPF1" || packet[8] != 2 {
        return Err("bad spectral header".into());
    }
    let samples = u32::from_le_bytes(packet[4..8].try_into()?) as usize;
    if !(1..=3 * RATE).contains(&samples) {
        return Err("invalid spectrum length".into());
    }
    let n = (samples + HOP - WIDTH) / HOP;
    let mask = n.div_ceil(8);
    let bytes = inflate_exact(&packet[9..], mask + 4 * n)?;
    let frames = (0..n)
        .map(|i| {
            let bit = |j: usize| {
                if bytes[mask + i * 4 + j / 8] & (1 << (j % 8)) != 0 {
                    1.
                } else {
                    -1.
                }
            };
            Frame {
                active: bytes[i / 8] & (1 << (i % 8)) != 0,
                shape: std::array::from_fn(bit),
                motion: std::array::from_fn(|j| bit(j + 16)),
            }
        })
        .collect();
    Ok(Reference { samples, frames })
}

fn weights() -> &'static [Vec<(usize, f64)>; 17] {
    static WEIGHTS: OnceLock<[Vec<(usize, f64)>; 17]> = OnceLock::new();
    WEIGHTS.get_or_init(|| {
        let a = (300f64 / 650.).asinh();
        let b = (3500f64 / 650.).asinh();
        let centers: [f64; 17] =
            std::array::from_fn(|i| 650. * (a + (b - a) * i as f64 / 16.).sinh());
        std::array::from_fn(|i: usize| {
            let mut band = Vec::new();
            for bin in 0..257 {
                let hz = bin as f64 * SR / 512.;
                if !(220.0..=3800.).contains(&hz) {
                    continue;
                }
                let dx = hz - centers[i];
                let neighbor = if dx < 0. {
                    i.saturating_sub(1)
                } else {
                    (i + 1).min(16)
                };
                let width = (centers[i] - centers[neighbor])
                    .abs()
                    .max(0.95 * SR / WIDTH as f64);
                if dx.abs() < width {
                    band.push((bin, 1. - dx.abs() / width))
                }
            }
            let total = band.iter().map(|v| v.1).sum::<f64>();
            for v in &mut band {
                v.1 /= total
            }
            band
        })
    })
}

fn features(pcm: &[f32]) -> Result<Vec<Frame>> {
    if pcm.len() < 512 {
        return Ok(vec![]);
    }
    let x: Vec<_> = pcm.iter().map(|&v| f64::from(v)).collect();
    // Use the right half of the centered FFT window so frame i starts at i*GRID.
    let mut window = [0.; 512];
    for (i, v) in window[256..256 + WIDTH].iter_mut().enumerate() {
        *v = 0.5 - 0.5 * (std::f64::consts::TAU * (i + 1) as f64 / (WIDTH + 1) as f64).cos();
    }
    let cols = x.len() / GRID + 1;
    let mut spec = vec![0.; 257 * cols];
    // Distinct slices match the fixed 512-point FFT and output geometry.
    if unsafe {
        crate::spectrum::veyra_spectrum_v1(
            x.as_ptr(),
            x.len(),
            window.as_ptr(),
            GRID,
            spec.as_mut_ptr(),
            spec.len(),
        )
    } != 0
    {
        return Err("short spectrum failed".into());
    }
    let mut history = [[0.; 16]; STEP];
    let mut frames = Vec::new();
    for i in 0..=(pcm.len() - WIDTH) / GRID {
        let mut energy = 0.;
        let mut db = [0.; 17];
        for (level, band) in db.iter_mut().zip(weights()) {
            let p = band
                .iter()
                .map(|&(k, w)| spec[k * cols + i].powi(2) * w)
                .sum::<f64>();
            energy += p;
            *level = 10. * p.max(1e-19).log10()
        }
        let peak = db.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        for d in &mut db {
            *d = (*d - peak).max(-44.)
        }
        let contrast: Bands = std::array::from_fn(|j| db[j + 1] - db[j]);
        let motion = if i < STEP {
            [0.; 16]
        } else {
            std::array::from_fn(|j| ((contrast[j] - history[i % STEP][j]) / 6.).clamp(-1., 1.))
        };
        history[i % STEP] = contrast;
        frames.push(Frame {
            shape: contrast.map(|v| (v / 5.).clamp(-1., 1.)),
            motion,
            active: energy > 1e-15,
        });
    }
    Ok(frames)
}

#[derive(Default)]
struct Cosine {
    xy: f64,
    xx: f64,
    yy: f64,
    x: Bands,
    y: Bands,
    n: usize,
}
impl Cosine {
    fn add(&mut self, a: &Bands, b: &Bands) {
        self.n += 1;
        for j in 0..16 {
            self.xy += a[j] * b[j];
            self.xx += a[j] * a[j];
            self.yy += b[j] * b[j];
            self.x[j] += a[j];
            self.y[j] += b[j];
        }
    }
    fn score(&self) -> f64 {
        self.xy / (self.xx * self.yy).max(1e-10).sqrt()
    }
    fn centered(mut self) -> f64 {
        for j in 0..16 {
            self.xy -= self.x[j] * self.y[j] / self.n as f64;
            self.xx -= self.x[j].powi(2) / self.n as f64;
            self.yy -= self.y[j].powi(2) / self.n as f64;
        }
        self.score()
    }
}
fn quantile(mut values: Vec<f64>) -> f64 {
    if values.is_empty() {
        return 0.;
    }
    values.sort_by(f64::total_cmp);
    let x = 0.75 * (values.len() - 1) as f64;
    let a = values[x.floor() as usize];
    let b = values[x.ceil() as usize];
    (a + (b - a) * x.fract()).max(0.)
}
fn round(t: f64) -> isize {
    (t * SR).round_ties_even() as isize
}
fn verify(
    pcm: &[f32],
    reference: &Reference,
    pos: f64,
    age: f64,
) -> Result<Option<(f64, f64, f64)>> {
    let n = pcm.len() as isize;
    let len = reference.samples as isize;
    let r = &reference.frames;
    let radius = round(0.075);
    let origin = round(pos) - n;
    let first = origin.max(0) + radius;
    let last = (n + origin).min(len) - radius;
    let short = len < round(1.4);
    let need = if short {
        round((0.55 * len as f64 / SR).clamp(0.3, 1.25))
    } else {
        round(1.25)
    };
    if last - first < need || short && 4 * (last - first) < 3 * len {
        return Ok(None);
    }
    let pool: Vec<_> = (0..r.len())
        .filter(|&i| (i * HOP) as isize >= first && (i * HOP + WIDTH) as isize <= last)
        .collect();
    let used: Vec<_> = pool.iter().copied().filter(|&i| r[i].active).collect();
    if used.len() < 8 {
        return Ok(None);
    }
    let q = features(pcm)?;
    let idx = |shift: isize, i: usize| (shift + (i * STEP) as isize) as usize;
    let score = |shift: isize, offset: usize| {
        let mut shape = Cosine::default();
        let mut motion = Cosine::default();
        for &i in &used {
            let j = if offset == 0 {
                i
            } else {
                pool[(i - pool[0] + offset) % pool.len()]
            };
            let f = q.get(idx(shift, j))?;
            shape.add(&f.shape, &r[i].shape);
            motion.add(&f.motion, &r[i].motion)
        }
        Some(0.22 * shape.score() + 0.53 * shape.centered() + 0.25 * motion.score())
    };
    let center = (-origin as f64 / GRID as f64).round_ties_even() as isize;
    let half = radius / GRID as isize;
    let scores: Vec<_> = (center - half..=center + half)
        .filter_map(|s| score(s, 0).map(|v| (s, v)))
        .collect();
    let Some(&(shift, best)) = scores.iter().rev().max_by(|a, b| a.1.total_cmp(&b.1)) else {
        return Ok(None);
    };
    let start = shift * GRID as isize;
    let aligned = (n - start) as f64 / SR;
    if (aligned - pos).abs() > 0.025 {
        return Ok(None);
    }
    let offset = |s: f64| (s * SR / HOP as f64).round_ties_even() as isize;
    let floor = quantile(
        [0.17, 0.29, 0.41, 0.57, 0.73, 0.89]
            .into_iter()
            .filter_map(|s| score(shift, offset(s) as usize))
            .collect(),
    );
    let rival = scores
        .iter()
        .filter(|(s, _)| s.abs_diff(shift) * GRID >= round(0.055) as usize)
        .map(|v| v.1)
        .fold(0., f64::max);
    if best - 0.65 * floor - 0.20 * rival < 0.235 {
        return Ok(None);
    }
    let boundary = (n - round(age.min(0.35))).max(0);
    if n.min(len + start) - boundary.max(start) < round(0.08) {
        return Ok(None);
    }
    let fresh: Vec<_> = (0..r.len())
        .filter(|&i| {
            let t = start + (i * HOP) as isize;
            r[i].active && t >= boundary + GUARD as isize && t + (WIDTH + GUARD) as isize <= n
        })
        .collect();
    if fresh.len() < 3 || !fresh.iter().any(|&i| q[idx(shift, i)].active) {
        return Ok(None);
    }
    let tail = |delta: isize| {
        let mut a = Cosine::default();
        let mut b = Cosine::default();
        for (j, &i) in fresh.iter().enumerate() {
            let f = &q[idx(shift, i)];
            let other = r.get((i as isize + delta) as usize)?;
            if !other.active {
                return None;
            }
            a.add(&f.shape, &other.shape);
            if j > 0 && fresh[j - 1] + 1 == i {
                b.add(&f.motion, &other.motion)
            }
        }
        Some(if b.n == 0 {
            a.score()
        } else {
            0.70 * a.score() + 0.30 * b.score()
        })
    };
    let wrong = quantile(
        [-0.81, -0.51, -0.25, -0.13, 0.13, 0.25, 0.51, 0.81]
            .into_iter()
            .filter_map(|s| tail(offset(s)))
            .collect(),
    );
    if tail(0).unwrap_or(0.) - 0.70 * wrong < 0.225 {
        return Ok(None);
    }
    let end = idx(shift, *fresh.last().ok_or("missing spectral tail")?) * GRID + WIDTH;
    Ok(Some((aligned, best, (pcm.len() - end) as f64 / SR)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn binary_reference_matches_and_requires_new_samples() {
        // gamesub.spectral_templates.encode on the deterministic signal below.
        let hex = "53504631584d000002789c0174018bfeffffffffffffffffffffff0329c6ffff85a58531991c5b1c91d524d3c746ce6a56ee36ac536a4b699eb39e93cee8e06caf682b3376325212ad578d45943196b8263e66defc91d8910be703ef659ae49832143255ab2b8dab51ac50e49a368e56903051b9686a68ee53f4d3d56ce76c6f68a77b18b3c8934864ce6c9e4c07dc21b965b365f6a8c69a962c1d5eb9796971332d162f29efe9c224b584b58d69db493e253e367b1c49182d1b25db2cecd8e436219631aa62896a8e175695ac72f4f29d9a19899a0a0a6a88cf65d599f2f372c964e7241ca41cb6d6dac2dbae3aad31b59831dcf2b2c2e61cc91cc9ec9de4b6ace49f64ea7463345bac198b4793c6d38a4388652c5b659cd479d2280a330bb38de795e443e6435697e6b6c9ce3968395ca559855735a7369b37999bd755754491c6b8ae4d554c51dc50d228a1b123adb1869e86b8c8fc48ccd4c6d52ec4334f36f73633ad2ced0ca60a868a5bdd5bddd664e462f42430b11ad81bda1bd399278d7ae47aeb27c2c5";
        let mut packet: Vec<_> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let r = decode(&packet).unwrap();
        let mut state = 123u32;
        let mut pcm: Vec<_> = (0..19800)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                ((state >> 16) as f32 - 32768.) / 32768.
            })
            .collect();
        let pos = pcm.len() as f64 / SR;
        let (p, corr, age) = verify(&pcm, &r, pos, 0.25).unwrap().unwrap();
        assert_eq!(p, pos);
        assert!((corr - 0.83703351).abs() < 1e-5, "{corr}");
        assert_eq!(age, 44. / SR);
        assert!(verify(&pcm, &r, pos, 0.05).unwrap().is_none());
        pcm[17044..].fill(0.);
        assert!(verify(&pcm, &r, pos, 0.25).unwrap().is_none());
        packet.push(0);
        assert!(decode(&packet).is_err());
    }
}
