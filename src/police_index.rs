//! Bounded streaming lookups for the large police posting file.
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::{ptr, slice};

#[cfg(windows)]
mod mapping;
const CACHE_WORDS: usize = 4 * 1024 * 1024 / 4;
const MAX_RUNS: usize = 4096;
const BUCKETS: usize = 1 << 19;
type Run = (u64, usize);

pub struct Reader {
    file: File,
    #[cfg(windows)]
    mapped: Option<mapping::View>,
    base: u64,
    length: u64,
    runs: HashMap<Run, Box<[u32]>>,
    fifo: VecDeque<Run>,
    words: usize,
    support: Vec<u8>,
    rows: Vec<u32>,
    ends: Vec<i64>,
    times: Vec<i64>,
}

#[test]
fn police_gather_skips_large_and_omitted_runs_and_resets() {
    // Supply the only eligible posting from the reader's in-memory cache.
    let mut reader = Reader::new(File::open("Cargo.toml").unwrap(), 0, 9);
    reader.runs.insert((6, 3), Box::new([128, 129, 130]));
    let offsets = [0u32, 6, 6, 9];
    let lookup = |h: usize| Ok((offsets[h] as u64, (offsets[h + 1] - offsets[h]) as usize));
    let mut sizes = [99; 3];
    reader
        .gather(lookup, &[[0, 1], [1, 2], [2, 3]], 3, 6, 3, &mut sizes)
        .unwrap();
    assert_eq!(sizes, [0, 0, 3]);
    assert_eq!(reader.ends, [0, 0, 3]);
    assert_eq!(reader.times, [1, 2, 3]);
    assert_eq!(reader.rows, [128, 129, 130]);
    reader
        .gather(lookup, &[[1, 7]], 3, 6, 3, &mut sizes[..1])
        .unwrap();
    assert_eq!(reader.ends, [0]);
    assert_eq!(reader.times, [7]);
    assert!(reader.rows.is_empty());
}

impl Reader {
    pub(crate) fn new(file: File, base: u64, length: u64) -> Self {
        Self {
            file,
            #[cfg(windows)]
            mapped: None,
            base,
            length,
            runs: HashMap::new(),
            fifo: VecDeque::new(),
            words: 0,
            support: Vec::new(),
            rows: Vec::new(),
            ends: Vec::new(),
            times: Vec::new(),
        }
    }

    pub(crate) fn enable_mapping(&mut self, _path: &std::path::Path) {
        #[cfg(windows)]
        {
            if mapping::fixed_disk(_path) {
                self.mapped = mapping::View::open(&self.file);
            }
        }
    }

    #[cfg(windows)]
    pub(crate) fn release_view(&mut self) {
        if let Some(view) = &mut self.mapped {
            view.release();
        }
    }

    pub(crate) fn run(&mut self, start: u64, size: usize) -> Result<&[u32], i32> {
        self.rows.clear();
        self.append(start, size)?;
        Ok(&self.rows)
    }

    fn append(&mut self, start: u64, size: usize) -> Result<(), i32> {
        if size == 0 {
            return Ok(());
        }
        if start > self.length || size as u64 > self.length - start || size > CACHE_WORDS {
            return Err(-3);
        }
        if self.rows.len() + size > 2_000_000 {
            return Err(-1);
        }
        let key = (start, size);
        if let Some(run) = self.runs.get(&key) {
            self.rows.extend_from_slice(run);
            return Ok(());
        }
        let offset = self.base + start * 4;
        #[cfg(windows)]
        if let Some(view) = &mut self.mapped {
            let old = self.rows.len();
            self.rows.resize(old + size, 0);
            if view.copy(offset, &mut self.rows[old..]) {
                return Ok(());
            }
            self.rows.truncate(old);
            self.mapped = None;
        }
        self.file.seek(SeekFrom::Start(offset)).map_err(|_| -3)?;
        let mut data = vec![0u32; size].into_boxed_slice();
        // A uint32 slice has no padding and all bit patterns are valid.
        let bytes = unsafe { slice::from_raw_parts_mut(data.as_mut_ptr().cast::<u8>(), size * 4) };
        self.file.read_exact(bytes).map_err(|_| -3)?;
        while self.words + size > CACHE_WORDS || self.fifo.len() >= MAX_RUNS {
            let old = self.fifo.pop_front().ok_or(-1)?;
            self.runs.remove(&old);
            self.words -= old.1;
        }
        self.rows.extend_from_slice(&data);
        self.words += size;
        self.fifo.push_back(key);
        self.runs.insert(key, data);
        Ok(())
    }

    pub(crate) fn gather(
        &mut self,
        mut lookup: impl FnMut(usize) -> Result<(u64, usize), i32>,
        pairs: &[[u32; 2]],
        cap: usize,
        bits: u32,
        minimum: usize,
        sizes: &mut [u32],
    ) -> Result<(), i32> {
        self.rows.clear();
        self.ends.clear();
        self.times.clear();
        if sizes.len() != pairs.len()
            || !(2..=30).contains(&bits)
            || !(1..=65536).contains(&cap)
            || !(3..=255).contains(&minimum)
            || pairs.len() > 1_000_000
        {
            return Err(-1);
        }
        for (&[hash, t], size) in pairs.iter().zip(sizes) {
            let h = hash as usize;
            if t >= i32::MAX as u32 {
                return Err(-1);
            }
            let (start, count) = lookup(h)?;
            let n = if count > cap { 0 } else { count };
            self.append(start, n)?;
            *size = n as u32;
            self.ends.push(self.rows.len() as i64);
            self.times.push(i64::from(t));
        }
        // Bucket collisions can only overestimate support. A track with fewer
        // total votes than the floor cannot qualify at any time offset.
        if self.rows.len() > 8192 {
            self.support.resize(BUCKETS, 0);
            self.support.fill(0);
            let bucket = |v: u32| (v >> bits) as usize & (BUCKETS - 1);
            for &v in &self.rows {
                let count = &mut self.support[bucket(v)];
                *count = count.saturating_add(1);
            }
            let mut read = 0;
            let mut write = 0;
            for end in &mut self.ends {
                while read < *end as usize {
                    let row = self.rows[read];
                    if self.support[bucket(row)] as usize >= minimum {
                        self.rows[write] = row;
                        write += 1;
                    }
                    read += 1;
                }
                *end = write as i64;
            }
            self.rows.truncate(write);
        }
        Ok(())
    }

    pub(crate) fn rank_hits(
        &self,
        bits: u32,
        minimum: usize,
        centers: &mut [i64],
        hits: &mut [u64],
        used: &mut usize,
    ) -> i32 {
        // Gather appends one time and cumulative end per input mark.
        assert_eq!(self.ends.len(), self.times.len());
        unsafe {
            super::veyra_rank_v1(
                self.rows.as_ptr(),
                self.rows.len(),
                self.ends.as_ptr(),
                self.times.as_ptr(),
                self.ends.len(),
                bits,
                minimum,
                centers.len(),
                centers.as_mut_ptr(),
                hits.as_mut_ptr(),
                hits.len(),
                used,
            )
        }
    }
}

/// # Safety
/// path is a readable UTF-8 byte slice of length n. The returned reader is
/// owned by one library and must be freed with veyra_police_close_v1.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_police_open_v1(
    path: *const u8,
    n: usize,
    base: u64,
    length: u64,
) -> *mut Reader {
    if path.is_null() || n == 0 || n > 131072 || length > (u64::MAX - base) / 4 {
        return ptr::null_mut();
    }
    let Ok(path) = std::str::from_utf8(unsafe { slice::from_raw_parts(path, n) }) else {
        return ptr::null_mut();
    };
    let Ok(file) = File::open(path) else {
        return ptr::null_mut();
    };
    if !file.metadata().is_ok_and(|m| m.len() >= base + 4 * length) {
        return ptr::null_mut();
    }
    Box::into_raw(Box::new(Reader::new(file, base, length)))
}

/// # Safety
/// reader is an unused, live handle from veyra_police_open_v1, consumed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_police_close_v1(reader: *mut Reader) {
    if !reader.is_null() {
        unsafe { drop(Box::from_raw(reader)) };
    }
}

/// # Safety
/// Exclusive live reader. counts/offsets have slots and slots+1 entries.
/// pairs and sizes have n entries. Outputs are disjoint, with the same
/// lengths and representation as veyra_rank_v1.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn veyra_police_probe_v1(
    reader: *mut Reader,
    counts: *const u32,
    offsets: *const u64,
    slots: usize,
    pairs: *const [u32; 2],
    n: usize,
    bits: u32,
    cap: usize,
    minimum: usize,
    limit: usize,
    sizes: *mut u32,
    centers: *mut i64,
    hits: *mut u64,
    capacity: usize,
    used: *mut usize,
) -> i32 {
    if reader.is_null()
        || counts.is_null()
        || offsets.is_null()
        || pairs.is_null()
        || sizes.is_null()
        || slots > 1 << 20
        || n > 1_000_000
        || !(2..=30).contains(&bits)
        || !(3..=255).contains(&minimum)
        || !(1..=65536).contains(&cap)
    {
        return -1;
    }
    let r = unsafe { &mut *reader };
    let counts = unsafe { slice::from_raw_parts(counts, slots) };
    let offsets = unsafe { slice::from_raw_parts(offsets, slots + 1) };
    let result = unsafe {
        r.gather(
            |h| {
                let n = if *counts.get(h).ok_or(-1)? as usize > cap {
                    0
                } else {
                    offsets[h + 1].checked_sub(offsets[h]).ok_or(-3)?
                };
                if n > cap as u64 {
                    return Err(-3);
                }
                Ok((offsets[h], n as usize))
            },
            slice::from_raw_parts(pairs, n),
            cap,
            bits,
            minimum,
            slice::from_raw_parts_mut(sizes, n),
        )
    };
    if let Err(status) = result {
        return status;
    }
    unsafe {
        super::veyra_rank_v1(
            r.rows.as_ptr(),
            r.rows.len(),
            r.ends.as_ptr(),
            r.times.as_ptr(),
            n,
            bits,
            minimum,
            limit,
            centers,
            hits,
            capacity,
            used,
        )
    }
}

#[cfg(all(test, windows))]
#[test]
fn mapped_runs_match_streaming_across_page_and_view_boundaries() {
    use std::os::windows::fs::OpenOptionsExt;
    let open = || {
        File::options()
            .read(true)
            .share_mode(1)
            .open("src/police_index.rs")
            .unwrap()
    };
    let words = (open().metadata().unwrap().len() - 3) / 4;
    let mut mapped = Reader::new(open(), 3, words);
    let mut stream = Reader::new(open(), 3, words);
    mapped.mapped = mapping::View::open(&mapped.file);
    assert!(mapped.mapped.is_some());
    for i in 0..1600 {
        if i == 1100 {
            mapped.release_view();
            mapped.release_view();
        }
        let n = 1 + (i % 100) as usize;
        let start = i * 701 % (words - n as u64);
        assert_eq!(mapped.run(start, n).unwrap(), stream.run(start, n).unwrap());
    }
    assert!(mapped.mapped.is_some());
    assert_eq!(
        mapped.run(words - 1, 1).unwrap(),
        stream.run(words - 1, 1).unwrap()
    );
    assert!(mapped.run(words, 1).is_err());
    assert!(mapped.run(0, 0).unwrap().is_empty());
}
