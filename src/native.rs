//! Offline recognition, tracking and time-aligned cues.
mod captions;
pub use captions::{Cue, Placement};
mod bands;
mod tracker;
mod views;
use tracker::{Evidence, Tracker};
pub use tracker::{State, Timeline};
mod catalog;
mod index;
use crate::spectrum::*;
use index::Index;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs::File,
    path::{Path, PathBuf},
};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub const RATE: usize = 11025;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_cache_matches_independent_passes() {
        let pcm: Vec<_> = (0..25909)
            .map(|i| ((i as f64 * 0.002).powi(2)).sin() as f32)
            .collect();
        let mut spectra = Spectra::default();
        for (density, enhanced) in [(70., false), (70., true), (140., false), (70., false)] {
            let direct = extract(&pcm, density, [0, 128], enhanced).unwrap();
            assert!(!direct.is_empty());
            assert_eq!(
                direct,
                extract_cached(&pcm, density, [0, 128], enhanced, Some(&mut spectra)).unwrap()
            );
        }
    }

    #[test]
    fn bounded_window_keeps_exact_suffix_for_any_chunking() {
        let pcm: Vec<_> = (0..26017).map(|i| i as f32).collect();
        for block in [1, 127, 4096, 26017] {
            let mut w = AudioWindow {
                limit: 11025,
                ..Default::default()
            };
            for samples in pcm.chunks(block) {
                w.append(samples);
                assert!(w.samples.len() <= w.limit);
            }
            assert_eq!(w.end, pcm.len() as u64);
            assert_eq!(w.samples.make_contiguous(), &pcm[pcm.len() - 11025..]);
        }
    }

    #[test]
    fn raw_marks_are_deduplicated_and_bounded() {
        assert!(marks(&[0.; 1024], 70.).unwrap().is_empty());
        let mut state = 42u32;
        let pcm: Vec<_> = (0..25909)
            .map(|_| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                (state as i32) as f32 / 2147483648.
            })
            .collect();
        let mut values = marks(&pcm, 70.).unwrap();
        // Reference extractor at 11025 Hz, density 70, raw shifts 0 and 128.
        values.sort_unstable();
        assert_eq!(values.len(), 699);
        let checksum: u64 = values
            .iter()
            .enumerate()
            .map(|(i, &[h, t])| (i as u64 + 1) * (u64::from(h) * 1024 + u64::from(t)))
            .sum();
        assert_eq!(checksum, 174014010829604);
        assert!(
            values
                .iter()
                .all(|&[h, t]| h < 1 << 20 && (t as usize) * 256 < pcm.len())
        );
        assert_eq!(values.iter().collect::<HashSet<_>>().len(), values.len());
    }
}

#[derive(Deserialize)]
struct Manifest {
    version: u32,
    resources: Vec<serde_json::Value>,
}
#[derive(Deserialize)]
struct Resource {
    subtitles: Option<serde_json::Value>,
    conversations: Option<PathBuf>,
    id: String,
    backend: String,
    index: PathBuf,
    database: PathBuf,
    config: serde_json::Value,
    templates: Option<PathBuf>,
    spectral_templates: Option<PathBuf>,
}
#[derive(Deserialize)]
#[serde(default)]
struct Config {
    rate: usize,
    density: f64,
    overlap_density: f64,
    window: f64,
    warmup: f64,
    interval: f64,
    min_votes: usize,
    max_postings: usize,
    fresh: f64,
    silence_db: f64,
    margin: f64,
    coast: f64,
    confirm: usize,
    jump: f64,
    slew: f64,
    track_votes: usize,
    track_error: f64,
    track_memory: f64,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            rate: RATE,
            density: 70.,
            overlap_density: 140.,
            window: 2.35,
            warmup: 1.5,
            interval: 0.5,
            min_votes: 9,
            max_postings: 240,
            fresh: 0.6,
            silence_db: -65.,
            margin: 1.55,
            coast: 0.8,
            confirm: 2,
            jump: 0.65,
            slew: 0.07,
            track_votes: 5,
            track_error: 0.24,
            track_memory: 2.,
        }
    }
}
impl Config {
    fn validate(&self) -> Result<()> {
        if self.rate != RATE
            || !(1.0..=300.).contains(&self.density)
            || !(0.0..=300.).contains(&self.overlap_density)
            || !(0.01..=self.warmup).contains(&self.interval)
            || !(self.warmup..=12.).contains(&self.window)
            || !(3..=255).contains(&self.min_votes)
            || !(1..=65536).contains(&self.max_postings)
            || self.fresh <= 0.
            || self.fresh > self.window
            || self.silence_db >= 0.
            || self.margin <= 1.
            || self.coast < self.fresh
            || self.confirm == 0
            || self.jump <= 0.
            || self.slew <= 0.
            || self.slew > self.jump
            || !(3..=255).contains(&self.track_votes)
            || self.track_error <= 0.
            || self.track_error > self.jump
            || self.track_memory < self.interval
        {
            return Err("unsupported native engine config".into());
        }
        Ok(())
    }
}
#[derive(Serialize, Debug, Clone)]
pub struct Candidate {
    pub track: i64,
    pub audio_id: String,
    pub votes: usize,
    pub position: f64,
}
#[derive(Serialize, Debug)]
pub struct Observation {
    pub cues: Vec<Cue>,
    pub conversation: Option<Placement>,
    pub view: &'static str,
    pub stage: &'static str,
    pub channel: String,
    pub end_sample: u64,
    pub marks: usize,
    pub candidate: Option<Candidate>,
    pub discovery: bool,
    pub timeline: Option<Timeline>,
}

#[cfg(test)]
fn marks(pcm: &[f32], density: f64) -> Result<Vec<[u32; 2]>> {
    phases(pcm, density, [0, 128])
}
fn phases(pcm: &[f32], density: f64, shifts: [usize; 2]) -> Result<Vec<[u32; 2]>> {
    extract(pcm, density, shifts, false)
}
fn extract(pcm: &[f32], density: f64, shifts: [usize; 2], enhanced: bool) -> Result<Vec<[u32; 2]>> {
    extract_cached(pcm, density, shifts, enhanced, None)
}
type Spectra = [Option<Vec<f64>>; 2];
fn extract_cached(
    pcm: &[f32],
    density: f64,
    shifts: [usize; 2],
    enhanced: bool,
    mut cache: Option<&mut Spectra>,
) -> Result<Vec<[u32; 2]>> {
    let window: [f64; 512] =
        std::array::from_fn(|i| 0.5 - 0.5 * (std::f64::consts::TAU * (i + 1) as f64 / 513.).cos());
    let gaussian: [f64; 513] =
        std::array::from_fn(|i| (-0.5 * ((i as f64 - 256.) / 30.).powi(2)).exp());
    let decay = 1. - 0.01 * density * (256_f64 / 352.8).sqrt() / 35.;
    let mut result = Vec::new();
    let mut seen = HashSet::new();
    for (slot, shift) in shifts.into_iter().enumerate() {
        if pcm.len() < 512 + shift {
            continue;
        }
        let cols = (pcm.len() - shift) / 256 + 1;
        // Peak extraction mutates the matrix. Share only normalized spectra
        // for the same view, window and sample offset within this tick.
        let mut s = if let Some(saved) = cache.as_ref().and_then(|pair| pair[slot].as_ref()) {
            saved.clone()
        } else {
            let x: Vec<f64> = pcm[shift..].iter().map(|&x| x as f64).collect();
            let mut s = vec![0.; 257 * cols];
            // Same disjoint slices and dimensions as the shared DSP interface.
            if unsafe {
                veyra_spectrum_v1(
                    x.as_ptr(),
                    x.len(),
                    window.as_ptr(),
                    256,
                    s.as_mut_ptr(),
                    s.len(),
                )
            } != 0
            {
                return Err("spectrum failed".into());
            }
            let peak = s.iter().copied().fold(0., f64::max);
            if peak == 0. {
                continue;
            }
            for v in &mut s {
                *v = v.max(peak / 1e6).ln()
            }
            let mean = s.iter().sum::<f64>() / s.len() as f64;
            for v in &mut s {
                *v -= mean
            }
            if let Some(pair) = cache.as_mut() {
                pair[slot] = Some(s.clone())
            }
            s
        };
        let mut points;
        let count = if enhanced {
            points = bands::peaks(&mut s, cols, decay, &gaussian)?;
            points.len() as i64
        } else {
            points = vec![[0i64; 2]; 5 * cols];
            // The last frequency bin is excluded after log normalization.
            let count = unsafe {
                if veyra_onset_v1(s.as_mut_ptr(), 256, cols) != 0 {
                    return Err("onset failed".into());
                }
                veyra_peak_points_v1(
                    256,
                    cols as u32,
                    s.as_ptr(),
                    gaussian.as_ptr(),
                    decay,
                    5,
                    points.as_mut_ptr().cast(),
                    points.len(),
                )
            };
            count
        };
        if count < 0 {
            return Err("peak pruning failed".into());
        }
        let mut pairs = vec![[0i64; 4]; 3 * count as usize];
        let n = unsafe {
            gs_peak_pair(
                points.as_ptr(),
                count as u64,
                2,
                63,
                31,
                3,
                pairs.as_mut_ptr(),
                pairs.len() as u64,
            )
        };
        if n < 0 {
            return Err("landmark pairing failed".into());
        }
        for &[t, f, g, dt] in &pairs[..n as usize] {
            let h = (f << 12) | (((g - f) & 63) << 6) | dt;
            let pair = [h as u32, t as u32];
            if seen.insert(pair) {
                result.push(pair)
            }
        }
    }
    Ok(result)
}

struct Channel {
    captions: captions::Captions,
    tracker: Tracker,
    id: String,
    cfg: Config,
    index: Index,
    next: u64,
    tick: u64,
}
impl Channel {
    fn open(root: &Path, r: Resource, music_only: bool) -> Result<Self> {
        let backend = if r.id == "police_unified" {
            "police_unified"
        } else {
            "compact"
        };
        if r.backend != backend {
            return Err("unsupported backend".into());
        }
        let mut cfg: Config = match r.config {
            serde_json::Value::String(path) => {
                serde_json::from_reader(std::io::BufReader::new(File::open(root.join(path))?))?
            }
            inline => serde_json::from_value(inline)?,
        };
        cfg.validate()?;
        let tracker = Tracker::new(&r.id, music_only, &mut cfg);
        let index = Index::open(
            &root.join(r.index),
            &root.join(r.database),
            &r.id,
            &cfg,
            r.templates.map(|p| root.join(p)).as_deref(),
            r.spectral_templates.map(|p| root.join(p)).as_deref(),
        )?;
        let captions = captions::Captions::open(root, &r.id, r.subtitles, r.conversations, &index)?;
        Ok(Self {
            captions,
            id: r.id,
            tracker,
            cfg,
            index,
            next: 0,
            tick: 0,
        })
    }
    fn schedule(&mut self, tick: u64) {
        self.tick = tick;
        self.next = ((self.cfg.warmup + tick as f64 * self.cfg.interval) * RATE as f64)
            .round_ties_even() as u64;
    }
}

#[derive(Default)]
struct AudioWindow {
    samples: VecDeque<f32>,
    end: u64,
    limit: usize,
}
impl AudioWindow {
    fn append(&mut self, block: &[f32]) {
        let drop = (self.samples.len() + block.len()).saturating_sub(self.limit);
        self.samples.drain(..drop.min(self.samples.len()));
        self.samples
            .extend(&block[block.len().saturating_sub(self.limit)..]);
        self.end += block.len() as u64;
    }
}
pub struct Engine {
    stereo: Option<[AudioWindow; 2]>,
    channels: Vec<Channel>,
    window: AudioWindow,
}
impl Engine {
    pub fn channel_ids(&self) -> Vec<String> {
        self.channels.iter().map(|c| c.id.clone()).collect()
    }
    pub fn music_track(&self, candidate: &Candidate) -> Result<(serde_json::Value, &[Cue])> {
        let music = self
            .channels
            .iter()
            .find(|c| c.id == "music")
            .ok_or("music unavailable")?;
        Ok((
            music.index.music_info(candidate.track)?,
            music.captions.cached(&candidate.audio_id),
        ))
    }
    pub fn open(path: &Path, music_only: bool) -> Result<Self> {
        let manifest: Manifest =
            serde_json::from_reader(std::io::BufReader::new(File::open(path)?))?;
        let root = path.parent().ok_or("missing resource directory")?;
        Self::from_manifest(root, manifest, music_only)
    }

    pub fn open_document(root: &Path, document: serde_json::Value, music_only: bool) -> Result<Self> {
        Self::from_manifest(root, serde_json::from_value(document)?, music_only)
    }

    fn from_manifest(root: &Path, manifest: Manifest, music_only: bool) -> Result<Self> {
        if manifest.version != 1 {
            return Err("unsupported manifest".into());
        }
        let mut ids = HashSet::new();
        let mut channels = Vec::new();
        for row in manifest.resources {
            let id = row["id"].as_str().ok_or("missing resource id")?.to_owned();
            if !ids.insert(id.clone()) {
                return Err(format!("duplicate resource {id}").into());
            }
            let enabled = row
                .get("enabled")
                .map_or(Some(true), |v| v.as_bool())
                .ok_or("invalid enabled flag")?;
            if !enabled
                || !(matches!(id.as_str(), "music" | "radio")
                    || !music_only && matches!(id.as_str(), "npc" | "police_unified"))
            {
                continue;
            }
            channels.push(
                Channel::open(root, serde_json::from_value(row)?, music_only)
                    .map_err(|e| format!("{id}: {e}"))?,
            );
        }
        let limit = channels
            .iter()
            .map(|c| (c.cfg.window * RATE as f64).round_ties_even() as usize)
            .max()
            .ok_or("no enabled resources")?;
        let mut engine = Self {
            stereo: None,
            channels,
            window: AudioWindow {
                limit,
                ..Default::default()
            },
        };
        engine.reset();
        Ok(engine)
    }
    /// Report a verified dispatch on the input sample clock. Raw police
    /// candidates alone are never sufficient to extend music presentation.
    pub fn confirmed_dispatch(&mut self, end_sample: u64) -> Result<()> {
        if end_sample > self.window.end {
            return Err("future dispatch timestamp".into());
        }
        for c in &mut self.channels {
            c.tracker
                .confirmed_dispatch(end_sample as f64 / RATE as f64);
        }
        Ok(())
    }
    pub fn reset(&mut self) {
        self.stereo = None;
        self.window.samples.clear();
        self.window.end = 0;
        for c in &mut self.channels {
            c.tracker.reset();
            c.captions.reset();
            c.schedule(0)
        }
    }
    /// Feed contiguous mono samples at RATE. Reset after a discontinuity or
    /// failed read so that subsequent windows cannot span missing audio.
    pub fn push(&mut self, audio: &[f32]) -> Result<Vec<Observation>> {
        self.process(audio, false)
    }
    /// Feed complete interleaved left/right frames. Reset before changing format.
    pub fn push_stereo(&mut self, audio: &[f32]) -> Result<Vec<Observation>> {
        self.process(audio, true)
    }
    fn process(&mut self, mut audio: &[f32], stereo: bool) -> Result<Vec<Observation>> {
        if stereo && audio.len() % 2 != 0 {
            return Err("incomplete stereo frame".into());
        }
        if self.window.end > 0 && stereo != self.stereo.is_some() {
            return Err("reset before changing PCM layout".into());
        }
        if !audio.iter().all(|x| x.is_finite()) {
            return Err("nonfinite PCM".into());
        }
        let mut out = Vec::new();
        while !audio.is_empty() {
            let next = self.channels.iter().map(|c| c.next).min().unwrap();
            let width = if stereo { 2 } else { 1 };
            let n = (audio.len() / width).min((next - self.window.end) as usize);
            if stereo {
                let channels = self.stereo.get_or_insert_with(|| {
                    std::array::from_fn(|_| AudioWindow {
                        limit: self.window.limit,
                        ..Default::default()
                    })
                });
                let frames = &audio[..2 * n];
                let mut block = Vec::with_capacity(n);
                for (i, ch) in channels.iter_mut().enumerate() {
                    block.clear();
                    block.extend(frames.chunks_exact(2).map(|f| f[i]));
                    ch.append(&block)
                }
                block.clear();
                block.extend(frames.chunks_exact(2).map(|f| 0.5 * f[0] + 0.5 * f[1]));
                self.window.append(&block)
            } else {
                self.window.append(&audio[..n]);
            }
            audio = &audio[n * width..];
            if self.window.end != next {
                continue;
            }
            let samples = self.window.samples.make_contiguous();
            let sides = self
                .stereo
                .as_mut()
                .map(|[l, r]| [&*l.samples.make_contiguous(), &*r.samples.make_contiguous()]);
            let mut shared = views::Cache::default();
            let mut dispatch = false;
            for c in self.channels.iter_mut().filter(|c| c.next == next) {
                let count = (c.cfg.window * RATE as f64).round_ties_even() as usize;
                let pcm = &samples[samples.len().saturating_sub(count)..];
                let now = next as f64 / RATE as f64;
                let parts = sides.map(|s| s.map(|p| &p[p.len() - pcm.len()..]));
                let views::Outcome {
                    view,
                    stage,
                    num,
                    mut evidence,
                    silent,
                } = c.search(pcm, parts, now, &mut shared)?;
                let candidate = evidence.raw.take();
                let discovery = evidence.discovery.is_some();
                let line = c.tracker.update(evidence, now, silent, &c.cfg);
                dispatch |=
                    c.id == "police_unified" && line.state == State::Locked && line.stamp == now;
                let (cues, conversation) = c.captions.current(&line, now)?;
                let timeline = Some(line);
                out.push(Observation {
                    cues,
                    conversation,
                    view,
                    stage,
                    timeline,
                    discovery,
                    channel: c.id.clone(),
                    end_sample: next,
                    marks: num,
                    candidate,
                });
                c.schedule(c.tick + 1);
            }
            if dispatch {
                self.confirmed_dispatch(next)?
            }
        }
        Ok(out)
    }
}
