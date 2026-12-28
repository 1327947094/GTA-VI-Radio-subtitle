//! One bounded request/response exchange per simultaneous channel search.
use super::{Channel, QueryStats, RATE, Result, Scratch, Spectra, Window, search_local, views};
use std::{
    sync::mpsc::{Receiver, SyncSender, sync_channel},
    thread::{Builder, JoinHandle},
};

struct Job {
    channel: Box<Channel>,
    samples: Vec<f32>,
    stereo: bool,
    end: u64,
    lag_us: u64,
}

impl Job {
    fn run(&mut self, cache: &mut views::Cache) -> Result<views::Outcome> {
        let len = self.samples.len() / if self.stereo { 3 } else { 1 };
        let (mid, rest) = self.samples.split_at(len);
        let sides = self.stereo.then(|| [&rest[..len], &rest[len..]]);
        self.channel
            .search(mid, sides, self.end as f64 / RATE as f64, cache)
    }
}

struct Reply {
    job: Job,
    stats: QueryStats,
    outcome: std::result::Result<views::Outcome, String>,
}

pub(super) struct ChannelWorker {
    requests: Option<SyncSender<Job>>,
    replies: Receiver<Reply>,
    thread: Option<JoinHandle<()>>,
    samples: Vec<f32>,
}

impl ChannelWorker {
    pub(super) fn start() -> std::io::Result<Self> {
        let (requests, input) = sync_channel::<Job>(1);
        let (output, replies) = sync_channel(1);
        let thread = Builder::new()
            .name("channel-search".into())
            .spawn(move || {
                let mut scratch = Scratch::default();
                let mut spectra = Spectra::default();
                while let Ok(mut job) = input.recv() {
                    let mut stats = QueryStats::default();
                    let mut cache =
                        views::Cache::new(job.lag_us, &mut stats, &mut scratch, &mut spectra);
                    let outcome = job.run(&mut cache).map_err(|e| e.to_string());
                    if output
                        .send(Reply {
                            job,
                            stats,
                            outcome,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })?;
        Ok(Self {
            requests: Some(requests),
            replies,
            thread: Some(thread),
            samples: Vec::new(),
        })
    }

    // Channels are boxed for cheap transfer into the worker thread.
    #[allow(clippy::vec_box)]
    pub(super) fn search(
        &mut self,
        channels: &mut Vec<Box<Channel>>,
        index: usize,
        window: Window<'_>,
        cache: &mut views::Cache,
        lag_us: u64,
    ) -> Result<Vec<views::Outcome>> {
        let Some(requests) = &self.requests else {
            return search_local(channels, window, cache);
        };
        let slot = channels[..index]
            .iter()
            .filter(|c| c.next == window.end)
            .count();
        let count = (channels[index].cfg.window * RATE as f64).round_ties_even() as usize;
        let len = count.min(window.samples.len());
        let mut samples = std::mem::take(&mut self.samples);
        samples.clear();
        samples.reserve(len * if window.sides.is_some() { 3 } else { 1 });
        samples.extend_from_slice(&window.samples[window.samples.len() - len..]);
        if let Some(sides) = window.sides {
            for side in sides {
                samples.extend_from_slice(&side[side.len() - len..]);
            }
        }
        let job = Job {
            channel: channels.remove(index),
            samples,
            stereo: window.sides.is_some(),
            end: window.end,
            lag_us,
        };
        if let Err(e) = requests.send(job) {
            channels.insert(index, e.0.channel);
            self.samples = e.0.samples;
            return search_local(channels, window, cache);
        }
        let local = search_local(channels, window, cache);
        // Drain even on local errors. Reset and tracker updates must see all
        // channels in manifest order, with no work pending from an earlier tick.
        let reply = self
            .replies
            .recv()
            .map_err(|_| "channel search worker stopped")?;
        channels.insert(index, reply.job.channel);
        self.samples = reply.job.samples;
        cache.add_stats(reply.stats);
        let mut results = local?;
        results.insert(slot, reply.outcome?);
        Ok(results)
    }
}

impl Drop for ChannelWorker {
    fn drop(&mut self) {
        drop(self.requests.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
