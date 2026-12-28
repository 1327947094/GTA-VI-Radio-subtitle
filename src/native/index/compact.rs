use super::{Candidate, Catalog, Config, Index, RATE, Result};
use crate::native::tracker::{Evidence, Match};
use crate::postings::{BIAS, Hit, MAX_HITS, prune_unsupported, score};
use std::collections::{HashMap, HashSet};

const FRAME: f64 = 256. / RATE as f64;
type Pair = [u32; 2];
fn end([h, t]: Pair) -> u32 {
    t + (h & 63)
}

impl Index {
    pub(in crate::native) fn probe(
        &mut self,
        marks: &[Pair],
        c: &Config,
        dur: f64,
        expected: Option<(i64, f64)>,
        elapsed: f64,
        hint: Option<(i64, f64)>,
    ) -> Result<Evidence> {
        // Preserve first-seen hash order across the two capture phases.
        let mut lookup = HashMap::new();
        let mut groups: Vec<(usize, Vec<usize>)> = Vec::new();
        for (i, &[h, _]) in marks.iter().enumerate() {
            let h = h as usize;
            let (_, size) = self.layout.run(h);
            if size == 0 || size > c.max_postings {
                continue;
            }
            let g = *lookup.entry(h).or_insert_with(|| {
                groups.push((h, Vec::new()));
                groups.len() - 1
            });
            groups[g].1.push(i);
        }
        let mask = (1u32 << self.bits) - 1;
        let mut hits = Vec::new();
        for (h, owners) in groups {
            let (start, size) = self.layout.run(h);
            if size * owners.len() > MAX_HITS - hits.len() {
                return Err("too many compact hits".into());
            }
            let rows = self
                .reader
                .run(start, size)
                .map_err(|n| format!("posting read failed ({n})"))?;
            for &row in rows {
                let base = (i64::from(row >> self.bits) << 32) + BIAS + i64::from(row & mask);
                for &i in &owners {
                    hits.push(Hit {
                        center: base - i64::from(marks[i][1]),
                        order: hits.len() as u32,
                        owner: i as u32,
                    });
                }
            }
        }
        let floor = c.min_votes / 2;
        let mut minimum = if expected.is_some() {
            floor.min(c.track_votes)
        } else {
            floor
        };
        if hint.is_some() {
            minimum = minimum.min(8.max(c.track_votes + 3));
        }
        prune_unsupported(&mut hits, minimum, expected.or(hint).map_or(-1, |a| a.0));
        hits.sort_unstable_by_key(|h| (h.center, h.order));
        let mut scores = vec![[0; 3]; (3 * hits.len()).min(65536)];
        let n = score(&hits, minimum, &mut scores).ok_or("too many compact centers")?;
        scores.truncate(n);
        scores.sort_unstable_by_key(|&[k, v, first]| (-v, first, k));
        let query = Query {
            marks,
            hits: &hits,
            dur,
            c,
            catalog: &self.catalog,
        };
        query.evaluate(&scores, expected, elapsed, hint)
    }
}

struct Query<'a> {
    marks: &'a [Pair],
    hits: &'a [Hit],
    dur: f64,
    c: &'a Config,
    catalog: &'a Catalog,
}

impl Query<'_> {
    fn pairs(&self, lo: i64, hi: i64) -> impl Iterator<Item = Pair> + '_ {
        let left = self.hits.partition_point(|h| h.center < lo);
        let right = self.hits.partition_point(|h| h.center <= hi);
        self.hits[left..right]
            .iter()
            .map(|h| self.marks[h.owner as usize])
    }
    fn candidate(&self, k: i64, span: f64) -> Result<Option<Match>> {
        let position = self.dur + (i64::from(k as u32) - BIAS) as f64 * FRAME;
        if position < 0. {
            return Ok(None);
        }
        let mut hashes = HashSet::new();
        let (mut first, mut last) = (u32::MAX, 0);
        let (mut earliest, mut latest) = (u32::MAX, 0);
        for pair @ [h, t] in self.pairs(k - 1, k + 1) {
            first = first.min(t);
            last = last.max(t);
            hashes.insert(h);
            let peak = end(pair);
            if peak as f64 >= (self.dur - self.c.fresh) / FRAME {
                earliest = earliest.min(peak);
                latest = latest.max(peak);
            }
        }
        if earliest >= latest || (last - first) as f64 * FRAME < span {
            return Ok(None);
        }
        let track = k >> 32;
        let (audio_id, length) = self.catalog.track(track, false)?;
        if position > length + 0.12 {
            return Ok(None);
        }
        let votes = hashes.len();
        Ok(Some(Match {
            duration: length,
            candidate: Candidate {
                track,
                audio_id,
                votes,
                position: position.min(length),
            },
            runner_up: 0,
            evidence_age: (self.dur - latest as f64 * FRAME).max(0.),
            confidence: (votes as f64 / (2 * self.c.min_votes) as f64).min(1.),
        }))
    }
    fn evaluate(
        &self,
        scores: &[[i64; 3]],
        expected: Option<(i64, f64)>,
        elapsed: f64,
        hint: Option<(i64, f64)>,
    ) -> Result<Evidence> {
        let c = self.c;
        let mut ranked: Vec<(usize, i64, Match)> = Vec::new();
        for &[k, upper, _] in scores {
            if upper < (c.min_votes / 2) as i64
                || ranked.get(1).is_some_and(|r| upper <= r.0 as i64)
            {
                break;
            }
            if ranked.iter().any(|r| r.1.abs_diff(k) <= 4) {
                continue;
            }
            if let Some(m) = self.candidate(k, 0.22)? {
                let key = (m.candidate.votes, k);
                let i = ranked.partition_point(|r| (r.0, r.1) > key);
                ranked.insert(i, (key.0, k, m));
            }
        }
        let mut e = Evidence::default();
        let second = ranked.get(1).map_or(0, |r| r.0);
        if expected.is_none()
            && let Some((votes, _, m)) = ranked.first()
            && *votes < c.min_votes
            && *votes >= c.track_votes.max(c.min_votes.saturating_sub(2))
            && *votes as f64 >= c.margin * second.max(1) as f64
        {
            e.near_hit = Some((m.candidate.track, m.candidate.position));
        }
        if let Some((votes, _, m)) = ranked.first_mut()
            && *votes >= c.min_votes
        {
            e.raw = Some(m.candidate.clone());
            if *votes as f64 >= c.margin * second.max(1) as f64 {
                m.runner_up = second;
                m.confidence =
                    round_confidence(m.confidence * (1. - second as f64 / *votes as f64));
                e.discovery = Some(m.clone());
            }
        }
        let ambiguous = expected.is_none()
            && second >= c.min_votes / 2
            && (ranked[0].0 as f64) < c.margin * second as f64;
        let finish = |mut e: Evidence| -> Result<Evidence> {
            e.ambiguous = ambiguous;
            if let Some((track, pos)) = hint
                && !ambiguous
                && e.continuation.is_none()
            {
                e.rechecked = true;
                if e.discovery
                    .as_ref()
                    .is_none_or(|m| m.candidate.track == track)
                {
                    e.reanchor = self.wide(scores, track, pos)?;
                }
            }
            Ok(e)
        };
        let Some((track, pos)) = expected else {
            return finish(e);
        };
        let base = (track << 32) + BIAS;
        let center = (pos - self.dur) / FRAME;
        let lo = base + (center - c.track_error / FRAME).round_ties_even() as i64;
        let hi = base + (center + c.track_error / FRAME).round_ties_even() as i64;
        let mut nearest = (0, f64::INFINITY, i64::MAX);
        for &[k, upper, _] in scores {
            if upper < c.track_votes as i64 {
                break;
            }
            if !(lo..=hi).contains(&k) {
                continue;
            }
            if let Some(mut local) = self.candidate(k, 0.16)? {
                let votes = local.candidate.votes;
                let distance = (center - (k - base) as f64).abs();
                if votes >= c.track_votes
                    && (votes > nearest.0
                        || votes == nearest.0 && (distance, k) < (nearest.1, nearest.2))
                {
                    nearest = (votes, distance, k);
                    local.confidence = round_confidence(local.confidence);
                    e.continuation = Some(local);
                }
            }
        }
        if let Some(m) = &e.discovery
            && (track != m.candidate.track || (pos - m.candidate.position).abs() >= c.jump)
        {
            let k = ranked[0].1;
            let current = self.pairs(lo - 1, hi + 1).collect();
            let cutoff = (self.dur - c.interval.min(c.fresh).min(elapsed)) / FRAME;
            let recent = self
                .pairs(k - 1, k + 1)
                .filter(|&p| end(p) as f64 >= cutoff)
                .collect();
            (e.can_switch, e.can_confirm_switch) = switch_support(&current, &recent, c.min_votes);
        }
        finish(e)
    }
    // Reuse the current posting runs, including the old track's weak hits.
    fn wide(&self, scores: &[[i64; 3]], track: i64, pos: f64) -> Result<Option<Match>> {
        let center = (track << 32) + BIAS + ((pos - self.dur) / FRAME).round_ties_even() as i64;
        let radius = (2. / FRAME).round_ties_even() as u64;
        let floor = 8.max(self.c.track_votes + 3);
        let mut choices = Vec::new();
        for &[k, upper, _] in scores {
            if upper < floor as i64 {
                break;
            }
            if k.abs_diff(center) <= radius
                && let Some(m) = self.candidate(k, 0.16)?
                && m.candidate.votes >= floor
            {
                choices.push((k, m));
            }
        }
        choices.sort_unstable_by(|(ka, a), (kb, b)| {
            b.candidate
                .votes
                .cmp(&a.candidate.votes)
                .then_with(|| {
                    (a.candidate.position - pos)
                        .abs()
                        .total_cmp(&(b.candidate.position - pos).abs())
                })
                .then(ka.cmp(kb))
        });
        let mut rows = choices.into_iter();
        let Some((k, mut best)) = rows.next() else {
            return Ok(None);
        };
        let second = rows
            .find(|(other, _)| k.abs_diff(*other) > 4)
            .map_or(0, |(_, m)| m.candidate.votes);
        let votes = best.candidate.votes as f64;
        if votes < self.c.margin * second.max(1) as f64 {
            return Ok(None);
        }
        best.runner_up = second;
        best.confidence = round_confidence(best.confidence * (1. - second as f64 / votes));
        Ok(Some(best))
    }
}

fn round_confidence(value: f64) -> f64 {
    (value * 10000.).round_ties_even() / 10000.
}

fn switch_support(current: &HashSet<Pair>, recent: &HashSet<Pair>, minimum: usize) -> (bool, bool) {
    let mut shared = 0;
    let mut common = HashSet::new();
    let mut common_ends = HashSet::new();
    let mut distinct = HashSet::new();
    let mut ends = HashSet::new();
    for &p in recent {
        if current.contains(&p) {
            shared += 1;
            common.insert(p[0]);
            common_ends.insert(end(p));
        } else {
            distinct.insert(p[0]);
            ends.insert(end(p));
        }
    }
    if common.len() >= 3 && common_ends.len() >= 2 && 4 * shared >= recent.len() {
        return (false, false);
    }
    (
        distinct.len() >= minimum.div_ceil(2).max(3) && ends.len() >= 2,
        distinct.len() >= 2,
    )
}

#[test]
fn repeated_jingle_cannot_trigger_a_switch() {
    let recent: HashSet<_> = (1..=8).map(|i| [i, 10]).collect();
    let shared = HashSet::from([[1, 10], [2, 10], [3, 10]]);
    assert_eq!(switch_support(&shared, &recent, 9), (false, false));
    assert_eq!(switch_support(&HashSet::new(), &recent, 9), (true, true));
    let same_end = HashSet::from([[1, 14], [2, 13], [3, 12], [4, 11], [5, 10]]);
    assert_eq!(switch_support(&shared, &same_end, 9), (false, true));
}
