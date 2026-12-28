//! Decode LocalizationPlus v1 track deltas, then transpose to hash postings.
use super::*;
use sha2::{Digest, Sha256};
const SLOTS: usize = 1 << 20;
const WIDTH: usize = 8192;

fn verify(file: &Path, spec: &Value) -> Result<()> {
    let mut source = File::open(file)?;
    let mut hash = Sha256::new();
    let len = io::copy(&mut source, &mut hash)?;
    if spec["bytes"] != len || spec["sha256"] != format!("{:x}", hash.finalize()) {
        return Err(format!("警频资源校验失败：{}", file.display()).into());
    }
    Ok(())
}

fn output(path: PathBuf, width: u8, count: usize) -> Result<BufWriter<File>> {
    let mut out = BufWriter::with_capacity(256 << 10, File::create_new(path)?);
    let header = format!("{{'descr': '<u{width}', 'fortran_order': False, 'shape': ({count},), }}");
    out.write_all(b"\x93NUMPY\x01\x00\x76\x00")?;
    writeln!(out, "{header:<117}")?;
    Ok(out)
}

pub(super) fn prepare(stage: &Path, status: &impl Fn(&str)) -> Result<()> {
    let source = stage.join(".distribution/police");
    let target = stage.join("police");
    let recipe: Value = serde_json::from_reader(BufReader::new(File::open(
        stage.join(".distribution/recipe.json"),
    )?))?;
    if recipe["version"] != 1 || recipe["block_tracks"] != 256 {
        return Err("不支持的警频压缩格式".into());
    }
    let postings = &recipe["postings"]["police/unified."];
    let specs = &postings["files"];
    for file in [
        "postings.index.json",
        "track-postings.index.json",
        "track-postings.offsets.npy",
    ] {
        let name = format!("unified.{file}");
        verify(&source.join(&name), &specs[file])?;
        if target.join(&name).exists() {
            return Err("警频资源重复".into());
        }
        fs::rename(source.join(&name), target.join(&name))?;
    }
    status("校验警频压缩索引…");
    let delta = source.join("unified.track-postings.delta.zlib");
    verify(&delta, &postings["blob"])?;
    rebuild(&delta, &target, specs, status)?;
    for (i, name) in [
        "unified.tracks.sqlite",
        "unified.subtitles.zh-Hans.sqlite",
        "police-metadata.sqlite",
    ]
    .iter()
    .enumerate()
    {
        status(&format!("还原警频数据库 {}/3", i + 1));
        let spec = &recipe["sqlite"][format!("police/{name}")];
        let compressed = source.join(format!("{name}.zst"));
        verify(&compressed, &spec["blob"])?;
        let size = spec["file"]["bytes"]
            .as_u64()
            .filter(|&n| n <= 3 * GIB)
            .ok_or("警频数据库大小异常")?;
        let decoder =
            ruzstd::decoding::StreamingDecoder::new(BufReader::new(File::open(compressed)?))?;
        let path = target.join(name);
        let mut out = BufWriter::with_capacity(256 << 10, File::create_new(&path)?);
        if io::copy(&mut decoder.take(size + 1), &mut out)? != size {
            return Err("警频数据库长度错误".into());
        }
        out.flush()?;
        verify(&path, &spec["file"])?;
    }
    Ok(())
}

fn parse_offsets(bytes: &[u8]) -> Result<Vec<usize>> {
    let data = bytes
        .get(128..)
        .ok_or("警频索引缺少表头")?;
    let (words, tail) = data.as_chunks::<4>();
    if !tail.is_empty() {
        return Err("警频轨道偏移表被截断".into());
    }
    let offsets: Vec<_> = words.iter()
        .map(|b| u32::from_le_bytes(*b) as usize)
        .collect();
    if offsets.first() != Some(&0)
        || !offsets.is_sorted()
        || offsets.len() < 2
        || offsets.len() > (1 << 22)
        || offsets.last().is_none_or(|&n| n > 400_000_000)
    {
        return Err("警频轨道偏移无效".into());
    }
    Ok(offsets)
}

#[test]
fn police_offsets_reject_partial_and_descending_words() {
    let mut data = vec![0; 132];
    data.extend_from_slice(&2u32.to_le_bytes());
    assert_eq!(parse_offsets(&data).unwrap(), [0, 2]);
    data.push(0);
    assert!(parse_offsets(&data).is_err());
    data.extend_from_slice(&[0; 3]);
    assert!(parse_offsets(&data).is_err());
    assert!(parse_offsets(&[]).is_err());
}

fn rebuild(delta: &Path, root: &Path, specs: &Value, status: &impl Fn(&str)) -> Result<()> {
    let table = root.join("unified.track-postings.offsets.npy");
    if table.metadata()?.len() > 16 << 20 {
        return Err("警频轨道数超限".into());
    }
    let bytes = fs::read(table)?;
    let offsets = parse_offsets(&bytes)?;
    let tracks = offsets.len() - 1;
    let mut input = BufReader::new(File::open(delta)?);
    let path = root.join("unified.track-postings.packed.npy");
    let mut out = output(path.clone(), 4, offsets[tracks])?;
    let mut counts = vec![0u32; SLOTS];
    let bucket_path = |i| delta.with_file_name(format!("bucket-{i}"));
    // Partition by the high hash bits to avoid retaining a multi-GB index in RAM.
    let mut buckets = (0..SLOTS / WIDTH)
        .map(|i| File::create_new(bucket_path(i)).map(|f| BufWriter::with_capacity(64 << 10, f)))
        .collect::<io::Result<Vec<_>>>()?;
    let mut block = Vec::new();
    for first in (0..tracks).step_by(256) {
        if first % 16384 == 0 {
            status(&format!("还原警频声纹 {}%", first * 100 / tracks));
        }
        let last = tracks.min(first + 256);
        let n = offsets[last] - offsets[first];
        let mut size = [0; 4];
        input.read_exact(&mut size)?;
        let len = u32::from_le_bytes(size) as u64;
        if n > 4_000_000 || len > 32 << 20 {
            return Err("警频压缩块过大".into());
        }
        block.clear();
        let mut stream = (&mut input).take(len);
        flate2::read::ZlibDecoder::new(&mut stream)
            .take((4 * n + 1) as u64)
            .read_to_end(&mut block)?;
        if block.len() != 4 * n || stream.limit() != 0 {
            return Err("警频压缩块不完整".into());
        }
        for track in first..last {
            let mut value = 0u32;
            for i in offsets[track] - offsets[first]..offsets[track + 1] - offsets[first] {
                let diff = u32::from_le_bytes([
                    block[i],
                    block[n + i],
                    block[2 * n + i],
                    block[3 * n + i],
                ]);
                value = value.checked_add(diff).ok_or("警频声纹增量错误")?;
                let hash = value as usize & (SLOTS - 1);
                let frame = value >> 20;
                if frame >= 1024 {
                    return Err("警频帧号超限".into());
                }
                out.write_all(&value.to_le_bytes())?;
                counts[hash] += 1;
                if counts[hash] <= 1000 {
                    let bucket = &mut buckets[hash / WIDTH];
                    bucket.write_all(&((hash % WIDTH) as u16).to_le_bytes())?;
                    bucket.write_all(&((track as u32) << 10 | frame).to_le_bytes())?;
                }
            }
        }
    }
    out.flush()?;
    for bucket in &mut buckets {
        bucket.flush()?;
    }
    drop(buckets);
    verify(&path, &specs["track-postings.packed.npy"])?;
    let mut count_file = output(root.join("unified.postings.counts.npy"), 4, SLOTS)?;
    let mut offset_file = output(root.join("unified.postings.offsets.npy"), 8, SLOTS + 1)?;
    let mut positions = Vec::with_capacity(SLOTS + 1);
    let mut total = 0usize;
    for &count in &counts {
        positions.push(total);
        count_file.write_all(&count.to_le_bytes())?;
        offset_file.write_all(&(total as u64).to_le_bytes())?;
        if count <= 1000 {
            total += count as usize;
        }
    }
    positions.push(total);
    offset_file.write_all(&(total as u64).to_le_bytes())?;
    count_file.flush()?;
    offset_file.flush()?;
    let mut packed = output(root.join("unified.postings.packed.npy"), 4, total)?;
    for i in 0..SLOTS / WIDTH {
        status(&format!("重建警频索引 {}%", i * WIDTH * 100 / SLOTS));
        let start = i * WIDTH;
        let base = positions[start];
        let mut data = vec![0u8; (positions[start + WIDTH] - base) * 4];
        let path = bucket_path(i);
        let mut bucket = BufReader::with_capacity(256 << 10, File::open(&path)?);
        let mut row = [0; 6];
        for _ in 0..bucket.get_ref().metadata()?.len() / 6 {
            bucket.read_exact(&mut row)?;
            let hash = start + u16::from_le_bytes([row[0], row[1]]) as usize;
            if counts[hash] > 1000 {
                continue;
            }
            let at = (positions[hash] - base) * 4;
            data[at..at + 4].copy_from_slice(&row[2..]);
            positions[hash] += 1;
        }
        packed.write_all(&data)?;
        drop(bucket);
        fs::remove_file(path)?;
    }
    packed.flush()?;
    for file in [
        "postings.counts.npy",
        "postings.offsets.npy",
        "postings.packed.npy",
    ] {
        verify(&root.join(format!("unified.{file}")), &specs[file])?;
    }
    Ok(())
}
