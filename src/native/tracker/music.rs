use super::{Config, Evidence, State, Tracker};
use crate::native::RATE;

const HOLD: f64 = 30.;
const SUPPORT: f64 = 10.;
const MASKED: f64 = 22.;
const DROPOUT: f64 = 1.5;
// Allow two more half-second probes to verify an overlapping voice.
const VERIFY_VOICE: f64 = DROPOUT + 1.;

#[derive(Default)]
pub(super) struct Music {
    pub music_only: bool,
    pub playing: bool,
    pub audible: Option<f64>,
    pub stopped: Option<f64>,
    pub checked: Option<f64>,
    pub recovered: Option<f64>,
    pub quiet: bool,
    pub stable: u8,
    pub police_at: Option<f64>,
    pub(super) dj_until: Option<f64>,
    pub(super) voice_enabled: bool,
    pub(super) strong: u8,
}

impl Tracker {
    // Only bridge an established song already playing when the DJ cuts in.
    // Never move the last music match or extend the deadline on each radio tick.
    pub(in crate::native) fn confirmed_dj(&mut self, now: f64, end: f64) {
        if let Some(m) = &mut self.music
            && self.line.state == State::Locked
            && m.playing
            && m.stable >= 3
            && m.strong >= 2
            && now - self.line.stamp <= VERIFY_VOICE
            && self.pending.is_none()
            && m.dj_until.is_none_or(|until| until <= now)
        {
            m.dj_until = Some((end + 2.).min(self.line.stamp + MASKED));
        }
    }

    pub(in crate::native) fn set_voice_enabled(&mut self, radio: bool, dispatch: bool) {
        if let Some(music) = self.music.as_mut() {
            music.voice_enabled = radio || (dispatch && !music.music_only);
        }
    }

    pub(in crate::native) fn feed(
        &mut self,
        pcm: &[f32],
        now: f64,
        silent: bool,
    ) -> Option<(i64, f64)> {
        let music = self.music.as_mut()?;
        music.feed(pcm, self.last, now);
        let (id, pos, stamp) = self.anchor?;
        if silent
            || !music.playing
            || now - stamp >= HOLD
            || self.source_end.is_some_and(|end| now >= end)
            || music.checked.is_some_and(|last| now - last < 0.5)
        {
            return None;
        }
        Some((id, pos + now - stamp))
    }
}

impl Music {
    // Only inspect newly arrived PCM. The first window starts monitoring at its tail.
    fn feed(&mut self, pcm: &[f32], last: Option<f64>, now: f64) {
        const FRAME: usize = (RATE + 10) / 20;
        let n = last
            .map_or(FRAME, |t| {
                ((now - t) * RATE as f64).round_ties_even() as usize
            })
            .min(pcm.len());
        for (i, block) in pcm[pcm.len() - n..].chunks(FRAME).enumerate() {
            if block.len() < FRAME / 2 {
                break;
            }
            let end = now - (n - i * FRAME - block.len()) as f64 / RATE as f64;
            let power =
                block.iter().map(|&x| f64::from(x).powi(2)).sum::<f64>() / block.len() as f64;
            let limit = if self.playing { -68. } else { -62. };
            if 10. * power.log10() >= limit {
                self.playing = true;
                self.audible = Some(end);
            } else if self.audible.is_some_and(|t| end - t > 0.35) {
                self.playing = false;
            }
        }
    }
    fn grace(&self, confirmed: f64, now: f64) -> f64 {
        let mut grace = if self.stable >= 3 && self.police_at.is_none_or(|t| confirmed - t > 4.) {
            DROPOUT
        } else {
            SUPPORT
        };
        if self.music_only {
            if self.quiet {
                grace = grace.max(6.)
            }
            if self
                .recovered
                .is_some_and(|t| (0.0..=SUPPORT).contains(&(confirmed - t)))
            {
                grace = MASKED
            }
        }
        if let Some(t) = self.police_at
            && t > confirmed
            && t <= now
        {
            grace = MASKED.min(t - confirmed + 12.)
        }
        grace
    }
    pub fn update(
        &mut self,
        tr: &mut Tracker,
        mut e: Evidence,
        now: f64,
        silent: bool,
        c: &Config,
    ) {
        let reason = self.advance(tr, &mut e, now, silent, c);
        if tr.line.state == State::Locked && tr.line.source_end.is_some_and(|end| now >= end) {
            tr.blank(State::Lost);
            tr.line.reason = Some("source_end");
        } else {
            tr.line.reason = Some(reason);
        }
    }
    fn advance(
        &mut self,
        tr: &mut Tracker,
        e: &mut Evidence,
        now: f64,
        silent: bool,
        c: &Config,
    ) -> &'static str {
        let old = tr.line.clone();
        let id = old.support.as_ref().map(|m| m.candidate.track);
        if silent
            || !self.playing
            || id.is_none()
            || e.discovery
                .as_ref()
                .is_some_and(|m| Some(m.candidate.track) != id)
        {
            self.dj_until = None;
        }
        let elapsed = now - old.stamp;
        let holding = id.is_some() && elapsed < HOLD;
        // DJ or dispatch verification may finish just after the normal dropout.
        // Never advance the evidence stamp on a prediction, or the extra
        // second could renew itself for as long as background audio plays.
        let wait_for_voice = self.voice_enabled
            && self.strong >= 2
            && self.stable >= 3
            && !silent
            && !e.ambiguous
            && e.raw.is_none()
            && e.discovery.is_none()
            && tr.pending.is_none();
        if self.music_only && silent && holding {
            self.quiet = true
        }
        if e.rechecked {
            self.checked = Some(now)
        }
        let recovery = e.reanchor.take();
        let recovered = recovery.is_some();
        if let Some(m) = recovery {
            tr.revision += 1;
            let pos = m.candidate.position;
            tr.lock(m, pos, now, c);
        } else {
            if holding && !self.playing {
                if now - *self.stopped.get_or_insert(now) < 3. {
                    return "stopped_hold";
                }
                self.stopped = None;
                tr.base(Evidence::default(), now, true, c);
                return "stopped_3s";
            }
            if self.playing {
                self.stopped = None
            }
            let saved = tr.anchor;
            if !e.can_switch
                && let Some(track) = id
                && e.discovery
                    .as_ref()
                    .is_some_and(|m| m.candidate.track != track)
            {
                tr.anchor = None;
            }
            tr.base(std::mem::take(e), now, false, c);
            if tr.anchor.is_none() {
                tr.anchor = saved
            }
        }
        if tr.line.state == State::Locked && tr.line.stamp == now {
            let same = id == tr.anchor.map(|a| a.0);
            if !same {
                self.dj_until = None;
                self.recovered = None
            } else if elapsed >= 2. {
                // Weak local support can correct the playhead, but cannot by
                // itself justify a long hold after a new gap.
                self.recovered = tr
                    .line
                    .support
                    .as_ref()
                    .filter(|m| m.candidate.votes >= c.min_votes)
                    .map(|_| now)
            }
            self.stable = if same && elapsed <= DROPOUT {
                (self.stable + 1).min(3)
            } else {
                1
            };
            if self.stable == 1 {
                self.strong = 0;
            }
            self.strong = if tr.line.support.as_ref().is_some_and(|m| {
                m.candidate.votes >= 3 * c.min_votes && m.candidate.votes >= 2 * m.runner_up
            }) {
                (self.strong + 1).min(2)
            } else {
                0
            };
            self.checked = None;
            self.stopped = None;
            self.quiet = false;
            tr.line.expires = (now + HOLD).min(tr.line.source_end.unwrap());
            return if recovered { "reanchored" } else { "confirmed" };
        }
        if holding && self.playing {
            let mut grace = self.grace(old.stamp, now);
            if wait_for_voice && grace == DROPOUT {
                grace = VERIFY_VOICE;
            }
            if let Some(until) = self.dj_until {
                grace = grace.max(until - old.stamp);
            }
            let pending = tr.pending.as_ref().is_some_and(|p| Some(p.0.track) == id);
            if elapsed >= grace && !(pending && elapsed < MASKED.min(grace + 0.5)) {
                tr.blank(State::Lost);
                return "unsupported";
            }
            tr.line = old;
            return "held_playing";
        }
        "searching"
    }
}
