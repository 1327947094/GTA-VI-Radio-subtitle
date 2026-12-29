//! Counts validate the offsets at load time. All channels retain only offsets
//! and stream posting runs through a bounded reader.
mod compact;
mod spectral;
mod templates;
mod verify;
use super::tracker::{Evidence, Match};
use super::{Candidate, Config, RATE, Result, catalog::Catalog};
use crate::police_index::Reader;
use serde::Deserialize;
use std::{
    collections::HashSet,
    fs::File,
    io::{Read, Seek},
    path::Path,
};
use templates::Templates;

const SLOTS: usize = 1 << 20;
#[derive(Deserialize)]
struct Meta {
    storage: String,
    frame_bits: u32,
    stored_rows: u64,
    cap: usize,
    signature: String,
    metadata_bytes: Option<u64>,
    resource_id: Option<String>,
}

fn array(path: &Path, len: u64, widths: &[usize]) -> Result<(File, usize)> {
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Keep validated index files immutable while a view can reference them.
        options.share_mode(1); // FILE_SHARE_READ
    }
    let mut f = options
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let mut prefix = [0; 10];
    f.read_exact(&mut prefix)?;
    if &prefix[..8] != b"\x93NUMPY\x01\x00" {
        return Err("expected NPY v1".into());
    }
    let mut header = vec![0; u16::from_le_bytes([prefix[8], prefix[9]]) as usize];
    f.read_exact(&mut header)?;
    let text = std::str::from_utf8(&header)?
        .split_whitespace()
        .collect::<String>();
    for &width in widths {
        let expected = format!("{{'descr':'<u{width}','fortran_order':False,'shape':({len},),}}");
        if text == expected
            && len
                .checked_mul(width as u64)
                .and_then(|n| n.checked_add(10 + header.len() as u64))
                == Some(f.metadata()?.len())
        {
            return Ok((f, width));
        }
    }
    Err(format!("invalid shape, type or length: {}", path.display()).into())
}

mod layout;
use layout::Layout;

pub(super) struct Index {
    layout: Layout,
    reader: Reader,
    police_hits: Vec<u64>,
    police_sizes: Vec<u32>,
    bits: u32,
    catalog: Catalog,
    templates: Option<Templates>,
    spectral: Option<spectral::Bank>,
}
impl Index {
    #[cfg(windows)]
    pub(super) fn release_view(&mut self) {
        self.reader.release_view();
    }

    pub fn music_info(&self, track: i64) -> Result<serde_json::Value> {
        let (info, _) = self.catalog.query(
            c"SELECT coalesce(info,'{}'),0 FROM tracks WHERE n=?",
            Some(track),
        )?;
        Ok(serde_json::from_str(&info)?)
    }
    pub fn revision(&self, id: &str) -> Result<String> {
        self.catalog.revision(id)
    }
    pub fn open(
        path: &Path,
        db: &Path,
        id: &str,
        cfg: &Config,
        templates: Option<&Path>,
        spectral: Option<&Path>,
    ) -> Result<Self> {
        let path = if path.is_dir() {
            path.join("index.json")
        } else {
            path.to_owned()
        };
        let prefix = path
            .file_name()
            .and_then(|p| p.to_str())
            .and_then(|p| p.strip_suffix("index.json"))
            .ok_or("invalid index name")?;
        let part = |name: &str| path.with_file_name(format!("{prefix}{name}.npy"));
        let meta: Meta = serde_json::from_reader(std::io::BufReader::new(File::open(&path)?))?;
        let signature: [f64; 5] = serde_json::from_str(&meta.signature)?;
        if meta.storage != "packed32"
            || !(2..=30).contains(&meta.frame_bits)
            || meta.cap != cfg.max_postings
            || signature != [1., RATE as f64, cfg.density, 512., 256.]
            || meta.resource_id.as_deref().is_some_and(|name| name != id)
            || meta
                .metadata_bytes
                .is_some_and(|n| db.metadata().map_or(true, |m| m.len() != n))
        {
            return Err("incompatible index or config".into());
        }
        let catalog = Catalog::open(db, &meta.signature)?;
        let templates = if id == "police_unified" {
            Some(Templates::open(
                templates.ok_or("missing police templates")?,
                &catalog,
                &meta.signature,
            )?)
        } else {
            None
        };
        let spectral = if id == "police_unified" {
            spectral
                .map(|p| spectral::Bank::open(p, &catalog, &meta.signature))
                .transpose()?
        } else {
            None
        };
        let layout = Layout::open(
            &part("counts"),
            &part("offsets"),
            meta.cap,
            meta.stored_rows,
        )?;
        let (mut f, _) = array(&part("packed"), meta.stored_rows, &[4])?;
        let base = f.stream_position()?;
        let mut reader = Reader::new(f, base, meta.stored_rows);
        reader.enable_mapping(&part("packed"));
        Ok(Self {
            layout,
            reader,
            police_hits: Vec::new(),
            police_sizes: Vec::new(),
            bits: meta.frame_bits,
            catalog,
            templates,
            spectral,
        })
    }

    pub fn police(
        &mut self,
        marks: &[[u32; 2]],
        cfg: &Config,
        pcm: &[f32],
        pending: Option<(&Candidate, f64)>,
        rescue: bool,
    ) -> Result<Evidence> {
        let minimum = if rescue && cfg.confirm == 2 { 5 } else { 6 };
        let seconds = pcm.len() as f64 / RATE as f64;
        let layout = &self.layout;
        if marks.is_empty() {
            return Ok(Evidence::default());
        }
        // The probe overwrites sizes and the used prefix of hits on every
        // call. Reuse the same storage for all views and rescue passes.
        self.police_sizes.resize(marks.len(), 0);
        self.police_hits.resize(65536, 0);
        let sizes = &mut self.police_sizes;
        let hits = &mut self.police_hits;
        let mut centers = [0i64; 256];
        let mut used = 0;
        self.reader
            .gather(
                |h| {
                    if h < SLOTS {
                        Ok(layout.run(h))
                    } else {
                        Err(-1)
                    }
                },
                marks,
                cfg.max_postings,
                self.bits,
                minimum,
                sizes,
            )
            .map_err(|status| format!("posting lookup failed ({status})"))?;
        let n = self
            .reader
            .rank_hits(self.bits, minimum, &mut centers, hits, &mut used);
        if n < 0 {
            return Err(format!("posting probe failed ({n})").into());
        }
        // Build per-center chains in the used hit buffer. One pass, no
        // per-center allocation. Order within a center does not affect votes.
        let mut heads = [u32::MAX; 256];
        for (i, hit) in hits[..used].iter_mut().enumerate() {
            let head = &mut heads[(*hit >> 32) as usize];
            *hit = (u64::from(*head) << 32) | u64::from(*hit as u32);
            *head = i as u32;
        }
        let frame = 256. / RATE as f64;
        let mut best: Option<Candidate> = None;
        let mut ranked = Vec::new();
        let mut hashes = Vec::new();
        let mut fresh = Vec::with_capacity(5);
        let mut fallback = Vec::new();
        let mut weak_lead = false;
        for (key, mut head) in centers[..n as usize].iter().zip(heads) {
            let position = seconds + ((*key as u32 as i64) - (1 << 31)) as f64 * frame;
            if position < 0. {
                continue;
            }
            hashes.clear();
            fresh.clear();
            let mut latest = 0;
            let (mut first, mut last) = (u32::MAX, 0);
            while head != u32::MAX {
                let hit = hits[head as usize];
                head = (hit >> 32) as u32;
                let [h, t] = marks[hit as u32 as usize];
                hashes.push(h);
                first = first.min(t);
                last = last.max(t);
                let end = t + (h & 63);
                if end as f64 * frame >= seconds - cfg.fresh {
                    latest = latest.max(end);
                    if fresh.len() < 5 && !fresh.contains(&end) {
                        fresh.push(end);
                    }
                }
            }
            if fresh.len() < 2 || hashes.len() < minimum {
                continue;
            }
            hashes.sort_unstable();
            hashes.dedup();
            let votes = hashes.len();
            // The earliest anchors cannot span half a second until their
            // paired peaks have arrived. Require dense, recent pairs instead.
            let span = (last - first) as f64 * frame;
            // Preserve a second pass for recent, spread-out hits even below
            // the admission threshold. This does not create a candidate.
            weak_lead |= votes >= 4 && span >= 0.35;
            let onset = verify::dense_onset(position, votes, cfg.min_votes)
                && fresh.len() >= 5
                && last as f64 * frame >= seconds - 0.35;
            let weak = votes < 6;
            let age = (seconds - latest as f64 * frame).max(0.);
            let pool = if weak { &mut fallback } else { &mut ranked };
            if votes < minimum
                || weak && (fresh.len() < 3 || span < 0.65 || age > 0.20 || position < 1.6)
                || span < if onset { 0.35 } else { 0.5 }
                || pool.iter().any(|r: &Nominee| r.key.abs_diff(*key) <= 4)
            {
                continue;
            }
            let track = key >> 32;
            let (audio_id, length) = self.catalog.track(track, true)?;
            if span < 0.5 && length < 1.4 {
                continue;
            }
            if position <= length + 0.12 {
                let candidate = Candidate {
                    track,
                    audio_id,
                    votes,
                    position,
                };
                if !weak && votes >= cfg.min_votes && best.as_ref().is_none_or(|b| votes > b.votes)
                {
                    best = Some(Candidate {
                        position: position.min(length),
                        ..candidate.clone()
                    });
                }
                let cap = cfg.max_postings as f64;
                let score = hashes
                    .iter()
                    // Only stored runs below or at the cap can produce a hit.
                    .map(|&h| {
                        1. + (cap / (1. + layout.run(h as usize).1 as f64)).ln_1p() / cap.ln_1p()
                    })
                    .sum();
                pool.push(Nominee {
                    key: *key,
                    candidate,
                    length,
                    score,
                    age,
                });
            }
        }
        let mut e = Evidence {
            weak_lead,
            raw: best,
            ..Default::default()
        };
        // A sparse match never competes with normal nominees or breaks a tie.
        if ranked.is_empty() && fallback.len() == 1 {
            ranked = fallback;
        }
        if ranked.is_empty() && pending.is_none() {
            return Ok(e);
        }
        let templates = self.templates.as_mut().ok_or("missing templates")?;
        ranked.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then(b.candidate.votes.cmp(&a.candidate.votes))
        });
        let query = verify::filter(pcm)?;
        let mut sources = HashSet::new();
        let mut verified = Vec::new();
        for row in ranked {
            let m = &row.candidate;
            if sources.len() == 3 && !sources.contains(&m.audio_id) {
                continue;
            }
            sources.insert(m.audio_id.clone());
            let reference = templates.get(m.track, row.length)?;
            let result = if m.votes < 6 {
                verify::split_rescue(&query, reference, m.position)?
            } else {
                verify::verify(&query, reference, m.position, m.votes, cfg.min_votes, false)?
            };
            if let Some(result) = result {
                verified.push((row, result))
            }
        }
        verified.sort_by(|(a, x), (b, y)| {
            b.score
                .total_cmp(&a.score)
                .then(b.candidate.votes.cmp(&a.candidate.votes))
                .then(y.correlation.total_cmp(&x.correlation))
        });
        let mut rows = verified.into_iter();
        let Some((mut winner, v)) = rows.next() else {
            if let Some((seed, elapsed)) = pending {
                let (_, length) = self.catalog.track(seed.track, true)?;
                let reference = templates.get(seed.track, length)?;
                if let Some((position, correlation, age)) = verify::fresh(
                    &query,
                    reference,
                    seed.position + elapsed,
                    elapsed,
                    cfg.fresh,
                )? {
                    e.directed = true;
                    e.discovery = Some(Match {
                        candidate: Candidate {
                            position,
                            votes: 0,
                            ..seed.clone()
                        },
                        duration: length,
                        runner_up: 0,
                        evidence_age: age,
                        confidence: (2. * correlation).min(1.),
                    });
                }
            }
            return Ok(e);
        };
        let runner = rows.find(|(r, w)| {
            r.candidate.audio_id != winner.candidate.audio_id
                || (v.position - w.position).abs() > cfg.track_error
        });
        if runner
            .as_ref()
            .is_some_and(|(r, _)| winner.score < cfg.margin * r.score)
        {
            e.ambiguous = true;
            return Ok(e);
        }
        if runner.is_none() && winner.age <= 0.25 {
            e.split = v.opening;
            // Waiting for the next query would lose the last active cue.
            let remaining = winner.length - v.position;
            if !e.split
                && cfg.confirm == 2
                && pending.is_none()
                && remaining > 0.
                && remaining <= cfg.interval.min(0.25)
                && v.correlation >= 0.30
            {
                let reference = templates.get(winner.candidate.track, winner.length)?;
                e.split =
                    verify::confirm_tail(&query, reference, winner.candidate.position, v.position)?;
            }
        }
        winner.candidate.position = v.position.min(winner.length);
        e.discovery = Some(Match {
            candidate: winner.candidate,
            duration: winner.length,
            runner_up: runner.map_or(0, |(r, _)| r.candidate.votes),
            evidence_age: winner.age,
            confidence: ((2. * v.correlation).min(1.) * 10000.).round_ties_even() / 10000.,
        });
        Ok(e)
    }
}

struct Nominee {
    key: i64,
    candidate: Candidate,
    length: f64,
    score: f64,
    age: f64,
}
