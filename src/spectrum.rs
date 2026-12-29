//! Fixed 512-sample, centered landmark spectrogram and peak selection.
use std::{slice, sync::OnceLock};

const N: usize = 512;
const BINS: usize = N / 2 + 1;
type Complex = (f64, f64);

struct Plan {
    roots: [Complex; N / 2],
    reversed: [usize; N],
}

// Fixed widths let the compiler remove the per-block splits and root bounds
// checks without changing the butterfly order used by existing fingerprints.
#[inline(always)]
fn stage<const WIDTH: usize>(a: &mut [Complex; N], plan: &Plan) {
    for block in a.as_chunks_mut::<WIDTH>().0 {
        let (lo, hi) = block.split_at_mut(WIDTH / 2);
        for (i, (p, q)) in lo.iter_mut().zip(hi).enumerate() {
            let (c, s) = plan.roots[i * (N / WIDTH)];
            let r = q.0 * c - q.1 * s;
            let im = q.0 * s + q.1 * c;
            *q = (p.0 - r, p.1 - im);
            *p = (p.0 + r, p.1 + im);
        }
    }
}

// Only the fixed landmark window may use this cache. A short signature is an
// admission hint, never an identity: compare every PCM bit before reusing bins.
// Disjoint/unaligned ticks only update the small tag table. Repeated frames
// get storage on second sight, capped at ~2 MiB per recognition worker.
#[derive(Default)]
pub(crate) struct FrameCache {
    tags: Vec<u64>,
    slots: Vec<Option<Box<RawFrame>>>,
    #[cfg(test)]
    pub hits: usize,
}

struct RawFrame {
    samples: [u32; N],
    bins: [f64; BINS],
}

impl FrameCache {
    fn slot(&mut self, samples: &[f32]) -> Option<&mut Option<Box<RawFrame>>> {
        let mut key = 1u64;
        for offset in [0, 127, 255, 383, 511] {
            key = (key ^ samples[offset].to_bits() as u64).wrapping_mul(0x9e3779b97f4a7c15);
        }
        if self.tags.is_empty() {
            self.tags.resize(4096, 0);
            self.slots.resize_with(512, || None);
        }
        let tag = &mut self.tags[(key >> 52) as usize];
        if std::mem::replace(tag, key) != key {
            return None;
        }
        Some(&mut self.slots[(key >> 32) as usize & 511])
    }
}

pub(crate) fn landmark_magnitude(
    pcm: &[f32],
    x: &[f64],
    window: &[f64; N],
    out: &mut [f64],
    cache: &mut FrameCache,
) {
    debug_assert_eq!(pcm.len(), x.len());
    debug_assert_eq!(out.len(), (x.len() / 256 + 1) * BINS);
    magnitude(x, window, 256, out, Some((pcm, cache)));
}

fn magnitude(
    x: &[f64],
    window: &[f64],
    hop: usize,
    out: &mut [f64],
    mut reuse: Option<(&[f32], &mut FrameCache)>,
) {
    static PLAN: OnceLock<Plan> = OnceLock::new();
    let plan = PLAN.get_or_init(|| Plan {
        roots: std::array::from_fn(|i| {
            let (s, c) = (-std::f64::consts::TAU * i as f64 / N as f64).sin_cos();
            (c, s)
        }),
        reversed: std::array::from_fn(|i: usize| i.reverse_bits() >> (usize::BITS - N.ilog2())),
    });
    let mut a = [(0., 0.); N];
    let frames = out.len() / BINS;
    for frame in 0..frames {
        // Reflection depends on both window edges. Recompute both margins.
        let mut store = None;
        let center = frame * hop;
        if center >= N / 2
            && center + N / 2 <= x.len()
            && let Some((pcm, cache)) = reuse.as_mut()
        {
            let samples = &pcm[center - N / 2..center + N / 2];
            if let Some(slot) = cache.slot(samples) {
                if let Some(previous) = slot.as_ref()
                    && previous
                        .samples
                        .iter()
                        .zip(samples)
                        .all(|(&a, b)| a == b.to_bits())
                {
                    for (bin, &value) in previous.bins.iter().enumerate() {
                        out[bin * frames + frame] = value;
                    }
                    #[cfg(test)]
                    {
                        cache.hits += 1;
                    }
                    continue;
                }
                store = Some((slot, samples));
            }
        }
        // Bit reversal puts samples half a window apart in adjacent slots.
        // Fuse the real-input first butterfly with windowing on interior frames.
        if center >= N / 2 && center + N / 2 <= x.len() {
            let samples = &x[center - N / 2..center + N / 2];
            for i in 0..N / 2 {
                let left = samples[i] * window[i];
                let right = samples[i + N / 2] * window[i + N / 2];
                let k = plan.reversed[i];
                a[k] = (left + right, 0.);
                a[k + 1] = (left - right, 0.);
            }
        } else {
            // Reflect without duplicating endpoints, including the final centered frame.
            for i in 0..N {
                let j = (frame * hop + i).abs_diff(N / 2);
                let k = if j < x.len() {
                    j
                } else {
                    2 * (x.len() - 1) - j
                };
                a[plan.reversed[i]] = (x[k] * window[i], 0.);
            }
            stage::<2>(&mut a, plan);
        }
        stage::<4>(&mut a, plan);
        stage::<8>(&mut a, plan);
        stage::<16>(&mut a, plan);
        stage::<32>(&mut a, plan);
        stage::<64>(&mut a, plan);
        stage::<128>(&mut a, plan);
        stage::<256>(&mut a, plan);
        // Only DC's butterfly contributes both outputs (DC and Nyquist).
        let (lo, hi) = a.split_at_mut(N / 2);
        let nyquist = (lo[0].0 - hi[0].0, lo[0].1 - hi[0].1);
        for ((p, q), &(c, s)) in lo.iter_mut().zip(hi.iter()).zip(&plan.roots) {
            p.0 += q.0 * c - q.1 * s;
            p.1 += q.0 * s + q.1 * c;
        }
        hi[0] = nyquist;
        for (bin, &(re, im)) in a[..BINS].iter().enumerate() {
            out[bin * frames + frame] = (re * re + im * im).sqrt();
        }
        if let Some((slot, samples)) = store {
            let entry = slot.get_or_insert_with(|| {
                Box::new(RawFrame {
                    samples: [0; N],
                    bins: [0.; BINS],
                })
            });
            entry.samples = std::array::from_fn(|i| samples[i].to_bits());
            entry.bins = std::array::from_fn(|i| out[i * frames + frame]);
        }
    }
}

/// # Safety
/// Non-overlapping aligned buffers of len, 512 and capacity doubles respectively.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_spectrum_v1(
    x: *const f64,
    len: usize,
    window: *const f64,
    hop: usize,
    out: *mut f64,
    capacity: usize,
) -> i32 {
    if x.is_null()
        || window.is_null()
        || out.is_null()
        || !(N..=16_000_000).contains(&len)
        || hop == 0
        || capacity > 64_000_000
        || capacity != (len / hop + 1) * BINS
    {
        return -1;
    }
    unsafe {
        magnitude(
            slice::from_raw_parts(x, len),
            slice::from_raw_parts(window, N),
            hop,
            slice::from_raw_parts_mut(out, capacity),
            None,
        );
    }
    0
}

/// # Safety
/// data points to rows * cols writable doubles in row-major order.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_onset_v1(data: *mut f64, rows: usize, cols: usize) -> i32 {
    if data.is_null() || cols == 0 || rows.saturating_mul(cols) > 64_000_000 {
        return -1;
    }
    for row in unsafe { slice::from_raw_parts_mut(data, rows * cols) }.chunks_exact_mut(cols) {
        let mut state = 0.;
        for x in row {
            let y = *x + state;
            state = 0.98 * y - *x;
            *x = y;
        }
    }
    0
}

/// # Safety
/// Input and peaks contain rows*cols doubles. Initial threshold has rows
/// elements, Gaussian has 2*rows+1. Peaks is writable and disjoint from inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gs_peak_prune(
    rows: u32,
    cols: u32,
    input: *const f64,
    initial: *const f64,
    basis: *const f64,
    decay: f64,
    quota: u32,
    reverse: u32,
    peaks: *mut f64,
) -> i32 {
    let (rows, cols) = (rows as usize, cols as usize);
    let len = rows.saturating_mul(cols);
    if rows > 4096
        || len == 0
        || len > 64_000_000
        || input.is_null()
        || initial.is_null()
        || basis.is_null()
        || peaks.is_null()
    {
        return -1;
    }
    let s = unsafe { slice::from_raw_parts(input, len) };
    let mut threshold = unsafe { slice::from_raw_parts(initial, rows) }.to_vec();
    let g = unsafe { slice::from_raw_parts(basis, 2 * rows + 1) };
    let p = unsafe { slice::from_raw_parts_mut(peaks, len) };
    let mut candidates = Vec::with_capacity(rows);
    for step in 0..cols {
        let col = if reverse != 0 { cols - 1 - step } else { step };
        candidates.clear();
        for (f, &t) in threshold.iter().enumerate() {
            let i = f * cols + col;
            let available = if reverse != 0 {
                p[i] != 0.
            } else {
                s[i] > t && (f == 0 || s[i] >= s[i - cols]) && (f + 1 == rows || s[i] > s[i + cols])
            };
            if available {
                candidates.push(f);
            }
        }
        candidates.sort_unstable_by(|&a, &b| {
            let (left, right) = (s[b * cols + col], s[a * cols + col]);
            if left == right {
                b.cmp(&a)
            } else {
                left.total_cmp(&right)
            }
        });
        if reverse == 0 {
            candidates.truncate(quota as usize);
        }
        for &f in &candidates {
            let i = f * cols + col;
            let value = s[i];
            if reverse != 0 && value < threshold[f] {
                p[i] = 0.;
                continue;
            }
            for (v, &factor) in threshold.iter_mut().zip(&g[rows - f..]) {
                *v = v.max(value * factor);
            }
            if reverse == 0 {
                p[i] = 1.;
            } else if col + 1 < cols {
                p[i + 1] = 0.;
            }
        }
        for v in &mut threshold {
            *v *= decay;
        }
    }
    0
}

// The recognizer keeps at most five peaks per frame, with 256 bins or fewer.
// Store them in forward strength order until the reverse pass is complete.
#[derive(Clone, Copy, Default)]
struct Peaks {
    bins: [u8; 5],
    len: u8,
}

impl Peaks {
    fn remove(&mut self, f: u8) {
        let n = self.len as usize;
        if let Some(i) = self.bins[..n].iter().position(|&bin| bin == f) {
            self.bins.copy_within(i + 1..n, i);
            self.len -= 1;
        }
    }
}

fn sparse_mask(
    s: &[f64],
    g: &[f64],
    threshold: &mut [f64],
    decay: f64,
    peaks: &mut [Peaks],
    reverse: bool,
) {
    let rows = threshold.len();
    let cols = peaks.len();
    let mut candidates = [0u8; 256];
    for step in 0..cols {
        let col = if reverse { cols - 1 - step } else { step };
        if !reverse {
            let mut n = 0;
            for (f, &t) in threshold.iter().enumerate() {
                let i = f * cols + col;
                if s[i] > t
                    && (f == 0 || s[i] >= s[i - cols])
                    && (f + 1 == rows || s[i] > s[i + cols])
                {
                    candidates[n] = f as u8;
                    n += 1;
                }
            }
            candidates[..n].sort_unstable_by(|&a, &b| {
                let (left, right) = (s[b as usize * cols + col], s[a as usize * cols + col]);
                if left == right {
                    b.cmp(&a)
                } else {
                    left.total_cmp(&right)
                }
            });
            let keep = n.min(5);
            peaks[col].bins[..keep].copy_from_slice(&candidates[..keep]);
            peaks[col].len = keep as u8;
        }
        // A reverse pass can only suppress the current or following frame,
        // so each incoming frame still has its original sorted candidates.
        let frame = peaks[col];
        for &bin in &frame.bins[..frame.len as usize] {
            let f = bin as usize;
            let value = s[f * cols + col];
            if reverse && value < threshold[f] {
                peaks[col].remove(bin);
                continue;
            }
            for (v, &factor) in threshold.iter_mut().zip(&g[rows - f..]) {
                *v = v.max(value * factor);
            }
            if reverse && col + 1 < cols {
                peaks[col + 1].remove(bin);
            }
        }
        for v in threshold.iter_mut() {
            *v *= decay;
        }
    }
}

#[test]
fn sparse_mask_matches_dense_with_ties_and_boundary_bins() {
    for (rows, cols) in [(1usize, 1usize), (6, 8), (23, 57), (256, 103)] {
        let mut x = 17u32;
        let mut s: Vec<_> = (0..rows * cols)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                ((x >> 27) as f64 - 10.) / 4.
            })
            .collect();
        s[rows * cols - 1] = 20.;
        let g: Vec<_> = (0..=2 * rows)
            .map(|i| (-0.04 * (i.abs_diff(rows) as f64).powi(2)).exp())
            .collect();
        let mut dense = vec![0.; s.len()];
        let mut sparse = vec![Peaks::default(); cols];
        for reverse in [false, true] {
            let mut initial = vec![if reverse { 0.75 } else { 0. }; rows];
            let status = unsafe {
                gs_peak_prune(
                    rows as u32,
                    cols as u32,
                    s.as_ptr(),
                    initial.as_ptr(),
                    g.as_ptr(),
                    0.94,
                    5,
                    reverse as u32,
                    dense.as_mut_ptr(),
                )
            };
            assert_eq!(status, 0);
            sparse_mask(&s, &g, &mut initial, 0.94, &mut sparse, reverse);
            for (t, frame) in sparse.iter().enumerate() {
                let bins = &frame.bins[..frame.len as usize];
                for f in 0..rows {
                    assert_eq!(bins.contains(&(f as u8)), dense[f * cols + t] != 0.);
                }
            }
        }
    }
}

/// Compute both masking envelopes and emit time-major peak coordinates.
/// # Safety
/// Input and basis contain rows*cols and 2*rows+1 aligned doubles.
/// Output holds capacity aligned i64 pairs disjoint from both inputs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_peak_points_v1(
    rows: u32,
    cols: u32,
    input: *const f64,
    basis: *const f64,
    decay: f64,
    quota: u32,
    output: *mut i64,
    capacity: usize,
) -> i64 {
    let (r, c) = (rows as usize, cols as usize);
    let len = r.saturating_mul(c);
    if r > 256
        || len == 0
        || len > 64_000_000
        || input.is_null()
        || basis.is_null()
        || output.is_null()
        || capacity > len
    {
        return -1;
    }
    let s = unsafe { slice::from_raw_parts(input, len) };
    let g = unsafe { slice::from_raw_parts(basis, 2 * r + 1) };
    let mut sparse = if quota == 5 {
        vec![Peaks::default(); c]
    } else {
        Vec::new()
    };
    let mut peaks = if sparse.is_empty() {
        vec![0.; len]
    } else {
        Vec::new()
    };
    let mut values = vec![0.; r];
    let mut initial = vec![0_f64; r];
    for reverse in 0..=1 {
        for (value, row) in values.iter_mut().zip(s.chunks_exact(c)) {
            *value = if reverse == 0 {
                row[..c.min(10)]
                    .iter()
                    .copied()
                    .fold(f64::NEG_INFINITY, f64::max)
            } else {
                row[c - 1]
            };
        }
        initial.fill(0.);
        for (f, &v) in values.iter().enumerate() {
            if v > 0. && (f == 0 || v >= values[f - 1]) && (f + 1 == r || v > values[f + 1]) {
                for (t, &a) in initial.iter_mut().zip(&g[r - f..]) {
                    *t = t.max(v * a);
                }
            }
        }
        if !sparse.is_empty() {
            sparse_mask(s, g, &mut initial, decay, &mut sparse, reverse != 0);
        } else if unsafe {
            gs_peak_prune(
                rows,
                cols,
                input,
                initial.as_ptr(),
                basis,
                decay,
                quota,
                reverse,
                peaks.as_mut_ptr(),
            )
        } != 0
        {
            return -1;
        }
    }
    let out = unsafe { slice::from_raw_parts_mut(output, capacity * 2) };
    let mut n = 0;
    if !sparse.is_empty() {
        for (t, frame) in sparse.iter_mut().enumerate() {
            let bins = &mut frame.bins[..frame.len as usize];
            bins.sort_unstable();
            for &f in bins.iter() {
                if n == capacity {
                    return -1;
                }
                out[2 * n] = t as i64;
                out[2 * n + 1] = f as i64;
                n += 1;
            }
        }
        return n as i64;
    }
    for t in 0..c {
        for f in 0..r {
            if peaks[f * c + t] != 0. {
                if n == capacity {
                    return -1;
                }
                out[2 * n] = t as i64;
                out[2 * n + 1] = f as i64;
                n += 1;
            }
        }
    }
    n as i64
}

/// # Safety
/// Input contains n pairs, output has room for capacity quadruples.
/// Both buffers contain aligned i64 values and do not overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn gs_peak_pair(
    points: *const [i64; 2],
    n: u64,
    min_dt: u32,
    max_dt: u32,
    max_df: u32,
    fanout: u32,
    out: *mut [i64; 4],
    capacity: u64,
) -> i64 {
    if n == 0 || fanout == 0 {
        return 0;
    }
    if points.is_null()
        || out.is_null()
        || n > 4_000_000
        || capacity > 32_000_000
        || n * u64::from(fanout) > capacity
    {
        return -1;
    }
    let points = unsafe { slice::from_raw_parts(points, n as usize) };
    let mut used = 0;
    for (i, &[t, f]) in points.iter().enumerate() {
        let limit = used + fanout as usize;
        for &[u, h] in &points[i + 1..] {
            let dt = u.saturating_sub(t);
            if dt >= i64::from(max_dt) || used == limit {
                break;
            }
            if dt >= i64::from(min_dt) && h.abs_diff(f) < u64::from(max_df) {
                unsafe {
                    out.add(used).write([t, f, h, dt]);
                }
                used += 1;
            }
        }
    }
    used as i64
}

#[test]
fn cross_tick_magnitude_is_bit_exact_for_shifts_edges_and_tag_collisions() {
    let mut cache = FrameCache::default();
    let window =
        std::array::from_fn(|i| 0.5 - 0.5 * (std::f64::consts::TAU * (i + 1) as f64 / 513.).cos());
    let mut audio: Vec<f32> = (0..30000)
        .map(|i| ((i as f64 * 0.002).powi(2)).sin() as f32)
        .collect();
    for start in [0, 256, 512, 768, 2756, 5512, 64, 128, 192, 512, 512, 512] {
        let pcm = &audio[start..start + 20001];
        let x: Vec<f64> = pcm.iter().copied().map(f64::from).collect();
        let mut expected = vec![0.; (x.len() / 256 + 1) * BINS];
        let mut actual = expected.clone();
        magnitude(&x, &window, 256, &mut expected, None);
        landmark_magnitude(pcm, &x, &window, &mut actual, &mut cache);
        assert!(
            actual
                .iter()
                .zip(&expected)
                .all(|(a, b)| a.to_bits() == b.to_bits())
        );
        // Same signature, different interior samples must never give a hit.
        audio[2409] *= -1.;
    }
    assert!(cache.hits > 50);
}

#[test]
fn real_input_fft_matches_full_complex_stages_bit_for_bit() {
    let plan = Plan {
        roots: std::array::from_fn(|i| {
            let (s, c) = (-std::f64::consts::TAU * i as f64 / N as f64).sin_cos();
            (c, s)
        }),
        reversed: std::array::from_fn(|i: usize| i.reverse_bits() >> (usize::BITS - N.ilog2())),
    };

    let window: [f64; N] =
        std::array::from_fn(|i| 0.5 - 0.5 * (std::f64::consts::TAU * (i + 1) as f64 / 513.).cos());
    let mut seed = 17u32;
    for signal in 0..4 {
        let x: [f64; N] = std::array::from_fn(|i| match signal {
            0 => 1.,
            1 => {
                if i % 2 == 0 {
                    1.
                } else {
                    -1.
                }
            }
            2 => {
                if i == N / 2 {
                    1.
                } else {
                    0.
                }
            }
            _ => {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                f64::from(seed as i32) / 2147483648.
            }
        });
        let mut actual = [0.; 3 * BINS];
        magnitude(&x, &window, N / 2, &mut actual, None);
        let mut a = [(0., 0.); N];
        for i in 0..N {
            a[plan.reversed[i]] = (x[i] * window[i], 0.);
        }
        stage::<2>(&mut a, &plan);
        stage::<4>(&mut a, &plan);
        stage::<8>(&mut a, &plan);
        stage::<16>(&mut a, &plan);
        stage::<32>(&mut a, &plan);
        stage::<64>(&mut a, &plan);
        stage::<128>(&mut a, &plan);
        stage::<256>(&mut a, &plan);
        stage::<512>(&mut a, &plan);

        for (bin, &(re, im)) in a[..BINS].iter().enumerate() {
            let expected = (re * re + im * im).sqrt();
            assert_eq!(
                actual[3 * bin + 1].to_bits(),
                expected.to_bits(),
                "signal {signal}, bin {bin}"
            );
        }
    }
}
