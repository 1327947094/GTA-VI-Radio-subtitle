use super::*;
use crate::config::{CaptionMode, Config};
use unicode_segmentation::UnicodeSegmentation;

// DirectWrite and Core Text both index text in UTF-16 code units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cursor {
    pub start: u32,
    pub end: u32,
    pub fraction: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Highlight {
    pub index: i64,
    pub main: Option<Cursor>,
    pub secondary: Option<Cursor>,
}

#[derive(Debug, Default)]
struct Timing(Vec<(u32, u32, f64)>);

impl Timing {
    fn new(text: &str) -> Self {
        let mut units = Vec::new();
        let mut offset = 0;
        let mut total = 0.;
        for part in text.split_word_bounds() {
            // Spread a word's budget over its graphemes. Vowel groups approximate
            // English syllables, so long spellings don't consume the whole line.
            let per_letter = if part.is_ascii() && part.bytes().any(|c| c.is_ascii_alphabetic()) {
                let groups = part
                    .split(|c: char| !"aeiouyAEIOUY".contains(c))
                    .filter(|s| !s.is_empty())
                    .count()
                    .max(1);
                (0.7 * groups as f64 + 0.15 * part.len() as f64) / part.len() as f64
            } else {
                0.45
            };
            for g in part.graphemes(true) {
                let start = offset;
                offset += g.encode_utf16().count() as u32;
                let c = g.chars().next().unwrap();
                if c.is_whitespace() {
                    continue;
                }
                total += match c {
                    ',' | '，' | '、' | ':' | '：' => 0.4,
                    '.' | '。' | '！' | '？' | '!' | '?' | '…' => 0.6,
                    _ if c.is_ascii_alphanumeric() => per_letter,
                    _ => 1.,
                };
                units.push((start, offset, total));
            }
        }
        if let Some(last) = units.last_mut() {
            last.2 += 0.5;
        }
        Self(units)
    }

    fn at(&self, progress: f64) -> Option<Cursor> {
        let t = self.0.last()?.2 * progress.clamp(0., 1.);
        let i = self.0.partition_point(|u| u.2 < t);
        let &(start, end, until) = self.0.get(i)?;
        let from = if i == 0 { 0. } else { self.0[i - 1].2 };
        Some(Cursor {
            start,
            end,
            fraction: ((t - from) / (until - from)) as f32,
        })
    }
}

#[derive(Default, Debug)]
struct Line {
    index: i64,
    original: Timing,
    translation: Timing,
}

#[derive(Default, Debug)]
pub(super) struct Estimator {
    pub position: f64,
    pub highlight: Option<Highlight>,
    line: Option<Line>,
    anchor_us: Option<i64>,
    anchor: f64,
    last_frame: Option<i64>,
}

fn playing(m: &MusicState, pos: f64) -> Option<&MusicCue> {
    if m.instrumental {
        return None;
    }
    m.cues.iter().find(|c| {
        c.start_seconds.is_finite()
            && c.end_seconds.is_finite()
            && c.start_seconds <= pos
            && pos < c.end_seconds
    })
}

pub(super) fn current(m: &MusicState, pos: f64) -> i64 {
    playing(m, pos).map_or(-1, |c| c.index)
}

impl Estimator {
    pub fn sync(&mut self, m: &MusicState, now: i64) -> bool {
        if m.stopped && self.anchor_us.is_some() {
            self.anchor = self.position;
            self.anchor_us = Some(now);
            return false;
        }
        let age = if m.stopped {
            0
        } else {
            now.saturating_sub(m.playout_us).max(0)
        };
        let observed = m.position_seconds + age as f64 / 1e6;
        let predicted = self.extrapolate(now);
        let error = observed - predicted;
        let jump = self.anchor_us.is_some() && error.abs() > 0.5;
        self.anchor = if self.anchor_us.is_none() || jump {
            observed
        } else {
            (predicted + error.clamp(-0.05, 0.05)).max(self.position)
        };
        self.anchor_us = Some(now);
        self.position = self.anchor;
        self.last_frame = None;
        jump
    }

    fn extrapolate(&self, now: i64) -> f64 {
        self.anchor + now.saturating_sub(self.anchor_us.unwrap_or(now)).max(0) as f64 / 1e6
    }

    fn sample(&mut self, m: &MusicState, mode: CaptionMode) -> Option<Highlight> {
        let cue = playing(m, self.position)?;
        if self
            .line
            .as_ref()
            .is_none_or(|line| line.index != cue.index)
        {
            self.line = Some(Line {
                index: cue.index,
                original: Timing::new(&cue.original),
                translation: Timing::new(&cue.translation),
            });
        }
        let line = self.line.as_ref()?;
        let fraction = (self.position - cue.start_seconds) / (cue.end_seconds - cue.start_seconds);
        let translated = mode != CaptionMode::SourceOnly && cue.is_translated();
        let main = if translated {
            &line.translation
        } else {
            &line.original
        };
        Some(Highlight {
            index: cue.index,
            main: main.at(fraction),
            secondary: if translated && mode == CaptionMode::Bilingual {
                line.original.at(fraction)
            } else {
                None
            },
        })
    }
}

impl MusicController {
    pub fn set_highlight(&mut self, enabled: bool) {
        if self.estimate.is_some() != enabled {
            self.estimate = enabled.then(Estimator::default);
            self.touch();
        }
    }

    pub fn update_highlight(&mut self, now_us: i64, now: Instant, cfg: &Config) {
        let (Some(est), Some(active)) = (&mut self.estimate, &self.active) else {
            return;
        };
        if self.cleared_at_us.is_some() || now_us > active.valid_until_us {
            return;
        }
        if est.anchor_us.is_none() {
            est.sync(active, now_us);
        }
        let interval = match cfg.performance.profile {
            veyra_dsp::native::Profile::Eco => 41_000,
            veyra_dsp::native::Profile::Accurate => 16_000,
            _ => 33_000,
        };
        if let Some(t) = est.last_frame {
            let delta = now_us.saturating_sub(t);
            if delta < interval {
                return;
            }
            est.last_frame = Some(now_us - delta % interval);
        } else {
            est.last_frame = Some(now_us);
        }
        if !active.stopped {
            est.position = est.extrapolate(now_us);
        }
        let highlight = est.sample(active, cfg.mode);
        let changed = highlight != est.highlight;
        est.highlight = highlight;
        let index = highlight.map_or(-1, |h| h.index);
        if index != active.current_index {
            let mut next = active.clone();
            next.position_seconds = est.position;
            next.playout_us = now_us;
            next.current_index = index;
            self.accept(next, now);
        } else if changed {
            self.touch();
        }
    }
}

#[test]
fn timing_keeps_composed_unicode_units_and_ignores_spaces() {
    let text = Timing::new("e\u{301} 👩‍🚀 好");
    assert_eq!(text.0.len(), 3);
    assert_eq!(text.at(0.).unwrap().end, 2);
    assert_eq!(text.at(1.).unwrap().start, 9);
    assert_eq!(text.at(1.).unwrap().fraction, 1.);
    assert!(Timing::new("  ").at(0.4).is_none());
}
