mod resample;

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
        stop.clone(),
        out,
        rx,
    );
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
    assert!(crate::native_compatible(&serde_json::from_slice(&std::fs::read(&filtered).unwrap()).unwrap()));
    let handle = spawn(filtered.clone(), false, stop.clone(), out, rx);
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
    let sender = thread::spawn(move || {
        let mut bytes = [0u8; 3840];
        for i in 0..packets {
            input.read_exact(&mut bytes).unwrap();
            let samples = bytes
                .chunks_exact(4)
                .map(|v| f32::from_le_bytes(v.try_into().unwrap()))
                .collect();
            tx.send(AudioPacket {
                epoch: 1,
                playout_us: i as i64 * 10000,
                format,
                samples,
            })
            .unwrap();
        }
        tx.send(AudioPacket {
            epoch: 2,
            playout_us: 0,
            format,
            samples: vec![0.; 960],
        })
        .unwrap();
        tx
    });
    let (mut songs, mut police, mut sent) = (0, 0, 0);
    let mut air_support = None;
    let mut cleared = false;
    let mut last = 0;
    while sent <= packets {
        match events.recv_timeout(Duration::from_secs(30)).unwrap() {
            AppEvent::WorkerError(e) => panic!("{e}"),
            AppEvent::AudioSent { .. } => sent += 1,
            AppEvent::Music(Some(s)) => {
                assert!(s.valid_until_us > s.playout_us);
                if s.title == "Gabriela" && s.artist == "KATSEYE" && s.current_index >= 0 {
                    songs += 1;
                    last = s.playout_us;
                }
            }
            AppEvent::Music(None) if sent == packets => cleared = true,
            AppEvent::Caption(Some(c)) if c.source_kind == "police" && c.has_translation => {
                police += 1;
                if (5900..6300).contains(&sent) {
                    println!("dispatch at packet {sent}");
                    if c.translation.contains("空中支援") {
                        air_support.get_or_insert(sent);
                    }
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
    assert!(air_support.is_some_and(|t| t <= 6025), "first air support: {air_support:?}");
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
use veyra_dsp::native::{Engine, Observation, RATE, Result, State};

pub fn spawn(
    path: PathBuf,
    music_only: bool,
    stop: Arc<AtomicBool>,
    events: Sender<AppEvent>,
    audio: Receiver<AudioPacket>,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("rust-recognition".into())
        .spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                if events.send(AppEvent::WorkerStarting).is_err() {
                    break;
                }
                let result = run(path.clone(), music_only, &stop, &events, &audio);
                clear(&events);
                let Err(e) = result else { break };
                let detail = format!("Rust 识别失败，{e}");
                let _ = events.send(AppEvent::WorkerError(detail.clone()));
                if events.send(AppEvent::WorkerExited { detail }).is_err() {
                    break;
                }
                // Drain stale capture packets while waiting to reopen the resource.
                let start = std::time::Instant::now();
                while start.elapsed() < Duration::from_secs(2) && !stop.load(Ordering::Relaxed) {
                    if matches!(
                        audio.recv_timeout(Duration::from_millis(30)),
                        Err(RecvTimeoutError::Disconnected)
                    ) {
                        return;
                    }
                }
            }
        })
        .expect("start native recognition")
}
fn clear(events: &Sender<AppEvent>) {
    let _ = events.send(AppEvent::Caption(None));
    let _ = events.send(AppEvent::Music(None));
}
fn run(
    path: PathBuf,
    music_only: bool,
    stop: &AtomicBool,
    events: &Sender<AppEvent>,
    audio: &Receiver<AudioPacket>,
) -> Result<()> {
    #[cfg(test)]
    let start = std::time::Instant::now();
    let mut engine = Engine::open(&path, music_only)?;
    #[cfg(test)]
    let (mut queries, mut lag, mut peak) = (Vec::new(), 0u64, 0u64);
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
    while !stop.load(Ordering::Relaxed) {
        let p = match audio.recv_timeout(Duration::from_millis(30)) {
            Ok(p) => p,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        #[cfg(test)]
        let tick = std::time::Instant::now();
        let fmt = p.format;
        fmt.validate().map_err(|e| e.to_string())?;
        if p.samples.len() % fmt.channels as usize != 0 || !p.samples.iter().all(|v| v.is_finite())
        {
            return Err("invalid capture samples".into());
        }
        let identity = (p.epoch, fmt);
        if stream != Some(identity)
            || last_end.is_some_and(|last: i64| p.playout_us.abs_diff(last) > 100_000)
        {
            engine.reset();
            display = Display::default();
            clear(events);
            converter = Some(Converter::new(fmt));
            stream = Some(identity);
        }
        let c = converter.as_mut().unwrap();
        c.push(&p.samples, &mut pcm);
        let end = p.playout_us
            + (p.samples.len() / fmt.channels as usize) as i64 * 1_000_000
                / i64::from(fmt.sample_rate);
        last_end = Some(end);
        display.frames += pcm.len() as u64 / 2;
        let origin = end - c.delay_us() - micros(display.frames as f64 / RATE as f64);
        let rows = engine.push_stereo(&pcm)?;
        #[cfg(test)]
        let queried = !rows.is_empty();
        for row in rows {
            display.publish(&engine, row, origin, events)?;
        }
        #[cfg(test)]
        {
            let us = tick.elapsed().as_micros() as u64;
            if queried {
                queries.push(us)
            }
            lag = lag
                .saturating_add(us)
                .saturating_sub((end - p.playout_us) as u64);
            peak = peak.max(lag);
        }
        events.send(AppEvent::AudioSent {
            epoch: p.epoch,
            bytes: p.samples.len() * 4,
        })?;
    }
    #[cfg(test)]
    if !queries.is_empty() {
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
        events: &Sender<AppEvent>,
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
                    playout_us: 0,
                    valid_until_us: 0,
                });
            }
            let song = self.song.as_mut().unwrap();
            song.position_seconds = position;
            song.playout_us = origin + micros(now);
            // Bound stale display if the capture device stops delivering packets.
            song.valid_until_us = origin + micros(deadline.min(now + 1.5));
            song.current_index = song
                .cues
                .iter()
                .find(|r| r.start_seconds <= position && position < r.end_seconds)
                .map_or(-1, |r| r.index);
            events.send(AppEvent::Music(Some(song.clone())))?;
        } else if !row.cues.is_empty() {
            let kind = if row.channel == "police_unified" {
                "police"
            } else {
                &row.channel
            };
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
