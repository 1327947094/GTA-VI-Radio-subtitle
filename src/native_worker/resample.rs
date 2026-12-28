use crate::protocol::AudioFormat;
use veyra_dsp::native::RATE;

// Rational input clock. Retain the FIR history and fractional phase across
// packet boundaries, including non-integral conversions such as 48 kHz.
pub(super) struct Converter {
    fmt: AudioFormat,
    matrix: Vec<[f32; 2]>,
    history: Vec<[f32; 2]>,
    taps: Vec<Vec<f32>>,
    cursor: usize,
    frames: u64,
    next: u64,
}
impl Converter {
    pub fn new(fmt: AudioFormat) -> Self {
        let rate = fmt.sample_rate as usize;
        let half = (rate * 10).div_ceil(RATE).max(12);
        let width = half * 2 + 1;
        let cutoff = (RATE as f64 / rate as f64).min(1.) * 0.92;
        let taps = (0..=256)
            .map(|phase| {
                let mut v: Vec<_> = (0..width)
                    .map(|i| {
                        let d = i as f64 - half as f64 - phase as f64 / 256.;
                        let t = d * std::f64::consts::PI;
                        let sinc = if t == 0. {
                            cutoff
                        } else {
                            (cutoff * t).sin() / t
                        };
                        let w = t / half as f64;
                        if d.abs() > half as f64 {
                            0.
                        } else {
                            sinc * (0.42 + 0.5 * w.cos() + 0.08 * (2. * w).cos())
                        }
                    })
                    .collect();
                let sum = v.iter().sum::<f64>();
                v.iter_mut().map(|x| (*x / sum) as f32).collect()
            })
            .collect();
        let mut matrix: Vec<_> = (0..18)
            .filter(|i| fmt.channel_mask & (1 << i) != 0)
            .map(|i| match i {
                0 => [1., 0.],
                1 => [0., 1.],
                3 => [0., 0.],
                4 | 6 | 9 | 12 | 15 => [0.707, 0.],
                5 | 7 | 10 | 14 | 17 => [0., 0.707],
                _ => [0.707, 0.707],
            })
            .collect();
        if fmt.channels == 1 {
            matrix[0] = [1., 1.]
        }
        let gain = (0..2)
            .map(|i| matrix.iter().map(|v| v[i]).sum::<f32>())
            .fold(1., f32::max);
        for v in matrix.iter_mut().flatten() {
            *v /= gain
        }
        Self {
            fmt,
            matrix,
            history: vec![[0.; 2]; width],
            taps,
            cursor: 0,
            frames: 0,
            next: 0,
        }
    }
    pub fn delay_us(&self) -> i64 {
        (self.history.len() / 2) as i64 * 1_000_000 / i64::from(self.fmt.sample_rate)
    }
    pub fn push(&mut self, input: &[f32], output: &mut Vec<f32>) {
        output.clear();
        for frame in input.chunks_exact(self.fmt.channels as usize) {
            let mut pair = [0.; 2];
            for (&sample, w) in frame.iter().zip(&self.matrix) {
                pair[0] += sample * w[0];
                pair[1] += sample * w[1];
            }
            self.history[self.cursor] = pair;
            self.cursor = (self.cursor + 1) % self.history.len();
            self.frames += 1;
            while self.next < self.frames * RATE as u64 {
                let phase = ((self.next % RATE as u64) * 256 + RATE as u64 / 2) / RATE as u64;
                let mut sample = [0.; 2];
                let (a, b) = self.history.split_at(self.cursor);
                for (v, &k) in b.iter().chain(a).zip(&self.taps[phase as usize]) {
                    sample[0] += v[0] * k;
                    sample[1] += v[1] * k;
                }
                output.extend(sample);
                self.next += u64::from(self.fmt.sample_rate);
            }
        }
    }
}

#[test]
fn continuous_clock_and_alias_rejection() {
    for rate in [44100, 48000] {
        let fmt = AudioFormat {
            sample_rate: rate,
            channels: 2,
            channel_mask: 3,
        };
        let x: Vec<_> = (0..rate)
            .flat_map(|i| {
                let t = i as f32 * std::f32::consts::TAU / rate as f32;
                [(t * 1000.).sin(), (t * 10000.).sin()]
            })
            .collect();
        let mut whole = vec![];
        Converter::new(fmt).push(&x, &mut whole);
        let mut c = Converter::new(fmt);
        let mut y = vec![];
        let mut block = vec![];
        for part in x.chunks(622) {
            c.push(part, &mut block);
            y.extend_from_slice(&block)
        }
        assert_eq!(whole, y);
        assert_eq!(y.len(), 2 * RATE);
        let power = |i: usize| {
            y[100..]
                .as_chunks::<2>()
                .0
                .iter()
                .map(|s| s[i] * s[i])
                .sum::<f32>()
                / RATE as f32
        };
        assert!(power(0) > 0.45 && power(1) < 0.00001);
    }
}
