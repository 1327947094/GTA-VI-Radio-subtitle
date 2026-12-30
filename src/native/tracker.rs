use super::{Candidate, Config};
use serde::Serialize;
mod music;
use music::Music;

#[derive(Clone, Debug, Serialize)]
pub struct Match {
    pub duration: f64,
    #[serde(flatten)]
    pub candidate: Candidate,
    pub runner_up: usize,
    pub confidence: f64,
    pub evidence_age: f64,
}

#[derive(Default)]
pub(super) struct Evidence {
    // Scheduling hint only. Never used to confirm a match.
    pub weak_lead: bool,
    // Below the discovery threshold. Only corroborates a separate NPC dense pass.
    pub near_hit: Option<(i64, f64)>,
    pub directed: bool,
    pub ambiguous: bool,
    pub split: bool,
    pub rechecked: bool,
    pub reanchor: Option<Match>,
    pub raw: Option<Candidate>,
    pub discovery: Option<Match>,
    pub continuation: Option<Match>,
    pub can_switch: bool,
    pub can_confirm_switch: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Default, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum State {
    #[default]
    Searching,
    Locked,
    Switching,
    Lost,
}

#[derive(Default, Debug, Clone, Serialize)]
pub struct Timeline {
    pub source_end: Option<f64>,
    pub reason: Option<&'static str>,
    pub state: State,
    pub position: f64,
    pub stamp: f64,
    pub expires: f64,
    pub revision: u64,
    pub support: Option<Match>,
}

#[derive(Default)]
pub(super) struct Tracker {
    police: bool,
    radio: bool,
    music: Option<Music>,
    source_end: Option<f64>,
    line: Timeline,
    anchor: Option<(i64, f64, f64)>,
    pending: Option<(Candidate, f64, usize)>,
    revision: u64,
    last: Option<f64>,
}

impl Tracker {
    pub fn pending(&self, now: f64) -> Option<(&Candidate, f64)> {
        let (seed, stamp, _) = self.pending.as_ref()?;
        let age = now - stamp;
        (self.police && age > 0. && age <= 0.75).then_some((seed, age))
    }
    pub fn confirmed_dispatch(&mut self, at: f64) {
        if let Some(m) = &mut self.music
            && !m.music_only
            && m.police_at.is_none_or(|prev| at > prev)
        {
            m.police_at = Some(at);
        }
    }
    pub fn new(id: &str, music_only: bool, c: &mut Config) -> Self {
        let mut tr = Self::default();
        match id {
            "police_unified" => tr.police = true,
            "radio" => {
                tr.radio = true;
                c.coast = c.coast.max(c.track_memory.min(c.coast + c.interval));
            }
            "music" => {
                c.track_memory = 5.;
                tr.music = Some(Music {
                    music_only,
                    ..Default::default()
                });
            }
            _ => {}
        }
        tr
    }
    pub fn reset(&mut self) {
        let music = self.music.as_ref().map(|m| Music {
            music_only: m.music_only,
            ..Default::default()
        });
        *self = Self {
            radio: self.radio,
            police: self.police,
            music,
            ..Default::default()
        };
    }
    pub fn elapsed(&self, now: f64, c: &Config) -> f64 {
        self.last.map_or(c.interval, |last| (now - last).max(0.))
    }
    pub fn expected(&self, now: f64, c: &Config) -> Option<(i64, f64)> {
        let (track, pos, stamp) = self.anchor?;
        (now >= stamp
            && (self.radio || now - stamp <= c.track_memory)
            && self.source_end.is_none_or(|end| now <= end))
        .then_some((track, pos + now - stamp))
    }
    fn lock(&mut self, m: Match, pos: f64, now: f64, c: &Config) -> Timeline {
        self.pending = None;
        self.anchor = Some((m.candidate.track, pos, now));
        self.source_end = Some(now + m.duration - pos);
        self.line = Timeline {
            source_end: self.source_end,
            reason: None,
            state: State::Locked,
            position: pos,
            stamp: now,
            expires: now + c.coast - m.evidence_age,
            revision: self.revision,
            support: Some(m),
        };
        self.line.clone()
    }
    fn blank(&mut self, state: State) -> Timeline {
        self.line = Timeline {
            state,
            ..Default::default()
        };
        self.line.clone()
    }
    pub fn update(&mut self, mut e: Evidence, now: f64, silent: bool, c: &Config) -> Timeline {
        self.last = Some(now);
        if self.source_end.is_some_and(|end| now > end)
            && let Some((id, pos, stamp)) = self.anchor
            && e.discovery.as_ref().is_some_and(|m| {
                m.candidate.track == id
                    && (m.candidate.position - pos - (now - stamp)).abs() < c.track_error
            })
        {
            e.discovery = None;
        }
        if let Some(mut music) = self.music.take() {
            music.update(self, e, now, silent, c);
            self.music = Some(music);
            return self.line.clone();
        }
        self.base(e, now, silent, c)
    }
    fn base(&mut self, e: Evidence, now: f64, silent: bool, c: &Config) -> Timeline {
        use State::*;
        let old = self.line.state;
        let pending = self.pending.take();
        if silent {
            if !self.radio || self.expected(now, c).is_none() {
                self.anchor = None;
                self.source_end = None;
            }
            return self.blank(if old == Searching { Searching } else { Lost });
        }
        if self.police
            && !e.ambiguous
            && e.discovery.is_none()
            && pending.as_ref().is_some_and(|p| now - p.1 <= 0.75)
        {
            self.pending = pending.clone();
        }
        let hits = match (pending, &e.discovery) {
            (Some((prev, stamp, n)), Some(m))
                if prev.audio_id == m.candidate.audio_id
                    && now > stamp
                    && now - stamp <= if e.directed { 0.75 } else { 1.6 * c.interval }
                    && (m.candidate.position - prev.position - (now - stamp)).abs()
                        < c.jump / 2. =>
            {
                n + 1
            }
            _ => 1,
        };
        let mut relocating = false;
        if let Some((track, pos)) = self.expected(now, c) {
            relocating = e.discovery.as_ref().is_some_and(|m| {
                let same_variant = self.police
                    && self
                        .line
                        .support
                        .as_ref()
                        .is_some_and(|old| old.candidate.audio_id == m.candidate.audio_id);
                (m.candidate.track != track && !same_variant)
                    || (m.candidate.position - pos).abs() >= c.jump
            });
            if !relocating || !(e.can_switch || hits > 1 && e.can_confirm_switch) {
                if !relocating && let Some(m) = e.discovery.as_ref() {
                    return self.follow(m.clone(), pos, now, c);
                }
                if let Some(m) = e.continuation {
                    return self.follow(m, pos, now, c);
                }
                if relocating {
                    return self.blank(Switching);
                }
            }
        }
        if let Some(m) = e.discovery {
            if hits >= c.confirm || (c.confirm == 2 && e.split && !relocating) {
                self.revision += 1;
                let pos = m.candidate.position;
                return self.lock(m, pos, now, c);
            }
            self.pending = Some((m.candidate, now, hits));
            return self.blank(if relocating || matches!(old, Locked | Switching) {
                Switching
            } else {
                old
            });
        }
        if old == Switching || old == Locked && now >= self.line.expires {
            return self.blank(Lost);
        }
        self.line.clone()
    }
    fn follow(&mut self, m: Match, pos: f64, now: f64, c: &Config) -> Timeline {
        let delta = ((m.candidate.position - pos) * 0.45).clamp(-c.slew, c.slew);
        self.lock(m, pos + delta, now, c)
    }
}

#[cfg(test)]
mod tests {
    use super::{State::*, *};
    #[test]
    fn police_pending_needs_verified_tail_after_a_gap() {
        let mut c = Config {
            interval: 0.25,
            ..Default::default()
        };
        let mut t = Tracker::new("police_unified", false, &mut c);
        t.update(found(1, 1.), 1., false, &c);
        t.update(Evidence::default(), 1.25, false, &c);
        assert!(t.pending(1.5).is_some());
        assert!(t.pending(1.76).is_none());
        let mut e = found(1, 1.5);
        e.directed = true;
        e.discovery.as_mut().unwrap().candidate.votes = 0;
        assert_eq!(t.update(e, 1.5, false, &c).state, Locked);
        t.reset();
        let mut e = found(1, 1.);
        e.split = true;
        assert_eq!(t.update(e, 1., false, &c).state, Locked);
    }
    #[test]
    fn radio_resumes_after_silence_only_within_reference() {
        let mut c = Config::default();
        let mut t = Tracker::new("radio", false, &mut c);
        t.update(found(1, 7.), 1., false, &c);
        let line = t.update(found(1, 7.5), 1.5, false, &c);
        assert!((line.expires - 2.7).abs() < 1e-8);
        assert_eq!(t.update(Evidence::default(), 2., true, &c).state, Lost);
        assert_eq!(t.expected(30., &c), Some((1, 36.)));
        assert_eq!(t.update(found(1, 36.), 30., false, &c).revision, 1);
        assert_eq!(t.expected(95., &c), None);
        assert_eq!(t.update(found(1, 1.), 95., false, &c).state, Switching);
    }

    fn song(only: bool) -> (Tracker, Config) {
        let mut c = Config::default();
        let mut t = Tracker::new("music", only, &mut c);
        for i in 0..4 {
            let now = 1. + i as f64 * 0.5;
            t.feed(&[0.2; 551], now, false);
            t.update(found(1, now), now, false, &c);
        }
        assert_eq!(t.line.state, Locked);
        (t, c)
    }

    #[test]
    fn strong_music_waits_for_late_dispatch_without_renewing_evidence() {
        for (enabled, only, silent, ambiguous, strong, waits) in [
            (true, false, false, false, true, true),
            (false, false, false, false, true, false),
            (true, true, false, false, true, false),
            (true, false, true, false, true, false),
            (true, false, false, true, true, false),
            (true, false, false, false, false, false),
        ] {
            let (mut t, c) = song(only);
            t.set_voice_enabled(false, enabled);
            for now in [3., 3.5] {
                let mut hit = found(1, now);
                if strong {
                    hit.discovery.as_mut().unwrap().candidate.votes = c.min_votes * 4;
                }
                t.update(hit, now, false, &c);
            }
            let e = Evidence {
                ambiguous,
                ..Default::default()
            };
            let line = t.update(e, 5., silent, &c);
            assert_eq!(line.state == Locked, waits);
            if waits {
                assert_eq!(line.stamp, 3.5);
                assert_eq!(t.update(Evidence::default(), 6., false, &c).state, Lost);
            }
        }
    }

    #[test]
    fn dj_overlap_preserves_song_clock_without_renewing_it() {
        for only in [true, false] {
            let (mut t, c) = song(only);
            for now in [3., 3.5] {
                let mut hit = found(1, now);
                hit.discovery.as_mut().unwrap().candidate.votes = c.min_votes * 4;
                t.update(hit, now, false, &c);
            }
            t.set_voice_enabled(true, false);
            assert_eq!(t.update(Evidence::default(), 5.5, false, &c).state, Locked);
            t.confirmed_dj(5.65, 11.25);
            for now in [6., 7., 10., 12.5] {
                t.confirmed_dj(now, 30.);
                let line = t.update(Evidence::default(), now, false, &c);
                assert_eq!((line.state, line.stamp), (Locked, 3.5));
                assert_eq!(line.position + now - line.stamp, now);
            }
            assert_eq!(t.update(Evidence::default(), 13.25, false, &c).state, Lost);
        }
    }

    #[test]
    fn confirmed_dispatch_extends_game_hold_but_has_a_deadline() {
        let (mut t, c) = song(false);
        t.confirmed_dispatch(3.);
        assert_eq!(t.update(Evidence::default(), 14., false, &c).state, Locked);
        assert_eq!(t.update(Evidence::default(), 15., false, &c).state, Lost);
        t.reset();
        assert!(t.music.unwrap().police_at.is_none());
    }

    #[test]
    fn recovery_strength_controls_hold_and_hidden_song_can_reanchor() {
        for (votes, expected) in [(8, Lost), (9, Locked)] {
            let (mut t, c) = song(true);
            let mut m = found(1, 4.5).discovery.unwrap();
            m.candidate.votes = votes;
            t.update(
                Evidence {
                    continuation: Some(m),
                    ..Default::default()
                },
                4.5,
                false,
                &c,
            );
            for now in [5., 5.5] {
                t.update(found(1, now), now, false, &c);
            }
            assert_eq!(t.update(Evidence::default(), 7., false, &c).state, expected);
            assert_eq!(t.feed(&[0.2; 551], 12., false), Some((1, 12.)));
            let e = Evidence {
                reanchor: found(1, 13.).discovery,
                ..Default::default()
            };
            let line = t.update(e, 12., false, &c);
            assert_eq!(
                (line.position, line.revision, line.reason),
                (13., 2, Some("reanchored"))
            );
        }
    }

    #[test]
    fn continuous_background_cannot_extend_natural_end() {
        let (mut t, c) = song(true);
        let mut e = found(1, 3.);
        e.discovery.as_mut().unwrap().duration = 4.;
        assert_eq!(t.update(e, 3., false, &c).expires, 4.);
        assert_eq!(
            t.update(Evidence::default(), 4., false, &c).reason,
            Some("source_end")
        );
        assert!(t.feed(&[0.2; 551], 4.5, false).is_none());
    }

    #[test]
    fn short_dip_survives_but_three_second_stop_clears_anchor() {
        let (mut t, c) = song(false);
        for i in 1..=8 {
            let now = 2.5 + i as f64 * 0.5;
            t.feed(&[0.; 5513], now, true);
            let line = t.update(Evidence::default(), now, true, &c);
            if i == 1 {
                assert_eq!(line.reason, Some("stopped_hold"))
            }
            if i == 7 {
                assert_eq!(line.reason, Some("stopped_3s"))
            }
        }
        assert!(t.anchor.is_none());
    }
    fn found(track: i64, position: f64) -> Evidence {
        Evidence {
            discovery: Some(Match {
                duration: 100.,
                candidate: Candidate {
                    track,
                    position,
                    audio_id: track.to_string(),
                    votes: 18,
                },
                runner_up: 0,
                confidence: 1.,
                evidence_age: 0.1,
            }),
            ..Default::default()
        }
    }
    fn locked(c: &Config) -> Tracker {
        let mut tr = Tracker::default();
        assert_eq!(tr.update(found(1, 7.), 1., false, c).state, Searching);
        assert_eq!(tr.update(found(1, 7.5), 1.5, false, c).state, Locked);
        tr
    }
    #[test]
    fn weak_support_slews_then_expires_and_silence_forgets() {
        let c = Config::default();
        let mut tr = locked(&c);
        let mut weak = found(1, 8.2).discovery.unwrap();
        weak.candidate.votes = 5;
        let line = tr.update(
            Evidence {
                continuation: Some(weak),
                ..Default::default()
            },
            2.,
            false,
            &c,
        );
        assert!((line.position - 8.07).abs() < 1e-9);
        assert_eq!(line.revision, 1);
        assert_eq!(tr.update(Evidence::default(), 2.5, false, &c).state, Locked);
        assert_eq!(tr.update(Evidence::default(), 2.75, false, &c).state, Lost);
        assert!(tr.expected(3., &c).is_some());
        tr.update(Evidence::default(), 3., true, &c);
        assert!(tr.expected(3., &c).is_none());
    }
    #[test]
    fn switch_needs_distinct_audio_then_consistent_confirmation() {
        let c = Config::default();
        let mut tr = locked(&c);
        assert_eq!(tr.update(found(2, 3.), 2., false, &c).state, Switching);
        let first = Evidence {
            can_switch: true,
            ..found(2, 3.5)
        };
        assert_eq!(tr.update(first, 2.5, false, &c).state, Switching);
        let next = Evidence {
            can_confirm_switch: true,
            ..found(2, 4.)
        };
        let line = tr.update(next, 3., false, &c);
        assert_eq!((line.state, line.revision, line.position), (Locked, 2, 4.));
    }
    #[test]
    fn silence_and_inconsistent_offsets_break_confirmation() {
        let c = Config::default();
        let mut tr = Tracker::default();
        tr.update(found(1, 1.), 1., false, &c);
        tr.update(Evidence::default(), 1.25, true, &c);
        assert_eq!(tr.update(found(1, 1.5), 1.5, false, &c).state, Searching);
        assert_eq!(tr.update(found(1, 5.), 2., false, &c).state, Searching);
    }
}
