//! Tiny loopback-only HTTP server hosting the local JSON control API used
//! by the desktop app. There is no web settings page.
//! Binding to 127.0.0.1 with an ephemeral port means no firewall prompt and no
//! exposure on the LAN. Every control request must carry the per-instance token
//! (`X-Veyra-Token`, published in `runtime/instance.json`) and a loopback
//! `Host` header, so web pages and other local processes cannot drive the
//! core just by finding the port. `GET /api/state` supports long polling:
//! `?since=<rev>&wait_ms=<ms>` blocks until the status revision moves.

use crate::bail;
use crate::config::{self, Config};
use crate::error::{Context, Result};
use crate::events::RuntimeStatus;
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

pub const ACTION_QUIT: u32 = 1;
pub const ACTION_TOGGLE_VISIBLE: u32 = 2;

#[derive(Default)]
struct SubtitleSnapshot {
    config_rev: u64,
    rev: u64,
    enabled: bool,
    items: Vec<Value>,
    track_id: String,
    track: Option<crate::MusicState>,
}

pub struct Shared {
    subtitles: Mutex<SubtitleSnapshot>,
    pub config: Mutex<Config>,
    pub status: Mutex<RuntimeStatus>,
    pub config_path: PathBuf,
    pub config_rev: AtomicU64,
    /// Highest `config_rev` the main loop has already applied to the caption
    /// state machine and mirrored into `status`. A config POST waits for this
    /// (bounded) before answering so a following `/api/state` never pairs a
    /// saved config with a stale caption state.
    applied: Mutex<u64>,
    applied_changed: Condvar,
    pub action: AtomicU32,
    overlay: thread::Thread,
    /// Per-instance API token; only the desktop app (which reads
    /// `instance.json`) is expected to know it.
    pub token: String,
    /// Port the server actually bound (for `Host` validation).
    pub port: AtomicU16,
    /// Status revision for long polling; bumped by `notify_state_changed`.
    state_rev: Mutex<u64>,
    state_changed: Condvar,
    active_conns: AtomicUsize,
    pub settings_url: Mutex<String>,
}

impl Shared {
    pub fn publish_subtitles(
        &self,
        config_rev: u64,
        enabled: bool,
        items: Vec<Value>,
        song: Option<&crate::MusicState>,
    ) {
        let mut state = self.subtitles.lock().unwrap_or_else(|e| e.into_inner());
        state.config_rev = config_rev;
        // Only retain lyrics for a song that passed BOTH resource filters.
        let song = song.filter(|_| enabled && items.iter().any(|item| item["resource"] == "music"));
        let changed = match (&state.track, song) {
            (Some(old), Some(new)) => {
                old.audio_id != new.audio_id
                    || old.title != new.title
                    || old.artist != new.artist
                    || old.instrumental != new.instrumental
                    || (!Arc::ptr_eq(&old.cues, &new.cues) && old.cues != new.cues)
            }
            (None, None) => false,
            _ => true,
        };
        if changed || state.enabled != enabled || state.items != items {
            state.rev = state.rev.wrapping_add(1);
            if changed {
                state.track_id = format!("{}-{}", std::process::id(), state.rev);
                state.track = song.cloned();
            }
            state.enabled = enabled;
            state.items = items;
        }
    }

    fn subtitle_response(&self, known: Option<&str>) -> (Value, Option<String>) {
        let state = self.subtitles.lock().unwrap_or_else(|e| e.into_inner());
        // Suppress old results until the overlay applies the new filters.
        let enabled = state.enabled && state.config_rev == self.config_rev.load(Ordering::SeqCst);
        let mut items = if enabled {
            state.items.clone()
        } else {
            Vec::new()
        };
        let rev = state.rev;
        let cues = state.track.as_ref().map(|s| s.cues.clone());
        let id = state.track_id.clone();
        drop(state);
        let mut cookie = None;
        if let Some(cues) = cues
            && let Some(row) = items.iter_mut().find(|r| r["resource"] == "music")
        {
            row["track_id"] = json!(id);
            if known != Some(id.as_str()) {
                row["lyrics"] =
                    Value::Array(cues.iter().map(crate::sharing::timed_lyric).collect());
                cookie = Some(id);
            }
        }
        (
            json!({"version":1, "enabled":enabled, "rev":rev, "items":items}),
            cookie,
        )
    }

    pub fn new(config_path: PathBuf, config: Config) -> Result<Arc<Self>> {
        Ok(Arc::new(Self {
            config: Mutex::new(config),
            status: Mutex::new(RuntimeStatus::default()),
            config_path,
            config_rev: AtomicU64::new(1),
            applied: Mutex::new(0),
            applied_changed: Condvar::new(),
            action: AtomicU32::new(0),
            overlay: thread::current(),
            token: generate_token()?,
            subtitles: Mutex::default(),
            port: AtomicU16::new(0),
            state_rev: Mutex::new(0),
            state_changed: Condvar::new(),
            active_conns: AtomicUsize::new(0),
            settings_url: Mutex::new(String::new()),
        }))
    }

    pub fn mark_applied(&self, rev: u64) {
        let mut applied = self.applied.lock().unwrap_or_else(|e| e.into_inner());
        if rev > *applied {
            *applied = rev;
            self.applied_changed.notify_all();
        }
    }

    fn wait_applied(&self, rev: u64, timeout: Duration) -> bool {
        let applied = self.applied.lock().unwrap_or_else(|e| e.into_inner());
        let (applied, _) = self
            .applied_changed
            .wait_timeout_while(applied, timeout, |current| *current < rev)
            .unwrap_or_else(|e| e.into_inner());
        *applied >= rev
    }
}

impl Shared {
    /// Mark the GUI-visible status as changed and wake long-poll waiters.
    /// Call after mutating `status` fields the desktop app displays;
    /// high-frequency counters (`packets_sent`) deliberately do not notify,
    /// they ride along with the next real change or heartbeat.
    pub fn notify_state_changed(&self) {
        let mut rev = self.state_rev.lock().unwrap_or_else(|e| e.into_inner());
        *rev = rev.wrapping_add(1);
        self.state_changed.notify_all();
    }

    pub fn state_rev(&self) -> u64 {
        *self.state_rev.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Block until the revision differs from `since` or `wait` elapses.
    /// Returns the current revision either way.
    fn wait_state_rev(&self, since: u64, wait: Duration) -> u64 {
        let deadline = Instant::now() + wait;
        let mut rev = self.state_rev.lock().unwrap_or_else(|e| e.into_inner());
        while *rev == since {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            let (guard, timeout) = self
                .state_changed
                .wait_timeout(rev, remaining)
                .unwrap_or_else(|e| e.into_inner());
            rev = guard;
            if timeout.timed_out() {
                break;
            }
        }
        *rev
    }
}

/// 128-bit random token as hex, from the OS RNG.
fn generate_token() -> Result<String> {
    let mut bytes = [0u8; 16];
    if !fill_random(&mut bytes) {
        bail!("系统随机数生成失败，无法创建本地控制令牌");
    }
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(windows)]
fn fill_random(bytes: &mut [u8]) -> bool {
    use windows::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    // SAFETY: BCryptGenRandom with a null algorithm handle and the
    // system-preferred RNG flag fills the caller-provided buffer.
    unsafe { BCryptGenRandom(None, bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG).is_ok() }
}

#[cfg(target_os = "macos")]
fn fill_random(bytes: &mut [u8]) -> bool {
    unsafe extern "C" {
        fn arc4random_buf(buf: *mut std::ffi::c_void, nbytes: usize);
    }
    // SAFETY: arc4random_buf fills exactly `nbytes` at `buf`.
    unsafe { arc4random_buf(bytes.as_mut_ptr().cast(), bytes.len()) };
    true
}

#[cfg(not(any(windows, target_os = "macos")))]
fn fill_random(bytes: &mut [u8]) -> bool {
    use std::io::Read as _;
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(bytes))
        .is_ok()
}

/// Constant-time-ish token comparison (lengths are not secret).
fn token_matches(expected: &str, given: Option<&str>) -> bool {
    let Some(given) = given else { return false };
    if given.len() != expected.len() {
        return false;
    }
    given
        .bytes()
        .zip(expected.bytes())
        .fold(0u8, |acc, (a, b)| acc | (a ^ b))
        == 0
}

const MAX_CONNECTIONS: usize = 16;

// A failed spawn drops the closure too, returning its slot automatically.
struct ConnectionSlot(Arc<Shared>);

impl ConnectionSlot {
    fn acquire(shared: &Arc<Shared>) -> Option<Self> {
        if shared.active_conns.fetch_add(1, Ordering::Relaxed) >= MAX_CONNECTIONS {
            shared.active_conns.fetch_sub(1, Ordering::Relaxed);
            return None;
        }
        Some(Self(shared.clone()))
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.active_conns.fetch_sub(1, Ordering::Relaxed);
    }
}

pub fn start_server(shared: Arc<Shared>) -> Result<u16> {
    let listener = TcpListener::bind("127.0.0.1:0").context("无法绑定本地设置服务端口")?;
    let port = listener.local_addr()?.port();
    shared.port.store(port, Ordering::SeqCst);
    let url = format!("http://127.0.0.1:{port}/");
    *shared
        .settings_url
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = url;
    thread::Builder::new()
        .name("settings-http".into())
        .spawn(move || {
            for incoming in listener.incoming() {
                let Ok(stream) = incoming else { continue };
                // Long polls hold a thread while waiting; cap concurrency so
                // a port scanner cannot exhaust threads.
                let Some(slot) = ConnectionSlot::acquire(&shared) else {
                    continue;
                };
                let _ = thread::Builder::new()
                    .name("settings-request".into())
                    .spawn(move || {
                        let _ = handle_connection(stream, slot.0.clone());
                        drop(slot);
                    });
            }
        })
        .context("启动设置服务线程失败")?;
    Ok(port)
}

struct Request {
    method: String,
    target: String,
    body: Vec<u8>,
    host: Option<String>,
    token: Option<String>,
    has_origin: bool,
    known_track: Option<String>,
}

fn read_request(stream: &mut TcpStream) -> Result<Request> {
    let deadline = Instant::now() + Duration::from_secs(3);
    let read = |stream: &mut TcpStream, buf: &mut [u8]| -> Result<usize> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            bail!("请求超时");
        }
        stream.set_read_timeout(Some(remaining))?;
        Ok(stream.read(buf)?)
    };
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() > 64 * 1024 {
            bail!("请求头过大");
        }
        let n = read(stream, &mut tmp)?;
        if n == 0 {
            bail!("请求不完整");
        }
        buf.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.lines();
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let target = parts.next().unwrap_or_default().to_string();
    let mut length = None;
    let mut host = None;
    let mut token = None;
    let mut has_origin = false;
    let mut known_track = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let value = value.trim();
            if name.trim().eq_ignore_ascii_case("content-length") {
                if length.replace(value.parse::<usize>()?).is_some() {
                    bail!("重复请求长度");
                }
            } else if name.trim().eq_ignore_ascii_case("transfer-encoding") {
                bail!("不支持的传输编码");
            } else if name.trim().eq_ignore_ascii_case("host") {
                if host.replace(value.to_string()).is_some() {
                    bail!("重复 Host");
                }
            } else if name.trim().eq_ignore_ascii_case("cookie") {
                known_track = value
                    .split(';')
                    .find_map(|pair| pair.trim().strip_prefix("veyra_track="))
                    .map(str::to_owned);
            } else if name.trim().eq_ignore_ascii_case("origin") {
                has_origin = true;
            } else if name.trim().eq_ignore_ascii_case("x-veyra-token")
                && token.replace(value.to_string()).is_some()
            {
                bail!("重复令牌");
            }
        }
    }
    let content_length = length.unwrap_or(0);
    if content_length > 256 * 1024 {
        bail!("请求体过大");
    }
    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        let n = read(stream, &mut tmp)?;
        if n == 0 {
            bail!("请求体不完整");
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);
    Ok(Request {
        method,
        target,
        body,
        host,
        token,
        has_origin,
        known_track,
    })
}

fn respond(stream: &mut TcpStream, status: u16, content_type: &str, body: &[u8]) {
    respond_http(stream, status, content_type, body, false, None);
}

fn respond_http(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
    public: bool,
    track: Option<&str>,
) {
    let cors = if public {
        "Access-Control-Allow-Origin: *\r\n"
    } else {
        ""
    };
    let cookie = track
        .map(|id| {
            format!(
                "Set-Cookie: veyra_track={id}; Path=/api/subtitles; HttpOnly; SameSite=Strict\r\n"
            )
        })
        .unwrap_or_default();
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        401 => "Unauthorized",
        403 => "Forbidden",
        405 => "Method Not Allowed",
        500 => "Internal Server Error",
        _ => "OK",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\n{cors}{cookie}Content-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\nX-Content-Type-Options: nosniff\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn handle_connection(mut stream: TcpStream, shared: Arc<Shared>) -> Result<()> {
    let Request {
        method,
        target,
        body,
        host,
        token,
        has_origin,
        known_track,
    } = match read_request(&mut stream) {
        Ok(v) => v,
        Err(_) => {
            respond(&mut stream, 400, "text/plain", b"bad request");
            return Ok(());
        }
    };
    let (path, query) = match target.split_once('?') {
        Some((path, query)) => (path, query),
        None => (target.as_str(), ""),
    };
    // Only the public subtitle GET accepts browser origins and anonymous reads.
    let port = shared.port.load(Ordering::SeqCst);
    let host_ok = host
        .as_deref()
        .is_some_and(|h| h == format!("127.0.0.1:{port}"));
    let read_subtitles = method == "GET" && path == "/api/subtitles";
    if path.starts_with("/api/") && (!host_ok || (has_origin && !read_subtitles)) {
        respond(
            &mut stream,
            403,
            "application/json; charset=utf-8",
            br#"{"ok":false,"error":"forbidden host"}"#,
        );
        return Ok(());
    }
    if path.starts_with("/api/")
        && !read_subtitles
        && !token_matches(&shared.token, token.as_deref())
    {
        respond(
            &mut stream,
            401,
            "application/json; charset=utf-8",
            br#"{"ok":false,"error":"unauthorized"}"#,
        );
        return Ok(());
    }
    match (method.as_str(), path) {
        ("GET", "/api/subtitles") => {
            let known = query
                .split('&')
                .find_map(|q| q.strip_prefix("known_track="))
                .or(known_track.as_deref());
            let (payload, cookie) = shared.subtitle_response(known);
            respond_http(
                &mut stream,
                200,
                "application/json; charset=utf-8",
                payload.to_string().as_bytes(),
                true,
                cookie.as_deref(),
            );
        }
        ("GET", "/api/state") => {
            // Long polling: `since` is the last revision the client saw;
            // `wait_ms` (capped at 30 s) blocks until the revision moves.
            // Without parameters this answers immediately, as before.
            let mut since: Option<u64> = None;
            let mut wait_ms: u64 = 0;
            for pair in query.split('&') {
                if let Some((key, value)) = pair.split_once('=') {
                    match key {
                        "since" => since = value.parse().ok(),
                        "wait_ms" => wait_ms = value.parse().unwrap_or(0).min(30_000),
                        _ => {}
                    }
                }
            }
            let rev = match since {
                Some(since) if wait_ms > 0 => {
                    shared.wait_state_rev(since, Duration::from_millis(wait_ms))
                }
                _ => shared.state_rev(),
            };
            let status = shared
                .status
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();
            // Only the fields the desktop app consumes; config/font/work
            // area used to ride along for the retired web settings page.
            let payload = json!({
                "rev": rev,
                "status": {
                    "performance": status.performance,
                    "worker": status.worker,
                    "worker_detail": status.worker_detail,
                    "capture": status.capture,
                    "device": status.device,
                    "resources_loaded": status.resources_loaded,
                    "resources_total": status.resources_total,
                    "resources_issues": status.resources_issues,
                    "packets_sent": status.packets_sent,
                    "last_error": status.last_error,
                },
                "version": env!("CARGO_PKG_VERSION"),
            });
            respond(
                &mut stream,
                200,
                "application/json; charset=utf-8",
                payload.to_string().as_bytes(),
            );
        }
        ("GET", "/api/config/applied") => {
            let rev = query
                .strip_prefix("rev=")
                .and_then(|v| v.parse::<u64>().ok());
            let applied = rev.is_some_and(|r| {
                r > 0
                    && r <= shared.config_rev.load(Ordering::SeqCst)
                    && shared.wait_applied(r, Duration::from_millis(750))
            });
            let payload = json!({"ok":true, "applied":applied});
            respond(
                &mut stream,
                200,
                "application/json; charset=utf-8",
                payload.to_string().as_bytes(),
            );
        }
        ("POST", "/api/config" | "/api/config/edit") => {
            let mut current = shared.config.lock().unwrap_or_else(|e| e.into_inner());
            let parsed = if path == "/api/config/edit" {
                parse_edit_body(&body, &current)
            } else {
                parse_config_body(&body)
            };
            match parsed {
                Ok(mut cfg) => {
                    cfg.sanitize();
                    match config::save(&shared.config_path, &cfg) {
                        Ok(()) => {
                            *current = cfg.clone();
                            let target_rev = shared.config_rev.fetch_add(1, Ordering::SeqCst) + 1;
                            drop(current);
                            shared.overlay.unpark();
                            let applied =
                                shared.wait_applied(target_rev, Duration::from_millis(250));
                            let payload = json!({"ok": true, "applied": applied, "config_rev":target_rev, "config": cfg});
                            respond(
                                &mut stream,
                                200,
                                "application/json; charset=utf-8",
                                payload.to_string().as_bytes(),
                            );
                        }
                        Err(err) => {
                            drop(current);
                            let payload = json!({"ok": false, "error": format!("{err:#}")});
                            respond(
                                &mut stream,
                                500,
                                "application/json; charset=utf-8",
                                payload.to_string().as_bytes(),
                            );
                        }
                    }
                }
                Err(err) => {
                    drop(current);
                    let payload = json!({"ok": false, "error": format!("配置无效：{err}")});
                    respond(
                        &mut stream,
                        400,
                        "application/json; charset=utf-8",
                        payload.to_string().as_bytes(),
                    );
                }
            }
        }
        ("POST", "/api/action") => {
            let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let action = value.get("action").and_then(Value::as_str).unwrap_or("");
            let flag = match action {
                "quit" => ACTION_QUIT,
                "toggle_visible" => ACTION_TOGGLE_VISIBLE,
                _ => 0,
            };
            if flag == 0 {
                let payload = json!({"ok": false, "error": "未知操作"});
                respond(
                    &mut stream,
                    400,
                    "application/json; charset=utf-8",
                    payload.to_string().as_bytes(),
                );
            } else {
                shared.action.fetch_or(flag, Ordering::SeqCst);
                shared.overlay.unpark();
                respond(
                    &mut stream,
                    200,
                    "application/json; charset=utf-8",
                    br#"{"ok":true}"#,
                );
            }
        }
        _ => respond(
            &mut stream,
            404,
            "application/json; charset=utf-8",
            br#"{"ok":false,"error":"not found"}"#,
        ),
    }
    Ok(())
}

/// Write an instance descriptor so the desktop app can adopt this running
/// core instead of starting a duplicate overlay.
pub fn write_instance_file(path: &PathBuf, url: &str, font: &str, token: &str) -> Result<()> {
    write_descriptor(
        path,
        json!({"pid": std::process::id(), "settings_url": url, "font": font, "token": token}),
    )
}

pub fn write_subtitle_file(path: &std::path::Path, url: &str) -> Result<()> {
    write_descriptor(
        path,
        json!({"pid": std::process::id(), "settings_url": url, "url": format!("{url}api/subtitles")}),
    )
}

fn write_descriptor(path: &std::path::Path, data: Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Publish in one rename so readers never observe a partial token.
    let temp = path.with_extension(format!("{}.tmp", generate_token()?));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let bytes = serde_json::to_vec_pretty(&data)?;
    let mut file = options.open(&temp)?;
    let result = file.write_all(&bytes);
    drop(file);
    if let Err(err) = result.and_then(|_| fs::rename(&temp, path)) {
        let _ = fs::remove_file(temp);
        return Err(err.into());
    }
    Ok(())
}

fn parse_edit_body(body: &[u8], current: &Config) -> std::result::Result<Config, String> {
    let edit: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    let parse = |field: &str| parse_config_body(edit[field].to_string().as_bytes());
    config::merge_edit(current, &parse("base")?, &parse("draft")?).map_err(|e| e.to_string())
}

/// Parse and strictly validate a `POST /api/config` body. A JSON array is not
/// a config object even though serde-derived structs would accept it field by
/// field, so JSON types are checked before deserialising into `Config`.
fn parse_config_body(body: &[u8]) -> std::result::Result<Config, String> {
    let value: Value = serde_json::from_slice(body).map_err(|e| format!("不是有效 JSON：{e}"))?;
    config::validate_wire(&value)?;
    serde_json::from_value::<Config>(value).map_err(|e| format!("字段无效：{e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(value: serde_json::Value) -> std::result::Result<Config, String> {
        parse_config_body(value.to_string().as_bytes())
    }

    #[test]
    fn config_edit_body_merges_only_draft_changes() {
        let base = Config::default();
        let mut draft = base.clone();
        draft.regions.music.highlight_color = "#123456".into();
        let mut current = base.clone();
        current.visible = false;
        let body = json!({"base": base,"draft": draft}).to_string();
        let cfg = parse_edit_body(body.as_bytes(), &current).unwrap();
        assert!(!cfg.visible);
        assert_eq!(cfg.regions.music.highlight_color, "#123456");
        assert!(parse_edit_body(b"{}", &current).is_err());
    }

    #[test]
    fn config_api_rejects_json_arrays_in_every_object_position() {
        assert!(parse(json!([])).is_err(), "top-level array");
        assert!(parse(json!({"regions": []})).is_err(), "regions as array");
        assert!(
            parse(json!({"regions": {"talk": []}})).is_err(),
            "region as array"
        );
        assert!(parse(json!({"regions": {"music": ["x"]}})).is_err());
        assert!(
            parse(json!({"regions": {"npc": null}})).is_err(),
            "null region"
        );
        assert!(parse(json!({"regions": null})).is_err(), "null regions");
        assert!(parse(json!(null)).is_err());
        assert!(parse(json!("config")).is_err());
    }

    #[test]
    fn config_api_rejects_wrong_scalar_types_without_touching_defaults() {
        for bad in [
            json!({"opacity": "high"}),
            json!({"delay_ms": "0"}),
            json!({"visible": 1}),
            json!({"visible": "true"}),
            json!({"mode": 1}),
            json!({"mode": "nope"}),
            json!({"regions": {"talk": {"x": "left"}}}),
            json!({"regions": {"talk": {"width": true}}}),
            json!({"regions": {"npc": {"font_size": null}}}),
            json!({"regions": {"music": {"color": 16777215}}}),
            json!({"regions": {"music": {"color": null}}}),
        ] {
            assert!(parse(bad.clone()).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn config_api_accepts_partial_and_full_objects() {
        let empty = parse(json!({})).unwrap();
        assert_eq!(empty, Config::default());

        let partial = parse(json!({
            "mode": "zh_only",
            "regions": {"music": {"x": 120}}
        }))
        .unwrap();
        assert_eq!(partial.mode, config::CaptionMode::ZhOnly);
        assert_eq!(partial.regions.music.x, 120.0);
        assert_eq!(partial.regions.music.y, 24.0);
        assert_eq!(partial.regions.talk, config::RegionConfig::talk_default());

        let mut full = parse(json!({
            "opacity": 0.8, "mode": "bilingual", "delay_ms": 250, "visible": true,
            "regions": {
                "talk": {"x": 10, "y": 20, "width": 600, "height": 180, "font_size": 30, "color": "#ffd166"},
                "music": {"x": 30, "y": 40, "width": 700, "height": 220, "font_size": 34, "color": "#7de2ff"},
                "npc": {"x": 50, "y": 60, "width": 500, "height": 130, "font_size": 26, "color": "#ff8fb3"}
            }
        }))
        .unwrap();
        full.sanitize();
        assert_eq!(full.regions.talk.color, "#FFD166");
        assert_eq!(full.regions.music.width, 700.0);
        assert_eq!(full.delay_ms, 250);

        // Legacy flat files are still accepted; the removed keys are ignored.
        let legacy = parse(json!({
            "opacity": 0.8, "mode": "zh_only", "font_size": 44, "position": "top",
            "max_width_percent": 86, "delay_ms": 250, "visible": false
        }))
        .unwrap();
        assert_eq!(legacy.regions, config::RegionsConfig::default());
        assert_eq!(legacy.opacity, 0.8);
        assert!(!legacy.visible);
    }

    #[test]
    fn instance_replacement_publishes_only_current_token() {
        let root =
            std::env::temp_dir().join(format!("veyra-instance-{}", generate_token().unwrap()));
        let path = root.join("instance.json");
        let url = "http://127.0.0.1:12345/";
        for _ in 0..2 {
            let token = generate_token().unwrap();
            write_instance_file(&path, url, "font", &token).unwrap();
            let data: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            assert_eq!(data["token"], token);
            assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                assert_eq!(path.metadata().unwrap().permissions().mode() & 0o077, 0);
            }
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn connection_slots_are_bounded_and_reusable() {
        let shared = Shared::new(PathBuf::new(), Config::default()).unwrap();
        let mut slots: Vec<_> = (0..MAX_CONNECTIONS)
            .map(|_| ConnectionSlot::acquire(&shared).unwrap())
            .collect();
        assert!(ConnectionSlot::acquire(&shared).is_none());
        slots.pop();
        assert!(ConnectionSlot::acquire(&shared).is_some());
        drop(slots);
        assert_eq!(shared.active_conns.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn config_ack_waits_for_target_and_remembers_early_completion() {
        let shared = Shared::new(PathBuf::new(), Config::default()).unwrap();
        shared.mark_applied(1);
        assert!(!shared.wait_applied(2, Duration::from_millis(5)));
        let other = shared.clone();
        let waiter = thread::spawn(move || other.wait_applied(2, Duration::from_secs(2)));
        shared.mark_applied(2);
        assert!(waiter.join().unwrap());
        assert!(shared.wait_applied(2, Duration::ZERO));
    }

    #[test]
    fn subtitle_endpoint_is_read_only_and_clears_old_results() {
        let shared = Shared::new(PathBuf::new(), Config::default()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        shared.port.store(addr.port(), Ordering::SeqCst);
        let get = |path: &str, headers: &str, status: u16| {
            let mut client = TcpStream::connect(addr).unwrap();
            write!(
                client,
                "GET {path} HTTP/1.1\r\nHost: {addr}\r\n{headers}\r\n"
            )
            .unwrap();
            handle_connection(listener.accept().unwrap().0, shared.clone()).unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            assert!(response.starts_with(&format!("HTTP/1.1 {status} ")));
            assert_eq!(
                response.contains("Access-Control-Allow-Origin: *"),
                status == 200
            );
            serde_json::from_str::<Value>(response.split_once("\r\n\r\n").unwrap().1).unwrap()
        };
        get("/api/state", "", 401);
        get("/api/subtitles/extra", "", 401);
        get("/api/subtitles", "Origin: https://example.org\r\n", 200);
        let read = || get("/api/subtitles", "", 200);
        assert_eq!(read()["enabled"], false);
        shared.publish_subtitles(
            1,
            true,
            vec![json!({"resource":"npc","source":"你好"})],
            None,
        );
        assert_eq!(read()["items"][0]["source"], "你好");
        let mut cfg = Config::default();
        cfg.sharing.enabled = true;
        let mut song = crate::demo_music_snapshot(0, &[0, 1, 2], 0);
        let publish = |song: &crate::MusicState, cfg: &Config| {
            let items = crate::sharing::items(cfg, &crate::CaptionState::new(), Some(song));
            shared.publish_subtitles(1, true, items, Some(song));
        };
        publish(&song, &cfg);
        let first = read();
        let row = &first["items"][0];
        let id = row["track_id"].as_str().unwrap();
        assert_eq!(row["lyrics"].as_array().unwrap().len(), 3);
        assert_eq!(
            row["lyrics"][1]["start_seconds"],
            song.cues[1].start_seconds
        );
        assert_eq!(row["lyrics"][1]["end_seconds"], song.cues[1].end_seconds);
        assert_eq!(read(), first, "independent receiver");
        song.current_index = 1;
        publish(&song, &cfg);
        let next = get(&format!("/api/subtitles?known_track={id}"), "", 200);
        let current = &next["items"][0];
        assert!(current.get("lyrics").is_none());
        assert_eq!(current["source"], song.cues[1].original);
        assert_eq!(current["translation"], song.cues[1].translation);
        assert_eq!(current["start_seconds"], row["lyrics"][1]["start_seconds"]);
        let header = format!("Cookie: veyra_track={id}\r\n");
        assert_eq!(get("/api/subtitles", &header, 200), next);
        assert_eq!(get("/api/subtitles?known_track=", &header, 200), read());
        song.audio_id = "different".into();
        publish(&song, &cfg);
        let switched = get("/api/subtitles", &header, 200);
        assert_ne!(switched["items"][0]["track_id"], id);
        assert_eq!(switched["items"][0]["lyrics"], row["lyrics"]);
        cfg.sharing.resources.clear();
        publish(&song, &cfg);
        assert_eq!(read()["items"], json!([]));
        shared.config_rev.store(2, Ordering::SeqCst);
        assert_eq!(read()["items"], json!([]));
        shared.publish_subtitles(2, false, Vec::new(), None);
        assert_eq!(read()["enabled"], false);
    }

    #[test]
    fn native_api_requires_host_token_and_no_browser_origin() {
        let shared = Shared::new(PathBuf::new(), Config::default()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        shared.port.store(addr.port(), Ordering::SeqCst);
        let token = format!("X-Veyra-Token: {}\r\n", shared.token);
        for (host, headers, status) in [
            (addr.to_string(), String::new(), 401),
            ("localhost".to_string(), token.clone(), 403),
            (addr.to_string(), format!("{token}Origin: null\r\n"), 403),
            (addr.to_string(), format!("{token}{token}"), 400),
            (addr.to_string(), token, 200),
        ] {
            let mut client = TcpStream::connect(addr).unwrap();
            let body = r#"{"action":"toggle_visible"}"#;
            write!(client, "POST /api/action HTTP/1.1\r\nHost: {host}\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
            handle_connection(listener.accept().unwrap().0, shared.clone()).unwrap();
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            assert!(
                response.starts_with(&format!("HTTP/1.1 {status} ")),
                "{response}"
            );
            assert_eq!(shared.action.load(Ordering::SeqCst) != 0, status == 200);
        }
    }

    #[test]
    fn token_matching_requires_exact_token() {
        assert!(token_matches("abc123", Some("abc123")));
        assert!(!token_matches("abc123", Some("abc124")));
        assert!(!token_matches("abc123", Some("abc12")));
        assert!(!token_matches("abc123", None));
        assert_eq!(generate_token().unwrap().len(), 32);
        assert_ne!(generate_token().unwrap(), generate_token().unwrap());
    }

    #[test]
    fn long_poll_wait_wakes_on_notify_and_times_out_otherwise() {
        let shared = Shared::new(PathBuf::from("config.json"), Config::default()).unwrap();
        // Timeout: revision unchanged.
        let started = Instant::now();
        assert_eq!(shared.wait_state_rev(0, Duration::from_millis(60)), 0);
        assert!(started.elapsed() >= Duration::from_millis(50));
        // Notify from another thread wakes the waiter promptly.
        let waiter = {
            let shared = Arc::clone(&shared);
            thread::spawn(move || shared.wait_state_rev(0, Duration::from_secs(10)))
        };
        thread::sleep(Duration::from_millis(50));
        shared.notify_state_changed();
        assert_eq!(waiter.join().unwrap(), 1);
        // A stale `since` answers immediately.
        assert_eq!(shared.wait_state_rev(0, Duration::from_secs(10)), 1);
    }

    #[test]
    fn config_deserialize_itself_rejects_sequences() {
        assert!(serde_json::from_value::<Config>(json!([])).is_err());
        assert!(serde_json::from_value::<Config>(json!({"regions": {"talk": []}})).is_err());
        assert!(serde_json::from_value::<Config>(json!({"visible": 1})).is_err());
        assert!(serde_json::from_value::<Config>(json!({"opacity": "high"})).is_err());
        assert!(serde_json::from_value::<Config>(json!({"regions": []})).is_err());
    }
}
