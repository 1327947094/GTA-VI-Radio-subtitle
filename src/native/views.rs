use super::*;
use std::collections::hash_map::Entry;
pub(super) struct Cache<'a> {
    prepared: Option<Prepared>,
    scratch: &'a mut Scratch,
    lag_us: u64,
    stats: &'a mut QueryStats,
    marks: HashMap<(&'static str, usize, u64), Vec<[u32; 2]>>,
    spectra: &'a mut Spectra,
    active: Option<(&'static str, usize)>,
}
impl<'a> Cache<'a> {
    pub(super) fn add_stats(&mut self, stats: QueryStats) {
        self.stats.police_probes += stats.police_probes;
        self.stats.rescues += stats.rescues;
        self.stats.skipped += stats.skipped;
    }
    pub(super) fn new(
        lag_us: u64,
        stats: &'a mut QueryStats,
        scratch: &'a mut Scratch,
        spectra: &'a mut Spectra,
    ) -> Self {
        Self {
            prepared: None,
            lag_us,
            stats,
            scratch,
            marks: HashMap::new(),
            spectra,
            active: None,
        }
    }

    // Density retries and enhanced passes run consecutively for one view.
    // Normalization depends on the whole window. Only raw FFT frames in
    // Scratch can survive a view change, after comparing the complete PCM.
    fn select(&mut self, view: &'static str, len: usize) {
        if self.active != Some((view, len)) {
            self.active = Some((view, len));
            for matrix in &mut *self.spectra {
                matrix.clear();
            }
        }
    }
}

// Only the last side may stop after its raw pass. Complete sweeps are
// scheduled independently of the signal, even under sustained backlog.
fn budget_side(profile: Profile, lag_us: u64, tick: u64) -> Option<&'static str> {
    let period = match (profile, lag_us) {
        (Profile::Accurate, 0..100_000) => return None,
        (Profile::Eco, _) => 4,
        (_, 0..100_000) => 2,
        (_, 100_000..250_000) => 3,
        _ => 4,
    };
    if tick.is_multiple_of(period) {
        return None;
    }
    let turn = tick - tick / period;
    Some(if turn % 2 == 1 { "left" } else { "right" })
}

// Differencing attenuates bass. Strong shared transients may be centered
// speech over stereo music. Keep both sides for those, imbalanced inputs,
// and phase cancellation. This signal only protects work, never adds votes.
fn protect_stereo(left: &[f32], right: &[f32]) -> bool {
    let (ll, rr, lr) = stereo_differences(left, right);
    ll >= 2. * rr || rr >= 2. * ll || 4. * lr * lr >= ll * rr
}

fn stereo_differences(left: &[f32], right: &[f32]) -> (f64, f64, f64) {
    let (mut ll, mut rr, mut lr) = (0., 0., 0.);
    for (l, r) in left.windows(2).zip(right.windows(2)) {
        let x = l[1] as f64 - l[0] as f64;
        let y = r[1] as f64 - r[0] as f64;
        ll += x * x;
        rr += y * y;
        lr += x * y;
    }
    (ll, rr, lr)
}

#[test]
fn stereo_guard_protects_shared_or_one_sided_audio() {
    let l = [0., 1., 1., 0., 0.];
    let r = [0., 0., 1., 1., 0.];
    assert!(!protect_stereo(&l, &r));
    assert!(protect_stereo(&l, &l));
    assert!(protect_stereo(&l, &l.map(|x| -x)));
    assert!(protect_stereo(&l, &r.map(|x| 0.1 * x)));
    assert!(protect_stereo(&l, &[0.; 5]));
}

fn has_lead(e: &Evidence) -> bool {
    e.weak_lead
        || e.ambiguous
        || e.raw.is_some()
        || e.discovery.is_some()
        || e.continuation.is_some()
}

#[test]
fn profile_budgets_keep_periodic_sweeps_and_backlog_protection() {
    for (profile, lag, skips) in [
        (Profile::Accurate, 0, 0),
        (Profile::Balanced, 0, 6),
        (Profile::Eco, 0, 9),
        (Profile::Accurate, 100_000, 8),
    ] {
        assert_eq!(
            (0..12)
                .filter(|&tick| budget_side(profile, lag, tick).is_some())
                .count(),
            skips
        );
    }
}

#[test]
fn rescue_budget_protects_leads_and_periodic_sweeps() {
    for (lag, expected) in [(0, 6), (99_999, 6), (100_000, 8), (250_000, 9)] {
        let mut skipped = 0;
        for tick in 0..12 {
            if let Some(side) = budget_side(Profile::Balanced, lag, tick) {
                assert!(matches!(side, "left" | "right"));
                assert_ne!(budget_side(Profile::Balanced, lag, tick + 1), Some(side));
                skipped += 1;
            }
        }
        assert_eq!(skipped, expected);
    }
    assert!(has_lead(&Evidence {
        weak_lead: true,
        ..Default::default()
    }));
    assert!(has_lead(&Evidence {
        ambiguous: true,
        ..Default::default()
    }));
    assert!(!has_lead(&Evidence::default()));
}
pub(super) struct Outcome {
    pub view: &'static str,
    pub stage: &'static str,
    pub num: usize,
    pub evidence: Evidence,
    pub silent: bool,
}
fn recent<'a>(pcm: &'a [f32], c: &Config) -> &'a [f32] {
    let n = ((0.35f64.min(c.interval) * RATE as f64).round_ties_even() as usize).min(pcm.len());
    &pcm[pcm.len() - n..]
}
fn quiet(pcm: &[f32], c: &Config) -> bool {
    let tail = recent(pcm, c);
    let power = tail.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / tail.len() as f64;
    10. * power.log10() < c.silence_db
}

// Power imbalance or destructive interference can hide a clean side in the mix.
fn music_interference(left: &[f32], right: &[f32]) -> bool {
    let (ll, rr, lr) = stereo_differences(left, right);
    ll > 0. && rr > 0. && (ll >= 2. * rr || rr >= 2. * ll || 4. * lr <= -(ll + rr))
}
fn same_reply(near: Option<(i64, f64)>, dense: &tracker::Match, c: &Config) -> bool {
    c.confirm >= 2
        && dense.candidate.votes >= c.min_votes
        && dense.evidence_age <= c.interval
        && near.is_some_and(|(track, pos)| {
            track == dense.candidate.track
                && (pos - dense.candidate.position).abs() <= c.track_error
        })
}

fn fingerprints<'a>(
    cache: &'a mut Cache,
    view: &'static str,
    pcm: &[f32],
    density: f64,
) -> Result<&'a [[u32; 2]]> {
    cache.select(view, pcm.len());
    Ok(
        match cache.marks.entry((view, pcm.len(), density.to_bits())) {
            Entry::Occupied(v) => v.into_mut(),
            Entry::Vacant(v) => v.insert(extract_cached(
                pcm,
                density,
                [0, 128],
                false,
                Some(cache.spectra),
                cache.scratch,
            )?),
        },
    )
}

struct Prepared {
    raw: Vec<[u32; 2]>,
    merged: std::result::Result<Vec<[u32; 2]>, String>,
}

fn rescue(
    mut merged: Vec<[u32; 2]>,
    pcm: &[f32],
    view: &'static str,
    c: &Config,
    cache: &mut Cache,
) -> Result<Vec<[u32; 2]>> {
    merged.extend(extract_cached(
        pcm,
        c.density,
        [64, 192],
        false,
        None,
        cache.scratch,
    )?);
    merged.extend(extract_cached(
        pcm,
        c.density,
        [0, 128],
        true,
        Some(cache.spectra),
        cache.scratch,
    )?);
    if c.overlap_density > 0. && c.overlap_density != c.density {
        merged.extend_from_slice(fingerprints(cache, view, pcm, c.overlap_density)?)
    }
    // Extraction has finished. Its set is cleared before each new pass.
    let seen = &mut cache.scratch.seen;
    seen.clear();
    seen.reserve(merged.len());
    merged.retain(|&p| seen.insert(p));
    Ok(merged)
}

struct Job {
    name: &'static str,
    pcm: Vec<f32>,
    reply: std::sync::mpsc::SyncSender<Prepared>,
}

pub(super) struct SideWorker {
    jobs: Option<std::sync::mpsc::SyncSender<Job>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SideWorker {
    pub(super) fn start(cfg: Config) -> std::io::Result<Self> {
        let (jobs, input) = std::sync::mpsc::sync_channel::<Job>(1);
        let thread = std::thread::Builder::new()
            .name("police-fingerprints".into())
            .spawn(move || {
                let mut scratch = Scratch::default();
                let mut spectra = Spectra::default();
                while let Ok(job) = input.recv() {
                    let mut stats = QueryStats::default();
                    let mut cache = Cache::new(0, &mut stats, &mut scratch, &mut spectra);
                    if let Ok(rows) = fingerprints(&mut cache, job.name, &job.pcm, cfg.density) {
                        let raw = rows.to_vec();
                        let merged = rescue(raw.clone(), &job.pcm, job.name, &cfg, &mut cache)
                            .map_err(|e| e.to_string());
                        let _ = job.reply.send(Prepared { raw, merged });
                    }
                }
            })?;
        Ok(Self {
            jobs: Some(jobs),
            thread: Some(thread),
        })
    }
    fn submit(
        &self,
        name: &'static str,
        pcm: &[f32],
    ) -> Option<std::sync::mpsc::Receiver<Prepared>> {
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        self.jobs
            .as_ref()?
            .try_send(Job {
                name,
                pcm: pcm.to_vec(),
                reply,
            })
            .ok()?;
        Some(rx)
    }
}

impl Drop for SideWorker {
    fn drop(&mut self) {
        drop(self.jobs.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Channel {
    pub(super) fn search(
        &mut self,
        mid: &[f32],
        sides: Option<[&[f32]; 2]>,
        now: f64,
        cache: &mut Cache,
    ) -> Result<Outcome> {
        let outcome = self.search_inner(mid, sides, now, cache);
        // Results own their data. Release resident file pages even on errors.
        #[cfg(windows)]
        self.index.release_view();
        outcome
    }

    fn search_inner(
        &mut self,
        mid: &[f32],
        sides: Option<[&[f32]; 2]>,
        now: f64,
        cache: &mut Cache,
    ) -> Result<Outcome> {
        let police = self.id == "police_unified";
        if self.id == "music"
            && let Some([left, right]) = sides
        {
            let c = &self.cfg;
            let cancelled = quiet(mid, c) && !quiet(left, c) && !quiet(right, c);
            // Feed the playback clock once, even when the channels cancel.
            let monitor = if cancelled { left } else { mid };
            let hint = self.tracker.feed(monitor, now, quiet(monitor, c));
            let mixed = self.search_view("mid", mid, now, hint, cache, false)?;
            let e = &mixed.evidence;
            if cache.lag_us >= 100_000
                || e.discovery.is_some()
                || e.continuation.is_some()
                || e.reanchor.is_some()
                || e.ambiguous
                || (mixed.silent && !cancelled)
                || (self.profile == Profile::Eco && self.tick % 4 >= 2 && !cancelled)
                || !(music_interference(left, right)
                    || self.profile == Profile::Accurate && left != right)
            {
                return Ok(mixed);
            }
            let mut results = vec![mixed];
            for (view, pcm) in [("left", left), ("right", right)] {
                if view == "right" && cancelled && mid.iter().all(|&x| x == 0.) {
                    break; // Exact opposites have identical magnitude spectra.
                }
                let side = self.search_view(view, pcm, now, hint, cache, false)?;
                let evidence = &side.evidence;
                if evidence.discovery.is_some()
                    || evidence.continuation.is_some()
                    || evidence.reanchor.is_some()
                {
                    results.push(side);
                }
            }
            return Ok(choose(results, self.cfg.track_error));
        }
        let hint = self.tracker.feed(mid, now, quiet(mid, &self.cfg));
        let mut inputs = vec![("mid", mid)];
        if (police || self.id == "npc")
            && let Some(parts) = sides
        {
            for (name, x) in ["left", "right"].into_iter().zip(parts) {
                if !inputs.iter().any(|&(_, y)| x == y) {
                    inputs.push((name, x))
                }
            }
        }
        let budget = if police
            && inputs.len() == 3
            && self.tracker.pending(now).is_none()
            && self.tracker.expected(now, &self.cfg).is_none()
        {
            budget_side(self.profile, cache.lag_us, self.tick)
                .filter(|_| !protect_stereo(inputs[1].1, inputs[2].1))
        } else {
            None
        };
        // Query the budgeted side last, then restore the original tie order.
        if budget == Some("left") {
            inputs.swap(1, 2);
        }
        let mut results = Vec::with_capacity(inputs.len());
        // At most one side ahead. Jobs own their samples and a private reply
        // channel, so an early exit can never feed stale marks into a new tick.
        let mut next = None;
        for (i, &(name, pcm)) in inputs.iter().enumerate() {
            cache.prepared = next
                .take()
                .and_then(|rx: std::sync::mpsc::Receiver<Prepared>| rx.recv().ok());
            if budget.is_none()
                && cache.lag_us < 100_000
                && let Some(worker) = &self.side
                && let Some(&(side, samples)) = inputs.get(i + 1)
                && !quiet(samples, &self.cfg)
            {
                next = worker.submit(side, samples);
            }
            let may_skip = budget == Some(name)
                && results
                    .iter()
                    .all(|r: &Outcome| !r.silent && !has_lead(&r.evidence));
            let result = self.search_view(name, pcm, now, hint, cache, may_skip)?;
            // Single-window confirmation still needs a side-view conflict check.
            let done = police
                && name == "mid"
                && !result.evidence.split
                && result.evidence.discovery.is_some();
            results.push(result);
            if done {
                break;
            }
        }
        if budget == Some("left") {
            inputs.swap(1, 2);
            if results.len() == 3 {
                results.swap(1, 2);
            }
        }
        let mut selected = choose(results, self.cfg.track_error);
        if police
            && !selected.silent
            && !selected.evidence.ambiguous
            && selected.evidence.discovery.is_none()
            && let Some((seed, age)) = self.tracker.pending(now)
        {
            for (name, x) in inputs {
                if quiet(x, &self.cfg) {
                    continue;
                }
                if let Some(m) = self.index.spectral(x, seed, age, &self.cfg)? {
                    selected.evidence.discovery = Some(m);
                    selected.evidence.directed = true;
                    selected.view = name;
                    selected.stage = "spectral";
                    break;
                }
            }
        }
        Ok(selected)
    }
    fn search_view(
        &mut self,
        view: &'static str,
        pcm: &[f32],
        now: f64,
        hint: Option<(i64, f64)>,
        cache: &mut Cache,
        may_skip: bool,
    ) -> Result<Outcome> {
        let c = &self.cfg;
        let mut out = Outcome {
            view,
            stage: "raw",
            num: 0,
            evidence: Evidence::default(),
            silent: quiet(pcm, c),
        };
        if out.silent {
            out.stage = "silent";
            return Ok(out);
        }
        if self.id == "police_unified" {
            cache.stats.police_probes += 1;
        }
        let prepared = cache.prepared.take();
        let rows = match &prepared {
            Some(p) => &p.raw[..],
            None => fingerprints(cache, view, pcm, c.density)?,
        };
        out.num = rows.len();
        if self.id == "police_unified" {
            let pending = self.tracker.pending(now);
            out.evidence = self.index.police(rows, c, pcm, pending, false)?;
            if out.evidence.directed {
                out.stage = "waveform"
            }
            if out.evidence.discovery.is_none() && !out.evidence.ambiguous {
                if may_skip && !has_lead(&out.evidence) {
                    cache.stats.skipped += 1;
                    return Ok(out);
                }
                let raw_lead = has_lead(&out.evidence);
                let raw = prepared.is_none().then(|| rows.to_vec());
                cache.stats.rescues += 1;
                let merged = match raw {
                    Some(rows) => rescue(rows, pcm, view, c, cache)?,
                    None => prepared.ok_or("missing side fingerprints")?.merged?,
                };
                out.num = merged.len();
                out.stage = "rescue";
                out.evidence = self.index.police(&merged, c, pcm, None, view == "mid")?;
                out.evidence.weak_lead |= raw_lead;
            }
        } else {
            let dur = pcm.len() as f64 / RATE as f64;
            let expected = self.tracker.expected(now, c);
            let elapsed = self.tracker.elapsed(now, c);
            out.evidence = self.index.probe(rows, c, dur, expected, elapsed, hint)?;
            let e = &out.evidence;
            let music_side = self.id == "music" && view != "mid";
            if (expected.is_none() || music_side && e.continuation.is_none())
                && e.discovery.is_none()
                && !e.ambiguous
                && e.reanchor.is_none()
                && c.overlap_density > 0.
                && c.overlap_density != c.density
            {
                let dense = fingerprints(cache, view, pcm, c.overlap_density)?;
                let retry = self.index.probe(dense, c, dur, expected, elapsed, None)?;
                if let Some(m) = &retry.discovery
                    && 2 * m.candidate.votes >= 5 * m.runner_up
                    && (m.candidate.votes >= c.min_votes + 3
                        || (self.id == "npc"
                            && !retry.ambiguous
                            && same_reply(e.near_hit, m, c)
                            && self.captions.supports_reply(&m.candidate.audio_id, now)))
                {
                    out.stage = if m.candidate.votes < c.min_votes + 3 {
                        "npc_reply"
                    } else {
                        "dense"
                    };
                    out.evidence = retry;
                    out.num = dense.len();
                }
            }
        }
        Ok(out)
    }
}

#[test]
fn spectra_are_isolated_across_views_lengths_and_ticks() {
    let audio: Vec<_> = (0..8192)
        .map(|i| ((i as f64 * 0.002).powi(2)).sin() as f32)
        .collect();
    let silence = vec![0.; audio.len()];
    let mut stats = QueryStats::default();
    let mut scratch = Scratch::default();
    let mut spectra = Spectra::default();
    {
        let mut cache = Cache::new(0, &mut stats, &mut scratch, &mut spectra);
        assert!(
            !fingerprints(&mut cache, "left", &audio, 70.)
                .unwrap()
                .is_empty()
        );
        assert!(
            fingerprints(&mut cache, "right", &silence, 70.)
                .unwrap()
                .is_empty()
        );
        let short = &audio[2048..];
        assert_eq!(
            fingerprints(&mut cache, "left", short, 70.).unwrap(),
            marks(short, 70.).unwrap()
        );
        // Revisit the original window via a marks hit before a dense pass.
        fingerprints(&mut cache, "left", &audio, 70.).unwrap();
        assert_eq!(
            fingerprints(&mut cache, "left", &audio, 140.).unwrap(),
            marks(&audio, 140.).unwrap()
        );
    }
    let capacity = spectra[0].capacity();
    assert!(capacity > 0);
    let mut cache = Cache::new(0, &mut stats, &mut scratch, &mut spectra);
    assert!(
        fingerprints(&mut cache, "left", &silence, 140.)
            .unwrap()
            .is_empty()
    );
    assert_eq!(spectra[0].capacity(), capacity);
}

fn choose(mut results: Vec<Outcome>, error: f64) -> Outcome {
    let mut best = 0;
    let mut first: Option<&tracker::Match> = None;
    let mut rank = (false, -1., 0);
    let silent = results.iter().all(|r| r.silent);
    for (i, r) in results.iter().enumerate() {
        let e = &r.evidence;
        let strong = e.reanchor.as_ref().or(e.discovery.as_ref());
        if let Some(m) = strong {
            if let Some(prev) = first {
                if prev.candidate.audio_id != m.candidate.audio_id
                    || (prev.candidate.position - m.candidate.position).abs() > error
                {
                    let mut mid = results.remove(0);
                    mid.evidence = Evidence {
                        ambiguous: true,
                        continuation: mid.evidence.continuation,
                        ..Default::default()
                    };
                    mid.stage = "conflict";
                    mid.silent = silent;
                    return mid;
                }
            } else {
                first = Some(m)
            }
        }
        if let Some(m) = strong.or(e.continuation.as_ref()) {
            let key = (strong.is_some(), m.confidence, m.candidate.votes);
            if key > rank {
                best = i;
                rank = key
            }
        } else if rank.1 < 0. && (e.ambiguous || results[best].silent && !r.silent) {
            best = i
        }
    }
    let mut chosen = results.swap_remove(best);
    chosen.silent = silent;
    chosen
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn music_retry_requires_imbalance_or_cancellation() {
        let x = [0., 1., 1., 0., 0.];
        let y = [0., 0., 1., 1., 0.];
        assert!(!music_interference(&x, &x));
        assert!(!music_interference(&x, &y));
        assert!(!music_interference(&x, &[0.; 5]));
        assert!(!music_interference(&[0.; 4], &[0.; 4]));
        assert!(music_interference(&x, &x.map(|v| -v)));
        assert!(music_interference(&x, &y.map(|v| v * 2.)));
        assert!(music_interference(&x.map(|v| v * 2.), &y));
    }
    fn hit(view: &'static str, id: i64, pos: f64, votes: usize) -> Outcome {
        let m = tracker::Match {
            duration: 10.,
            candidate: Candidate {
                track: id,
                audio_id: id.to_string(),
                position: pos,
                votes,
            },
            runner_up: 0,
            confidence: 0.8,
            evidence_age: 0.,
        };
        Outcome {
            view,
            num: 20,
            stage: "raw",
            silent: false,
            evidence: Evidence {
                discovery: Some(m),
                ..Default::default()
            },
        }
    }
    #[test]
    fn npc_reply_requires_fresh_aligned_audio_and_two_windows() {
        let mut c = Config::default();
        let mut tr = Tracker::new("npc", false, &mut c);
        let mut first = hit("mid", 2, 0.5, 9).evidence;
        let m = first.discovery.as_mut().unwrap();
        assert!(!same_reply(None, m, &c));
        assert!(!same_reply(Some((1, 0.5)), m, &c));
        assert!(!same_reply(Some((2, 0.9)), m, &c));
        m.evidence_age = 0.55;
        assert!(!same_reply(Some((2, 0.5)), m, &c));
        m.evidence_age = 0.1;
        assert!(same_reply(Some((2, 0.5)), m, &c));
        assert_ne!(tr.update(first, 2., false, &c).state, State::Locked);
        let second = hit("mid", 2, 1., 9).evidence;
        assert_eq!(tr.update(second, 2.5, false, &c).state, State::Locked);
    }

    #[test]
    fn music_reanchor_cannot_override_conflicting_discovery() {
        let mut left = hit("left", 1, 10., 16);
        left.evidence.reanchor = left.evidence.discovery.take();
        let result = choose(vec![left, hit("right", 2, 10., 13)], 0.24);
        assert_eq!(result.stage, "conflict");
        assert!(result.evidence.ambiguous);
        assert!(result.evidence.discovery.is_none() && result.evidence.reanchor.is_none());
    }

    #[test]
    fn sparse_mid_rescue_cannot_override_conflicting_side() {
        let result = choose(vec![hit("mid", 1, 1., 5), hit("right", 2, 1., 12)], 0.24);
        assert_eq!(result.stage, "conflict");
        assert!(result.evidence.ambiguous && result.evidence.discovery.is_none());
    }

    #[test]
    fn disagreement_blocks_discovery_and_agreement_does_not_sum_votes() {
        for (id, pos) in [(2, 1.), (1, 1.5)] {
            let r = choose(
                vec![hit("left", 1, 1., 10), hit("right", id, pos, 18)],
                0.24,
            );
            assert!(r.evidence.ambiguous && r.evidence.discovery.is_none());
        }
        let r = choose(vec![hit("left", 1, 1., 10), hit("right", 1, 1.1, 18)], 0.24);
        assert_eq!(r.view, "right");
        assert_eq!(r.evidence.discovery.unwrap().candidate.votes, 18);
    }
}
