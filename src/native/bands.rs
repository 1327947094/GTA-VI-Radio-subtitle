use super::*;
pub(super) fn peaks(
    s: &mut [f64],
    cols: usize,
    decay: f64,
    gaussian: &[f64; 513],
    scratch: &mut Vec<f64>,
    points: &mut [[i64; 2]],
    out: &mut Vec<[i64; 2]>,
) -> Result<()> {
    assert_eq!(s.len(), 257 * cols);
    static WEIGHTS: std::sync::LazyLock<[f64; 21]> = std::sync::LazyLock::new(|| {
        let mut weights = std::array::from_fn(|i| (-0.02 * (i * i) as f64).exp());
        let sum = 2. * weights.iter().sum::<f64>() - weights[0];
        for w in &mut weights {
            *w /= sum;
        }
        weights
    });
    let edges = [250, 750, 1500, 2250, 3500]
        .map(|hz| ((hz * 512) as f64 / RATE as f64).round_ties_even() as usize);
    // Median and onset are row-local. Keep the original lower boundary and
    // one smoothing radius above the last band so reflection stays identical.
    let rows = (edges[4] + WEIGHTS.len() - 1).min(257);
    let s = &mut s[..rows * cols];
    scratch.resize(s.len(), 0.);
    out.clear();
    unsafe {
        if crate::veyra_median_v1(s.as_ptr(), scratch.as_mut_ptr(), rows, cols) != 0 {
            return Err("median failed".into());
        }
        for (x, y) in s.iter_mut().zip(scratch.iter()) {
            *x -= 0.65 * y
        }
        if crate::waveform::veyra_smooth_v1(
            s.as_ptr(),
            rows,
            cols,
            WEIGHTS.as_ptr(),
            scratch.as_mut_ptr(),
        ) != 0
        {
            return Err("smoothing failed".into());
        }
        for (x, y) in s.iter_mut().zip(scratch.iter()) {
            *x -= 0.35 * y
        }
        if veyra_onset_v1(s.as_mut_ptr(), edges[4], cols) != 0 {
            return Err("band onset failed".into());
        }
    }
    for (i, row) in s
        .chunks_exact_mut(cols)
        .enumerate()
        .take(edges[4])
        .skip(edges[0])
    {
        let hz = (i * RATE) as f64 / 512.;
        let gain = 0.65 * ((hz - 180.) / 220.).min((3800. - hz) / 500.).clamp(0., 1.);
        for v in row {
            *v += gain
        }
    }
    for band in edges.windows(2) {
        let rows = band[1] - band[0];
        // Recenter the Gaussian basis for the narrower peak detector.
        let n = unsafe {
            veyra_peak_points_v1(
                rows as u32,
                cols as u32,
                s[band[0] * cols..band[1] * cols].as_ptr(),
                gaussian[256 - rows..].as_ptr(),
                decay,
                5,
                points.as_mut_ptr().cast(),
                points.len(),
            )
        };
        if n < 0 {
            return Err("band peaks failed".into());
        }
        out.extend(
            points[..n as usize]
                .iter()
                .map(|&[t, f]| [t, f + band[0] as i64]),
        );
    }
    out.sort_unstable();
    Ok(())
}
#[test]
fn combined_matches_reference() {
    let mut state = 42u32;
    let pcm: Vec<_> = (0..25909)
        .map(|_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            state as i32 as f32 / 2147483648.
        })
        .collect();
    let mut v = extract(&pcm, 70., [0, 128], true).unwrap();
    v.sort_unstable();
    assert_eq!(v.len(), 640);
    assert_eq!(
        v.iter()
            .enumerate()
            .map(|(i, &[h, t])| (i as u64 + 1) * (h as u64 * 1024 + t as u64))
            .sum::<u64>(),
        91472977552692
    );
}
