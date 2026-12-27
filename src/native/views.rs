use super::*;
use std::collections::hash_map::Entry;
#[derive(Default)]
pub(super) struct Cache {
    marks: HashMap<(&'static str, usize, u64), Vec<[u32; 2]>>,
    spectra: HashMap<(&'static str, usize), Spectra>,
}
pub(super) struct Outcome {
    pub view: &'static str,
    pub stage: &'static str,
    pub num: usize,
    pub evidence: Evidence,
    pub silent: bool,
}
fn quiet(pcm: &[f32], c: &Config) -> bool {
    let n = ((0.35f64.min(c.interval) * RATE as f64).round_ties_even() as usize).min(pcm.len());
    let power = pcm[pcm.len() - n..]
        .iter()
        .map(|&x| f64::from(x).powi(2))
        .sum::<f64>()
        / n as f64;
    10. * power.log10() < c.silence_db
}
fn fingerprints<'a>(
    cache: &'a mut Cache,
    view: &'static str,
    pcm: &[f32],
    density: f64,
) -> Result<&'a [[u32; 2]]> {
    Ok(
        match cache.marks.entry((view, pcm.len(), density.to_bits())) {
            Entry::Occupied(v) => v.into_mut(),
            Entry::Vacant(v) => v.insert(extract_cached(
                pcm,
                density,
                [0, 128],
                false,
                Some(cache.spectra.entry((view, pcm.len())).or_default()),
            )?),
        },
    )
}

impl Channel {
    pub(super) fn search(
        &mut self,
        mid: &[f32],
        sides: Option<[&[f32]; 2]>,
        now: f64,
        cache: &mut Cache,
    ) -> Result<Outcome> {
        let police = self.id == "police_unified";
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
        let mut results = Vec::new();
        for &(name, pcm) in &inputs {
            let result = self.search_view(name, pcm, now, hint, cache)?;
            let done = police && name == "mid" && result.evidence.discovery.is_some();
            results.push(result);
            if done {
                break;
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
        let rows = fingerprints(cache, view, pcm, c.density)?;
        out.num = rows.len();
        if self.id == "police_unified" {
            let pending = self.tracker.pending(now);
            out.evidence = self.index.police(rows, c, pcm, pending)?;
            if out.evidence.directed {
                out.stage = "waveform"
            }
            if out.evidence.discovery.is_none() && !out.evidence.ambiguous {
                let mut merged = rows.to_vec();
                merged.extend(phases(pcm, c.density, [64, 192])?);
                merged.extend(extract_cached(
                    pcm,
                    c.density,
                    [0, 128],
                    true,
                    cache.spectra.get_mut(&(view, pcm.len())),
                )?);
                if c.overlap_density > 0. && c.overlap_density != c.density {
                    merged.extend_from_slice(fingerprints(cache, view, pcm, c.overlap_density)?)
                }
                let mut seen = HashSet::new();
                merged.retain(|&p| seen.insert(p));
                out.num = merged.len();
                out.stage = "rescue";
                out.evidence = self.index.police(&merged, c, pcm, None)?;
            }
        } else {
            let dur = pcm.len() as f64 / RATE as f64;
            let expected = self.tracker.expected(now, c);
            let elapsed = self.tracker.elapsed(now, c);
            out.evidence = self.index.probe(rows, c, dur, expected, elapsed, hint)?;
            let e = &out.evidence;
            if expected.is_none()
                && e.discovery.is_none()
                && !e.ambiguous
                && e.reanchor.is_none()
                && c.overlap_density > 0.
                && c.overlap_density != c.density
            {
                let dense = fingerprints(cache, view, pcm, c.overlap_density)?;
                let retry = self.index.probe(dense, c, dur, None, elapsed, None)?;
                if retry.discovery.as_ref().is_some_and(|m| {
                    m.candidate.votes >= c.min_votes + 3 && 2 * m.candidate.votes >= 5 * m.runner_up
                }) {
                    out.evidence = retry;
                    out.num = dense.len();
                    out.stage = "dense";
                }
            }
        }
        Ok(out)
    }
}

fn choose(mut results: Vec<Outcome>, error: f64) -> Outcome {
    let mut best = 0;
    let mut first: Option<&tracker::Match> = None;
    let mut rank = (false, -1., 0);
    let silent = results.iter().all(|r| r.silent);
    for (i, r) in results.iter().enumerate() {
        let e = &r.evidence;
        if let Some(m) = &e.discovery {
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
        if let Some(m) = e.discovery.as_ref().or(e.continuation.as_ref()) {
            let key = (e.discovery.is_some(), m.confidence, m.candidate.votes);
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
