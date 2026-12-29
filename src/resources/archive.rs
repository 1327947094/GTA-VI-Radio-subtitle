//! Import only the known GameSub payload. Archive paths and manifests never
//! choose where files are installed or what the application executes.
use super::{ResourceInfo, inspect_dir};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use zip::ZipArchive;

#[path = "unpack_police.rs"]
mod police;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const GIB: u64 = 1 << 30;
const CATEGORIES: [&str; 4] = ["radio", "music", "npc", "police"];

fn resource(category: &str) -> Value {
    if category == "police" {
        return json!({
            "id":"police_unified", "backend":"police_unified", "enabled":true, "priority":30,
            "database":"police/unified.tracks.sqlite", "config":"police/unified.engine.json",
            "index":"police/unified.postings.index.json", "track_index":"police/unified.track-postings.index.json",
            "templates":"police/unified.dct.templates.json", "spectral_templates":"police/unified.spectral.templates.json",
            "police_metadata":"police/police-metadata.sqlite",
            "subtitles":{"zh-Hans":"police/unified.subtitles.zh-Hans.sqlite","default":"police/unified.subtitles.zh-Hans.sqlite"}
        });
    }
    let npc = category == "npc";
    let path = |name: &str| format!("{category}/{name}");
    let mut item = json!({
        "id":category, "backend":"compact", "enabled":true,
        "priority":match category { "radio"=>10, "music"=>15, _=>20 },
        "database":path(if npc {"fingerprints.sqlite"} else {"tracks.sqlite"}),
        "index":path(if npc {"npc.postings.index.json"} else {"postings.index.json"}),
        "config":path("engine.json"),
        "subtitles":{"zh-Hans":path("subtitles.zh-Hans.sqlite"),"default":path("subtitles.zh-Hans.sqlite")}
    });
    if npc {
        item["conversations"] = path("conversations.json").into();
    }
    item
}

fn allowed(name: &str) -> Result<Option<(&str, &str)>> {
    if name.contains(['\\', ':', '\0'])
        || name.starts_with('/')
        || name
            .split('/')
            .any(|s| matches!(s, "." | "..") || s.ends_with(['.', ' ']))
    {
        return Err("压缩包包含不安全路径".into());
    }
    let path = name.strip_prefix("GameSub/").unwrap_or(name);
    if path == ".distribution/recipe.json" {
        return Ok(Some(("police", path)));
    }
    let Some((category, file)) = path
        .strip_prefix(".distribution/")
        .unwrap_or(path)
        .split_once('/')
    else {
        return Ok(None);
    };
    if !CATEGORIES.contains(&category) {
        return Ok(None);
    }
    if file.is_empty() {
        return Ok(None);
    }
    if file.starts_with('.')
        || !file
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    {
        return Err(format!("不支持的资源路径：{path}").into());
    }
    let supported = match category {
        "police" => matches!(
            file,
            "police-metadata.sqlite.zst"
                | "police-metadata.sqlite"
                | "unified.engine.json"
                | "unified.subtitles.zh-Hans.sqlite.zst"
                | "unified.tracks.sqlite.zst"
                | "unified.subtitles.zh-Hans.sqlite"
                | "unified.tracks.sqlite"
                | "unified.track-postings.delta.zlib"
                | "unified.track-postings.index.json"
                | "unified.track-postings.offsets.npy"
                | "unified.track-postings.packed.npy"
                | "unified.postings.index.json"
                | "unified.postings.counts.npy"
                | "unified.postings.offsets.npy"
                | "unified.postings.packed.npy"
                | "unified.dct.entries.npy"
                | "unified.dct.packets.bin"
                | "unified.dct.templates.json"
                | "unified.spectral.entries.npy"
                | "unified.spectral.packets.bin"
                | "unified.spectral.templates.json"
        ),
        _ => matches!(
            file,
            "engine.json"
                | "fingerprints.sqlite"
                | "tracks.sqlite"
                | "conversations.json"
                | "subtitles.zh-Hans.sqlite"
                | "subtitles.zh-Hant.sqlite"
                | "postings.index.json"
                | "postings.counts.npy"
                | "postings.offsets.npy"
                | "postings.packed.npy"
                | "npc.postings.index.json"
                | "npc.postings.counts.npy"
                | "npc.postings.offsets.npy"
                | "npc.postings.packed.npy"
        ),
    };
    Ok(supported.then_some((category, path)))
}

struct Work(PathBuf);
impl Drop for Work {
    fn drop(&mut self) {
        // Never delete a backup that could not be restored after a failed commit.
        if !self.0.join("preserve").exists() {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}

pub fn import(
    paths: &[PathBuf],
    dest: &Path,
    status: impl Fn(&str),
) -> std::result::Result<ResourceInfo, String> {
    install(paths, dest, status).map_err(|e| e.to_string())
}

fn install(paths: &[PathBuf], dest: &Path, status: impl Fn(&str)) -> Result<ResourceInfo> {
    if paths.is_empty() || paths.len() > 4 {
        return Err("请选择 1–4 个资源 ZIP 包".into());
    }
    fs::create_dir_all(dest)?;
    let mut dest = std::path::absolute(dest)?;
    if dest.symlink_metadata()?.is_symlink() {
        return Err("请使用非链接的 data 资源目录".into());
    }
    if let Some(manifest) = super::find_manifest(&dest)
        && let Some(base) = crate::manifest::resource_base_dir(&manifest)
        && base != dest
    {
        if base != dest.join("GameSub")
            || base.symlink_metadata()?.is_symlink()
            || base.canonicalize()? != dest.canonicalize()?.join("GameSub")
        {
            return Err("不支持此嵌套资源目录，请检查 data 目录".into());
        }
        dest = base;
    }
    let stage = dest.join(format!(
        ".import-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    fs::create_dir(&stage)?;
    let _work = Work(stage.clone());
    let mut entries = BTreeSet::new();
    let mut categories = BTreeMap::new();
    let mut total = 0;
    for (i, path) in paths.iter().enumerate() {
        if !path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        {
            return Err("请选择 ZIP 格式的资源包".into());
        }
        let mut zip = ZipArchive::new(BufReader::new(File::open(path)?))?;
        if zip.len() > 256 {
            return Err("ZIP 内文件过多".into());
        }
        let before = entries.len();
        let count = zip.len();
        for n in 0..count {
            let file = zip.by_index(n)?;
            if file.is_symlink() || file.enclosed_name().is_none() {
                return Err("拒绝导入链接或越界路径".into());
            }
            let entry_name = file.name()?;
            let Some((category, name)) = allowed(&entry_name)? else {
                continue;
            };
            if file.is_dir() {
                continue;
            }
            if categories
                .insert(category.to_owned(), i)
                .is_some_and(|other| other != i)
                || !entries.insert(name.to_owned())
            {
                return Err(format!("重复选择了 {category} 资源，请每类只选一个包").into());
            }
            let size = file.size();
            if size > 3 * GIB
                || total + size > 8 * GIB
                || name.ends_with(".json") && size > 32 << 20
            {
                return Err("资源超过解压大小限制".into());
            }
            total += size;
            status(&format!(
                "解压 {}/{} · {category} · {}/{}",
                i + 1,
                paths.len(),
                n + 1,
                count
            ));
            let target = stage.join(name);
            fs::create_dir_all(target.parent().ok_or("无效的资源路径")?)?;
            let mut out = BufWriter::with_capacity(256 << 10, File::create_new(&target)?);
            if io::copy(&mut file.take(size + 1), &mut out)? != size {
                return Err("ZIP 文件长度不一致".into());
            }
            out.flush()?;
        }
        if before == entries.len() {
            return Err(format!("没有可用的 GameSub 资源：{}", path.display()).into());
        }
    }
    if entries.contains(".distribution/police/unified.track-postings.delta.zlib") {
        police::prepare(&stage, &status)?;
    }
    status("校验资源与索引…");
    let mut rows = Vec::new();
    for category in categories.keys() {
        let mut row = resource(category);
        let hant = format!("{category}/subtitles.zh-Hant.sqlite");
        if stage.join(&hant).is_file() {
            row["subtitles"]["zh-Hant"] = hant.into();
        }
        rows.push(row);
    }
    let document = json!({"version":1,"resources":rows});
    drop(
        veyra_dsp::native::Engine::open_document(&stage, document, false)
            .map_err(|e| format!("资源不完整或版本不兼容：{e}"))?,
    );
    status("正在安装资源…");
    publish(&stage, &dest, rows, categories.keys())
}

fn publish<'a>(
    stage: &Path,
    dest: &Path,
    mut rows: Vec<Value>,
    categories: impl Iterator<Item = &'a String>,
) -> Result<ResourceInfo> {
    let mut files = Vec::new();
    for category in categories {
        for file in fs::read_dir(stage.join(category))? {
            files.push(Path::new(category).join(file?.file_name()));
        }
    }
    let manifest = Path::new(".distribution/resources.json");
    if let Some(path) = super::find_manifest(dest) {
        if path.parent() != Some(dest) && path != dest.join(manifest) {
            return Err("资源清单位置已更改，请重新导入".into());
        }
        let old: Value = serde_json::from_reader(BufReader::new(File::open(path)?))?;
        for row in old["resources"].as_array().ok_or("已有清单格式无效")? {
            if !rows.iter().any(|r| r["id"] == row["id"]) {
                rows.push(row.clone());
            }
        }
    }
    fs::create_dir_all(stage.join(".distribution"))?;
    fs::write(
        stage.join(manifest),
        serde_json::to_vec_pretty(&json!({"version":1,"resources":rows}))?,
    )?;
    files.push(manifest.to_owned());
    let backup = stage.join("previous");
    fs::create_dir(&backup)?;
    let canonical = dest.canonicalize()?;
    let preserve = stage.join("preserve");
    File::create_new(&preserve)?;
    let mut changes = Vec::new();
    let commit = (|| -> Result<ResourceInfo> {
        for (i, rel) in files.iter().enumerate() {
            let to = dest.join(rel);
            let parent = to.parent().ok_or("无效的目标路径")?;
            fs::create_dir_all(parent)?;
            if parent.canonicalize()? != canonical.join(parent.file_name().ok_or("无效的目录名")?)
                || parent.symlink_metadata()?.is_symlink()
            {
                return Err("目标资源目录不能是链接".into());
            }
            let old = backup.join(i.to_string());
            if to.try_exists()? {
                if !to.symlink_metadata()?.is_file() {
                    return Err("目标资源文件异常".into());
                }
                fs::rename(&to, &old)?;
            }
            let installed = fs::rename(stage.join(rel), &to);
            changes.push((to, old, installed.is_ok()));
            installed?;
        }
        Ok(inspect_dir(dest)?)
    })();
    if commit.is_err() {
        let mut failed = false;
        for (path, old, installed) in changes.into_iter().rev() {
            if installed && fs::remove_file(&path).is_err() {
                failed = true;
            }
            if old.exists() && fs::rename(old, path).is_err() {
                failed = true;
            }
        }
        if failed {
            return Err(format!("资源回滚未完成，备份保留在 {}", backup.display()).into());
        }
    }
    let _ = fs::remove_file(preserve);
    commit
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> Work {
        let path = std::env::temp_dir().join(format!(
            "veyra-zip-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Work(path)
    }

    #[test]
    fn rejects_unsafe_names_and_ignores_unrelated_files() {
        for name in [
            "../radio/tracks.sqlite",
            "/music/engine.json",
            r"GameSub\..\bad",
            "C:/npc/tracks.sqlite",
        ] {
            assert!(allowed(name).is_err());
        }
        assert_eq!(allowed("GameSub/music/run.exe").unwrap(), None);
        assert_eq!(
            allowed("GameSub/music/tracks.sqlite").unwrap(),
            Some(("music", "music/tracks.sqlite"))
        );
    }

    #[test]
    fn incomplete_and_duplicate_packages_leave_existing_files_alone() {
        let tmp = scratch();
        let dest = tmp.0.join("data");
        let path = tmp.0.join("music.ZIP");
        let mut zip = zip::ZipWriter::new(File::create(&path).unwrap());
        zip.start_file(
            "GameSub/music/engine.json",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        zip.write_all(b"{}").unwrap();
        zip.finish().unwrap();
        fs::create_dir_all(dest.join("music")).unwrap();
        let old = dest.join("music/engine.json");
        fs::write(&old, b"old").unwrap();
        assert!(import(std::slice::from_ref(&path), &dest, |_| {}).is_err());
        assert!(
            import(&[path.clone(), path], &dest, |_| {})
                .unwrap_err()
                .contains("重复")
        );
        assert_eq!(fs::read(old).unwrap(), b"old");
        assert_eq!(fs::read_dir(dest).unwrap().count(), 1);
    }

    #[test]
    fn restores_files_and_manifest_after_failed_validation() {
        let tmp = scratch();
        let stage = tmp.0.join("stage");
        let dest = tmp.0.join("data");
        for root in [&stage, &dest] {
            fs::create_dir_all(root.join("radio")).unwrap();
        }
        let file = "radio/tracks.sqlite";
        fs::write(stage.join(file), b"new").unwrap();
        fs::write(dest.join(file), b"old").unwrap();
        fs::create_dir(dest.join(".distribution")).unwrap();
        let manifest = dest.join(".distribution/resources.json");
        let original = br#"{"resources":[]}"#;
        fs::write(&manifest, original).unwrap();
        assert!(
            publish(
                &stage,
                &dest,
                vec![resource("radio")],
                ["radio".to_owned()].iter()
            )
            .is_err()
        );
        assert_eq!(fs::read(dest.join(file)).unwrap(), b"old");
        assert_eq!(fs::read(manifest).unwrap(), original);
    }

    #[test]
    #[ignore = "requires the four LocalizationPlus ZIPs and 10 GiB free space"]
    fn import_localization_archives() {
        let input = PathBuf::from(std::env::var_os("VEYRA_ZIP_DIR").unwrap());
        let dest = PathBuf::from(std::env::var_os("VEYRA_ZIP_DEST").unwrap());
        assert!(!dest.exists());
        let paths = ["Radio", "Music", "NPC", "Police"]
            .map(|name| input.join(format!("LocalizationPlus-Database-{name}-2026.12.7.zip")));
        let info = import(&paths, &dest, |s| {
            if !s.ends_with('%') || s.ends_with("0%") {
                eprintln!("{s}");
            }
        })
        .unwrap();
        assert_eq!(info.enabled_count(), 4);
        let info = import(&paths[0..1], &dest, |_| {}).unwrap();
        assert_eq!(info.enabled_count(), 4);
    }
}
