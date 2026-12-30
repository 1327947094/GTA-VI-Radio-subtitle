//! Offline recognition, tracking and time-aligned cues.
mod captions;
pub use captions::{Cue, Placement};
mod bands;
mod parallel;
mod tracker;
mod views;
use parallel::ChannelWorker;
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
    #[ignore = "requires four-channel manifest and 10 s stereo 1.20 police mix"]
    fn weak_dispatch_survives_budget_rotation() {
        let manifest = std::env::var_os("VEYRA_TEST_MANIFEST").unwrap();
        let bytes = std::fs::read(std::env::var_os("VEYRA_TEST_MIX").unwrap()).unwrap();
        assert_eq!(bytes.len(), 10 * RATE * 2 * 4);
        let pcm: Vec<_> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        let mut engine = Engine::open(Path::new(&manifest), false).unwrap();
        for (ticks, lag) in [(0, 0), (1, 0), (2, 0), (3, 0), (1, 150_000), (3, 300_000)] {
            engine.reset();
            let pad = (ticks * RATE + 2) / 4;
            engine.push_stereo(&vec![0.; pad * 2]).unwrap();
            let mut stats = QueryStats::default();
            let rows = engine.push_stereo_live(&pcm, lag, &mut stats).unwrap();
            for (text, deadline) in [("预计到场时间", 4.55), ("空中支援", 7.5)] {
                assert!(
                    rows.iter().any(|row| {
                        row.channel == "police_unified"
                            && (row.end_sample as usize - pad) as f64 / RATE as f64 <= deadline
                            && row.cues.iter().any(|cue| cue.translation.contains(text))
                    }),
                    "missing {text} with {ticks} ticks padding and {lag} us backlog"
                );
            }
        }
    }

    #[test]
    #[ignore = "requires VEYRA_TEST_MANIFEST with all four game channels"]
    fn parallel_search_matches_serial_after_reset() {
        let manifest = std::env::var_os("VEYRA_TEST_MANIFEST").unwrap();
        let mut engine = Engine::open(Path::new(&manifest), false).unwrap();
        let police = engine
            .channels
            .iter()
            .position(|c| c.id == "police_unified")
            .unwrap();
        engine.channels.swap(1, police);
        let pcm: Vec<_> = (0..RATE * 4)
            .flat_map(|i| {
                let t = i as f64 / RATE as f64;
                [(t * t * 1700.).sin() as f32, (t * t * 3100.).cos() as f32]
            })
            .collect();
        let run = |engine: &mut Engine| {
            engine.reset();
            let mut stats = QueryStats::default();
            let mut output = Vec::new();
            for (i, chunk) in pcm.chunks(RATE * 2).enumerate() {
                let lag = if i >= 2 { 300_000 } else { 0 };
                output.extend(engine.push_stereo_live(chunk, lag, &mut stats).unwrap());
            }
            assert!(stats.police_probes > 0 && stats.rescues > 0);
            assert!(output.windows(2).any(|pair| {
                pair[0].end_sample == pair[1].end_sample && pair[1].channel == "police_unified"
            }));
            let stereo = serde_json::to_string(&output).unwrap();
            engine.reset();
            let mono = serde_json::to_string(&engine.push(&pcm[..RATE * 3]).unwrap()).unwrap();
            (
                stereo,
                mono,
                stats.police_probes,
                stats.rescues,
                stats.skipped,
            )
        };
        engine.parallel = None;
        let reference = run(&mut engine);
        engine.parallel = Some(ChannelWorker::start().unwrap());
        assert_eq!(reference, run(&mut engine));
        assert_eq!(reference, run(&mut engine));
        engine.set_profile(Profile::Accurate);
        let helper = engine.channels[1].side.take();
        let serial_sides = run(&mut engine);
        engine.channels[1].side =
            Some(helper.unwrap_or_else(|| {
                views::SideWorker::start(engine.channels[1].cfg.clone()).unwrap()
            }));
        assert_eq!(serial_sides, run(&mut engine));
        assert_eq!(serial_sides, run(&mut engine));
        // Exercise the other worker path with radio and NPC due together.
        engine.channels.retain(|c| c.id != "police_unified");
        engine.set_profile(Profile::Accurate);
        engine.parallel = None;
        engine.reset();
        let serial = serde_json::to_string(&engine.push_stereo(&pcm).unwrap()).unwrap();
        engine.parallel = Some(ChannelWorker::start().unwrap());
        engine.reset();
        assert_eq!(
            serial,
            serde_json::to_string(&engine.push_stereo(&pcm).unwrap()).unwrap()
        );
        let music = Engine::open(Path::new(&manifest), true).unwrap();
        assert!(music.parallel.is_none());
    }

    #[test]
    fn normalized_cache_matches_independent_passes() {
        let pcm: Vec<_> = (0..25909)
            .map(|i| ((i as f64 * 0.002).powi(2)).sin() as f32)
            .collect();
        let mut spectra = Spectra::default();
        let mut scratch = Scratch::default();
        for (density, enhanced) in [(70., false), (70., true), (140., false), (70., false)] {
            let direct = extract(&pcm, density, [0, 128], enhanced).unwrap();
            assert!(!direct.is_empty());
            assert_eq!(
                direct,
                extract_cached(
                    &pcm,
                    density,
                    [0, 128],
                    enhanced,
                    Some(&mut spectra),
                    &mut scratch
                )
                .unwrap()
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
#[derive(Clone, Deserialize)]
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
#[derive(Clone, Deserialize)]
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
#[cfg(test)]
fn phases(pcm: &[f32], density: f64, shifts: [usize; 2]) -> Result<Vec<[u32; 2]>> {
    extract(pcm, density, shifts, false)
}
#[cfg(test)]
fn extract(pcm: &[f32], density: f64, shifts: [usize; 2], enhanced: bool) -> Result<Vec<[u32; 2]>> {
    extract_cached(
        pcm,
        density,
        shifts,
        enhanced,
        None,
        &mut Scratch::default(),
    )
}
#[derive(Default)]
struct Scratch {
    frames: FrameCache,
    input: Vec<f64>,
    spectrum: Vec<f64>,
    regular: Vec<[i64; 2]>,
    enhanced_points: Vec<[i64; 2]>,
    filtered: Vec<f64>,
    seen: HashSet<[u32; 2]>,
    pairs: Vec<[i64; 4]>,
}
type Spectra = [Vec<f64>; 2];
fn extract_cached(
    pcm: &[f32],
    density: f64,
    shifts: [usize; 2],
    enhanced: bool,
    mut cache: Option<&mut Spectra>,
    scratch: &mut Scratch,
) -> Result<Vec<[u32; 2]>> {
    use std::sync::LazyLock;
    static WINDOW: LazyLock<[f64; 512]> = LazyLock::new(|| {
        std::array::from_fn(|i| 0.5 - 0.5 * (std::f64::consts::TAU * (i + 1) as f64 / 513.).cos())
    });
    static GAUSSIAN: LazyLock<[f64; 513]> =
        LazyLock::new(|| std::array::from_fn(|i| (-0.5 * ((i as f64 - 256.) / 30.).powi(2)).exp()));
    let Scratch {
        frames,
        input,
        spectrum: s,
        regular,
        enhanced_points,
        filtered,
        seen,
        pairs,
    } = scratch;
    let mut converted = false;
    let decay = 1. - 0.01 * density * (256_f64 / 352.8).sqrt() / 35.;
    let mut result = Vec::new();
    seen.clear();
    for (slot, shift) in shifts.into_iter().enumerate() {
        if pcm.len() < 512 + shift {
            continue;
        }
        let cols = (pcm.len() - shift) / 256 + 1;
        // Peak extraction mutates the matrix. Share only normalized spectra
        // for the same view, window and sample offset within this tick.
        if let Some(saved) = cache
            .as_ref()
            .map(|pair| &pair[slot])
            .filter(|v| !v.is_empty())
        {
            s.clone_from(saved);
        } else {
            if !converted {
                input.clear();
                input.extend(pcm.iter().map(|&x| x as f64));
                converted = true;
            }
            let x = &input[shift..];
            s.resize(257 * cols, 0.);
            if x.len() > 16_000_000 {
                return Err("spectrum too long".into());
            }
            landmark_magnitude(&pcm[shift..], x, &WINDOW, s, frames);
            let peak = s.iter().copied().fold(0., f64::max);
            if peak == 0. {
                continue;
            }
            for v in s.iter_mut() {
                *v = v.max(peak / 1e6).ln()
            }
            let mean = s.iter().sum::<f64>() / s.len() as f64;
            for v in s.iter_mut() {
                *v -= mean
            }
            if let Some(pair) = cache.as_mut() {
                pair[slot].clone_from(s);
            }
        }
        regular.resize(5 * cols, [0; 2]);
        let points;
        let count = if enhanced {
            bands::peaks(
                s,
                cols,
                decay,
                &GAUSSIAN,
                filtered,
                regular,
                enhanced_points,
            )?;
            points = &*enhanced_points;
            points.len() as i64
        } else {
            // The last frequency bin is excluded after log normalization.
            let count = unsafe {
                if veyra_onset_v1(s.as_mut_ptr(), 256, cols) != 0 {
                    return Err("onset failed".into());
                }
                veyra_peak_points_v1(
                    256,
                    cols as u32,
                    s.as_ptr(),
                    GAUSSIAN.as_ptr(),
                    decay,
                    5,
                    regular.as_mut_ptr().cast(),
                    regular.len(),
                )
            };
            points = &*regular;
            count
        };
        if count < 0 {
            return Err("peak pruning failed".into());
        }
        pairs.resize(3 * count as usize, [0; 4]);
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Profile {
    Eco,
    #[default]
    Balanced,
    Accurate,
    Adaptive,
}

struct Channel {
    side: Option<views::SideWorker>,
    dj_clip: Option<(i64, bool)>,
    profile: Profile,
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
            profile: Profile::Balanced,
            side: None,
            dj_clip: None,
            id: r.id,
            tracker,
            cfg,
            index,
            next: 0,
            tick: 0,
        })
    }
    // A station ID, an ad or a podcast need not have music underneath it.
    // Only use labelled DJ speech, and read metadata once per clip.
    fn dj_end(&mut self, line: &Timeline, now: f64) -> Option<f64> {
        if self.id != "radio" || line.state != State::Locked || line.stamp != now {
            return None;
        }
        let track = line.support.as_ref()?.candidate.track;
        if self.dj_clip.is_none_or(|(id, _)| id != track) {
            let dj = self.index.track_info(track).is_ok_and(|info| {
                info["layout"] == "speech"
                    && info["refs"].as_array().is_some_and(|refs| {
                        refs.iter().any(|r| {
                            r["kind"]
                                .as_str()
                                .is_some_and(|kind| kind.starts_with("dj_"))
                        })
                    })
            });
            self.dj_clip = Some((track, dj));
        }
        line.source_end
            .filter(|end| *end > now && self.dj_clip.is_some_and(|(_, dj)| dj))
    }

    fn schedule(&mut self, tick: u64) {
        self.tick = tick;
        self.next = ((self.cfg.warmup + tick as f64 * self.cfg.interval) * RATE as f64)
            .round_ties_even() as u64;
    }

    fn search_window(
        &mut self,
        window: Window<'_>,
        cache: &mut views::Cache,
    ) -> Result<views::Outcome> {
        let count = (self.cfg.window * RATE as f64).round_ties_even() as usize;
        let pcm = &window.samples[window.samples.len().saturating_sub(count)..];
        let parts = window.sides.map(|s| s.map(|p| &p[p.len() - pcm.len()..]));
        self.search(pcm, parts, window.end as f64 / RATE as f64, cache)
    }
}

#[derive(Clone, Copy)]
struct Window<'a> {
    samples: &'a [f32],
    sides: Option<[&'a [f32]; 2]>,
    end: u64,
}

// Reuse one worker. The default music clock is offset from police queries,
// so an extra permanent worker would not shorten the critical path.
fn parallel_slot<'a>(due: impl Iterator<Item = (usize, &'a str, Profile)>) -> Option<usize> {
    let mut count = 0;
    let mut best = None;
    for (index, id, profile) in due {
        count += 1;
        let priority = match (id, profile) {
            ("police_unified", _) => 3,
            ("music", Profile::Accurate) => 2,
            ("npc", Profile::Accurate) => 1,
            _ => continue,
        };
        best = best.max(Some((priority, index)));
    }
    best.filter(|_| count > 1).map(|(_, index)| index)
}

#[test]
fn dispatch_only_simultaneous_channels_by_profile() {
    use Profile::*;
    let choose = |ids: &[&str], profile| {
        parallel_slot(ids.iter().enumerate().map(|(i, id)| (i, *id, profile)))
    };
    assert_eq!(choose(&["music"], Accurate), None);
    assert_eq!(choose(&["radio", "npc"], Balanced), None);
    assert_eq!(choose(&["radio", "npc"], Accurate), Some(1));
    assert_eq!(choose(&["npc", "music"], Accurate), Some(1));
    assert_eq!(
        choose(&["radio", "police_unified", "npc"], Accurate),
        Some(1)
    );
}

// Channels are boxed so one can be moved to the parallel worker without
// moving its index/tracker buffers; see `Engine::channels`.
#[allow(clippy::vec_box)]
fn search_due(
    channels: &mut Vec<Box<Channel>>,
    window: Window<'_>,
    cache: &mut views::Cache,
    parallel: Option<&mut ChannelWorker>,
    lag_us: u64,
) -> Result<Vec<views::Outcome>> {
    if let Some(worker) = parallel
        && let Some(i) = parallel_slot(
            channels
                .iter()
                .enumerate()
                .filter(|(_, c)| c.next == window.end)
                .map(|(i, c)| (i, c.id.as_str(), c.profile)),
        )
    {
        return worker.search(channels, i, window, cache, lag_us);
    }
    search_local(channels, window, cache)
}

fn search_local(
    channels: &mut [Box<Channel>],
    window: Window<'_>,
    cache: &mut views::Cache,
) -> Result<Vec<views::Outcome>> {
    channels
        .iter_mut()
        .filter(|c| c.next == window.end)
        .map(|c| c.search_window(window, cache))
        .collect()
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
#[derive(Default)]
pub struct QueryStats {
    pub police_probes: u64,
    pub rescues: u64,
    pub skipped: u64,
}

// Keep the costly channel opens independent, then restore manifest order.
// Each helper owns its SQLite handles. Only owned channels or strings cross threads.
#[allow(clippy::vec_box)] // boxed for cheap transfer to the parallel worker
fn open_channels(
    root: &Path,
    resources: &[Resource],
    music_only: bool,
    cpus: usize,
) -> Result<Vec<Box<Channel>>> {
    let open = |r: &Resource| {
        Channel::open(root, r.clone(), music_only)
            .map(Box::new)
            .map_err(|e| format!("{}: {e}", r.id))
    };
    let workers = (cpus / 2).clamp(1, 4);
    let mut channels = Vec::with_capacity(resources.len());
    for group in resources.chunks(workers) {
        if group.len() == 1 {
            channels.push(open(&group[0])?);
            continue;
        }
        std::thread::scope(|scope| -> Result<()> {
            let (last, others) = group.split_last().ok_or("empty channel group")?;
            let jobs: Vec<_> = others
                .iter()
                .map(|r| {
                    std::thread::Builder::new()
                        .name(format!("open-{}", r.id))
                        .spawn_scoped(scope, move || open(r))
                })
                .collect();
            let last_result = open(last);
            // Join every helper even if an earlier channel failed.
            let results: Vec<_> = others
                .iter()
                .zip(jobs)
                .map(|(r, job)| match job {
                    Ok(handle) => handle
                        .join()
                        .unwrap_or_else(|_| Err(format!("{}: channel open panicked", r.id))),
                    Err(_) => open(r),
                })
                .collect();
            for result in results {
                channels.push(result?);
            }
            channels.push(last_result?);
            Ok(())
        })?;
    }
    Ok(channels)
}

#[test]
#[ignore = "requires external four-channel resources"]
fn compare_channel_open_order_and_time() {
    let path = PathBuf::from(std::env::var_os("VEYRA_TEST_MANIFEST").unwrap());
    let manifest: Manifest = serde_json::from_reader(File::open(&path).unwrap()).unwrap();
    let resources: Vec<Resource> = manifest
        .resources
        .into_iter()
        .map(|row| serde_json::from_value(row).unwrap())
        .collect();
    assert_eq!(resources.len(), 4);
    let root = path.parent().unwrap();
    for cpus in [1, 4, 8, 8, 4, 1, 4, 1, 8, 8, 1, 4] {
        let start = std::time::Instant::now();
        let channels = open_channels(root, &resources, false, cpus).unwrap();
        println!(
            "workers={} open_ms={}",
            (cpus / 2).max(1),
            start.elapsed().as_millis()
        );
        assert!(
            channels
                .iter()
                .map(|c| &c.id)
                .eq(resources.iter().map(|r| &r.id))
        );
    }
    let mut invalid = resources;
    invalid[0].config = serde_json::Value::Null;
    invalid[2].config = serde_json::Value::Null;
    let err = open_channels(root, &invalid, false, 8).err().unwrap();
    assert!(err.to_string().starts_with(&invalid[0].id));
}

#[allow(clippy::vec_box)] // boxed for cheap transfer to the parallel worker
pub struct Engine {
    parallel: Option<ChannelWorker>,
    stereo: Option<[AudioWindow; 2]>,
    // Transfer ownership of a single channel without moving its index and tracker buffers.
    channels: Vec<Box<Channel>>,
    scratch: Scratch,
    spectra: Spectra,
    mix_block: Vec<f32>,
    window: AudioWindow,
}
impl Engine {
    pub fn set_profile(&mut self, profile: Profile) {
        // Leave CPU headroom for the game on smaller systems.
        if profile == Profile::Accurate
            && self.parallel.is_none()
            && self.channels.len() > 1
            && std::thread::available_parallelism().is_ok_and(|n| n.get() >= 4)
        {
            self.parallel = ChannelWorker::start().ok();
        }
        for channel in &mut self.channels {
            channel.profile = profile;
            if channel.id == "police_unified"
                && profile == Profile::Accurate
                && channel.side.is_none()
                && std::thread::available_parallelism().is_ok_and(|n| n.get() >= 8)
            {
                channel.side = views::SideWorker::start(channel.cfg.clone()).ok();
            } else if profile != Profile::Accurate {
                channel.side = None;
            }
        }
    }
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
            music.index.track_info(candidate.track)?,
            music.captions.cached(&candidate.audio_id),
        ))
    }
    pub fn open(path: &Path, music_only: bool) -> Result<Self> {
        let manifest: Manifest =
            serde_json::from_reader(std::io::BufReader::new(File::open(path)?))?;
        let root = path.parent().ok_or("missing resource directory")?;
        Self::from_manifest(root, manifest, music_only)
    }

    pub fn open_document(
        root: &Path,
        document: serde_json::Value,
        music_only: bool,
    ) -> Result<Self> {
        Self::from_manifest(root, serde_json::from_value(document)?, music_only)
    }

    fn from_manifest(root: &Path, manifest: Manifest, music_only: bool) -> Result<Self> {
        if manifest.version != 1 {
            return Err("unsupported manifest".into());
        }
        let mut ids = HashSet::new();
        let mut resources = Vec::new();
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
            resources.push(serde_json::from_value(row).map_err(|e| format!("{id}: {e}"))?);
        }
        let cpus = std::thread::available_parallelism().map_or(1, usize::from);
        let channels = open_channels(root, &resources, music_only, cpus)?;
        let limit = channels
            .iter()
            .map(|c| (c.cfg.window * RATE as f64).round_ties_even() as usize)
            .max()
            .ok_or("no enabled resources")?;
        let mut engine = Self {
            parallel: if !music_only
                && channels.len() > 1
                && channels.iter().any(|c| c.id == "police_unified")
                && std::thread::available_parallelism().is_ok_and(|n| n.get() >= 2)
            {
                ChannelWorker::start().ok()
            } else {
                None
            },
            stereo: None,
            channels,
            scratch: Scratch::default(),
            spectra: Spectra::default(),
            mix_block: Vec::new(),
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
        let radio_enabled = self.channels.iter().any(|c| c.id == "radio");
        let dispatch_enabled = self.channels.iter().any(|c| c.id == "police_unified");
        for c in &mut self.channels {
            c.tracker.reset();
            c.tracker.set_voice_enabled(radio_enabled, dispatch_enabled);
            c.captions.reset();
            c.schedule(0)
        }
    }
    /// Feed contiguous mono samples at RATE. Reset after a discontinuity or
    /// failed read so that subsequent windows cannot span missing audio.
    pub fn push(&mut self, audio: &[f32]) -> Result<Vec<Observation>> {
        self.process(audio, false, 0, &mut QueryStats::default())
    }
    /// Feed complete interleaved left/right frames. Reset before changing format.
    pub fn push_stereo(&mut self, audio: &[f32]) -> Result<Vec<Observation>> {
        self.push_stereo_live(audio, 0, &mut QueryStats::default())
    }
    pub fn push_stereo_live(
        &mut self,
        audio: &[f32],
        lag_us: u64,
        stats: &mut QueryStats,
    ) -> Result<Vec<Observation>> {
        self.process(audio, true, lag_us, stats)
    }
    fn process(
        &mut self,
        mut audio: &[f32],
        stereo: bool,
        lag_us: u64,
        stats: &mut QueryStats,
    ) -> Result<Vec<Observation>> {
        if stereo && !audio.len().is_multiple_of(2) {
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
                let block = &mut self.mix_block;
                for (i, ch) in channels.iter_mut().enumerate() {
                    block.clear();
                    block.extend(frames.as_chunks::<2>().0.iter().map(|f| f[i]));
                    ch.append(block)
                }
                block.clear();
                block.extend(
                    frames
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|f| 0.5 * f[0] + 0.5 * f[1]),
                );
                self.window.append(block)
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
            let mut shared = views::Cache::new(lag_us, stats, &mut self.scratch, &mut self.spectra);
            let mut dispatch = false;
            let mut dj_end = None;
            let window = Window {
                samples,
                sides,
                end: next,
            };
            let outcomes = search_due(
                &mut self.channels,
                window,
                &mut shared,
                self.parallel.as_mut(),
                lag_us,
            )?;
            for (c, outcome) in self
                .channels
                .iter_mut()
                .filter(|c| c.next == next)
                .zip(outcomes)
            {
                let now = next as f64 / RATE as f64;
                let views::Outcome {
                    view,
                    stage,
                    num,
                    mut evidence,
                    silent,
                } = outcome;
                let candidate = evidence.raw.take();
                let discovery = evidence.discovery.is_some();
                let line = c.tracker.update(evidence, now, silent, &c.cfg);
                dispatch |=
                    c.id == "police_unified" && line.state == State::Locked && line.stamp == now;
                dj_end = dj_end.or_else(|| c.dj_end(&line, now));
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
            if let Some(end) = dj_end {
                for c in &mut self.channels {
                    c.tracker.confirmed_dj(next as f64 / RATE as f64, end);
                }
            }
            if dispatch {
                self.confirmed_dispatch(next)?
            }
        }
        Ok(out)
    }
}
