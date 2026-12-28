use super::{AudioPacket, Receiver};

const CLOCK_TOLERANCE_US: u64 = 1_000;

pub(super) fn end_us(p: &AudioPacket) -> i64 {
    let frames = p.samples.len() / p.format.channels as usize;
    p.playout_us
        .saturating_add(frames as i64 * 1_000_000 / i64::from(p.format.sample_rate))
}

// None means the capture clock cannot be bridged safely. Only the producer
// can report queue loss. Never infer missing samples from jitter alone.
pub(super) fn padding(p: &AudioPacket, previous: Option<i64>) -> Option<usize> {
    if p.dropped_frames == 0 {
        return (!previous.is_some_and(|t| p.playout_us.abs_diff(t) > 100_000)).then_some(0);
    }
    let rate = u64::from(p.format.sample_rate);
    if p.dropped_frames > rate * 40 / 1000 {
        return None;
    }
    let expected = (p.dropped_frames * 1_000_000 / rate) as i64;
    let gap = p.playout_us.saturating_sub(previous?);
    (gap > 0 && gap.abs_diff(expected) <= CLOCK_TOLERANCE_US)
        .then_some(p.dropped_frames as usize * p.format.channels as usize)
}

pub(super) struct Batch {
    pub end: i64,
    pub bytes: [usize; 16],
    pub count: usize,
}

// Drain only immediately available, contiguous packets. The first incompatible
// packet remains the next input, including its loss marker and original clock.
pub(super) fn drain(
    p: &mut AudioPacket,
    audio: &Receiver<AudioPacket>,
    pending: &mut Option<AudioPacket>,
    lag: u64,
) -> Batch {
    let limit = match lag {
        0..100_000 => 1,
        100_000..200_000 => 4,
        200_000..400_000 => 8,
        _ => 16,
    };
    let mut batch = Batch {
        end: end_us(p),
        bytes: [0; 16],
        count: 1,
    };
    batch.bytes[0] = p.samples.len() * 4;
    while batch.count < limit {
        let Ok(next) = audio.try_recv() else { break };
        if next.epoch != p.epoch
            || next.format != p.format
            || next.dropped_frames != 0
            || next.samples.len() % p.format.channels as usize != 0
            || next.playout_us.abs_diff(batch.end) > CLOCK_TOLERANCE_US
            || next.playout_us.abs_diff(end_us(p)) > CLOCK_TOLERANCE_US
            || end_us(&next).saturating_sub(p.playout_us) > 160_000
        {
            *pending = Some(next);
            break;
        }
        batch.end = end_us(&next);
        batch.bytes[batch.count] = next.samples.len() * 4;
        batch.count += 1;
        p.samples.extend_from_slice(&next.samples);
    }
    batch
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::AudioFormat;
    use std::sync::mpsc::sync_channel;

    fn packet(i: i64) -> AudioPacket {
        AudioPacket {
            dropped_frames: 0,
            epoch: 1,
            playout_us: i * 10_000,
            format: AudioFormat {
                sample_rate: 48000,
                channels: 2,
                channel_mask: 3,
            },
            samples: vec![i as f32; 960],
        }
    }

    #[test]
    fn burst_frees_slots_without_losing_samples() {
        for (lag, count) in [
            (0, 1),
            (99_999, 1),
            (100_000, 4),
            (200_000, 8),
            (400_000, 16),
        ] {
            let (tx, rx) = sync_channel(64);
            for i in 0..64 {
                tx.try_send(packet(i)).unwrap();
            }
            assert!(tx.try_send(packet(64)).is_err());
            let mut first = rx.recv().unwrap();
            let batch = drain(&mut first, &rx, &mut None, lag);
            assert_eq!(batch.count, count);
            assert_eq!(batch.end, count as i64 * 10_000);
            assert_eq!(first.samples.len(), count * 960);
            for (i, samples) in first.samples.as_chunks::<960>().0.iter().enumerate() {
                assert_eq!(samples, packet(i as i64).samples.as_slice());
                tx.try_send(packet(64 + i as i64)).unwrap();
            }
            assert!(tx.try_send(packet(80)).is_err());
        }
    }

    #[test]
    fn drain_preserves_first_packet_after_boundary() {
        for case in 0..4 {
            let (tx, rx) = sync_channel(2);
            let mut next = packet(1);
            match case {
                0 => next.epoch += 1,
                1 => next.format.sample_rate = 44100,
                2 => next.playout_us += 2_000,
                _ => next.dropped_frames = 480,
            }
            tx.send(next.clone()).unwrap();
            let mut pending = None;
            assert_eq!(drain(&mut packet(0), &rx, &mut pending, 500_000).count, 1);
            let saved = pending.unwrap();
            assert_eq!(saved.epoch, next.epoch);
            assert_eq!(saved.format, next.format);
            assert_eq!(saved.playout_us, next.playout_us);
            assert_eq!(saved.dropped_frames, next.dropped_frames);
        }
    }

    #[test]
    fn only_bridge_clock_verified_short_queue_loss() {
        let mut p = packet(5);
        p.dropped_frames = 1920;
        assert_eq!(padding(&p, Some(10_000)), Some(3840));
        assert_eq!(padding(&p, Some(40_000)), None);
        assert_eq!(padding(&p, None), None);
        p.dropped_frames += 1;
        assert_eq!(padding(&p, Some(10_000)), None);
        p.dropped_frames = 0;
        assert_eq!(padding(&p, Some(10_000)), Some(0));
        assert_eq!(padding(&p, Some(200_000)), None);
    }
}
