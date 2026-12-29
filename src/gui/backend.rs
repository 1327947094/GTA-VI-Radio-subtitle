//! Backend process and loopback-HTTP manager for the VeyraSub desktop app.
//!
//! The UI thread never blocks on a child process or on HTTP: it reads a cloned
//! [`BackendSnapshot`] and sends commands into a single `gui-backend` thread.
//! That thread owns the child process handle and performs all IO. Device
//! enumeration (`veyrasub-core.exe --list-devices`) runs on short-lived helper
//! threads so a slow enumeration never delays Start/Stop.
//!
//! Only start and stop deadlines need a periodic [`RECV_TICK`]
//! (50 ms). Otherwise the loop blocks on commands and state changes. No external HTTP crate is used:
//! the handful of loopback requests are written with `std::net::TcpStream`.
//!
//! # Note on `start`
//!
//! The agreed interface has both a constructor `BackendHandle::start(cfg)` and
//! a command method `handle.start()`. Rust does not allow two inherent items
//! with the same name in one impl block (E0592), so the constructor lives on
//! [`BackendHandle`] while the command methods live on [`BackendControl`],
//! which `BackendHandle` dereferences to. Both `BackendHandle::start(cfg)` and
//! `handle.start()` therefore compile without importing any trait; `handle`
//! also forwards every other method inherently.

use crate::config::Config;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::ops::Deref;
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(windows)]
/// Label of the implicit "follow the Windows default output" selection.
pub const DEFAULT_DEVICE_LABEL: &str = "系统默认输出（跟随 Windows 切换）";

#[cfg(not(windows))]
pub const DEFAULT_DEVICE_LABEL: &str = "系统默认输出（跟随系统切换）";

#[cfg(windows)]
/// `CREATE_NO_WINDOW` from the Win32 process creation flags.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// How long `recv_timeout` waits before the manager runs its tick.
const RECV_TICK: Duration = Duration::from_millis(50);
/// Maximum time from spawning the core to its `/api/state` answering.
const START_TIMEOUT: Duration = Duration::from_millis(12_000);
/// Instance-file / state polling interval while `Starting`.
const START_POLL_INTERVAL: Duration = Duration::from_millis(80);
/// Long-poll wait requested from the core while `Running`: the core answers
/// as soon as its status revision moves, or after this heartbeat.
const STATE_LONG_POLL_WAIT: Duration = Duration::from_secs(25);
/// Fallback interval when talking to an old core without long polling
/// (immediate answers with no revision).
const STATE_FALLBACK_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// How long to wait for the core to exit after asking it to quit.
const STOP_WAIT: Duration = Duration::from_millis(5_000);
/// After this many consecutive state failures we check the child process.
const FAIL_SOFT: u32 = 6;
/// After this many consecutive state failures the core is declared dead.
const FAIL_HARD: u32 = 12;
/// Timeouts for a normal state poll.
const STATE_CONNECT_TIMEOUT: Duration = Duration::from_millis(400);
const STATE_IO_TIMEOUT: Duration = Duration::from_millis(500);
/// Short timeouts for probing an already-running instance at Start.
const PROBE_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
const PROBE_IO_TIMEOUT: Duration = Duration::from_millis(300);
/// Timeouts for `POST /api/action`.
const ACTION_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
const ACTION_IO_TIMEOUT: Duration = Duration::from_millis(600);
/// Timeouts for `POST /api/config` (the core may wait up to 250 ms).
const CONFIG_CONNECT_TIMEOUT: Duration = Duration::from_millis(400);
const CONFIG_IO_TIMEOUT: Duration = Duration::from_millis(1500);

const MAX_HTTP_RESPONSE: usize = 8 * 1024 * 1024;
const QUIT_BODY: &[u8] = br#"{"action":"quit"}"#;
const TOGGLE_VISIBLE_BODY: &[u8] = br#"{"action":"toggle_visible"}"#;

// ---------------------------------------------------------------------------
// Public data model (matches the agreed GUI contract exactly)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum BackendStatus {
    #[default]
    Idle,
    Starting,
    Running,
    Stopping,
    Error(String),
}

impl BackendStatus {
    pub fn label(&self) -> &'static str {
        match self {
            BackendStatus::Idle => "Idle",
            BackendStatus::Starting => "Starting",
            BackendStatus::Running => "Running",
            BackendStatus::Stopping => "Stopping",
            BackendStatus::Error(_) => "Error",
        }
    }
}

#[derive(Clone, Debug)]
pub struct BackendConfig {
    pub app_dir: PathBuf,
    pub config_path: PathBuf,
    pub core_exe: PathBuf,
    pub manifest: Option<PathBuf>,
    /// Resource root chosen in the app (absolute after startup resolution).
    /// `None`/empty resolves to `<app_dir>\data`, with legacy `data\GameSub`
    /// discovery when `data` has no manifest of its own.
    pub resource_dir: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BackendSnapshot {
    pub performance: Option<String>,
    pub status: BackendStatus,
    pub backend_url: Option<String>,
    pub backend_pid: Option<u32>,
    pub devices: Vec<Device>,
    pub devices_loading: bool,
    pub selected_device: Option<String>,
    pub selected_device_name: String,
    pub last_error: Option<String>,
    pub packets_sent: u64,
    pub resources_loaded: u32,
    pub resources_total: u32,
    pub resources_issues: Vec<String>,
    pub worker: String,
    pub worker_detail: String,
    pub device: String,
    pub capture: String,
    pub generation: u64,
    pub shutdown_done: bool,
}

impl Default for BackendSnapshot {
    fn default() -> Self {
        Self {
            status: BackendStatus::Idle,
            performance: None,
            backend_url: None,
            backend_pid: None,
            devices: Vec::new(),
            devices_loading: false,
            selected_device: None,
            selected_device_name: DEFAULT_DEVICE_LABEL.to_string(),
            last_error: None,
            packets_sent: 0,
            resources_loaded: 0,
            resources_total: 0,
            resources_issues: Vec::new(),
            worker: String::new(),
            worker_detail: String::new(),
            device: String::new(),
            capture: String::new(),
            generation: 0,
            shutdown_done: false,
        }
    }
}

struct Shared {
    snapshot: Mutex<BackendSnapshot>,
}

pub type ConfigReply = Result<(Config, bool), String>;
struct Edit {
    base: Config,
    draft: Config,
    reply: Sender<ConfigReply>,
}

fn config_ack(body: &[u8]) -> Result<(Config, Option<u64>), String> {
    let v: Value = serde_json::from_slice(body).map_err(|e| e.to_string())?;
    if v["ok"] != true {
        return Err("核心未接受配置".into());
    }
    let pending = match v["applied"].as_bool() {
        Some(true) => None,
        Some(false) => Some(
            v["config_rev"]
                .as_u64()
                .filter(|r| *r > 0)
                .ok_or("缺少配置版本")?,
        ),
        None => return Err("缺少应用结果".into()),
    };
    let cfg = serde_json::from_value(v["config"].clone()).map_err(|e| e.to_string())?;
    Ok((cfg, pending))
}

#[test]
fn config_ack_requires_explicit_application() {
    let mut v = json!({"ok":true,"config":Config::default()});
    assert!(config_ack(v.to_string().as_bytes()).is_err());
    v["applied"] = json!(false);
    v["config_rev"] = json!(42);
    assert_eq!(config_ack(v.to_string().as_bytes()).unwrap().1, Some(42));
    v["applied"] = json!(true);
    assert_eq!(config_ack(v.to_string().as_bytes()).unwrap().1, None);
}

/// Commands handled by the manager thread. `DevicesListed` is internal: it is
/// sent by the short-lived device-enumeration threads.
#[allow(clippy::large_enum_variant)]
enum Cmd {
    Start,
    Stop,
    ToggleVisible,
    ApplyConfig(Box<Edit>),
    SetResourceDir(Option<PathBuf>),
    RefreshDevices,
    SelectDevice {
        id: Option<String>,
        name: Option<String>,
    },
    Shutdown,
    DevicesListed {
        seq: u64,
        result: Result<Vec<Device>, String>,
    },
    /// State pushed by the long-poll watch thread. `session` identifies the
    /// watch generation; stale sessions (previous core) are ignored.
    CoreState {
        session: u64,
        result: Result<StateFields, String>,
    },
}

/// Command face of a running backend manager (`snapshot`, `start`, `stop`, …).
///
/// This is the `Deref` target of [`BackendHandle`] and carries the `start(&self)`
/// method that cannot share the impl block with `BackendHandle::start(cfg)`.
pub struct BackendControl {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
}

impl BackendControl {
    /// Current snapshot clone. Never blocks on IO (only the snapshot mutex).
    pub fn snapshot(&self) -> BackendSnapshot {
        self.shared
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Ask the manager to start the core (no-op unless Idle/Error). Non-blocking.
    pub fn start(&self) {
        let _ = self.tx.send(Cmd::Start);
    }

    /// Ask the manager to stop the core (no-op unless Running/Starting).
    pub fn stop(&self) {
        let _ = self.tx.send(Cmd::Stop);
    }

    /// Toggle overlay visibility while Running; ignored in every other state.
    pub fn toggle_visible(&self) {
        let _ = self.tx.send(Cmd::ToggleVisible);
    }

    pub fn apply_config(&self, base: Config, draft: Config) -> Receiver<ConfigReply> {
        let (reply, rx) = mpsc::channel();
        let _ = self
            .tx
            .send(Cmd::ApplyConfig(Box::new(Edit { base, draft, reply })));
        rx
    }

    /// Point the manager at a resource root before (re)starting the core.
    pub fn set_resource_dir(&self, dir: Option<PathBuf>) {
        let _ = self.tx.send(Cmd::SetResourceDir(dir));
    }

    /// Re-run `--list-devices` on a helper thread.
    pub fn refresh_devices(&self) {
        let _ = self.tx.send(Cmd::RefreshDevices);
    }

    /// Select a device (`None` = follow the Windows default) and persist it.
    pub fn select_device(&self, id: Option<String>, name: Option<String>) {
        let _ = self.tx.send(Cmd::SelectDevice { id, name });
    }

    /// Gracefully stop (if running) and end the manager thread.
    pub fn shutdown(&self) {
        if self.tx.send(Cmd::Shutdown).is_err() {
            // Manager thread is already gone; make sure waiters are released.
            let mut s = self
                .shared
                .snapshot
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if !s.shutdown_done {
                s.shutdown_done = true;
                s.generation = s.generation.wrapping_add(1);
            }
        }
    }
}

/// Handle to the backend manager thread. Cloning is cheap.
#[derive(Clone)]
pub struct BackendHandle {
    control: Arc<BackendControl>,
}

impl Deref for BackendHandle {
    type Target = BackendControl;

    fn deref(&self) -> &BackendControl {
        &self.control
    }
}

impl BackendHandle {
    /// Spawn the `gui-backend` manager thread for `cfg` and return immediately.
    ///
    /// Initial state is `Idle`, with the persisted device selection and the
    /// manifest resource summary already loaded; a device enumeration is
    /// kicked off asynchronously.
    pub fn start(cfg: BackendConfig) -> Self {
        let (selected_device, selected_device_name) = load_ui_selection(&cfg.app_dir);
        let manifest_total = read_manifest_total(&manifest_path(&cfg));

        let snapshot = BackendSnapshot {
            selected_device,
            selected_device_name,
            resources_loaded: manifest_total,
            resources_total: manifest_total,
            devices_loading: true,
            ..BackendSnapshot::default()
        };

        let shared = Arc::new(Shared {
            snapshot: Mutex::new(snapshot),
        });
        let (tx, rx) = mpsc::channel::<Cmd>();
        let control = Arc::new(BackendControl {
            shared: Arc::clone(&shared),
            tx: tx.clone(),
        });
        let manager = Manager {
            shared: Arc::clone(&shared),
            tx: tx.clone(),
            cfg,
            manifest_total,
            child: None,
            adopted: false,
            backend_url: None,
            backend_token: None,
            backend_pid: None,
            starting: None,
            stopping: None,
            consecutive_failures: 0,
            next_start_poll: Instant::now(),
            state_session: 0,
            state_stop: None,
            device_seq: 0,
            device_error: None,
            shutdown_requested: false,
            exit: false,
        };
        if let Err(err) = thread::Builder::new()
            .name("gui-backend".to_string())
            .spawn(move || manager.run(rx))
        {
            let msg = format!("无法启动后端管理线程：{err}");
            let mut s = shared.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            s.status = BackendStatus::Error(msg.clone());
            s.last_error = Some(msg);
            s.devices_loading = false;
        }
        Self { control }
    }

    // Inherent forwarding so that `BackendHandle::stop(&h)` etc. also work.
    // Only the `start` command method is reachable via `Deref` (see module docs).
    pub fn snapshot(&self) -> BackendSnapshot {
        self.control.snapshot()
    }

    pub fn stop(&self) {
        self.control.stop()
    }

    pub fn toggle_visible(&self) {
        self.control.toggle_visible()
    }

    pub fn refresh_devices(&self) {
        self.control.refresh_devices()
    }

    pub fn select_device(&self, id: Option<String>, name: Option<String>) {
        self.control.select_device(id, name)
    }

    pub fn shutdown(&self) {
        self.control.shutdown()
    }
}

// ---------------------------------------------------------------------------
// Manager thread state
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct StartingState {
    deadline: Instant,
}

struct StoppingState {
    /// Whether `POST /api/action {"action":"quit"}` was accepted (2xx) or at
    /// least dispatched successfully; until then we may still be looking for
    /// the settings URL of a Starting core.
    quit_sent: bool,
    /// When to stop waiting: URL discovery deadline before `quit_sent`, then
    /// the 5 s exit deadline, then the overall adopted-instance deadline.
    deadline: Instant,
    next_action: Instant,
}

struct Manager {
    shared: Arc<Shared>,
    tx: Sender<Cmd>,
    cfg: BackendConfig,
    manifest_total: u32,
    child: Option<Child>,
    adopted: bool,
    backend_url: Option<String>,
    backend_token: Option<String>,
    backend_pid: Option<u32>,
    starting: Option<StartingState>,
    stopping: Option<StoppingState>,
    consecutive_failures: u32,
    next_start_poll: Instant,
    state_session: u64,
    state_stop: Option<Arc<AtomicBool>>,
    device_seq: u64,
    device_error: Option<String>,
    shutdown_requested: bool,
    exit: bool,
}

impl Manager {
    // -- snapshot helpers ---------------------------------------------------

    /// Apply `f` to a copy of the snapshot; publish it and bump `generation`
    /// only if something other than `generation` actually changed.
    fn update<F: FnOnce(&mut BackendSnapshot)>(&self, f: F) {
        let mut guard = self
            .shared
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut next = guard.clone();
        f(&mut next);
        let generation = guard.generation;
        next.generation = generation;
        if next != *guard {
            next.generation = generation.wrapping_add(1);
            *guard = next;
        }
    }

    fn snapshot(&self) -> BackendSnapshot {
        self.shared
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn status(&self) -> BackendStatus {
        self.shared
            .snapshot
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .status
            .clone()
    }

    // -- main loop ----------------------------------------------------------

    fn run(mut self, rx: Receiver<Cmd>) {
        // Initial device enumeration, off the manager thread.
        self.begin_device_refresh();
        let mut inbox_open = true;
        let mut waiting = std::collections::VecDeque::new();
        loop {
            if inbox_open {
                // Only Starting/Stopping have deadlines to tick against;
                // Running state arrives via the long-poll watch thread and
                // Idle/Error need no wakeups at all.
                let received = match self.status() {
                    BackendStatus::Starting | BackendStatus::Stopping => rx.recv_timeout(RECV_TICK),
                    _ => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                match received {
                    Ok(cmd @ Cmd::ApplyConfig(_))
                        if matches!(
                            self.status(),
                            BackendStatus::Starting | BackendStatus::Stopping
                        ) =>
                    {
                        waiting.push_back(cmd)
                    }
                    Ok(cmd) => self.handle_cmd(cmd),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        // Every handle was dropped without shutdown(): stop the
                        // core and exit instead of spinning on a closed channel.
                        inbox_open = false;
                        self.handle_cmd(Cmd::Shutdown);
                    }
                }
            } else {
                thread::sleep(RECV_TICK);
            }
            if self.exit {
                break;
            }
            self.tick(Instant::now());
            if !matches!(
                self.status(),
                BackendStatus::Starting | BackendStatus::Stopping
            ) {
                for cmd in waiting.drain(..) {
                    self.handle_cmd(cmd);
                }
            }
            if self.exit {
                break;
            }
        }
    }

    fn handle_cmd(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Start => self.cmd_start(),
            Cmd::Stop => self.cmd_stop(),
            Cmd::ToggleVisible => self.cmd_toggle_visible(),
            Cmd::ApplyConfig(edit) => {
                let _ = edit.reply.send(self.cmd_apply_config(&edit));
            }
            Cmd::SetResourceDir(dir) => self.cmd_set_resource_dir(dir),
            Cmd::RefreshDevices => self.begin_device_refresh(),
            Cmd::SelectDevice { id, name } => self.cmd_select_device(id, name),
            Cmd::Shutdown => self.cmd_shutdown(),
            Cmd::DevicesListed { seq, result } => self.on_devices_listed(seq, result),
            Cmd::CoreState { session, result } => self.on_core_state(session, result),
        }
    }

    fn tick(&mut self, now: Instant) {
        match self.status() {
            BackendStatus::Starting => self.tick_starting(now),
            BackendStatus::Running => {} // state arrives via long polling
            BackendStatus::Stopping => self.tick_stopping(now),
            BackendStatus::Idle | BackendStatus::Error(_) => {}
        }
    }

    fn cmd_set_resource_dir(&mut self, dir: Option<PathBuf>) {
        self.cfg.resource_dir = dir;
        self.manifest_total = read_manifest_total(&manifest_path(&self.cfg));
        let total = self.manifest_total;
        if matches!(self.status(), BackendStatus::Idle | BackendStatus::Error(_)) {
            self.update(|s| {
                s.resources_loaded = total;
                s.resources_total = total;
                s.resources_issues.clear();
            });
        }
    }

    // -- start --------------------------------------------------------------

    fn cmd_start(&mut self) {
        if !matches!(self.status(), BackendStatus::Idle | BackendStatus::Error(_)) {
            return;
        }
        let now = Instant::now();
        self.stop_state_watch();
        self.child = None;
        self.adopted = false;
        self.backend_url = None;
        self.backend_token = None;
        self.backend_pid = None;
        self.starting = None;
        self.stopping = None;
        self.consecutive_failures = 0;
        let total = self.manifest_total;
        self.update(|s| {
            s.status = BackendStatus::Starting;
            s.performance = None;
            s.last_error = None;
            s.shutdown_done = false;
            s.backend_url = None;
            s.backend_pid = None;
            s.packets_sent = 0;
            s.worker.clear();
            s.worker_detail.clear();
            s.device.clear();
            s.capture.clear();
            s.resources_loaded = total;
            s.resources_total = total;
            s.resources_issues.clear();
        });

        // 1) Adopt an already-running core described by runtime/instance.json.
        if let Some(info) = read_instance_file(&self.cfg.app_dir)
            && let Ok(fields) = query_state(
                &info.settings_url,
                info.token.as_deref(),
                PROBE_CONNECT_TIMEOUT,
                PROBE_IO_TIMEOUT,
            )
        {
            self.adopted = true;
            self.backend_url = Some(info.settings_url.clone());
            self.backend_token = info.token.clone();
            self.backend_pid = Some(info.pid);
            self.starting = None;
            self.consecutive_failures = 0;
            let url = info.settings_url;
            let pid = info.pid;
            self.update(|s| {
                s.status = BackendStatus::Running;
                s.backend_url = Some(url.clone());
                s.backend_pid = Some(pid);
                fields.apply(s);
                s.last_error = None;
            });
            let rev = fields.rev;
            self.begin_state_watch(url, info.token.clone(), rev);
            return;
        }

        // 2) No live instance: spawn our own core process.
        let snap = self.snapshot();
        match spawn_core(&self.cfg, &snap) {
            Ok(child) => {
                let pid = child.id();
                self.child = Some(child);
                self.backend_pid = Some(pid);
                self.starting = Some(StartingState {
                    deadline: Instant::now() + START_TIMEOUT,
                });
                self.next_start_poll = now + START_POLL_INTERVAL;
                self.update(|s| s.backend_pid = Some(pid));
            }
            Err(err) => {
                self.enter_error(format!("无法启动核心进程：{err}"));
            }
        }
    }

    fn tick_starting(&mut self, now: Instant) {
        let Some(deadline) = self.starting.map(|s| s.deadline) else {
            return;
        };

        // An early exit is an error during Starting.
        if let Some(child) = self.child.as_mut()
            && let Ok(Some(status)) = child.try_wait()
        {
            let code = status.code();
            self.child = None;
            self.enter_error(format!("核心进程提前退出（退出码 {code:?}）"));
            return;
        }

        if now >= self.next_start_poll {
            self.next_start_poll = now + START_POLL_INTERVAL;
            if let Some(info) = read_instance_file(&self.cfg.app_dir) {
                // Only trust the instance descriptor if it belongs to our child.
                let pid_matches = self.child.as_ref().is_some_and(|c| c.id() == info.pid);
                if pid_matches
                    && let Ok(fields) = query_state(
                        &info.settings_url,
                        info.token.as_deref(),
                        STATE_CONNECT_TIMEOUT,
                        STATE_IO_TIMEOUT,
                    )
                {
                    let url = info.settings_url;
                    let pid = info.pid;
                    self.starting = None;
                    self.backend_url = Some(url.clone());
                    self.backend_token = info.token.clone();
                    self.backend_pid = Some(pid);
                    self.consecutive_failures = 0;
                    self.update(|s| {
                        s.status = BackendStatus::Running;
                        s.backend_url = Some(url.clone());
                        s.backend_pid = Some(pid);
                        fields.apply(s);
                        s.last_error = None;
                    });
                    let rev = fields.rev;
                    self.begin_state_watch(url, info.token.clone(), rev);
                    return;
                }
            }
        }

        if now >= deadline {
            self.start_timeout();
        }
    }

    fn start_timeout(&mut self) {
        let our_pid = self
            .backend_pid
            .or_else(|| self.child.as_ref().map(|c| c.id()));
        if let Some(pid) = our_pid {
            cleanup_instance_if_pid(&self.cfg.app_dir, pid);
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stop_state_watch();
        self.starting = None;
        self.backend_url = None;
        self.backend_token = None;
        self.backend_pid = None;
        self.adopted = false;
        self.enter_error("核心启动超时：未检测到本地服务".to_string());
    }

    // -- long-poll state watch while Running -------------------------------

    /// Start (or restart) the watch thread that long-polls `/api/state`.
    /// It reports through `Cmd::CoreState`; the manager thread itself never
    /// blocks on HTTP while Running, so Stop/Toggle/ApplyConfig commands
    /// are never queued behind a state request.
    fn begin_state_watch(&mut self, url: String, token: Option<String>, rev: Option<u64>) {
        self.stop_state_watch();
        self.state_session = self.state_session.wrapping_add(1);
        let session = self.state_session;
        let stop = Arc::new(AtomicBool::new(false));
        self.state_stop = Some(Arc::clone(&stop));
        let tx = self.tx.clone();
        if let Err(err) = thread::Builder::new()
            .name("gui-state-watch".to_string())
            .spawn(move || state_watch_loop(session, url, token, rev, stop, tx))
        {
            // A failed local watcher must not remove another process's descriptor.
            if self.adopted {
                self.backend_pid = None;
            }
            self.enter_error(format!("无法启动状态监听线程：{err}"));
        }
    }

    fn stop_state_watch(&mut self) {
        if let Some(stop) = self.state_stop.take() {
            stop.store(true, Ordering::SeqCst);
        }
        // Invalidate any in-flight events from the old watch.
        self.state_session = self.state_session.wrapping_add(1);
    }

    fn on_core_state(&mut self, session: u64, result: Result<StateFields, String>) {
        if session != self.state_session || self.status() != BackendStatus::Running {
            return;
        }
        match result {
            Ok(fields) => {
                self.consecutive_failures = 0;
                self.update(|s| fields.apply(s));
            }
            Err(err) => {
                // Auth failure will never heal by retrying.
                if err.contains("HTTP 401") || err.contains("HTTP 403") {
                    self.enter_error(format!("本地服务鉴权失败（{err}），请重启桌面 App"));
                    return;
                }
                // An owned child that exited is an error immediately.
                if let Some(child) = self.child.as_mut()
                    && let Ok(Some(status)) = child.try_wait()
                {
                    let code = status.code();
                    self.child = None;
                    self.enter_error(format!("核心进程已退出（退出码 {code:?}）"));
                    return;
                }
                self.consecutive_failures = self.consecutive_failures.saturating_add(1);
                let failures = self.consecutive_failures;
                if failures < FAIL_SOFT {
                    return;
                }
                if self.child.is_some() {
                    if failures >= FAIL_HARD {
                        self.enter_error(format!(
                            "本地服务无响应：连续 {failures} 次状态请求失败（{err}）"
                        ));
                    }
                } else if self.adopted {
                    let gone = read_instance_file(&self.cfg.app_dir)
                        .is_none_or(|i| Some(i.pid) != self.backend_pid);
                    if gone || failures >= FAIL_HARD {
                        let mut msg = "核心实例已退出或无法连接".to_string();
                        if failures >= FAIL_HARD {
                            if let Some(pid) = self.backend_pid {
                                terminate_pid(pid);
                            }
                            if !gone {
                                msg = format!(
                                    "本地服务无响应：连续 {failures} 次状态请求失败（{err}）"
                                );
                            }
                        }
                        self.enter_error(msg);
                    }
                }
            }
        }
    }

    /// Move to `Error(msg)`, make sure no child or instance descriptor is left
    /// behind, and expose the same text through `last_error`.
    fn enter_error(&mut self, msg: String) {
        let our_pid = self
            .backend_pid
            .or_else(|| self.child.as_ref().map(|c| c.id()));
        if let Some(pid) = our_pid {
            cleanup_instance_if_pid(&self.cfg.app_dir, pid);
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stop_state_watch();
        self.adopted = false;
        self.backend_url = None;
        self.backend_token = None;
        self.backend_pid = None;
        self.starting = None;
        self.stopping = None;
        self.consecutive_failures = 0;
        let total = self.manifest_total;
        self.update(|s| {
            s.status = BackendStatus::Error(msg.clone());
            s.last_error = Some(msg);
            s.backend_url = None;
            s.backend_pid = None;
            s.packets_sent = 0;
            s.worker.clear();
            s.worker_detail.clear();
            s.device.clear();
            s.capture.clear();
            s.resources_loaded = total;
            s.resources_total = total;
            s.resources_issues.clear();
        });
    }

    // -- stop / shutdown ----------------------------------------------------

    fn cmd_stop(&mut self) {
        self.stop_state_watch();
        let now = Instant::now();
        match self.status() {
            BackendStatus::Running => {
                self.starting = None;
                self.update(|s| s.status = BackendStatus::Stopping);
                self.stopping = Some(StoppingState {
                    quit_sent: false,
                    deadline: now + STOP_WAIT,
                    next_action: now,
                });
                self.tick_stopping(now);
            }
            BackendStatus::Starting => {
                // The settings URL may not exist yet: keep probing the instance
                // file until the original start deadline, then ask it to quit.
                let deadline = self.starting.map(|s| s.deadline).unwrap_or(now + STOP_WAIT);
                self.starting = None;
                self.update(|s| s.status = BackendStatus::Stopping);
                self.stopping = Some(StoppingState {
                    quit_sent: false,
                    deadline,
                    next_action: now,
                });
                self.tick_stopping(now);
            }
            BackendStatus::Stopping | BackendStatus::Idle | BackendStatus::Error(_) => {}
        }
    }

    fn tick_stopping(&mut self, now: Instant) {
        let Some(mut st) = self.stopping.take() else {
            self.complete_stop();
            return;
        };

        // An owned core that exited by itself completes the stop normally.
        if let Some(child) = self.child.as_mut()
            && let Ok(Some(_)) = child.try_wait()
        {
            self.complete_stop();
            return;
        }

        if !st.quit_sent {
            // Starting -> Stopping: look for our instance descriptor.
            if self.backend_url.is_none()
                && let Some(info) = read_instance_file(&self.cfg.app_dir)
            {
                let ours = match self.child.as_ref() {
                    Some(c) => c.id() == info.pid,
                    None => self.backend_pid == Some(info.pid),
                };
                if ours {
                    self.backend_url = Some(info.settings_url.clone());
                    self.backend_token = info.token.clone();
                    self.backend_pid = Some(info.pid);
                    let url = info.settings_url;
                    self.update(|s| s.backend_url = Some(url));
                }
            }
            if let Some(url) = self.backend_url.clone()
                && now >= st.next_action
            {
                st.next_action = now + Duration::from_millis(120);
                if post_action(
                    &url,
                    self.backend_token.as_deref(),
                    QUIT_BODY,
                    ACTION_CONNECT_TIMEOUT,
                    ACTION_IO_TIMEOUT,
                )
                .is_ok()
                {
                    st.quit_sent = true;
                    st.deadline = now + STOP_WAIT;
                    st.next_action = now;
                }
            }
            if !st.quit_sent && now >= st.deadline {
                self.force_terminate_child();
                self.complete_stop();
                return;
            }
        } else {
            // Quit accepted. Owned children are detected by try_wait above; an
            // adopted instance is detected by its HTTP endpoint going away.
            if self.child.is_none() && now >= st.next_action {
                st.next_action = now + Duration::from_millis(100);
                let alive = match self.backend_url.as_ref() {
                    Some(url) => http_get(
                        &endpoint(url, "api/state"),
                        PROBE_CONNECT_TIMEOUT,
                        PROBE_IO_TIMEOUT,
                        self.backend_token.as_deref(),
                    )
                    .is_ok(),
                    None => false,
                };
                if !alive {
                    self.complete_stop();
                    return;
                }
            }
            if now >= st.deadline {
                self.force_terminate_child();
                self.complete_stop();
                return;
            }
        }
        self.stopping = Some(st);
    }

    /// Kill the child / terminate an adopted PID after a stop deadline.
    fn force_terminate_child(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        } else if self.adopted
            && let Some(pid) = self.backend_pid
        {
            terminate_pid(pid);
        }
    }

    /// Finish either a user-requested stop or shutdown: clear process/URL state,
    /// restore Idle with manifest totals, and exit when shutdown was requested.
    fn complete_stop(&mut self) {
        let our_pid = self
            .backend_pid
            .or_else(|| self.child.as_ref().map(|c| c.id()));
        if let Some(pid) = our_pid {
            cleanup_instance_if_pid(&self.cfg.app_dir, pid);
        }
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.stop_state_watch();
        self.adopted = false;
        self.backend_url = None;
        self.backend_token = None;
        self.backend_pid = None;
        self.starting = None;
        self.stopping = None;
        self.consecutive_failures = 0;
        let total = self.manifest_total;
        self.update(|s| {
            s.status = BackendStatus::Idle;
            s.backend_url = None;
            s.backend_pid = None;
            s.packets_sent = 0;
            s.worker.clear();
            s.worker_detail.clear();
            s.device.clear();
            s.capture.clear();
            s.resources_loaded = total;
            s.resources_total = total;
            s.resources_issues.clear();
            s.last_error = None;
        });
        if self.shutdown_requested {
            self.finish_shutdown();
        }
    }

    fn finish_shutdown(&mut self) {
        self.update(|s| s.shutdown_done = true);
        self.exit = true;
    }

    fn cmd_shutdown(&mut self) {
        self.shutdown_requested = true;
        match self.status() {
            BackendStatus::Idle | BackendStatus::Error(_) => {
                self.force_terminate_child();
                self.finish_shutdown();
            }
            BackendStatus::Starting | BackendStatus::Running => self.cmd_stop(),
            BackendStatus::Stopping => {
                // Registered above; tick_stopping -> complete_stop will finish it.
            }
        }
    }

    // -- actions / config ---------------------------------------------------

    fn cmd_toggle_visible(&mut self) {
        if self.status() != BackendStatus::Running {
            return;
        }
        let Some(base) = self.backend_url.clone() else {
            return;
        };
        let _ = http_post_json(
            &endpoint(&base, "api/action"),
            TOGGLE_VISIBLE_BODY,
            ACTION_CONNECT_TIMEOUT,
            ACTION_IO_TIMEOUT,
            self.backend_token.as_deref(),
        );
    }

    fn cmd_apply_config(&self, edit: &Edit) -> ConfigReply {
        if self.status() != BackendStatus::Running {
            let path = &self.cfg.config_path;
            let current = if path.exists() {
                crate::config::load(path).map_err(|e| e.to_string())?
            } else {
                edit.base.clone()
            };
            let cfg = crate::config::merge_edit(&current, &edit.base, &edit.draft)
                .map_err(|e| e.to_string())?;
            crate::config::save(path, &cfg).map_err(|e| e.to_string())?;
            return Ok((cfg, true));
        }
        let base = self.backend_url.as_deref().ok_or("核心未就绪")?;
        let token = self.backend_token.as_deref();
        let body = serde_json::to_vec(&json!({"base": edit.base, "draft": edit.draft}))
            .map_err(|e| e.to_string())?;
        let response = http_post_json(
            &endpoint(base, "api/config/edit"),
            &body,
            CONFIG_CONNECT_TIMEOUT,
            CONFIG_IO_TIMEOUT,
            token,
        )?;
        let (cfg, pending) = config_ack(&response)?;
        let applied = match pending {
            None => true,
            Some(rev) => http_get(
                &endpoint(base, &format!("api/config/applied?rev={rev}")),
                CONFIG_CONNECT_TIMEOUT,
                CONFIG_IO_TIMEOUT,
                token,
            )
            .ok()
            .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
            .is_some_and(|v| v["ok"] == true && v["applied"] == true),
        };
        Ok((cfg, applied))
    }

    // -- device selection ---------------------------------------------------

    fn begin_device_refresh(&mut self) {
        self.device_seq = self.device_seq.wrapping_add(1);
        let seq = self.device_seq;
        self.update(|s| s.devices_loading = true);
        let tx = self.tx.clone();
        let core = self.cfg.core_exe.clone();
        let spawned = thread::Builder::new()
            .name("gui-devices".to_string())
            .spawn(move || {
                let result = list_devices_blocking(&core);
                let _ = tx.send(Cmd::DevicesListed { seq, result });
            });
        if let Err(err) = spawned {
            let _ = self.tx.send(Cmd::DevicesListed {
                seq,
                result: Err(format!("无法启动设备枚举线程：{err}")),
            });
        }
    }

    fn on_devices_listed(&mut self, seq: u64, result: Result<Vec<Device>, String>) {
        // A newer refresh superseded this result.
        if seq != self.device_seq {
            return;
        }
        match result {
            Ok(devices) => {
                let prev_error = self.device_error.take();
                self.update(|s| {
                    s.devices = devices;
                    s.devices_loading = false;
                    if prev_error.is_some() && s.last_error == prev_error {
                        s.last_error = None;
                    }
                });
            }
            Err(err) => {
                let msg = format!("无法枚举音频设备：{}", clip(&err, 400));
                self.device_error = Some(msg.clone());
                self.update(|s| {
                    s.devices_loading = false;
                    // Keep the old list; only surface the error if we have
                    // nothing usable to show. Never changes the run status.
                    if s.devices.is_empty() {
                        s.last_error = Some(msg);
                    }
                });
            }
        }
    }

    fn cmd_select_device(&mut self, id: Option<String>, name: Option<String>) {
        let id = id.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let (selected, display) = match id {
            None => (None, DEFAULT_DEVICE_LABEL.to_string()),
            Some(id) => {
                let given = name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
                let display = given
                    .or_else(|| {
                        self.snapshot()
                            .devices
                            .iter()
                            .find(|d| d.id == id)
                            .map(|d| d.name.trim().to_string())
                            .filter(|n| !n.is_empty())
                    })
                    .unwrap_or_else(|| id.clone());
                (Some(id), display)
            }
        };
        self.update(|s| {
            s.selected_device = selected.clone();
            s.selected_device_name = display.clone();
        });
        let written = write_ui_state(
            &self.cfg.app_dir,
            selected.as_deref(),
            if selected.is_some() {
                Some(display.as_str())
            } else {
                None
            },
        );
        let _ = written;
    }
}

// ---------------------------------------------------------------------------
// Process helpers
// ---------------------------------------------------------------------------

fn spawn_core(cfg: &BackendConfig, snap: &BackendSnapshot) -> Result<Child, String> {
    let runtime_dir = cfg.app_dir.join("runtime");
    let _ = fs::create_dir_all(&runtime_dir);

    let mut cmd = Command::new(&cfg.core_exe);
    cmd.arg("--app-dir")
        .arg(&cfg.app_dir)
        .arg("--config")
        .arg(&cfg.config_path);
    if let Some(manifest) = &cfg.manifest {
        cmd.arg("--manifest").arg(manifest);
    }
    if let Some(id) = snap
        .selected_device
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        cmd.arg("--device-id").arg(id);
        let label = snap.selected_device_name.trim();
        cmd.arg("--device-label")
            .arg(if label.is_empty() { id } else { label });
    }
    cmd.arg("--no-hotkeys");
    cmd.stdin(Stdio::null());

    // One pipe preserves stdout/stderr order. Always drain it, even after
    // a disk error, so a diagnostic cannot stall the recognition process.
    cmd.stdout(Stdio::null()).stderr(Stdio::null());
    if let Ok((mut reader, writer)) = std::io::pipe()
        && let Ok(dup) = writer.try_clone()
        && let Ok(mut log) =
            crate::rolling_log::RollingLog::open(runtime_dir.join("gui-core.log"), true)
        && thread::Builder::new()
            .name("core-log".into())
            .spawn(move || {
                let mut buf = [0u8; 8192];
                let mut enabled = true;
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) if enabled => enabled = log.append(&buf[..n]).is_ok(),
                        Ok(_) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            })
            .is_ok()
    {
        cmd.stdout(Stdio::from(dup)).stderr(Stdio::from(writer));
    }
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().map_err(|e| e.to_string())
}

/// Best-effort termination of a process we adopted (no `Child` handle).
#[cfg(windows)]
fn terminate_pid(pid: u32) -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ok = TerminateProcess(handle, 1).is_ok();
        let _ = CloseHandle(handle);
        ok
    }
}

#[cfg(target_os = "macos")]
fn terminate_pid(pid: u32) -> bool {
    if pid == 0 || pid > i32::MAX as u32 {
        return false;
    }
    // SAFETY: `kill` with a positive pid targets exactly that process and
    // SIGKILL cannot be caught; no pointers or Rust memory are involved.
    unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) == 0 }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn terminate_pid(_pid: u32) -> bool {
    false
}

fn list_devices_blocking(core_exe: &Path) -> Result<Vec<Device>, String> {
    let mut cmd = Command::new(core_exe);
    cmd.arg("--list-devices");
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let output = cmd.output().map_err(|e| format!("无法运行设备枚举：{e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .map(|l| clip(l.trim(), 200))
            .unwrap_or_default();
        return Err(if detail.is_empty() {
            format!("设备枚举进程退出（{}）", output.status)
        } else {
            format!("设备枚举进程退出（{}）：{detail}", output.status)
        });
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_devices(&stdout)
}

fn parse_devices(text: &str) -> Result<Vec<Device>, String> {
    let cleaned = text.trim_start_matches('\u{feff}').trim();
    let value = match serde_json::from_str::<Value>(cleaned) {
        Ok(v) => v,
        Err(first_err) => {
            // Tolerate leading log lines before the JSON array: try parsing
            // from each '[' until one yields a valid JSON value.
            let mut parsed = None;
            for (i, b) in cleaned.bytes().enumerate() {
                if b == b'['
                    && let Ok(v) = serde_json::from_str::<Value>(&cleaned[i..])
                {
                    parsed = Some(v);
                    break;
                }
            }
            parsed.ok_or_else(|| format!("设备列表不是有效 JSON：{first_err}"))?
        }
    };
    let array = value
        .as_array()
        .ok_or_else(|| "设备列表不是 JSON 数组".to_string())?;
    let mut devices = Vec::with_capacity(array.len());
    for item in array {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let id = obj
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if id.is_empty() {
            continue;
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let is_default = obj
            .get("is_default")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        devices.push(Device {
            id,
            name,
            is_default,
        });
    }
    Ok(devices)
}

// ---------------------------------------------------------------------------
// Paths, manifest summary, persisted selection
// ---------------------------------------------------------------------------

fn manifest_path(cfg: &BackendConfig) -> PathBuf {
    if let Some(manifest) = &cfg.manifest {
        return manifest.clone();
    }
    let configured = cfg
        .resource_dir
        .as_ref()
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(root) = crate::resources::resolve_resource_root(&cfg.app_dir, &configured)
        && let Some(manifest) = crate::resources::find_manifest(&root)
    {
        return manifest;
    }
    crate::resources::configured_selection(&cfg.app_dir, &configured)
        .join(".distribution")
        .join("resources.json")
}

/// Count resources whose `enabled` field is literally `true`.
fn manifest_enabled_count(text: &str) -> Option<u32> {
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let resources = value.get("resources")?.as_array()?;
    let count = resources
        .iter()
        .filter(|row| row.get("enabled").and_then(Value::as_bool) == Some(true))
        .count();
    Some(count.min(u32::MAX as usize) as u32)
}

fn read_manifest_total(path: &Path) -> u32 {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| manifest_enabled_count(&text))
        .unwrap_or(0)
}

fn ui_state_path(app_dir: &Path) -> PathBuf {
    app_dir.join("ui-state.json")
}

fn launcher_path(app_dir: &Path) -> PathBuf {
    app_dir.join("launcher.json")
}

fn clean_selection_str(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Extract `(device_id, display_name)` from a UI-state / launcher JSON object.
/// Returns `None` only when the value is not a JSON object.
fn selection_from_json(value: &Value) -> Option<(Option<String>, Option<String>)> {
    let obj = value.as_object()?;
    let parse_source = |v: &Value| -> (Option<String>, Option<String>) {
        match v {
            Value::String(s) => (clean_selection_str(Some(s)), None),
            Value::Object(o) => {
                let id = clean_selection_str(o.get("id").and_then(Value::as_str));
                let name = clean_selection_str(
                    o.get("name")
                        .or_else(|| o.get("label"))
                        .and_then(Value::as_str),
                );
                (id, name)
            }
            _ => (None, None),
        }
    };
    let (id, inline_name) = if let Some(v) = obj.get("device_id") {
        parse_source(v)
    } else if let Some(v) = obj.get("selected_device").or_else(|| obj.get("device")) {
        parse_source(v)
    } else {
        (None, None)
    };
    let name = clean_selection_str(
        obj.get("device_name")
            .or_else(|| obj.get("device_label"))
            .and_then(Value::as_str),
    )
    .or(inline_name);
    Some(if id.is_some() {
        (id, name)
    } else {
        (None, None)
    })
}

/// Read the persisted selection: `ui-state.json` first, then `launcher.json`
/// (0.2.x migration). `ui-state.json` wins whenever it is valid JSON, even
/// when it explicitly records `device_id: null` (follow the system default).
fn load_ui_selection(app_dir: &Path) -> (Option<String>, String) {
    let mut found: Option<(Option<String>, Option<String>)> = None;
    if let Ok(text) = fs::read_to_string(ui_state_path(app_dir))
        && let Ok(value) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
    {
        found = selection_from_json(&value);
    }
    if found.is_none()
        && let Ok(text) = fs::read_to_string(launcher_path(app_dir))
        && let Ok(value) = serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}'))
    {
        found = selection_from_json(&value);
    }
    match found.and_then(|(id, name)| id.map(|id| (id, name))) {
        Some((id, name)) => {
            let display = clean_selection_str(name.as_deref()).unwrap_or_else(|| id.clone());
            (Some(id), display)
        }
        None => (None, DEFAULT_DEVICE_LABEL.to_string()),
    }
}

/// Atomically write `ui-state.json` (tmp + rename). Failures are reported via
/// the return value and otherwise ignored. `device_label` is written as an
/// alias of `device_name` for compatibility with older notes/tools.
fn write_ui_state(app_dir: &Path, id: Option<&str>, name: Option<&str>) -> bool {
    let id = clean_selection_str(id);
    let name = if id.is_some() {
        clean_selection_str(name)
    } else {
        None
    };
    let payload = json!({
        "device_id": id,
        "device_name": name,
        "device_label": name,
    });
    let mut bytes = match serde_json::to_vec_pretty(&payload) {
        Ok(b) => b,
        Err(_) => return false,
    };
    bytes.push(b'\n');
    if fs::create_dir_all(app_dir).is_err() {
        return false;
    }
    let path = ui_state_path(app_dir);
    let tmp = app_dir.join("ui-state.json.tmp");
    if fs::write(&tmp, &bytes).is_err() {
        return false;
    }
    if fs::rename(&tmp, &path).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

// ---------------------------------------------------------------------------
// Instance descriptor helpers
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct InstanceInfo {
    pid: u32,
    settings_url: String,
    /// API token published by new cores; `None` for old cores.
    token: Option<String>,
}

/// Accept only `http://127.0.0.1:<port>` or `http://127.0.0.1:<port>/`.
fn normalize_loopback_base_url(raw: &str) -> Option<String> {
    let rest = raw.trim().strip_prefix("http://127.0.0.1:")?;
    let (port_part, tail) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if !(tail.is_empty() || tail == "/") {
        return None;
    }
    let port: u16 = port_part.parse().ok()?;
    if port == 0 {
        return None;
    }
    Some(format!("http://127.0.0.1:{port}/"))
}

fn parse_instance(text: &str) -> Option<InstanceInfo> {
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let pid = value.get("pid")?.as_u64()?;
    if pid == 0 || pid > u32::MAX as u64 {
        return None;
    }
    let url = value.get("settings_url")?.as_str()?;
    let settings_url = normalize_loopback_base_url(url)?;
    let token = match value.get("token") {
        None => None, // Legacy core
        Some(value) => {
            let t = value.as_str()?;
            if t.is_empty() || !t.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            Some(t.to_owned())
        }
    };
    Some(InstanceInfo {
        pid: pid as u32,
        settings_url,
        token,
    })
}

fn instance_file_path(app_dir: &Path) -> PathBuf {
    app_dir.join("runtime").join("instance.json")
}

fn read_instance_file(app_dir: &Path) -> Option<InstanceInfo> {
    let text = fs::read_to_string(instance_file_path(app_dir)).ok()?;
    parse_instance(&text)
}

/// Remove `runtime/instance.json` only when it still describes `pid`.
fn cleanup_instance_if_pid(app_dir: &Path, pid: u32) {
    let path = instance_file_path(app_dir);
    let Ok(text) = fs::read_to_string(&path) else {
        return;
    };
    if let Some(info) = parse_instance(&text)
        && info.pid == pid
    {
        let _ = fs::remove_file(&path);
    }
}

// ---------------------------------------------------------------------------
// `/api/state` extraction
// ---------------------------------------------------------------------------

/// Fields we take from the `status` object of `GET /api/state`.
#[derive(Clone, Debug, Default, PartialEq)]
struct StateFields {
    /// Core status revision (long polling); `None` from old cores.
    rev: Option<u64>,
    performance: Option<String>,
    worker: Option<String>,
    worker_detail: Option<String>,
    device: Option<String>,
    capture: Option<String>,
    resources_loaded: Option<u32>,
    resources_total: Option<u32>,
    resources_issues: Option<Vec<String>>,
    packets_sent: Option<u64>,
}

impl StateFields {
    fn from_body(body: &[u8]) -> Result<Self, String> {
        let value: Value =
            serde_json::from_slice(body).map_err(|e| format!("状态响应不是有效 JSON：{e}"))?;
        let status = value
            .get("status")
            .and_then(Value::as_object)
            .ok_or_else(|| "状态响应缺少 status 对象".to_string())?;
        let text = |key: &str| status.get(key).and_then(Value::as_str).map(str::to_string);
        let count32 = |key: &str| {
            status
                .get(key)
                .and_then(Value::as_u64)
                .map(|n| n.min(u32::MAX as u64) as u32)
        };
        let issues = status
            .get("resources_issues")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| row.as_str().map(str::to_string))
                    .collect::<Vec<_>>()
            });
        Ok(Self {
            rev: value.get("rev").and_then(Value::as_u64),
            worker: text("worker"),
            performance: text("performance"),
            worker_detail: text("worker_detail"),
            device: text("device"),
            capture: text("capture"),
            resources_loaded: count32("resources_loaded"),
            resources_total: count32("resources_total"),
            resources_issues: issues,
            packets_sent: status.get("packets_sent").and_then(Value::as_u64),
        })
    }

    /// Apply present fields to the snapshot, leaving missing ones untouched.
    fn apply(&self, snapshot: &mut BackendSnapshot) {
        snapshot.performance.clone_from(&self.performance);
        if let Some(v) = &self.worker {
            snapshot.worker = v.clone();
        }
        if let Some(v) = &self.worker_detail {
            snapshot.worker_detail = v.clone();
        }
        if let Some(v) = &self.device {
            snapshot.device = v.clone();
        }
        if let Some(v) = &self.capture {
            snapshot.capture = v.clone();
        }
        if let Some(v) = self.resources_loaded {
            snapshot.resources_loaded = v;
        }
        if let Some(v) = self.resources_total {
            snapshot.resources_total = v;
        }
        if let Some(v) = &self.resources_issues {
            snapshot.resources_issues = v.clone();
        }
        if let Some(v) = self.packets_sent {
            snapshot.packets_sent = v;
        }
    }
}

/// Long-poll loop for one Running session. Exits when `stop` is set or the
/// manager channel closes. Old cores answer immediately without a revision;
/// those fall back to a gentle poll interval instead of busy-looping.
fn state_watch_loop(
    session: u64,
    base_url: String,
    token: Option<String>,
    mut rev: Option<u64>,
    stop: Arc<AtomicBool>,
    tx: Sender<Cmd>,
) {
    let mut backoff = Duration::from_millis(100);
    while !stop.load(Ordering::SeqCst) {
        let path = match rev {
            Some(rev) => format!(
                "api/state?since={rev}&wait_ms={}",
                STATE_LONG_POLL_WAIT.as_millis()
            ),
            None => "api/state".to_string(),
        };
        let started = Instant::now();
        let result = http_get(
            &endpoint(&base_url, &path),
            STATE_CONNECT_TIMEOUT,
            STATE_LONG_POLL_WAIT + Duration::from_secs(5),
            token.as_deref(),
        )
        .and_then(|body| StateFields::from_body(&body));
        if stop.load(Ordering::SeqCst) {
            return;
        }
        match result {
            Ok(fields) => {
                let new_rev = fields.rev;
                let long_polling = new_rev.is_some();
                if tx
                    .send(Cmd::CoreState {
                        session,
                        result: Ok(fields),
                    })
                    .is_err()
                {
                    return;
                }
                backoff = Duration::from_millis(100);
                if long_polling {
                    rev = new_rev;
                } else if started.elapsed() < STATE_FALLBACK_POLL_INTERVAL {
                    // Old core without long polling: pace ourselves.
                    sleep_interruptible(STATE_FALLBACK_POLL_INTERVAL, &stop);
                }
            }
            Err(err) => {
                if tx
                    .send(Cmd::CoreState {
                        session,
                        result: Err(err),
                    })
                    .is_err()
                {
                    return;
                }
                sleep_interruptible(backoff, &stop);
                backoff = (backoff * 2).min(Duration::from_secs(2));
            }
        }
    }
}

fn sleep_interruptible(total: Duration, stop: &AtomicBool) {
    let deadline = Instant::now() + total;
    while !stop.load(Ordering::SeqCst) {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return;
        };
        thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

/// `GET <base>/api/state` and parse the `status` object.
fn query_state(
    base_url: &str,
    token: Option<&str>,
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<StateFields, String> {
    let body = http_get(
        &endpoint(base_url, "api/state"),
        connect_timeout,
        io_timeout,
        token,
    )?;
    StateFields::from_body(&body)
}

fn endpoint(base_url: &str, path: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    format!("{base}/{}", path.trim_start_matches('/'))
}

fn post_action(
    base_url: &str,
    token: Option<&str>,
    body: &[u8],
    connect_timeout: Duration,
    io_timeout: Duration,
) -> Result<(), String> {
    http_post_json(
        &endpoint(base_url, "api/action"),
        body,
        connect_timeout,
        io_timeout,
        token,
    )
    .map(|_| ())
}

fn error_message_from_body(body: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(body).ok()?;
    let msg = value.get("error")?.as_str()?.trim();
    if msg.is_empty() {
        None
    } else {
        Some(msg.to_string())
    }
}

fn clip(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut total = 0usize;
    for ch in text.chars() {
        total += 1;
        if total > max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

// ---------------------------------------------------------------------------
// Minimal loopback HTTP/1.1 client (std only)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

/// Parse `http://127.0.0.1:<port>/<path>` into `(port, path)`.
fn parse_http_url(url: &str) -> Result<(u16, String), String> {
    let raw = url.trim();
    let rest = raw
        .strip_prefix("http://")
        .ok_or_else(|| "仅支持 http:// 回环地址".to_string())?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let port_part = authority
        .strip_prefix("127.0.0.1:")
        .ok_or_else(|| "仅支持 127.0.0.1 回环地址".to_string())?;
    let port: u16 = port_part
        .parse()
        .map_err(|_| format!("无效的本地服务端口：{port_part}"))?;
    if port == 0 {
        return Err("无效的本地服务端口：0".to_string());
    }
    if path.is_empty() || !path.starts_with('/') {
        return Err("无效的请求路径".to_string());
    }
    if path
        .bytes()
        .any(|b| b == b'\r' || b == b'\n' || b == b' ' || b == b'\t' || b == 0)
    {
        return Err("请求路径包含非法字符".to_string());
    }
    Ok((port, path.to_string()))
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// Locate the end of the header block: `(offset of terminator, terminator len)`.
fn header_end(buf: &[u8]) -> Option<(usize, usize)> {
    if let Some(i) = find_bytes(buf, b"\r\n\r\n") {
        return Some((i, 4));
    }
    find_bytes(buf, b"\n\n").map(|i| (i, 2))
}

fn decode_chunked(mut data: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(line_end) = find_bytes(data, b"\r\n") else {
            return Err("chunked 响应缺少块头结束符".to_string());
        };
        let line = std::str::from_utf8(&data[..line_end])
            .map_err(|_| "chunked 块头不是有效文本".to_string())?;
        let size_part = line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_part, 16)
            .map_err(|_| format!("无效的 chunked 块大小：{size_part}"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            // Optional trailers follow, terminated by an empty line. Nothing
            // else is needed from the body.
            break;
        }
        if size.checked_add(2).is_none_or(|end| end > data.len()) {
            return Err("chunked 响应体不完整".to_string());
        }
        out.extend_from_slice(&data[..size]);
        if &data[size..size + 2] != b"\r\n" {
            return Err("chunked 分块后缺少 CRLF".to_string());
        }
        data = &data[size + 2..];
    }
    Ok(out)
}

fn parse_http_response(bytes: &[u8]) -> Result<HttpResponse, String> {
    let Some((head_end, sep_len)) = header_end(bytes) else {
        return Err("HTTP 响应缺少头部结束标记".to_string());
    };
    let head = String::from_utf8_lossy(&bytes[..head_end]);
    let mut lines = head.split('\n').map(|l| l.trim_end_matches('\r'));
    let status_line = lines.next().unwrap_or("").trim();
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        return Err(format!("无效的 HTTP 状态行：{status_line}"));
    }
    let status: u16 = parts
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("无效的 HTTP 状态行：{status_line}"))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        if name == "content-length" {
            content_length = value.parse::<usize>().ok();
        } else if name == "transfer-encoding"
            && value
                .to_ascii_lowercase()
                .split(',')
                .any(|part| part.trim() == "chunked")
        {
            chunked = true;
        }
    }

    let raw_body = &bytes[head_end + sep_len..];
    let body = if chunked {
        decode_chunked(raw_body)?
    } else if let Some(len) = content_length {
        if raw_body.len() < len {
            return Err("HTTP 响应体不完整".to_string());
        }
        raw_body[..len].to_vec()
    } else {
        raw_body.to_vec()
    };
    Ok(HttpResponse { status, body })
}

/// Whether `buf` already holds a complete response (so we need not wait for
/// the server to close the connection). Unknown lengths wait for EOF.
fn response_complete(buf: &[u8]) -> bool {
    let Some((head_end, sep_len)) = header_end(buf) else {
        return false;
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_ascii_lowercase();
    if head.contains("transfer-encoding") && head.contains("chunked") {
        return false;
    }
    let mut content_length: Option<usize> = None;
    for line in head.split('\n').skip(1) {
        if let Some((name, value)) = line.split_once(':')
            && name.trim() == "content-length"
        {
            content_length = value.trim().parse::<usize>().ok();
        }
    }
    match content_length {
        Some(len) => buf.len().saturating_sub(head_end + sep_len) >= len,
        None => false,
    }
}

fn http_exchange(
    url: &str,
    method: &str,
    body: Option<&[u8]>,
    connect_timeout: Duration,
    io_timeout: Duration,
    token: Option<&str>,
) -> Result<HttpResponse, String> {
    let (port, path) = parse_http_url(url)?;
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&addr, connect_timeout)
        .map_err(|e| format!("连接本地服务失败：{e}"))?;
    let _ = stream.set_read_timeout(Some(io_timeout));
    let _ = stream.set_write_timeout(Some(io_timeout));
    let _ = stream.set_nodelay(true);

    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: application/json\r\nConnection: close\r\n"
    );
    if let Some(token) = token {
        head.push_str(&format!("X-Veyra-Token: {token}\r\n"));
    }
    if let Some(body) = body {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    stream
        .write_all(head.as_bytes())
        .map_err(|e| format!("发送请求失败：{e}"))?;
    if let Some(body) = body {
        stream
            .write_all(body)
            .map_err(|e| format!("发送请求失败：{e}"))?;
    }
    stream.flush().map_err(|e| format!("发送请求失败：{e}"))?;

    let mut buf: Vec<u8> = Vec::with_capacity(2048);
    let mut tmp = [0u8; 4096];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => break,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                if buf.len() > MAX_HTTP_RESPONSE {
                    return Err("HTTP 响应过大".to_string());
                }
                if response_complete(&buf) {
                    break;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(format!("读取本地服务响应失败：{err}")),
        }
    }
    parse_http_response(&buf)
}

fn http_get(
    url: &str,
    connect_timeout: Duration,
    io_timeout: Duration,
    token: Option<&str>,
) -> Result<Vec<u8>, String> {
    let response = http_exchange(url, "GET", None, connect_timeout, io_timeout, token)?;
    if (200..300).contains(&response.status) {
        Ok(response.body)
    } else {
        Err(format!("HTTP {}", response.status))
    }
}

fn http_post_json(
    url: &str,
    body: &[u8],
    connect_timeout: Duration,
    io_timeout: Duration,
    token: Option<&str>,
) -> Result<Vec<u8>, String> {
    let response = http_exchange(url, "POST", Some(body), connect_timeout, io_timeout, token)?;
    if (200..300).contains(&response.status) {
        Ok(response.body)
    } else {
        Err(error_message_from_body(&response.body)
            .unwrap_or_else(|| format!("HTTP {}", response.status)))
    }
}

// ---------------------------------------------------------------------------
// Tests (pure helpers + loopback fixtures; no real core required)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
            let path = std::env::temp_dir().join(format!(
                "veyrasub-backend-test-{}-{tag}-{n}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Accept one connection, record the raw request, send `response`, close.
    fn spawn_fake_server(response: &'static [u8]) -> (u16, thread::JoinHandle<Vec<u8>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut buf: Vec<u8> = Vec::new();
            let mut tmp = [0u8; 1024];
            loop {
                let n = stream.read(&mut tmp).unwrap();
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some((head_end, sep_len)) = header_end(&buf) {
                    let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
                    let mut len = 0usize;
                    for line in head.split('\n') {
                        if let Some((name, value)) = line.split_once(':')
                            && name.trim() == "content-length"
                        {
                            len = value.trim().parse().unwrap_or(0);
                        }
                    }
                    if buf.len() >= head_end + sep_len + len {
                        break;
                    }
                }
            }
            let _ = stream.write_all(response);
            let _ = stream.flush();
            buf
        });
        (port, handle)
    }

    fn wait_until<F: Fn() -> bool>(timeout: Duration, cond: F) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if cond() {
                return true;
            }
            thread::sleep(Duration::from_millis(15));
        }
        cond()
    }

    fn fake_backend_config(td: &TempDir) -> BackendConfig {
        BackendConfig {
            app_dir: td.path().to_path_buf(),
            config_path: td.path().join("config.json"),
            core_exe: td.path().join("missing-core.exe"),
            manifest: None,
            resource_dir: None,
        }
    }

    // -- data model ---------------------------------------------------------

    #[test]
    fn default_snapshot_and_status_labels() {
        let s = BackendSnapshot::default();
        assert_eq!(s.status, BackendStatus::Idle);
        assert_eq!(s.status.label(), "Idle");
        assert_eq!(s.selected_device, None);
        assert_eq!(s.selected_device_name, DEFAULT_DEVICE_LABEL);
        assert_eq!(s.selected_device_name, DEFAULT_DEVICE_LABEL);
        assert_eq!(s.backend_url, None);
        assert_eq!(s.backend_pid, None);
        assert!(s.devices.is_empty());
        assert!(!s.devices_loading);
        assert_eq!(s.last_error, None);
        assert_eq!(s.packets_sent, 0);
        assert_eq!((s.resources_loaded, s.resources_total), (0, 0));
        assert!(s.resources_issues.is_empty());
        assert_eq!(s.worker, "");
        assert_eq!(s.generation, 0);
        assert!(!s.shutdown_done);
        assert_eq!(BackendStatus::Starting.label(), "Starting");
        assert_eq!(BackendStatus::Running.label(), "Running");
        assert_eq!(BackendStatus::Stopping.label(), "Stopping");
        assert_eq!(BackendStatus::Error("x".into()).label(), "Error");
        assert_eq!(BackendStatus::default(), BackendStatus::Idle);
    }

    #[test]
    fn device_json_roundtrip_and_tolerance() {
        let text = r#"[{"id":"a","name":"Speaker","is_default":true},{"id":"","name":"skip"},{"id":" b ","name":" Headset "},{"id":"c","name":"C","is_default":false}]"#;
        let devices = parse_devices(text).unwrap();
        assert_eq!(
            devices,
            vec![
                Device {
                    id: "a".into(),
                    name: "Speaker".into(),
                    is_default: true
                },
                Device {
                    id: "b".into(),
                    name: "Headset".into(),
                    is_default: false
                },
                Device {
                    id: "c".into(),
                    name: "C".into(),
                    is_default: false
                },
            ]
        );
        // BOM + surrounding whitespace are fine.
        assert_eq!(
            parse_devices("\u{feff}  []  ").unwrap(),
            Vec::<Device>::new()
        );
        // Leading log lines before the array are tolerated.
        let noisy = "warning: something\n[{\"id\":\"d\",\"name\":\"D\"}]\n";
        assert_eq!(parse_devices(noisy).unwrap()[0].id, "d");
        assert!(parse_devices("not json").is_err());
        assert!(parse_devices("{\"id\":\"a\"}").is_err());
        // Wire shape stays exactly id/name/is_default.
        let value = serde_json::to_value(Device {
            id: "x".into(),
            name: "X".into(),
            is_default: true,
        })
        .unwrap();
        assert_eq!(value, json!({"id":"x","name":"X","is_default":true}));
    }

    #[test]
    fn instance_descriptor_rules() {
        let info =
            parse_instance(r#"{"pid": 4321, "settings_url": "http://127.0.0.1:51234/"}"#).unwrap();
        assert_eq!(
            info,
            InstanceInfo {
                pid: 4321,
                settings_url: "http://127.0.0.1:51234/".into(),
                token: None
            }
        );
        // New cores publish an API token in the descriptor.
        let info = parse_instance(
            r#"{"pid": 9, "settings_url": "http://127.0.0.1:8080/", "token": "abc123"}"#,
        )
        .unwrap();
        assert_eq!(info.token.as_deref(), Some("abc123"));
        // Missing trailing slash is normalised; extra fields are ignored.
        let info =
            parse_instance(r#"{"font":"x","pid": 7, "settings_url": "http://127.0.0.1:8080"}"#)
                .unwrap();
        assert_eq!(info.settings_url, "http://127.0.0.1:8080/");
        for bad in [
            "not json",
            "{}",
            r#"{"pid": 1, "settings_url":"http://127.0.0.1:80/", "token":"aa\r\nbad"}"#,
            r#"{"pid": 0, "settings_url": "http://127.0.0.1:80/"}"#,
            r#"{"pid": -3, "settings_url": "http://127.0.0.1:80/"}"#,
            r#"{"pid": 5, "settings_url": "http://10.0.0.1:80/"}"#,
            r#"{"pid": 5, "settings_url": "https://127.0.0.1:80/"}"#,
            r#"{"pid": 5, "settings_url": "http://127.0.0.1:0/"}"#,
            r#"{"pid": 5, "settings_url": "http://127.0.0.1:80/other"}"#,
            r#"{"pid": 5, "settings_url": ""}"#,
            r#"{"pid": 5}"#,
            r#"{"settings_url": "http://127.0.0.1:80/"}"#,
        ] {
            assert!(parse_instance(bad).is_none(), "should reject: {bad}");
        }
    }

    #[test]
    fn endpoints_join_with_exactly_one_slash() {
        assert_eq!(
            endpoint("http://127.0.0.1:9/", "api/state"),
            "http://127.0.0.1:9/api/state"
        );
        assert_eq!(
            endpoint("http://127.0.0.1:9", "/api/state"),
            "http://127.0.0.1:9/api/state"
        );
        assert_eq!(
            endpoint("http://127.0.0.1:9/base", "api/config"),
            "http://127.0.0.1:9/base/api/config"
        );
    }

    #[test]
    fn loopback_url_rules() {
        assert_eq!(
            parse_http_url("http://127.0.0.1:8080/api/state").unwrap(),
            (8080, "/api/state".to_string())
        );
        assert_eq!(
            parse_http_url("http://127.0.0.1:8080").unwrap(),
            (8080, "/".to_string())
        );
        assert_eq!(
            parse_http_url("http://127.0.0.1:1/api/state?x=1")
                .unwrap()
                .1,
            "/api/state?x=1"
        );
        for bad in [
            "https://127.0.0.1:8080/",
            "http://10.0.0.1:8080/",
            "http://localhost:8080/",
            "http://127.0.0.1:0/",
            "http://127.0.0.1:99999/",
            "http://127.0.0.1:80/a b",
            "http://127.0.0.1:80/a\r\nX: y",
            "ftp://127.0.0.1:80/",
        ] {
            assert!(parse_http_url(bad).is_err(), "should reject: {bad:?}");
        }
    }

    // -- HTTP response parsing ---------------------------------------------

    #[test]
    fn http_response_parses_content_length_and_chunked() {
        assert!(decode_chunked(format!("{:x}\r\n", usize::MAX).as_bytes()).is_err());
        let huge = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", usize::MAX);
        assert!(!response_complete(huge.as_bytes()));
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}trailing";
        let parsed = parse_http_response(raw).unwrap();
        assert_eq!(parsed.status, 200);
        assert_eq!(parsed.body, br#"{"ok":true}"#);

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n";
        assert_eq!(parse_http_response(chunked).unwrap().body, b"Wikipedia");

        // No Content-Length: everything after the head is the body.
        assert_eq!(
            parse_http_response(b"HTTP/1.0 404 Not Found\r\n\r\nnope")
                .unwrap()
                .status,
            404
        );
        assert_eq!(
            parse_http_response(b"HTTP/1.1 204 No Content\r\n\r\n")
                .unwrap()
                .body,
            b""
        );

        assert!(parse_http_response(b"garbage").is_err());
        assert!(parse_http_response(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nabc").is_err());
        assert!(
            parse_http_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n")
                .is_err()
        );
    }

    #[test]
    fn response_complete_detects_content_length() {
        assert!(!response_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nabc"
        ));
        assert!(response_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nabc"
        ));
        assert!(!response_complete(b"HTTP/1.1 200 OK\r\n\r\nabc"));
        assert!(!response_complete(b"HTTP/1.1 200"));
    }

    #[test]
    fn http_get_and_post_against_fake_loopback_server() {
        let (port, handle) = spawn_fake_server(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
        );
        let url = format!("http://127.0.0.1:{port}/api/state");
        let body = http_get(
            &url,
            Duration::from_millis(500),
            Duration::from_millis(1000),
            None,
        )
        .unwrap();
        assert_eq!(body, br#"{"ok":true}"#);
        let request = String::from_utf8(handle.join().unwrap()).unwrap();
        assert!(
            request.starts_with("GET /api/state HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(
            request.contains(&format!("Host: 127.0.0.1:{port}\r\n")),
            "{request}"
        );
        assert!(request.contains("Connection: close\r\n"), "{request}");
        assert!(request.ends_with("\r\n\r\n"), "{request}");
    }

    #[test]
    fn http_post_sends_json_body_and_content_length() {
        let (port, handle) = spawn_fake_server(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\n\r\n{\"ok\":true}",
        );
        let url = format!("http://127.0.0.1:{port}/api/action");
        let payload = br#"{"action":"quit"}"#;
        let body = http_post_json(
            &url,
            payload,
            Duration::from_millis(500),
            Duration::from_millis(1000),
            Some("bc12"),
        )
        .unwrap();
        assert_eq!(body, br#"{"ok":true}"#);
        let request = String::from_utf8(handle.join().unwrap()).unwrap();
        assert!(
            request.starts_with("POST /api/action HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(request.contains("X-Veyra-Token: bc12\r\n"), "{request}");
        assert!(
            request.contains("Content-Type: application/json\r\n"),
            "{request}"
        );
        assert!(
            request.contains(&format!("Content-Length: {}\r\n", payload.len())),
            "{request}"
        );
        assert!(
            request.ends_with(std::str::from_utf8(payload).unwrap()),
            "{request}"
        );
    }

    #[test]
    fn http_non_2xx_is_an_error_but_exchange_exposes_body() {
        let response = b"HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: 30\r\n\r\n{\"ok\":false,\"error\":\"bad cfg\"}x";
        let (port, handle) = spawn_fake_server(response);
        let url = format!("http://127.0.0.1:{port}/api/config");
        let result = http_post_json(
            &url,
            b"{}",
            Duration::from_millis(500),
            Duration::from_millis(1000),
            None,
        );
        assert_eq!(result.unwrap_err(), "bad cfg");
        let _ = handle.join().unwrap();

        let (port, handle) = spawn_fake_server(response);
        let url = format!("http://127.0.0.1:{port}/api/config");
        let resp = http_exchange(
            &url,
            "POST",
            Some(b"{}"),
            Duration::from_millis(500),
            Duration::from_millis(1000),
            None,
        )
        .unwrap();
        assert_eq!(resp.status, 400);
        assert_eq!(
            error_message_from_body(&resp.body).as_deref(),
            Some("bad cfg")
        );
        let _ = handle.join().unwrap();
    }

    #[test]
    fn http_post_falls_back_to_status_without_json_error() {
        let (port, server) =
            spawn_fake_server(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 2\r\n\r\n{}");
        let result = http_post_json(
            &format!("http://127.0.0.1:{port}/api/config"),
            b"{}",
            Duration::from_millis(500),
            Duration::from_millis(1000),
            None,
        );
        assert_eq!(result.unwrap_err(), "HTTP 400");
        server.join().unwrap();
    }

    #[test]
    fn watch_sends_token_and_revision_and_forwards_status() {
        let (port, server) = spawn_fake_server(
            b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"rev\":6,\"status\":{\"worker\":\"ready\"}}",
        );
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = thread::spawn(move || {
            state_watch_loop(
                9,
                format!("http://127.0.0.1:{port}/"),
                Some("abc123".into()),
                Some(5),
                flag,
                tx,
            )
        });
        let received = rx.recv_timeout(Duration::from_secs(3));
        stop.store(true, Ordering::SeqCst);
        worker.join().unwrap();
        let request = String::from_utf8(server.join().unwrap()).unwrap();
        assert!(request.starts_with("GET /api/state?since=5&wait_ms=25000 HTTP/1.1\r\n"));
        assert!(request.contains("X-Veyra-Token: abc123\r\n"));
        let Ok(Cmd::CoreState {
            session: 9,
            result: Ok(fields),
        }) = received
        else {
            panic!("missing watch reply");
        };
        assert_eq!(fields.rev, Some(6));
        assert_eq!(fields.worker.as_deref(), Some("ready"));
    }

    #[test]
    fn query_state_reads_status_over_http() {
        let json_body = br#"{"config":null,"status":{"worker":"starting","worker_detail":"loading","device":"Speakers","capture":"48 kHz","resources_loaded":1,"resources_total":4,"resources_issues":["music"],"packets_sent":7}}"#;
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            json_body.len()
        )
        .into_bytes();
        response.extend_from_slice(json_body);
        let response: &'static [u8] = Box::leak(response.into_boxed_slice());
        let (port, handle) = spawn_fake_server(response);
        // Base URL without trailing slash: endpoint() must add exactly one.
        let base = format!("http://127.0.0.1:{port}");
        let fields = query_state(
            &base,
            None,
            Duration::from_millis(500),
            Duration::from_millis(1000),
        )
        .unwrap();
        assert_eq!(fields.worker.as_deref(), Some("starting"));
        assert_eq!(fields.packets_sent, Some(7));
        let request = String::from_utf8(handle.join().unwrap()).unwrap();
        assert!(
            request.starts_with("GET /api/state HTTP/1.1\r\n"),
            "{request}"
        );
    }

    #[test]
    fn performance_summary_clears_when_core_restarts() {
        let mut snap = BackendSnapshot::default();
        StateFields::from_body(br#"{"status":{"performance":"P95 42 ms"}}"#)
            .unwrap()
            .apply(&mut snap);
        assert_eq!(snap.performance.as_deref(), Some("P95 42 ms"));
        StateFields::from_body(br#"{"status":{}}"#)
            .unwrap()
            .apply(&mut snap);
        assert!(snap.performance.is_none());
    }

    #[test]
    fn state_fields_extract_apply_and_leave_missing_fields_alone() {
        let body = br#"{"config":{},"status":{"worker":"ready","worker_detail":"2 channels","device":"Speakers","capture":"48 kHz","resources_loaded":3,"resources_total":4,"resources_issues":["music missing"],"packets_sent":42,"caption_active":true}}"#;
        let fields = StateFields::from_body(body).unwrap();
        let mut snap = BackendSnapshot::default();
        fields.apply(&mut snap);
        assert_eq!(snap.worker, "ready");
        assert_eq!(snap.worker_detail, "2 channels");
        assert_eq!(snap.device, "Speakers");
        assert_eq!(snap.capture, "48 kHz");
        assert_eq!((snap.resources_loaded, snap.resources_total), (3, 4));
        assert_eq!(snap.resources_issues, vec!["music missing".to_string()]);
        assert_eq!(snap.packets_sent, 42);

        let partial = StateFields::from_body(br#"{"status":{"worker":"starting"}}"#).unwrap();
        partial.apply(&mut snap);
        assert_eq!(snap.worker, "starting");
        assert_eq!(snap.device, "Speakers");
        assert_eq!(snap.packets_sent, 42);

        assert!(StateFields::from_body(b"{}").is_err());
        assert!(StateFields::from_body(b"not json").is_err());
        assert!(StateFields::from_body(br#"{"status":[]}"#).is_err());
    }

    // -- manifest / selection persistence ----------------------------------

    #[test]
    fn manifest_counts_only_enabled_true() {
        let text = r#"{"version":1,"resources":[{"id":"radio","enabled":true},{"id":"music","enabled":false},{"id":"npc","enabled":true},{"id":"police_unified"}]}"#;
        assert_eq!(manifest_enabled_count(text), Some(2));
        assert_eq!(manifest_enabled_count(r#"{"resources":[]}"#), Some(0));
        assert_eq!(manifest_enabled_count("{}"), None);
        assert_eq!(manifest_enabled_count("not json"), None);

        let td = TempDir::new("manifest");
        assert_eq!(read_manifest_total(&td.path().join("missing.json")), 0);
        let path = td.path().join("resources.json");
        fs::write(&path, text).unwrap();
        assert_eq!(read_manifest_total(&path), 2);

        let cfg = BackendConfig {
            manifest: Some(path.clone()),
            ..fake_backend_config(&td)
        };
        assert_eq!(manifest_path(&cfg), path);
        let default_path = manifest_path(&fake_backend_config(&td));
        assert_eq!(
            default_path,
            td.path()
                .join("data")
                .join(".distribution")
                .join("resources.json")
        );
    }

    #[test]
    fn manifest_path_resolves_default_data_and_legacy_gamesub() {
        let td = TempDir::new("manifest-data");
        let manifest = td
            .path()
            .join("data")
            .join(".distribution")
            .join("resources.json");
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(
            &manifest,
            r#"{"version":1,"resources":[{"id":"radio","enabled":true},{"id":"music","enabled":true}]}"#,
        )
        .unwrap();

        let default_cfg = fake_backend_config(&td);
        assert_eq!(manifest_path(&default_cfg), manifest);
        assert_eq!(read_manifest_total(&manifest_path(&default_cfg)), 2);

        // A relative configured root resolves against app_dir, not the cwd.
        let mut relative = fake_backend_config(&td);
        relative.resource_dir = Some(PathBuf::from("data"));
        assert_eq!(manifest_path(&relative), manifest);

        // Explicit invalid roots are not silently replaced by the default data.
        let mut invalid = fake_backend_config(&td);
        let missing = td.path().join("missing-root");
        invalid.resource_dir = Some(missing.clone());
        assert_eq!(
            manifest_path(&invalid),
            missing.join(".distribution").join("resources.json")
        );
        assert_eq!(read_manifest_total(&manifest_path(&invalid)), 0);

        // With no manifest under data/, a legacy data/GameSub bundle is used.
        let legacy_td = TempDir::new("manifest-legacy");
        let legacy_manifest = legacy_td
            .path()
            .join("data")
            .join("GameSub")
            .join(".distribution")
            .join("resources.json");
        fs::create_dir_all(legacy_manifest.parent().unwrap()).unwrap();
        fs::write(
            &legacy_manifest,
            r#"{"version":1,"resources":[{"id":"radio","enabled":true}]}"#,
        )
        .unwrap();
        let legacy_cfg = fake_backend_config(&legacy_td);
        assert_eq!(manifest_path(&legacy_cfg), legacy_manifest);
        assert_eq!(read_manifest_total(&manifest_path(&legacy_cfg)), 1);
    }

    #[test]
    fn resource_dir_drives_manifest_and_refreshes_idle_summary() {
        let td = TempDir::new("resdir");
        let root = td.path().join("GameSub");
        let manifest = root.join(".distribution").join("resources.json");
        fs::create_dir_all(manifest.parent().unwrap()).unwrap();
        fs::write(
            &manifest,
            r#"{"version":1,"resources":[{"id":"radio","enabled":true},{"id":"music","enabled":true},{"id":"npc","enabled":false}]}"#,
        )
        .unwrap();
        let mut cfg = fake_backend_config(&td);
        cfg.resource_dir = Some(root.clone());
        assert_eq!(manifest_path(&cfg), manifest);

        let h = BackendHandle::start(cfg);
        h.set_resource_dir(Some(root));
        assert!(wait_until(Duration::from_secs(2), || {
            let s = h.snapshot();
            s.resources_total == 2 && s.resources_loaded == 2
        }));
        h.set_resource_dir(None);
        assert!(wait_until(Duration::from_secs(2), || {
            let s = h.snapshot();
            s.resources_total == 0 && s.resources_loaded == 0
        }));
        h.shutdown();
        assert!(wait_until(Duration::from_secs(2), || h
            .snapshot()
            .shutdown_done));
    }

    #[test]
    fn ui_state_write_and_load_rules() {
        let td = TempDir::new("uistate");
        // Nothing persisted yet -> system default.
        let (id, name) = load_ui_selection(td.path());
        assert_eq!(id, None);
        assert_eq!(name, DEFAULT_DEVICE_LABEL);

        // Round trip of a selected device.
        assert!(write_ui_state(td.path(), Some("dev-1"), Some("Speakers")));
        let raw = fs::read_to_string(td.path().join("ui-state.json")).unwrap();
        let value: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(value["device_id"], json!("dev-1"));
        assert_eq!(value["device_name"], json!("Speakers"));
        assert_eq!(value["device_label"], json!("Speakers"));
        assert!(!td.path().join("ui-state.json.tmp").exists());
        let (id, name) = load_ui_selection(td.path());
        assert_eq!(id.as_deref(), Some("dev-1"));
        assert_eq!(name, "Speakers");

        // Selecting the system default writes null ids and displays the label.
        assert!(write_ui_state(td.path(), None, Some("ignored")));
        let value: Value =
            serde_json::from_str(&fs::read_to_string(td.path().join("ui-state.json")).unwrap())
                .unwrap();
        assert!(value["device_id"].is_null());
        assert!(value["device_name"].is_null());
        let (id, name) = load_ui_selection(td.path());
        assert_eq!(id, None);
        assert_eq!(name, DEFAULT_DEVICE_LABEL);

        // Name falls back to the id when it was not provided.
        assert!(write_ui_state(td.path(), Some("dev-2"), None));
        let (id, name) = load_ui_selection(td.path());
        assert_eq!(id.as_deref(), Some("dev-2"));
        assert_eq!(name, "dev-2");
    }

    #[test]
    fn launcher_json_is_used_only_without_valid_ui_state() {
        let td = TempDir::new("launcher");
        fs::write(
            td.path().join("launcher.json"),
            r#"{"device_id":"legacy-dev","device_label":"Legacy Speaker","open_settings":false}"#,
        )
        .unwrap();
        let (id, name) = load_ui_selection(td.path());
        assert_eq!(id.as_deref(), Some("legacy-dev"));
        assert_eq!(name, "Legacy Speaker");

        // An explicit system-default choice in ui-state.json beats launcher.json.
        write_ui_state(td.path(), None, None);
        let (id, name) = load_ui_selection(td.path());
        assert_eq!(id, None);
        assert_eq!(name, DEFAULT_DEVICE_LABEL);

        // Legacy `device` field object shape.
        fs::remove_file(ui_state_path(td.path())).unwrap();
        fs::write(
            td.path().join("launcher.json"),
            r#"{"device":{"id":"obj-dev","name":"Obj Speaker"}}"#,
        )
        .unwrap();
        let (id, name) = load_ui_selection(td.path());
        assert_eq!(id.as_deref(), Some("obj-dev"));
        assert_eq!(name, "Obj Speaker");

        // Corrupt files simply mean "no persisted choice".
        fs::write(td.path().join("launcher.json"), "not json").unwrap();
        let (id, _) = load_ui_selection(td.path());
        assert_eq!(id, None);
    }

    #[test]
    fn cleanup_instance_only_removes_our_pid() {
        let td = TempDir::new("instance");
        fs::create_dir_all(td.path().join("runtime")).unwrap();
        let path = instance_file_path(td.path());
        fs::write(
            &path,
            r#"{"pid": 42, "settings_url": "http://127.0.0.1:5555/"}"#,
        )
        .unwrap();
        cleanup_instance_if_pid(td.path(), 7);
        assert!(path.exists(), "a different pid must not delete the file");
        cleanup_instance_if_pid(td.path(), 42);
        assert!(!path.exists());
        // Nothing left / unparseable files are harmless.
        cleanup_instance_if_pid(td.path(), 42);
        fs::write(&path, "broken").unwrap();
        cleanup_instance_if_pid(td.path(), 42);
        assert!(path.exists(), "unparseable descriptor is left alone");
    }

    // -- handle lifecycle without a core -----------------------------------

    #[test]
    fn idle_handle_reports_defaults_shuts_down_and_selects_device() {
        let td = TempDir::new("idle-handle");
        let h = BackendHandle::start(fake_backend_config(&td));
        let s = h.snapshot();
        assert_eq!(s.status, BackendStatus::Idle);
        assert_eq!(s.selected_device, None);
        assert_eq!(s.selected_device_name, DEFAULT_DEVICE_LABEL);
        assert_eq!((s.resources_loaded, s.resources_total), (0, 0));
        assert!(s.devices_loading);

        // The spawned --list-devices fails (missing exe): list stays empty and
        // the failure ends loading without changing the status.
        assert!(
            wait_until(Duration::from_secs(5), || !h.snapshot().devices_loading),
            "device enumeration should finish"
        );
        let s = h.snapshot();
        assert_eq!(s.status, BackendStatus::Idle);
        assert!(s.devices.is_empty());
        assert!(
            s.last_error
                .as_deref()
                .unwrap_or("")
                .contains("无法枚举音频设备"),
            "{:?}",
            s.last_error
        );

        let generation_before = s.generation;
        h.select_device(Some("dev-x".into()), Some("Speakers X".into()));
        assert!(wait_until(Duration::from_secs(2), || h
            .snapshot()
            .selected_device
            .as_deref()
            == Some("dev-x")));
        let s = h.snapshot();
        assert_eq!(s.selected_device_name, "Speakers X");
        assert!(s.generation > generation_before);
        // The snapshot flips before the manager thread persists ui_state;
        // wait for the file instead of assuming it is already written.
        assert!(
            wait_until(Duration::from_secs(2), || {
                fs::read_to_string(ui_state_path(td.path()))
                    .is_ok_and(|text| text.contains("dev-x"))
            }),
            "ui_state should be persisted"
        );
        let stored: Value =
            serde_json::from_str(&fs::read_to_string(ui_state_path(td.path())).unwrap()).unwrap();
        assert_eq!(stored["device_id"], json!("dev-x"));
        assert_eq!(stored["device_name"], json!("Speakers X"));

        // Selecting the system default clears the choice and restores the label.
        h.select_device(None, None);
        assert!(wait_until(Duration::from_secs(2), || h
            .snapshot()
            .selected_device
            .is_none()));
        assert_eq!(h.snapshot().selected_device_name, DEFAULT_DEVICE_LABEL);

        // Commands that need a running core are harmless no-ops while Idle.
        h.toggle_visible();
        h.stop();
        let base = Config::default();
        let mut draft = base.clone();
        draft.regions.music.estimated_highlight = true;
        let reply = h.apply_config(base, draft);
        let (saved, applied) = reply.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
        assert!(applied && saved.regions.music.estimated_highlight);

        h.shutdown();
        assert!(
            wait_until(Duration::from_secs(3), || h.snapshot().shutdown_done),
            "shutdown_done should be set"
        );
        // The handle clones observe the same state.
        let clone = h.clone();
        assert!(clone.snapshot().shutdown_done);
    }

    #[test]
    fn idle_start_with_missing_core_reports_error() {
        let td = TempDir::new("missing-core");
        let h = BackendHandle::start(fake_backend_config(&td));
        assert!(wait_until(Duration::from_secs(5), || !h
            .snapshot()
            .devices_loading));
        h.start();
        assert!(
            wait_until(Duration::from_secs(5), || matches!(
                h.snapshot().status,
                BackendStatus::Error(_)
            )),
            "missing core should surface Error; got {:?}",
            h.snapshot().status
        );
        let s = h.snapshot();
        assert_eq!(s.status.label(), "Error");
        match &s.status {
            BackendStatus::Error(msg) => {
                assert!(msg.starts_with("无法启动核心进程："), "{msg}");
                assert_eq!(s.last_error.as_deref(), Some(msg.as_str()));
            }
            other => panic!("unexpected status {other:?}"),
        }
        assert_eq!(s.backend_url, None);
        assert_eq!(s.backend_pid, None);
        // A fresh Start from Error is accepted again (and fails the same way).
        h.start();
        assert!(wait_until(Duration::from_secs(5), || {
            let s = h.snapshot();
            matches!(s.status, BackendStatus::Error(_)) && s.last_error.is_some()
        }));
        h.shutdown();
        assert!(wait_until(Duration::from_secs(3), || h
            .snapshot()
            .shutdown_done));
    }

    #[test]
    fn endpoint_and_clip_helpers() {
        assert_eq!(clip("abcdef", 3), "abc…");
        assert_eq!(clip("abc", 3), "abc");
        assert_eq!(clip("", 3), "");
    }
}
