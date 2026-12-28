use super::{RATE, Result};
use crate::waveform::{veyra_bandpass_v1, veyra_correlate_v1};
const SR: f64 = RATE as f64;
// butter4-300-3500-causal-emphasis09-v1, 11025 Hz.
const SOS: [f64; 24] = [
    0.15049729714039098,
    0.30099459428078196,
    0.15049729714039098,
    1.,
    0.3503448577703291,
    0.07844557986354192,
    1.,
    2.,
    1.,
    1.,
    0.6070620404933107,
    0.5177170263385216,
    1.,
    -2.,
    1.,
    1.,
    -1.6795303655842622,
    0.7099371656463125,
    1.,
    -2.,
    1.,
    1.,
    -1.8589185225188471,
    0.8871826712067075,
];

pub(super) fn filter(x: &[f32]) -> Result<Vec<f64>> {
    let input: Vec<_> = x.iter().map(|&v| f64::from(v)).collect();
    let mut out = vec![0.; x.len()];
    // Four SOS sections and matching disjoint PCM slices.
    if unsafe { veyra_bandpass_v1(input.as_ptr(), x.len(), SOS.as_ptr(), out.as_mut_ptr()) } != 0 {
        return Err("police filter failed".into());
    }
    Ok(out)
}
fn samples(t: f64) -> usize {
    (t * SR).round_ties_even() as usize
}
fn dot(x: &[f64], y: &[f64]) -> f64 {
    x.iter().zip(y).map(|(a, b)| a * b).sum()
}
fn fit(search: &[f64], reference: &[f64]) -> Result<usize> {
    let n = reference.len();
    let mut dots = vec![0.; search.len() - n + 1];
    // The valid correlation has exactly search.len() - n + 1 lags.
    if unsafe {
        veyra_correlate_v1(
            search.as_ptr(),
            search.len(),
            reference.as_ptr(),
            n,
            dots.as_mut_ptr(),
        )
    } != 0
    {
        return Err("police correlation failed".into());
    }
    let power = dot(reference, reference);
    let mut energy = dot(&search[..n], &search[..n]);
    let mut best = (0, 0.);
    for (i, v) in dots.into_iter().enumerate() {
        if i > 0 {
            energy += search[i + n - 1].powi(2) - search[i - 1].powi(2)
        }
        let score = v.abs() / (power * energy).max(1e-20).sqrt();
        if score > best.1 {
            best = (i, score)
        }
    }
    Ok(best.0)
}
fn score(x: &[f64], y: &[f64], min: f64, ratio: f64) -> Option<f64> {
    let norm = (dot(x, x) * dot(y, y)).max(1e-20).sqrt();
    let corr = dot(x, y).abs() / norm;
    if corr < min {
        return None;
    }
    let mut wrong = [0.23, 0.41, 0.67, 0.89].map(|t| {
        let shift = samples(t) % y.len();
        let (a, b) = y.split_at(y.len() - shift);
        (dot(&x[..shift], b) + dot(&x[shift..], a)).abs() / norm
    });
    wrong.sort_by(f64::total_cmp);
    let floor = ((wrong[1] + wrong[2]) / 2.).max(0.015);
    (corr >= ratio * floor).then_some(corr)
}

// Two independent 300 ms segments plus 75 ms for lag search. At 900 ms
// the ordinary early check already has 750 ms of usable overlap.
pub(super) fn dense_onset(position: f64, votes: usize, minimum: usize) -> bool {
    (0.675..0.9).contains(&position) && votes >= 2 * minimum
}

pub(super) struct Verified {
    pub position: f64,
    pub correlation: f64,
    pub opening: bool,
}
pub(super) fn verify(
    q: &[f64],
    r: &[f64],
    position: f64,
    votes: usize,
    minimum: usize,
    directed: bool,
) -> Result<Option<Verified>> {
    let radius = samples(0.075);
    let nominal = samples(position);
    let first = q.len().saturating_sub(nominal) + radius;
    let last = q
        .len()
        .saturating_sub(nominal.saturating_sub(r.len()) + radius);
    let overlap = last.saturating_sub(first);
    let short = r.len() < samples(1.4);
    let early = !short && votes >= 2 * minimum && position <= 1.4 && overlap < samples(1.25);
    let onset = early && dense_onset(position, votes, minimum);
    let need = if short {
        samples((0.55 * r.len() as f64 / SR).clamp(0.3, 1.25))
    } else if onset {
        samples(0.675) - 2 * radius
    } else if early {
        samples(0.75)
    } else {
        samples(1.25)
    };
    if overlap < need || short && (votes < minimum || 4 * overlap < 3 * r.len()) {
        return Ok(None);
    }
    let start = nominal + first - q.len();
    let reference = &r[start..start + overlap];
    let search = &q[first - radius..last + radius];
    let k = fit(search, reference)?;
    let (min, ratio) = if short || early || directed {
        (0.55, 4.)
    } else {
        (0.16, 2.5)
    };
    let Some(correlation) = score(&search[k..k + overlap], reference, min, ratio) else {
        return Ok(None);
    };
    let corrected = position + (radius as f64 - k as f64) / SR;
    let opening = early && correlation >= 0.60 && split(q, &r[..nominal], corrected)?;
    // Never seed a later pending match from a partial, unconfirmed onset.
    if onset && (!opening || correlation < 0.65) {
        return Ok(None);
    }
    Ok(Some(Verified {
        position: corrected,
        correlation,
        opening,
    }))
}

// Sparse fingerprints need two disjoint waveform matches. Fit the first
// section only, then check the second at exactly the same lag, without refitting.
pub(super) fn split_rescue(q: &[f64], r: &[f64], position: f64) -> Result<Option<Verified>> {
    let radius = samples(0.075);
    let p = samples(position);
    if p > r.len() || p.min(q.len()) < samples(1.6) {
        return Ok(None);
    }
    let len = p.min(q.len());
    let x = &q[q.len() - len..];
    let y = &r[p - len..p];
    let half = len / 2;
    let a = &y[radius..half - radius];
    let k = fit(&x[..half], a)?;
    let b = &y[half + radius..len - radius];
    // Require stronger evidence in the recent, independently checked half.
    let Some(left) = score(&x[k..k + a.len()], a, 0.25, 4.) else {
        return Ok(None);
    };
    let Some(right) = score(&x[half + k..half + k + b.len()], b, 0.45, 4.) else {
        return Ok(None);
    };
    let correlation = (left + right) / 2.;
    Ok((correlation >= 0.40).then_some(Verified {
        position: position + (radius as f64 - k as f64) / SR,
        correlation,
        opening: true,
    }))
}

// Re-estimate the lag on two disjoint intervals. Each interval must agree
// with the full-window fit to within three samples, including polarity.
pub(super) fn confirm_tail(q: &[f64], r: &[f64], nominal: f64, fitted: f64) -> Result<bool> {
    let radius = samples(0.075);
    let p = samples(nominal);
    let len = p.min(q.len());
    if p > r.len() || len < samples(1.6) {
        return Ok(false);
    }
    let x = &q[q.len() - len..];
    let y = &r[p - len..p];
    let expected = samples(nominal - fitted + radius as f64 / SR);
    if expected > 2 * radius {
        return Ok(false);
    }
    let half = len / 2;
    let mut polarity = None;
    for (start, end, min) in [(0, half, 0.12), (half, len, 0.35)] {
        let reference = &y[start + radius..end - radius];
        let k = fit(&x[start..end], reference)?;
        if k.abs_diff(expected) > 3 {
            return Ok(false);
        }
        // Evaluate both segments at the same lag even if a nearby sample
        // has a slightly larger absolute correlation with opposite polarity.
        let segment = &x[start + expected..start + expected + reference.len()];
        let sign = dot(segment, reference).is_sign_negative();
        if polarity.is_some_and(|prev| prev != sign) || score(segment, reference, min, 4.).is_none()
        {
            return Ok(false);
        }
        polarity = Some(sign);
    }
    Ok(true)
}

// A pending candidate must independently match newly arrived PCM. Never
// credit its original fingerprint votes to this directed check.
pub(super) fn fresh(
    q: &[f64],
    r: &[f64],
    position: f64,
    elapsed: f64,
    fresh: f64,
) -> Result<Option<(f64, f64, f64)>> {
    let limit = r.len() as f64 / SR + fresh.min(0.35);
    if !(0.0..=limit).contains(&position) {
        return Ok(None);
    }
    let Some(v) = verify(q, r, position, 1, 1, true)? else {
        return Ok(None);
    };
    if v.correlation < 0.55 || !(0.0..=limit).contains(&v.position) {
        return Ok(None);
    }
    let p = samples(v.position);
    let tail = samples(elapsed.min(0.35)).min(p).min(q.len());
    let excess = p.saturating_sub(r.len());
    if tail.saturating_sub(excess) < samples(0.03) {
        return Ok(None);
    }
    let a = &q[q.len() - tail..q.len() - excess];
    let b = &r[p - tail..p - excess];
    let min = if a.len() < samples(0.08) { 0.55 } else { 0.35 };
    if dot(a, b).abs() < min * (dot(a, a) * dot(b, b)).max(1e-20).sqrt() {
        return Ok(None);
    }
    let threshold = 0.02 * r.iter().fold(1e-12_f64, |peak, x| peak.max(x.abs()));
    let Some(last) = b.iter().rposition(|x| x.abs() >= threshold) else {
        return Ok(None);
    };
    let age = (tail - last - 1) as f64 / SR;
    Ok((age <= fresh).then_some((v.position, v.correlation, age)))
}

// Fit the opening 300 ms, then test only samples never examined at any lag.
fn split(q: &[f64], r: &[f64], position: f64) -> Result<bool> {
    let radius = samples(0.075);
    let train = samples(0.30);
    if q.len() < r.len() + radius || r.len() < 2 * train + radius {
        return Ok(false);
    }
    let nominal = q.len() - r.len();
    let search_end = nominal + train + radius;
    let origin = nominal - radius + fit(&q[nominal - radius..search_end], &r[..train])?;
    if ((q.len() - origin) as f64 / SR - position).abs() > 256. / SR {
        return Ok(false);
    }
    let hold = search_end - origin;
    let stop = r.len().min(q.len() - origin);
    if stop.saturating_sub(hold) < train || 4 * (train + stop - hold) < 3 * r.len() {
        return Ok(false);
    }
    let floor = (0.02 * dot(r, r)).max(1e-12);
    for (a, b, min) in [(0, train, 0.65), (hold, stop, 0.45)] {
        let part = &r[a..b];
        if dot(part, part) < floor || score(&q[origin + a..origin + b], part, min, 4.).is_none() {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn noise(len: usize) -> Vec<f64> {
        let mut x = 123u32;
        (0..len)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                x as i32 as f64 / 2147483648.
            })
            .collect()
    }
    #[test]
    fn tail_requires_consistent_lag_and_polarity_in_both_halves() {
        let r = noise(3 * RATE);
        let mut q = r[RATE - 100..3 * RATE - 100].to_vec();
        let pos = 3. - 100. / SR;
        assert!(confirm_tail(&q, &r, 3., pos).unwrap());
        assert!(!confirm_tail(&q, &r, 3., pos + 10. / SR).unwrap());
        assert!(!confirm_tail(&q[..RATE], &r, 3., pos).unwrap());
        q.iter_mut().for_each(|x| *x = -*x);
        assert!(confirm_tail(&q, &r, 3., pos).unwrap());
        q[RATE..].iter_mut().for_each(|x| *x = -*x);
        assert!(!confirm_tail(&q, &r, 3., pos).unwrap());
        q[RATE..].fill(0.);
        assert!(!confirm_tail(&q, &r, 3., pos).unwrap());
        let tone = vec![1.; 2 * RATE];
        assert!(!confirm_tail(&tone, &tone, 2., 2.).unwrap());
    }

    #[test]
    fn split_rescue_requires_consistent_lag_and_new_audio() {
        let r = noise(3 * RATE);
        let mut q = r[..2 * RATE].to_vec();
        let v = split_rescue(&q, &r, 2. + 100. / SR).unwrap().unwrap();
        assert!(v.opening && (v.position - 2.).abs() < 1e-8);
        assert!(split_rescue(&q, &r, 1.5).unwrap().is_none());
        assert!(split_rescue(&q, &r, 3.1).unwrap().is_none());
        q[RATE..].rotate_left(100);
        assert!(split_rescue(&q, &r, 2.).unwrap().is_none());
        q[RATE..].fill(0.);
        assert!(split_rescue(&q, &r, 2.).unwrap().is_none());
        let tone = vec![1.; 2 * RATE];
        assert!(split_rescue(&tone, &tone, 2.).unwrap().is_none());
    }
    #[test]
    fn dense_onset_needs_both_halves_and_double_votes() {
        let r = noise(3 * RATE);
        let n = samples(0.73);
        let mut q = vec![0.; 2 * RATE];
        q[RATE..RATE + n].copy_from_slice(&r[..n]);
        let q = &mut q[..RATE + n];
        let hit = verify(q, &r, 0.73, 18, 9, false).unwrap().unwrap();
        assert!(hit.opening && (hit.position - 0.73).abs() < 1. / SR);
        assert!(verify(q, &r, 0.73, 17, 9, false).unwrap().is_none());
        assert!(verify(q, &r, 0.65, 30, 9, false).unwrap().is_none());
        q[RATE + samples(0.385)..].fill(0.);
        assert!(verify(q, &r, 0.73, 30, 9, false).unwrap().is_none());
    }
    #[test]
    fn opening_requires_an_independent_suffix() {
        let r = noise(3 * RATE);
        let mut q = vec![0.; 2 * RATE];
        q[RATE..].copy_from_slice(&r[..RATE]);
        let v = verify(&q, &r, 1., 18, 9, false).unwrap().unwrap();
        assert!(v.opening && v.correlation > 0.999);
        assert!(verify(&q, &r, 1., 17, 9, false).unwrap().is_none());
        q[RATE + samples(0.45)..].fill(0.);
        assert!(!split(&q, &r[..RATE], 1.).unwrap());
    }
    #[test]
    fn directed_recheck_rejects_stale_overlap() {
        let r = noise(3 * RATE);
        let mut q = r[..2 * RATE].to_vec();
        assert!(fresh(&q, &r, 2., 0.25, 0.6).unwrap().is_some());
        q[2 * RATE - samples(0.25)..].fill(0.);
        assert!(fresh(&q, &r, 2., 0.25, 0.6).unwrap().is_none());
    }
    #[test]
    fn polarity_and_lag_are_corrected_but_tonal_decoys_fail() {
        let r = noise(3 * RATE);
        let q: Vec<_> = r[..2 * RATE].iter().map(|x| -0.5 * x).collect();
        let v = verify(&q, &r, 2. + 100. / SR, 9, 9, false)
            .unwrap()
            .unwrap();
        assert!((v.position - 2.).abs() < 1e-8);
        let tone = vec![1.; RATE];
        assert!(score(&tone, &tone, 0.16, 2.5).is_none());
    }
}
