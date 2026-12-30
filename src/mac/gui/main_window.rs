//! macOS 主窗口 —— Windows `src/gui/main_window.rs` 的完整移植。
//!
//! 固定 1040×690 逻辑点、无边框、自绘标题栏的主窗口；全部视觉与交互逻辑逐段对照
//! Windows 版实现（绘制代码在 [`draw_ui`]，本文件负责状态、事件、资源导入、设置
//! 编辑器联动、菜单栏状态项、全局热键与 QA 测试状态快照）。
//!
//! 平台映射：
//! * Win32 消息循环 / `wndproc` → [`MacWindow`] 的 `UiEvent` handler + AppKit 主循环；
//! * `WM_TIMER(80ms)` → `WindowOptions::with_timer_ms(80)` + [`UiEvent::Tick`]；
//! * 托盘图标 → 菜单栏 `NSStatusItem`（[`super::tray`]）；`WM_HOTKEY` → [`super::mac_window::hotkey`] 常量；
//! * `WM_CLOSE` → [`UiEvent::CloseRequested`] → [`request_exit`]（与 Windows 的 WM_CLOSE 分支一致，
//!   不是隐藏到托盘；只有「隐藏到托盘」按钮才隐藏）；
//! * `WM_APP_DESTROY` → 定时器在 core 停止后调用 `terminate_app`，`applicationWillTerminate:`
//!   中做与 Windows `on_destroy` + 消息循环之后相同的清理（移除状态项、注销热键、关闭后端并等待退出）。
//!
//! 坐标：`UiEvent` 与 `Hit` 都是物理客户端像素（左上原点，逻辑坐标 × backing scale），
//! 与 Windows 的 96-DPI 逻辑像素模型一一对应。

mod draw_ui;

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use objc2::MainThreadMarker;
use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSApplication, NSWindowStyleMask};
use objc2_foundation::NSString;

use super::backend::{
    BackendConfig, BackendHandle, BackendSnapshot, BackendStatus, DEFAULT_DEVICE_LABEL, Device,
};
use super::draw::Target;
use super::editor::{self, EditorOutcome};
use super::folder_picker;
use super::icon;
use super::mac_window::{self, MacWindow, MouseButton, UiEvent, WindowOptions, hotkey};
use super::test_api::{self, Hit, SharedGuiState};
use super::theme;
use super::tray::{self, TrayAction};
use crate::{config, resources};

/// 主窗口启动所需的全部输入（字段与 Windows `main_window::AppInit` / mac `app.rs` 对齐）。
pub struct AppInit {
    pub app_dir: PathBuf,
    pub config_path: PathBuf,
    pub config: config::Config,
    pub local_error: Option<String>,
    pub backend: BackendHandle,
    pub backend_cfg: BackendConfig,
    pub shared: Arc<Mutex<SharedGuiState>>,
    pub device_id: Option<String>,
    pub device_label: Option<String>,
    pub verbose: bool,
}

/// `config.json` 的廉价身份（修改时间 + 字节长度），用于发现窗口之外对配置的修改。
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

fn file_stamp(path: &Path) -> Option<FileStamp> {
    let md = std::fs::metadata(path).ok()?;
    Some(FileStamp {
        modified: md.modified().ok(),
        len: md.len(),
    })
}

struct AppCtx {
    app_dir: PathBuf,
    config_path: PathBuf,
    config: config::Config,
    backend: BackendHandle,
    #[allow(dead_code)]
    backend_cfg: BackendConfig,
    shared: Arc<Mutex<SharedGuiState>>,
    test_api: Option<test_api::TestApi>,
    snapshot: BackendSnapshot,
    local_error: Option<String>,
    drop_open: bool,
    share_only: bool,
    page_scroll: f32,
    copied_at: Option<Instant>,
    drop_scroll: usize,
    hover: Option<String>,
    exiting: bool,
    exit_started: Option<Instant>,
    exit_posted: bool,
    editor_open: bool,
    resource_import: Option<Receiver<Result<resources::ResourceInfo, String>>>,
    import_progress: Arc<Mutex<String>>,
    /// Last `config.json` stamp this window has synced with.
    config_stamp: Option<FileStamp>,
    /// When the config file was last probed for external edits.
    pending_edit: Option<PendingEdit>,
    config_checked: Instant,
    /// 0.6.0: 菜单栏状态项安装成功，归本窗口所有。
    tray_installed: bool,
    /// When the tray icon was last (re)install-attempted while missing.
    tray_last_try: Option<Instant>,
    hits: Vec<Hit>,
    scale: f32,
    client_w: i32,
    client_h: i32,
    last_fp: u64,
    started_at: Instant,
    #[allow(dead_code)]
    verbose: bool,
    #[allow(dead_code)]
    device_id: Option<String>,
    #[allow(dead_code)]
    device_label: Option<String>,
    window: Option<MacWindow>,
    target: Rc<RefCell<Target>>,
    /// Stable non-zero pseudo handle for the QA snapshot (`main_window_hwnd` has no macOS
    /// equivalent; it exists so the shared snapshot schema stays identical to Windows).
    handle: isize,
}

impl AppCtx {
    fn new(init: AppInit, window: MacWindow, target: Rc<RefCell<Target>>, handle: isize) -> Self {
        let AppInit {
            app_dir,
            config_path,
            config,
            local_error,
            backend,
            backend_cfg,
            shared,
            device_id,
            device_label,
            verbose,
        } = init;
        let snapshot = backend.snapshot();
        let editor_open = editor::is_open();
        let config_stamp = file_stamp(&config_path);
        let scale = window.scale();
        let (cw, ch) = window.content_px();
        Self {
            app_dir,
            config_path,
            config,
            backend,
            backend_cfg,
            shared,
            test_api: None,
            snapshot,
            local_error,
            drop_open: false,
            share_only: false,
            page_scroll: 0.,
            copied_at: None,
            drop_scroll: 0,
            hover: None,
            exiting: false,
            exit_started: None,
            exit_posted: false,
            editor_open,
            resource_import: None,
            import_progress: Arc::default(),
            config_stamp,
            pending_edit: None,
            config_checked: Instant::now(),
            tray_installed: false,
            tray_last_try: None,
            hits: Vec::new(),
            scale,
            client_w: cw as i32,
            client_h: ch as i32,
            last_fp: 0,
            started_at: Instant::now(),
            verbose,
            device_id,
            device_label,
            window: Some(window),
            target,
            handle,
        }
    }
}

thread_local! {
    static CTX: RefCell<Option<Box<AppCtx>>> = const { RefCell::new(None) };
    /// Set once when the terminate cleanup has run (`applicationWillTerminate:` may also be
    /// followed by the code after `run_event_loop`, and Cmd+Q/Dock quit can call it directly).
    static CLEANED: Cell<bool> = const { Cell::new(false) };
}

fn with_ctx<R>(f: impl FnOnce(&mut AppCtx) -> R) -> R {
    CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ctx = borrow
            .as_mut()
            .expect("VeyraSub main window context missing");
        f(ctx)
    })
}

// ---------------------------------------------------------------------------
// Small helpers (same semantics as the Windows file)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Lifecycle: terminate cleanup, request_exit, public tray helpers
// ---------------------------------------------------------------------------

/// 退出清理（幂等）：关闭设置编辑器、移除菜单栏状态项、注销全局热键、关闭后端并
/// 等待 core 结束（最长约 6.8 s），并释放 QA 测试服务器（删除端口文件）。
///
/// 由 `mac_window::set_terminate_handler` 注册到 `applicationWillTerminate:`：Cmd+Q、
/// Dock 退出和 [`request_exit`] 都不会回到 `run()` 之后的代码，所以清理必须在这里做。
fn cleanup_on_terminate() {
    if CLEANED.with(|c| c.replace(true)) {
        return;
    }
    editor::close();
    let backend = CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        match borrow.as_mut() {
            Some(ctx) => {
                // Drop the loopback test server and delete the runtime port file.
                ctx.test_api = None;
                Some(ctx.backend.clone())
            }
            None => None,
        }
    });
    tray::remove();
    crate::mac_sys::hotkeys::unregister_all();
    if let Some(backend) = backend
        && !backend.snapshot().shutdown_done
    {
        backend.shutdown();
        // Windows waits up to 340 × 20 ms for the shutdown confirmation.
        let deadline = Instant::now() + Duration::from_millis(6800);
        while !backend.snapshot().shutdown_done && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// 以「完成退出」收尾：对应 Windows 定时器里的 `PostMessage(WM_APP_DESTROY)` →
/// `DestroyWindow` → `PostQuitMessage`。macOS 上调用 `NSApp.terminate`，由
/// `applicationWillTerminate:` 执行 [`cleanup_on_terminate`]；AppKit 随后结束事件循环。
fn finish_exit(win: &MacWindow) {
    let _ = win;
    editor::close();
    if let Some(mtm) = MainThreadMarker::new() {
        mac_window::terminate_app(mtm);
    } else {
        cleanup_on_terminate();
        std::process::exit(0);
    }
}

/// 退出应用（等价 Windows 主窗的 `request_exit(hwnd)`）：与 Windows 相同，先进入
/// `exiting` 状态、关闭编辑器并停止 core；定时器在 core 回到 Idle/Error 且至少 180 ms
/// 的宽限期后（或 12 s 超时）再真正结束进程。可在事件回调之外调用（需在主线程）。
/// 退出进行中重复调用是空操作。
pub fn request_exit() {
    // Windows: `if already { return; } editor::close(); ...` — close the editor before the
    // exiting state is published, so its "Cancelled" outcome can never be consumed afterwards.
    let already = CTX.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|ctx| ctx.exiting)
            .unwrap_or(false)
    });
    if already {
        return;
    }
    editor::close();
    let action = CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let ctx = borrow.as_mut()?;
        if ctx.exiting {
            return Some(None);
        }
        ctx.exiting = true;
        ctx.exit_started = Some(Instant::now());
        ctx.exit_posted = false;
        ctx.drop_open = false;
        ctx.drop_scroll = 0;
        ctx.hover = None;
        ctx.editor_open = false;
        Some(Some((
            ctx.snapshot.status.clone(),
            ctx.backend.clone(),
            ctx.window.clone(),
        )))
    });
    match action {
        Some(Some((status, backend, window))) => {
            match status {
                BackendStatus::Idle | BackendStatus::Error(_) => {
                    // 没有在运行：定时器在短暂宽限期后结束退出（确保触发本次退出的
                    // mouse-up 仍能到达仍存活的窗口）。
                }
                BackendStatus::Starting | BackendStatus::Running | BackendStatus::Stopping => {
                    backend.stop();
                }
            }
            if let Some(win) = window {
                win.set_hand_cursor(false);
                redraw(&win);
            }
        }
        Some(None) => {}
        None => {
            // Called before run() populated the context (or from a non-main thread).
            if let Some(mtm) = MainThreadMarker::new() {
                cleanup_on_terminate();
                mac_window::terminate_app(mtm);
            } else {
                std::process::exit(0);
            }
        }
    }
}

/// 托盘 / 全局热键“显示 / 隐藏字幕”入口：投递到窗口事件队列，由统一的 handler 处理。
pub fn tray_toggle_captions() {
    let win = CTX.with(|cell| cell.borrow().as_ref().and_then(|ctx| ctx.window.clone()));
    if let Some(win) = win {
        win.post_event(UiEvent::Tray(TrayAction::ToggleCaptions));
    }
}

/// 托盘“显示主窗口”入口：投递 `UiEvent::Tray(TrayAction::Show)`。
pub fn tray_show_main_window() {
    let win = CTX.with(|cell| cell.borrow().as_ref().and_then(|ctx| ctx.window.clone()));
    if let Some(win) = win {
        win.post_event(UiEvent::Tray(TrayAction::Show));
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// 运行主窗口事件循环（阻塞到应用退出），返回进程退出码。必须在主线程调用。
pub fn run(init: AppInit) -> i32 {
    let Some(mtm) = MainThreadMarker::new() else {
        eprintln!("VeyraSub: 图形界面必须在主线程启动（AppKit 要求）");
        return 1;
    };
    CLEANED.with(|c| c.set(false));

    let app = mac_window::init_app(mtm);
    // 退出清理注册在 applicationWillTerminate:（Cmd+Q / Dock 退出 / terminate_app 都覆盖）。
    mac_window::set_terminate_handler(cleanup_on_terminate);
    let _ = icon::install_dock_icon(mtm);

    let shared = init.shared.clone();
    let app_dir = init.app_dir.clone();

    let available = mac_window::main_work_area().height as f32;
    let height = if available > 16. {
        theme::LOGICAL_H.min(available - 16.)
    } else {
        theme::LOGICAL_H
    } as u32;
    let opts = WindowOptions::borderless(theme::LOGICAL_W as u32, height, "VeyraSub")
        .with_timer_ms(80)
        .with_poll_hotkeys(true);
    let Some(win) = MacWindow::new(mtm, opts) else {
        eprintln!("VeyraSub: 创建主窗口失败");
        // 后端管理器在 app::run 里已经启动；窗口创建失败时也要把它带下来。
        if !init.backend.snapshot().shutdown_done {
            init.backend.shutdown();
            let deadline = Instant::now() + Duration::from_millis(6800);
            while !init.backend.snapshot().shutdown_done && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        return 1;
    };

    let scale = win.scale();
    let target = Rc::new(RefCell::new(Target::new(
        theme::LOGICAL_W as u32,
        height,
        scale,
    )));
    let handle = CTX.with(|cell| cell as *const _ as isize);
    let ctx = AppCtx::new(init, win.clone(), target, handle);
    CTX.with(|cell| {
        *cell.borrow_mut() = Some(Box::new(ctx));
    });

    // 全局热键（主线程注册一次；由窗口定时器轮询 take_pressed() 转成 UiEvent::Hotkey）。
    crate::mac_sys::hotkeys::register_gui();
    // 先注册 handler 再 show：set_handler 会排空此前排队的事件（如首次 Resize）。
    win.set_handler(on_event);

    // 第一帧：先同步 UI 快照与命中区，再把位图呈现到窗口内容视图。
    let _ = sync_ui(&win);
    redraw(&win);
    win.show_and_activate();

    // 菜单栏状态项：动作以 UiEvent::Tray(..) 进入同一个事件队列。
    let tray_ok = tray::install_for_window(&win);
    with_ctx(|ctx| {
        ctx.tray_installed = tray_ok;
        ctx.tray_last_try = Some(Instant::now());
    });
    if !tray_ok {
        eprintln!("VeyraSub: 安装菜单栏状态项失败（稍后重试，仅减少托盘入口）");
    }

    let api = test_api::start_if_enabled(&app_dir, shared);
    with_ctx(|ctx| {
        ctx.test_api = api;
    });
    let _ = sync_ui(&win);
    redraw(&win);

    // 主事件循环（阻塞，直到 NSApp terminate）。
    mac_window::run_event_loop(&app);

    // 正常情况下 terminate_app / Cmd+Q 不会回到这里（NSApp terminate 会结束进程）；
    // 若 run_event_loop 返回，做一次幂等清理并正常返回 0。
    cleanup_on_terminate();
    0
}

// ---------------------------------------------------------------------------
// Event handler (the UiEvent replacement for wndproc)
// ---------------------------------------------------------------------------

fn on_event(win: &MacWindow, ev: UiEvent) {
    match ev {
        UiEvent::Tick => on_timer(win),
        UiEvent::Resize { .. } => {
            // backing scale may have changed (window moved to another screen): sync_ui picks
            // up the new scale, resize_target rebuilds the bitmap, and draw_frame uses it.
            redraw(win);
        }
        UiEvent::MouseMove { x, y } => on_mouse_move(win, x, y),
        UiEvent::MouseLeave => on_mouse_leave(win),
        UiEvent::MouseDown {
            button: MouseButton::Left,
            x,
            y,
            ..
        } => dispatch_click(win, x, y, || start_drag(win)),
        UiEvent::Scroll { dy, .. } => on_mouse_wheel(win, dy),
        UiEvent::KeyDown { key_code: 53, .. } => on_escape(win),
        UiEvent::Hotkey(id) => match id {
            hotkey::QUIT => request_exit(),
            hotkey::TOGGLE_CAPTIONS => toggle_captions(),
            hotkey::OPEN_SETTINGS => open_settings(win),
            _ => {}
        },
        UiEvent::CloseRequested => {
            // Windows main_window's WM_CLOSE branch calls request_exit(hwnd); follow the real
            // Windows implementation (the base-window doc comment's "hide to tray" note is
            // stale — hiding is only the "隐藏到托盘" button / main.tray hit).
            request_exit();
        }
        UiEvent::Tray(action) => match action {
            TrayAction::Show => show_main_window(win),
            TrayAction::ToggleCaptions => toggle_captions(),
            TrayAction::Exit => request_exit(),
        },
        // The main window owns no text input: clipboard commands, other mouse buttons,
        // mouse-up/drag and other keys have no behavior in the Windows main window either.
        UiEvent::MouseUp { .. }
        | UiEvent::MouseDrag { .. }
        | UiEvent::MouseDown { .. }
        | UiEvent::KeyDown { .. }
        | UiEvent::Copy
        | UiEvent::Cut
        | UiEvent::Paste(_)
        | UiEvent::SelectAll
        | UiEvent::FocusChanged(_)
        | UiEvent::Closed => {}
    }
}

fn on_mouse_move(win: &MacWindow, x: f32, y: f32) {
    let changed = with_ctx(|ctx| {
        let next = if ctx.exiting {
            None
        } else {
            hit_at_enabled(&ctx.hits, x, y).map(|h| h.id.clone())
        };
        if ctx.hover != next {
            ctx.hover = next;
            true
        } else {
            false
        }
    });
    if changed {
        redraw(win);
    }
}

/// Show/hide the caption overlay (⌃⌥H and the tray menu's "显示 / 隐藏字幕").
/// Only a running backend has an overlay to toggle.
fn toggle_captions() {
    let running =
        with_ctx(|ctx| !ctx.exiting && matches!(ctx.snapshot.status, BackendStatus::Running));
    if running {
        let backend = with_ctx(|ctx| ctx.backend.clone());
        backend.toggle_visible();
    }
}

// ---------------------------------------------------------------------------
// Painting glue
// ---------------------------------------------------------------------------

/// Sync UI state and repaint the window content view. This is the mac equivalent of
/// `invalidate(hwnd)` + `WM_PAINT` (immediate rather than deferred, since the base window
/// presents from an in-memory bitmap).
fn redraw(win: &MacWindow) {
    let _ = sync_ui(win);
    let hand = CTX.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|ctx| ctx.hover.is_some())
            .unwrap_or(false)
    });
    win.set_hand_cursor(hand);
    let target = CTX.with(|cell| cell.borrow().as_ref().map(|ctx| ctx.target.clone()));
    let Some(target) = target else { return };
    // Nested run-loop ticks (NSOpenPanel / NSAlert modal loops) could have a paint in
    // flight; skipping is harmless there and avoids a second mutable borrow.
    let Ok(mut tgt) = target.try_borrow_mut() else {
        return;
    };
    // Size/scale changes rebuild the backing bitmap (idempotent when unchanged).
    win.resize_target(&mut tgt);
    let drawn = CTX.with(|cell| {
        let borrow = cell.borrow();
        let Some(ctx) = borrow.as_ref() else {
            return false;
        };
        draw_ui::draw_frame(&tgt, ctx);
        true
    });
    if drawn {
        win.present(&tgt);
    }
}

fn publish(ctx: &AppCtx) {
    let Ok(mut st) = ctx.shared.lock() else {
        return;
    };
    let snap = &ctx.snapshot;
    let mut rect = [0i32; 4];
    let mut cw = ctx.client_w.max(0) as u32;
    let mut ch = ctx.client_h.max(0) as u32;
    let mut visible = false;
    if let Some(win) = ctx.window.as_ref() {
        let f = win.frame();
        let screen = mac_window::main_screen_bounds();
        if screen.width > 0.0 && screen.height > 0.0 && f.width > 0.0 && f.height > 0.0 {
            let scale = ctx.scale as f64;
            // Cocoa screen coordinates: origin bottom-left, points. The QA snapshot uses
            // physical pixels with a top-left origin (same as Windows' GetWindowRect).
            let left = f.x * scale;
            let top = (screen.height - (f.y + f.height)) * scale;
            let right = (f.x + f.width) * scale;
            let bottom = (screen.height - f.y) * scale;
            rect = [
                left.round() as i32,
                top.round() as i32,
                right.round() as i32,
                bottom.round() as i32,
            ];
        }
        let (pw, ph) = win.content_px();
        cw = pw;
        ch = ph;
        visible = win.is_visible();
    }
    st.dpi_scale = ctx.scale;
    st.main_window_rect = rect;
    st.main_window_client = (cw, ch);
    st.main_window_hwnd = ctx.handle;
    st.status = snap.status.label().to_string();
    st.backend_url = snap.backend_url.clone();
    st.backend_pid = snap.backend_pid;
    // The public snapshot (and the dropdown indexing: option.0 = default,
    // option.i = devices[i]) starts with a synthetic "follow the system default" row.
    let mut devices = Vec::with_capacity(snap.devices.len() + 1);
    devices.push(Device {
        id: String::new(),
        name: DEFAULT_DEVICE_LABEL.to_string(),
        is_default: true,
    });
    devices.extend(snap.devices.iter().cloned());
    st.devices = devices;
    st.devices_loading = snap.devices_loading;
    // The default selection is published as the empty string, not null.
    st.selected_device = Some(snap.selected_device.clone().unwrap_or_default());
    st.selected_device_name = snap.selected_device_name.clone();
    st.config = serde_json::to_value(&ctx.config).unwrap_or(serde_json::Value::Null);
    st.last_error = effective_error(ctx);
    st.hits = ctx.hits.clone();
    st.resources_loaded = snap.resources_loaded;
    st.resources_total = snap.resources_total;
    st.packets_sent = snap.packets_sent;
    st.worker = snap.worker.clone();
    st.worker_detail = snap.worker_detail.clone();
    st.generation = snap.generation;
    st.updated_ms = test_api::now_ms();
    // 0.6.0 tray state (extras for QA; existing fields are unchanged).
    st.main_window_visible = visible;
    st.tray_installed = ctx.tray_installed;
}

fn sync_ui(win: &MacWindow) -> bool {
    let scale = win.scale();
    let (cw, ch) = win.content_px();
    let (cw, ch) = (cw as i32, ch as i32);
    CTX.with(|cell| {
        let mut borrow = cell.borrow_mut();
        let Some(ctx) = borrow.as_mut() else {
            return false;
        };
        let mut changed = false;
        if (scale - ctx.scale).abs() > 1e-4 {
            ctx.scale = scale;
            changed = true;
        }
        if cw > 0 && ch > 0 && (cw != ctx.client_w || ch != ctx.client_h) {
            ctx.client_w = cw;
            ctx.client_h = ch;
            changed = true;
        }

        // A device menu can only stay open while devices can be chosen.
        let device_enabled = matches!(
            ctx.snapshot.status,
            BackendStatus::Idle | BackendStatus::Error(_)
        ) && !ctx.exiting;
        if ctx.drop_open && !device_enabled {
            ctx.drop_open = false;
            ctx.drop_scroll = 0;
            if ctx
                .hover
                .as_deref()
                .map(|h| h.starts_with("main.device.option."))
                .unwrap_or(false)
            {
                ctx.hover = None;
            }
        }
        let max_scroll = ctx
            .snapshot
            .devices
            .len()
            .saturating_sub(theme::DEVICE_VISIBLE_ROWS);
        if ctx.drop_scroll > max_scroll {
            ctx.drop_scroll = max_scroll;
        }

        ctx.hits = build_hits(ctx);
        let fp = fingerprint(ctx);
        if fp != ctx.last_fp {
            ctx.last_fp = fp;
            changed = true;
        }
        publish(ctx);
        changed
    })
}

// ---------------------------------------------------------------------------
// Interaction
// ---------------------------------------------------------------------------

fn minimize_main_window(win: &MacWindow) {
    // The base window is an NSWindow with NSWindowStyleMaskBorderless, which does not
    // include Miniaturizable; `-[NSWindow miniaturize:]` is documented to do nothing
    // without it. Add the flag on the live NSWindow (the window that received the click
    // is the key window) before asking the base to miniaturize. The window stays
    // borderless — no titlebar flag is added and its size/position are untouched.
    if let Some(mtm) = MainThreadMarker::new() {
        let app = NSApplication::sharedApplication(mtm);
        let target = app.keyWindow().or_else(|| app.mainWindow());
        if let Some(w) = target {
            let mask = w.styleMask();
            if !mask.contains(NSWindowStyleMask::Miniaturizable) {
                w.setStyleMask(mask | NSWindowStyleMask::Miniaturizable);
            }
        }
    }
    win.miniaturize();
}

fn start_drag(win: &MacWindow) {
    with_ctx(|ctx| {
        ctx.hover = None;
    });
    win.begin_window_drag();
    redraw(win);
}

fn choose_resource_dir(win: &MacWindow) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let Some(dir) = folder_picker::pick_folder(
        win,
        "选择识别资源目录（GameSub，包含 .distribution/resources.json）",
    ) else {
        return;
    };
    match resources::inspect_dir(&dir) {
        Ok(info) => apply_resource_dir(win, info.root),
        Err(err) => {
            with_ctx(|ctx| {
                ctx.local_error = Some(format!("识别资源目录不可用：{err}"));
            });
            redraw(win);
        }
    }
}

/// Windows `MessageBoxW(MB_YESNO | MB_ICONQUESTION, "导入识别资源", …)` → NSAlert.
fn confirm_import_overwrite(dest: &Path) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str("导入识别资源"));
    alert.setInformativeText(&NSString::from_str(&format!(
        "将资源导入到：\n{}\n\nZIP 中的同名资源会覆盖已有文件，未选类别将保留。是否继续？",
        dest.display()
    )));
    alert.addButtonWithTitle(&NSString::from_str("继续导入"));
    alert.addButtonWithTitle(&NSString::from_str("取消"));
    alert.runModal() == NSAlertFirstButtonReturn
}

include!("../../resource_import.rs");

fn import_resource_zip(win: &MacWindow) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let Some(paths) = folder_picker::pick_archives(win) else {
        return;
    };
    let app_dir = with_ctx(|ctx| ctx.app_dir.clone());
    let dest = resources::default_resource_root(&app_dir);
    if dest.exists() && !confirm_import_overwrite(&dest) {
        return;
    }
    start_import(paths, dest);
    redraw(win);
}

/// 0.6.0: hide the main window to the notification area (the macOS menu-bar status item).
/// This is the only click that hides instead of exiting: the backend, the core and the
/// caption overlay keep running, the timer keeps polling, and the tray icon stays.
/// If the editor is open its unsaved draft is closed first (nothing is saved).
fn hide_to_tray(win: &MacWindow) {
    if with_ctx(|ctx| ctx.exiting) {
        return;
    }
    if editor::is_open() {
        editor::close();
    }
    with_ctx(|ctx| {
        ctx.editor_open = false;
        ctx.drop_open = false;
        ctx.drop_scroll = 0;
        ctx.hover = None;
    });
    win.hide();
    win.set_hand_cursor(false);
    redraw(win);
}

/// 0.6.0: bring the main window back from the tray (or from minimized) and make it the
/// foreground window. Shared by the tray "显示主窗口" item and [`tray_show_main_window`].
fn show_main_window(win: &MacWindow) {
    // SW_SHOWNORMAL + SW_RESTORE when iconic: on macOS deminiaturize restores a Dock-
    // minimized window; show_and_activate orders the window front and activates the app.
    win.deminiaturize();
    win.show_and_activate();
    redraw(win);
}

fn focus_main_window(win: &MacWindow) {
    // Windows: SetForegroundWindow(hwnd) after the editor closed. Don't un-hide the main
    // window if the user hid it (the editor is already closed when hiding to tray).
    if win.is_visible() {
        win.make_key();
        mac_window::activate_app();
    }
}

fn open_settings(win: &MacWindow) {
    let allowed = with_ctx(|ctx| {
        !ctx.exiting
            && ctx.pending_edit.is_none()
            && !matches!(
                ctx.snapshot.status,
                BackendStatus::Starting | BackendStatus::Stopping
            )
    });
    if !allowed {
        return;
    }
    if editor::is_open() {
        editor::focus();
        return;
    }
    let (cfg, categories_locked) = with_ctx(|ctx| {
        (
            ctx.config.clone(),
            matches!(
                ctx.snapshot.status,
                BackendStatus::Starting | BackendStatus::Running | BackendStatus::Stopping
            ),
        )
    });
    // macOS: the work area is in Cocoa screen points (what NSOpenPanel/editor layout
    // uses), and the editor's dpi_scale is the window's backing scale (1.0 or 2.0),
    // the mac analogue of Windows' GetDpiForSystem()/96.
    let work = win.work_area();
    let dpi_scale = win.scale();
    // 0.5.0: while a run is starting/running/stopping the category selection is locked
    // inside the editor (region geometry and linger stay editable); at rest the editor
    // can toggle the same four categories as the chips.
    match editor::open(cfg, work, dpi_scale, categories_locked) {
        Ok(()) => {
            with_ctx(|ctx| {
                ctx.editor_open = true;
            });
        }
        Err(e) => {
            with_ctx(|ctx| {
                ctx.editor_open = false;
                ctx.local_error = Some(format!("无法打开设置：{e}"));
            });
        }
    }
    redraw(win);
}

type MainWindow<'a> = &'a MacWindow;
fn refresh_settings(win: &MacWindow) {
    let _ = sync_ui(win);
    redraw(win);
}

fn on_timer(win: &MacWindow) {
    poll_resource_import(win);
    let (animating, post_destroy, need_focus, relaxed) = update_window(win);
    if relaxed {
        win.defer_tick(160);
    }
    if post_destroy {
        // Windows posts WM_APP_DESTROY so DestroyWindow runs later, outside this borrow.
        // On macOS the equivalent is terminating the app: applicationWillTerminate: runs
        // cleanup_on_terminate (tray/hotkeys/backend shutdown) and the loop ends.
        with_ctx(|ctx| ctx.exit_posted = true);
        finish_exit(win);
        return;
    }
    if need_focus {
        focus_main_window(win);
    }
    // 0.6.0: retry installing the tray icon while it is missing. At most once every 2 s.
    let tray_try = with_ctx(|ctx| {
        if ctx.tray_installed {
            return false;
        }
        match ctx.tray_last_try {
            Some(t) if t.elapsed() < Duration::from_secs(2) => false,
            _ => {
                ctx.tray_last_try = Some(Instant::now());
                true
            }
        }
    });
    if tray_try {
        let ok = tray::install_for_window(win);
        with_ctx(|ctx| ctx.tray_installed = ok);
    }
    let config_changed = poll_external_config();
    let changed = sync_ui(win);
    if changed || animating || config_changed {
        redraw(win);
    }
}

fn exit_from_click(_: &MacWindow) {
    request_exit();
}

fn reopen_editor(
    win: &MacWindow,
    cfg: config::Config,
    locked: bool,
) -> std::result::Result<(), String> {
    editor::open(cfg, win.work_area(), win.scale(), locked)
}

// Shared main-window model (ends with its test module, hence last).
include!("../../main_window_model.rs");
