mod backlog;
mod monitor;
mod resample;
use crate::config::PerformanceSettings;

#[cfg(test)]
#[test]
fn failed_open_reports_exit_and_retry_can_stop() {
    use std::sync::mpsc;
    let (_tx, rx) = mpsc::sync_channel(1);
    let (out, events) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let handle = spawn(
        PathBuf::from("missing-native-worker-test/manifest.json"),
        false,
        PerformanceSettings::default(),
        stop.clone(),
        out,
        rx,
    )
    .unwrap();
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)),
        Ok(AppEvent::WorkerStarting)
    ));
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)),
        Ok(AppEvent::Caption(None))
    ));
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)),
        Ok(AppEvent::Music(None))
    ));
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)),
        Ok(AppEvent::WorkerError(_))
    ));
    assert!(matches!(
        events.recv_timeout(Duration::from_secs(2)),
        Ok(AppEvent::WorkerExited { .. })
    ));
    stop.store(true, Ordering::Relaxed);
    handle.join().unwrap();
}

#[cfg(test)]
#[test]
#[ignore = "requires external resources and 48 kHz stereo replay"]
fn replay_capture_packets() {
    use crate::protocol::AudioFormat;
    use std::sync::mpsc;
    let (tx, rx) = mpsc::sync_channel(64);
    let (out, events) = mpsc::channel();
    let stop = Arc::new(AtomicBool::new(false));
    let source = PathBuf::from(std::env::var_os("VEYRA_TEST_MANIFEST").unwrap());
    let filtered =
        std::env::temp_dir().join(format!("veyrasub-replay-{}.json", std::process::id()));
    crate::manifest::prepare_selected(&source, &filtered, &crate::config::RegionKey::ALL).unwrap();
    assert!(crate::native_compatible(
        &serde_json::from_slice(&std::fs::read(&filtered).unwrap()).unwrap()
    ));
    let profile = std::env::var("VEYRA_TEST_PROFILE").unwrap_or_else(|_| "balanced".into());
    let settings = PerformanceSettings {
        monitor: true,
        profile: serde_json::from_value(serde_json::Value::String(profile)).unwrap(),
    };
    println!("profile={:?}", settings.profile);
    let handle = spawn(filtered.clone(), false, settings, stop.clone(), out, rx).unwrap();
    let mut reports = 0;
    use std::io::Read;
    let mut input = std::io::BufReader::new(
        std::fs::File::open(std::env::var_os("VEYRA_TEST_PCM").unwrap()).unwrap(),
    );
    let size = input.get_ref().metadata().unwrap().len() as usize;
    assert_eq!(size % 3840, 0, "expected complete 10 ms frames");
    let format = AudioFormat {
        sample_rate: 48000,
        channels: 2,
        channel_mask: 3,
    };
    let packets = size / 3840;
    let burst = std::env::var_os("VEYRA_TEST_BURST").is_some();
    if burst {
        assert!(packets >= 6300);
    }
    let sender = thread::spawn(move || {
        let mut bytes = [0u8; 3840];
        for i in 0..packets {
            input.read_exact(&mut bytes).unwrap();
            if burst && (5500..5502).contains(&i) {
                continue;
            }
            let samples = bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|v| f32::from_le_bytes(*v))
                .collect();
            tx.send(AudioPacket {
                dropped_frames: if burst && i == 5502 { 960 } else { 0 },
                epoch: 1,
                playout_us: i as i64 * 10000,
                format,
                samples,
            })
            .unwrap();
        }
        tx.send(AudioPacket {
            dropped_frames: 0,
            epoch: 2,
            playout_us: 0,
            format,
            samples: vec![0.; 960],
        })
        .unwrap();
        tx
    });
    let packets = packets - if burst { 2 } else { 0 };
    let (mut songs, mut police, mut sent) = (0, 0, 0);
    let mut held_song = false;
    let mut lyrics = crate::music::MusicController::new();
    lyrics.set_highlight(true);
    let cfg = crate::config::Config::default();
    let start = std::time::Instant::now();
    let mut fills = 0;
    let mut dual = 0;
    let mut air_support = None;
    let mut cleared = false;
    let mut last = 0;
    while sent <= packets {
        match events.recv_timeout(Duration::from_secs(30)).unwrap() {
            AppEvent::WorkerError(e) => panic!("{e}"),
            AppEvent::AudioSent { .. } => sent += 1,
            AppEvent::Performance(text) => {
                assert!(text.contains("P95") && text.contains("警频"));
                reports += 1;
            }
            AppEvent::Music(Some(s)) => {
                assert!(s.valid_until_us > s.playout_us);
                if s.title == "Gabriela" && s.artist == "KATSEYE" && s.current_index >= 0 {
                    songs += 1;
                    last = s.playout_us;
                    held_song |= (55_020_000..56_020_000).contains(&last);
                }
                let at = s.playout_us;
                let now = start + Duration::from_micros(at.max(0) as u64);
                lyrics.tick(at, now, 0);
                lyrics.on_event(Some(s), at, now, 0);
                lyrics.update_highlight(at, now, &cfg);
                let frame = lyrics.lyric_frame(now);
                if let Some(h) = frame.highlight {
                    assert!(frame.slots.iter().flatten().any(|c| c.index == h.index));
                    fills += 1;
                    dual += usize::from(h.main.is_some() && h.secondary.is_some());
                }
            }
            AppEvent::Music(None) if sent == packets => cleared = true,
            AppEvent::Music(None) if burst && (5500..5600).contains(&sent) => {
                panic!("short queue loss cleared the song");
            }
            AppEvent::Music(None) => {
                lyrics.clear();
            }
            AppEvent::Caption(Some(c)) if c.source_kind == "police" && c.has_translation => {
                police += 1;
                if (5900..6300).contains(&sent) && c.translation.contains("空中支援") {
                    air_support.get_or_insert(sent);
                }
            }
            _ => {}
        }
    }
    stop.store(true, Ordering::Relaxed);
    let _tx = sender.join().unwrap();
    handle.join().unwrap();
    std::fs::remove_file(filtered).unwrap();
    println!("{sent} packets {songs} lyric snapshots {police} police captions last lyric {last}");
    assert!(cleared && songs > 0 && police > 0 && last < 157000000);
    assert!(reports > 0);
    println!("estimated snapshots={fills} bilingual={dual}");
    assert!(fills > 0 && dual > 0);
    if burst {
        assert!(held_song, "no lyric update after short queue loss");
    }
    assert!(
        air_support.is_some_and(|t| t <= 6025),
        "first air support: {air_support:?}"
    );
}
use crate::{
    AppEvent,
    audio::AudioPacket,
    protocol::{CaptionEvent, MusicCue, MusicState},
};
use resample::Converter;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use veyra_dsp::native::{Engine, Observation, QueryStats, RATE, Result, State};

#[derive(Default)]
struct Performance {
    merged: usize,
    bridged: usize,
    dropped_frames: u64,
    queries_us: Vec<u64>,
    peak_lag_us: u64,
    resets: u64,
    stats: QueryStats,
}

impl Performance {
    fn report(&mut self) -> String {
        self.queries_us.sort_unstable();
        let count = self.queries_us.len();
        let p95 = self
            .queries_us
            .get((count * 95).div_ceil(100).saturating_sub(1))
            .copied()
            .unwrap_or(0);
        let msg = format!(
            "识别统计：查询批次={count}，P95={:.1}ms，峰值音频积压={:.1}ms，音频重置={}，警频分声道初查={}，补查={}，分级跳过={}，合并包={}，队列丢帧={}，短缺口补齐={}",
            p95 as f64 / 1000.,
            self.peak_lag_us as f64 / 1000.,
            self.resets,
            self.stats.police_probes,
            self.stats.rescues,
            self.stats.skipped,
            self.merged,
            self.dropped_frames,
            self.bridged,
        );
        self.queries_us.clear();
        self.stats = QueryStats::default();
        self.resets = 0;
        self.merged = 0;
        self.bridged = 0;
        self.dropped_frames = 0;
        self.peak_lag_us = 0;
        msg
    }
}

#[test]
fn performance_report_resets_the_window() {
    let mut perf = Performance::default();
    perf.queries_us.extend((1..=20).rev().map(|i| i * 1000));
    perf.peak_lag_us = 120_000;
    perf.stats.skipped = 4;
    perf.merged = 5;
    perf.dropped_frames = 480;
    perf.bridged = 1;
    let log = perf.report();
    assert!(log.contains("合并包=5，队列丢帧=480，短缺口补齐=1"));
    assert!(log.contains("P95=19.0ms") && log.contains("120.0ms") && log.contains("跳过=4"));
    let next = perf.report();
    assert!(next.contains("合并包=0，队列丢帧=0，短缺口补齐=0"));
    assert!(next.contains("P95=0.0ms") && next.contains("跳过=0"));
}

// Packet accounting should not wake an otherwise idle overlay every 10 ms.
struct WorkerEvents {
    tx: Sender<AppEvent>,
    overlay: thread::Thread,
    ready: std::cell::Cell<Option<std::time::Instant>>,
}

impl WorkerEvents {
    // SendError carries the unsent AppEvent; boxing it would change every
    // call site for a cold error path (receiver already gone).
    #[allow(clippy::result_large_err)]
    fn send(
        &self,
        event: AppEvent,
    ) -> std::result::Result<(), std::sync::mpsc::SendError<AppEvent>> {
        if matches!(event, AppEvent::WorkerReady { .. }) {
            self.ready.set(Some(std::time::Instant::now()));
        }
        let wake = !matches!(event, AppEvent::AudioSent { .. } | AppEvent::WorkerLog(_));
        self.tx.send(event)?;
        if wake {
            self.overlay.unpark();
        }
        Ok(())
    }
}

fn guarded_run(f: impl FnOnce() -> Result<()>) -> std::result::Result<(), String> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(result) => result.map_err(|e| e.to_string()),
        Err(payload) => {
            let msg = payload
                .downcast_ref::<String>()
                .map(String::as_str)
                .or_else(|| payload.downcast_ref::<&str>().copied())
                .unwrap_or("未知异常");
            Err(format!("识别线程发生内部错误：{msg}"))
        }
    }
}

fn retry_delay(failures: &mut u32, healthy: Duration) -> Duration {
    if healthy >= Duration::from_secs(60) {
        *failures = 0;
    }
    let seconds = (2u64 << (*failures).min(4)).min(30);
    *failures = failures.saturating_add(1);
    Duration::from_secs(seconds)
}

#[test]
fn packet_accounting_does_not_wake_idle_overlay_but_captions_do() {
    let (tx, _rx) = std::sync::mpsc::channel();
    let (ready, waiting) = std::sync::mpsc::channel();
    let waiter = thread::spawn(move || {
        let start = std::time::Instant::now();
        ready.send(thread::current()).unwrap();
        thread::park_timeout(Duration::from_secs(3));
        start.elapsed()
    });
    let events = WorkerEvents {
        tx,
        overlay: waiting.recv().unwrap(),
        ready: std::cell::Cell::new(None),
    };
    events
        .send(AppEvent::AudioSent {
            epoch: 1,
            bytes: 16,
        })
        .unwrap();
    thread::sleep(Duration::from_millis(20));
    assert!(!waiter.is_finished());
    events.send(AppEvent::Caption(None)).unwrap();
    assert!(waiter.join().unwrap() < Duration::from_secs(2));
}

#[test]
fn worker_panic_is_reported_and_retry_delay_resets() {
    assert!(
        guarded_run(|| panic!("worker-test"))
            .unwrap_err()
            .contains("worker-test")
    );
    assert!(guarded_run(|| Ok(())).is_ok());
    let mut count = 0;
    assert_eq!(
        [0; 6].map(|_| retry_delay(&mut count, Duration::ZERO).as_secs()),
        [2, 4, 8, 16, 30, 30]
    );
    assert_eq!(
        retry_delay(&mut count, Duration::from_secs(60)).as_secs(),
        2
    );
}

pub fn spawn(
    path: PathBuf,
    music_only: bool,
    settings: PerformanceSettings,
    stop: Arc<AtomicBool>,
    events: Sender<AppEvent>,
    audio: Receiver<AudioPacket>,
) -> std::io::Result<JoinHandle<()>> {
    let events = WorkerEvents {
        tx: events,
        overlay: thread::current(),
        ready: std::cell::Cell::new(None),
    };
    thread::Builder::new()
        .name("rust-recognition".into())
        .spawn(move || {
            let mut failures = 0;
            while !stop.load(Ordering::Relaxed) {
                if events.send(AppEvent::WorkerStarting).is_err() {
                    break;
                }
                events.ready.set(None);
                let result =
                    guarded_run(|| run(path.clone(), music_only, settings, &stop, &events, &audio));
                clear(&events);
                let Err(e) = result else { break };
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let ready = events.ready.take();
                let delay =
                    retry_delay(&mut failures, ready.map_or(Duration::ZERO, |t| t.elapsed()));
                let phase = if ready.is_some() {
                    "识别中断"
                } else {
                    "资源加载失败"
                };
                let detail = format!("{phase}，{} 秒后重试：{e}", delay.as_secs());
                let _ = events.send(AppEvent::WorkerError(detail.clone()));
                if events.send(AppEvent::WorkerExited { detail }).is_err() {
                    break;
                }
                // Drain stale capture packets while waiting to reopen the resource.
                let start = std::time::Instant::now();
                while start.elapsed() < delay && !stop.load(Ordering::Relaxed) {
                    if matches!(
                        audio.recv_timeout(Duration::from_millis(30)),
                        Err(RecvTimeoutError::Disconnected)
                    ) {
                        return;
                    }
                }
            }
        })
}
fn clear(events: &WorkerEvents) {
    let _ = events.send(AppEvent::Caption(None));
    let _ = events.send(AppEvent::Music(None));
}
fn run(
    path: PathBuf,
    music_only: bool,
    settings: PerformanceSettings,
    stop: &AtomicBool,
    events: &WorkerEvents,
    audio: &Receiver<AudioPacket>,
) -> Result<()> {
    #[cfg(test)]
    let start = std::time::Instant::now();
    let mut engine = Engine::open(&path, music_only)?;
    let mut policy = monitor::Policy::new(settings.profile);
    engine.set_profile(policy.current);
    let mut monitor = settings.monitor.then(monitor::Monitor::default);
    #[cfg(test)]
    let (mut queries, mut lag, mut peak) = (Vec::new(), 0u64, 0u64);
    #[cfg(test)]
    let burst = std::env::var_os("VEYRA_TEST_BURST").is_some();
    #[cfg(test)]
    let (mut merged, mut bridged, mut resets, mut first_air_us) = (0usize, 0usize, 0usize, None);
    #[cfg(test)]
    println!("open_ms={}", start.elapsed().as_millis());
    let channels = engine.channel_ids();
    let loaded = channels.len() as u32;
    events.send(AppEvent::WorkerReady { channels })?;
    events.send(AppEvent::WorkerResources {
        loaded,
        loading: 0,
        issues: vec![],
    })?;
    events.send(AppEvent::WorkerLog("Rust 实时识别已启动".into()))?;
    let mut stream = None;
    let mut pcm = Vec::new();
    let mut converter = None;
    let mut display = Display::default();
    let mut last_end = None;
    let mut perf = Performance::default();
    let mut since_report = std::time::Instant::now();
    let mut pending = None;
    while !stop.load(Ordering::Relaxed) {
        let mut p = match pending
            .take()
            .map(Ok)
            .unwrap_or_else(|| audio.recv_timeout(Duration::from_millis(30)))
        {
            Ok(p) => p,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        let tick = std::time::Instant::now();
        let fmt = p.format;
        fmt.validate().map_err(|e| e.to_string())?;
        if p.samples.len() % fmt.channels as usize != 0 {
            return Err("incomplete capture frame".into());
        }
        #[cfg(not(test))]
        let backlog = crate::audio::qpc_now_us()
            .saturating_sub(backlog::end_us(&p))
            .max(0) as u64;
        #[cfg(test)]
        let backlog = if burst && (54_000_000..62_000_000).contains(&p.playout_us) {
            lag.max(400_000)
        } else {
            lag
        };
        let batch = backlog::drain(&mut p, audio, &mut pending, backlog);
        perf.merged += batch.count - 1;
        perf.dropped_frames = perf.dropped_frames.saturating_add(p.dropped_frames);
        if !p.samples.iter().all(|v| v.is_finite()) {
            return Err("invalid capture samples".into());
        }
        let identity = (p.epoch, fmt);
        let padding = backlog::padding(&p, last_end).filter(|_| stream == Some(identity));
        #[cfg(test)]
        {
            merged += batch.count - 1;
            bridged += usize::from(padding.is_some_and(|n| n > 0));
            resets += usize::from(padding.is_none() && stream.is_some());
        }
        if let Some(pad) = padding {
            if pad != 0 {
                // Silence advances the resampler and song clock without replaying old sound.
                let len = p.samples.len();
                p.samples.resize(len + pad, 0.);
                p.samples.copy_within(..len, pad);
                p.samples[..pad].fill(0.);
                perf.bridged += 1;
            }
        } else {
            perf.resets += u64::from(stream.is_some());
            engine.reset();
            if let Some(m) = &mut monitor {
                m.reset_stream();
            }
            display = Display::default();
            clear(events);
            converter = Some(Converter::new(fmt));
            stream = Some(identity);
        }
        let c = converter.as_mut().unwrap();
        c.push(&p.samples, &mut pcm);
        let end = batch.end;
        last_end = Some(end);
        display.frames += pcm.len() as u64 / 2;
        let origin = end - c.delay_us() - micros(display.frames as f64 / RATE as f64);
        perf.peak_lag_us = perf.peak_lag_us.max(backlog);
        if let Some(m) = &mut monitor {
            m.dropped = m.dropped.saturating_add(p.dropped_frames);
        }
        let rows = engine.push_stereo_live(&pcm, backlog, &mut perf.stats)?;
        let queried = !rows.is_empty();
        for row in rows {
            if let Some(m) = &mut monitor {
                m.observe(&row);
            }
            #[cfg(test)]
            if row.channel == "police_unified"
                && row.cues.iter().any(|c| c.translation.contains("空中支援"))
            {
                let at = origin + micros(row.end_sample as f64 / RATE as f64);
                if (59_000_000..63_000_000).contains(&at) {
                    first_air_us.get_or_insert(at);
                }
            }
            display.publish(&engine, row, origin, events)?;
        }
        let us = tick.elapsed().as_micros() as u64;
        if queried {
            perf.queries_us.push(us);
            if policy.adjust(us, backlog) {
                engine.set_profile(policy.current);
            }
            if let Some(m) = &mut monitor {
                m.record(us);
            }
        }
        if let Some(m) = &mut monitor
            && m.due()
        {
            events.send(AppEvent::Performance(m.summary(backlog, policy.current)))?;
        }
        if since_report.elapsed() >= Duration::from_secs(30) || perf.queries_us.len() >= 1024 {
            events.send(AppEvent::WorkerLog(perf.report()))?;
            since_report = std::time::Instant::now();
        }
        #[cfg(test)]
        {
            if queried {
                queries.push(us)
            }
            lag = lag
                .saturating_add(us)
                .saturating_sub((end - p.playout_us) as u64);
            peak = peak.max(lag);
        }
        for &bytes in &batch.bytes[..batch.count] {
            events.send(AppEvent::AudioSent {
                epoch: p.epoch,
                bytes,
            })?;
        }
    }
    #[cfg(test)]
    if !queries.is_empty() {
        println!("merged={merged} bridged={bridged} resets={resets} first_air_us={first_air_us:?}");
        if burst {
            assert!(merged > 0 && bridged == 1 && resets == 1);
            assert!(first_air_us.is_some_and(|t| t <= 60_260_000));
        }
        queries.sort_unstable();
        println!(
            "queries={} p50_us={} p95_us={} max_us={} simulated_peak_backlog_us={peak}",
            queries.len(),
            queries[queries.len() / 2],
            queries[queries.len() * 95 / 100],
            queries.last().unwrap()
        );
    }
    Ok(())
}
fn micros(seconds: f64) -> i64 {
    (seconds * 1_000_000.).round() as i64
}

#[derive(Default)]
struct Display {
    frames: u64,
    song: Option<MusicState>,
}
impl Display {
    fn publish(
        &mut self,
        engine: &Engine,
        row: Observation,
        origin: i64,
        events: &WorkerEvents,
    ) -> Result<()> {
        let now = row.end_sample as f64 / RATE as f64;
        let music = row.channel == "music";
        let Some(line) = row.timeline.filter(|l| {
            l.state == State::Locked && l.expires > now && l.source_end.is_none_or(|end| end > now)
        }) else {
            if music && self.song.take().is_some() {
                events.send(AppEvent::Music(None))?
            }
            return Ok(());
        };
        let Some(m) = line.support else { return Ok(()) };
        let position = line.position + (now - line.stamp);
        let deadline = line.expires.min(line.source_end.unwrap_or(f64::INFINITY));
        if music {
            let id = &m.candidate.audio_id;
            if self.song.as_ref().is_none_or(|s| s.audio_id != *id) {
                let (info, cues) = engine.music_track(&m.candidate)?;
                let cues = cues
                    .iter()
                    .enumerate()
                    .map(|(i, r)| MusicCue {
                        index: i as i64,
                        start_seconds: r.start,
                        end_seconds: r.end,
                        original: r.source.clone(),
                        translation: r.translation.clone(),
                    })
                    .collect();
                self.song = Some(MusicState {
                    title: info["display_title"]
                        .as_str()
                        .or_else(|| info["title"].as_str())
                        .unwrap_or(id)
                        .into(),
                    artist: info["artist"].as_str().unwrap_or("").into(),
                    instrumental: info["instrumental"].as_bool().unwrap_or(false),
                    audio_id: id.clone(),
                    cues,
                    current_index: -1,
                    position_seconds: 0.,
                    stopped: false,
                    playout_us: 0,
                    valid_until_us: 0,
                });
            }
            let song = self.song.as_mut().unwrap();
            song.position_seconds = position;
            song.stopped = line.reason == Some("stopped_hold");
            song.playout_us = origin + micros(now);
            // Bound stale display if the capture device stops delivering packets.
            song.valid_until_us = origin + micros(deadline.min(now + 1.5));
            song.current_index = song
                .cues
                .iter()
                .find(|r| r.start_seconds <= position && position < r.end_seconds)
                .map_or(-1, |r| r.index);
            events.send(AppEvent::Music(Some(song.clone())))?;
        } else if row.channel == "police_unified" {
            // Keep overlapping cues independent: joining A+B here would
            // duplicate A on the card when the previous snapshot was A.
            for cue in row.cues {
                let until = deadline.min(now + cue.end - position);
                events.send(AppEvent::Caption(Some(police_caption(
                    cue,
                    origin + micros(until),
                ))))?;
            }
        } else if !row.cues.is_empty() {
            let kind = &row.channel;
            let until = row
                .cues
                .iter()
                .map(|r| now + r.end - position)
                .fold(deadline, f64::min);
            let source = row
                .cues
                .iter()
                .map(|r| r.source.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let has_translation = row
                .cues
                .iter()
                .any(|r| !r.translation.trim().is_empty() && r.source != r.translation);
            let translation = row
                .cues
                .iter()
                .map(|r| {
                    if r.translation.trim().is_empty() {
                        &*r.source
                    } else {
                        &*r.translation
                    }
                })
                .collect::<Vec<_>>()
                .join("\n");
            events.send(AppEvent::Caption(Some(CaptionEvent {
                source,
                translation,
                has_translation,
                valid_until_us: origin + micros(until),
                source_kind: kind.into(),
                channels: vec![],
            })))?;
        }
        Ok(())
    }
}

fn police_caption(cue: veyra_dsp::native::Cue, valid_until_us: i64) -> CaptionEvent {
    let has_translation = !cue.translation.trim().is_empty() && cue.translation != cue.source;
    CaptionEvent {
        translation: if has_translation {
            cue.translation
        } else {
            cue.source.clone()
        },
        source: cue.source,
        has_translation,
        valid_until_us,
        source_kind: "police".into(),
        channels: vec![],
    }
}

#[test]
fn overlapping_police_snapshots_do_not_repeat_shared_cues() {
    use crate::config::{Config, RegionKey};
    let mut state = crate::caption::CaptionState::new();
    let cfg = Config::default();
    for (at, lines) in [
        (0, vec!["A"]),
        (250_000, vec!["A", "B"]),
        (500_000, vec!["B"]),
    ] {
        for text in lines {
            let cue = veyra_dsp::native::Cue {
                start: 0.,
                end: 1.,
                source: text.into(),
                translation: String::new(),
                speaker: String::new(),
            };
            state.on_event(Some(police_caption(cue, 800_000)), at, &cfg);
        }
    }
    assert_eq!(
        state.active_for(RegionKey::Police).unwrap().content.main,
        "A\nB"
    );
    state.tick(1_000_000, &cfg);
    assert_eq!(
        state.active_for(RegionKey::Police).unwrap().content.main,
        "B"
    );
}

#[test]
#[ignore = "requires external Flash FM DJ overlap replay (44100 Hz stereo s16le) and manifest"]
fn replay_dj_lyrics() {
    let manifest = PathBuf::from(std::env::var_os("VEYRA_TEST_MANIFEST").unwrap());
    let input = std::fs::read(std::env::var_os("VEYRA_TEST_DJ_PCM").unwrap()).unwrap();
    let mut converter = Converter::new(crate::protocol::AudioFormat {
        sample_rate: 44100,
        channels: 2,
        channel_mask: 3,
    });
    let mut engine = Engine::open(&manifest, true).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let events = WorkerEvents {
        tx,
        overlay: thread::current(),
        ready: std::cell::Cell::new(None),
    };
    let mut cfg = crate::config::Config::default();
    cfg.sharing.enabled = true;
    let mut display = Display::default();
    let mut pcm = Vec::new();
    let mut lyrics = crate::music::MusicController::new();
    let start = std::time::Instant::now();
    let mut lines = std::collections::BTreeSet::new();
    let mut snapshots = 0;
    for block in input.as_chunks::<{ 441 * 4 }>().0.iter().take(4050) {
        let samples: Vec<_> = block
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b) as f32 / 32768.)
            .collect();
        converter.push(&samples, &mut pcm);
        for row in engine.push_stereo(&pcm).unwrap() {
            let at = micros(row.end_sample as f64 / RATE as f64);
            let check = row.channel == "music" && (28_000_000..40_000_000).contains(&at);
            display.publish(&engine, row, 0, &events).unwrap();
            let now = start + Duration::from_micros(at as u64);
            for event in rx.try_iter() {
                if let AppEvent::Music(m) = event {
                    lyrics.on_event(m, at, now, 0);
                }
            }
            lyrics.tick(at, now, 0);
            if check {
                let song = lyrics
                    .active()
                    .unwrap_or_else(|| panic!("music lost at {at}"));
                assert_eq!(song.title, "Jaded");
                let items = crate::sharing::items(&cfg, &crate::CaptionState::new(), Some(song));
                let line = &items[0];
                assert_eq!(line["resource"], "music");
                if let Some(i) = line["index"].as_i64() {
                    assert!(!line["source"].as_str().unwrap().is_empty());
                    lines.insert(i);
                }
                snapshots += 1;
            }
        }
    }
    println!("music snapshots={snapshots}, lyric indices={lines:?}");
    assert_eq!(snapshots, 24);
    assert!(lines.is_superset(&[2, 3, 4, 5].into_iter().collect()));
}
