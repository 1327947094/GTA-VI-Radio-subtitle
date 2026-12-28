//! VeyraSub — transparent visual region editor (macOS port of `src/gui/editor.rs`).
//!
//! A full-work-area, per-pixel translucent floating window that previews the
//! four subtitle regions (radio/talk, music, NPC, police) with their real style
//! (background colour/opacity, text colour/size, soft text shadow), offers
//! floating per-region toolbars (background / text / shadow popovers, font-size
//! stepper, shadow toggle, per-region "延迟消失" linger stepper, music-only
//! "显示歌词条数" stepper), eight resize handles, drag-to-move and a bottom
//! global bar (caption mode, overall opacity, appearance delay, recognition
//! categories, restore defaults, cancel, save).
//!
//! Public API (agreed with the main window / test API):
//! `open`, `is_open`, `close`, `take_outcome`, `snapshot_json`, `focus`,
//! [`EditorOutcome`]. The editor never writes config files and never talks to
//! the backend: "保存并关闭" sanitises the working copy, hides the window and
//! publishes `EditorOutcome::Saved(cfg)`; the main window persists it and
//! calls [`close`]. "取消" / Esc / ⌘W publish `Cancelled`.
//!
//! Geometry: config region x/y/width/height are logical (96-DPI) pixels
//! relative to the work-area top-left; the editor scales them by the
//! `dpi_scale` handed to [`open`] and draws in physical client pixels.
//! `snapshot_json()` hits are physical client pixels.
//!
//! macOS specifics (see also the module docs in `editor/gfx.rs`):
//! * The window is a borderless `MacWindow` covering the work area in points
//!   (`WindowOptions::borderless` + `with_frame_origin`, `WindowLevel::Floating`
//!   as the WS_EX_TOPMOST analogue, no hotkey polling, 50 ms timer).
//! * `mac_window` creates opaque windows; the editor switches its NSWindow to
//!   non-opaque with a clear background so the 60 % dark scrim and the rounded
//!   cards composite per pixel like the Windows layered window (WS_EX_LAYERED).
//! * Editor logic lives in a process-wide `Mutex<Slot>` (like Windows) so the
//!   HTTP test API thread can read `snapshot_json()` / `is_open()` /
//!   `take_outcome()`; the AppKit window + `Target` live in a thread-local on
//!   the main thread. Cross-thread `close()` / `focus()` requests are carried
//!   out on the next main-thread timer tick.
//! * `draw.rs` has no `IDWriteTextLayout` equivalent: multi-line preview text is
//!   laid out here (`gfx::Canvas::layout_with`, greedy wrapping + per-line
//!   `draw::draw_text`), single-line labels use `draw::truncate`+`draw_text`.
//! * Cursors: `NSCursor` (pointing hand / open hand / up-down / left-right /
//!   crosshair for corners — AppKit has no diagonal resize cursor).
//! * Numeric fields use KeyDown and SelectAll.


use crate::config::{CaptionMode, Config, RegionConfig, RegionKey, MAX_LYRIC_LINES, MIN_LYRIC_LINES};
use objc2::MainThreadMarker;
use serde_json::{json, Map, Value};
use std::cell::RefCell;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::draw::{self, Target};
use super::mac_window::{self, MacWindow, MouseButton, ScreenRect, UiEvent, WindowLevel, WindowOptions};
use super::theme::Color;

mod gfx;

const WIN_TITLE: &str = "VeyraSub · 布局与样式";
/// Main-thread timer interval: only used to carry out `close()` / `focus()`
/// requests posted from other threads (the Windows editor has no timer).
const TIMER_MS: u32 = 50;
/// Base of the synthetic, monotonically increasing `editor_hwnd` ids reported
/// by `snapshot_json()` (Windows reports a real HWND there).
const HWND_BASE: i64 = 0x5645_4400;
static NEXT_ID: AtomicI64 = AtomicI64::new(0);

// ---- design tokens (sRGB 0..1 triples, identical to Windows) ---------------
type Rgb = (f32, f32, f32);
const AMBER: Rgb = (1.0, 0.757, 0.353); // #FFC15A
const AMBER_HOVER: Rgb = (1.0, 0.824, 0.490); // #FFD27D
const AMBER_TEXT: Rgb = (1.0, 0.890, 0.690); // #FFE3B0
const TEXT1: Rgb = (0.957, 0.969, 0.988); // #F4F7FC
const TEXT2: Rgb = (0.659, 0.702, 0.780); // #A8B3C7
const TEXT3: Rgb = (0.498, 0.549, 0.635); // #7F8CA2
const DARK_INK: Rgb = (0.129, 0.082, 0.024); // #211506
const BAR_LABEL: Rgb = (0.561, 0.608, 0.690); // #8F9BB0

// ---- palettes (identical to the UX spec / mockup) --------------------------
const BG_PALETTE: [&str; 12] = [
    "#0B0E17", "#121826", "#1B2230", "#2C3442", "#3B2C24", "#47252A", "#3B2A4A", "#1F3B5C",
    "#143C38", "#1D3A2A", "#4A3719", "#5C5043",
];
const BG_NAMES: [&str; 12] = [
    "墨夜", "藏蓝", "岩灰", "铅灰", "暖棕", "酒红", "暮紫", "靛蓝", "松石", "墨绿", "琥珀棕", "棕灰",
];
const TEXT_PALETTE: [&str; 12] = [
    "#FFFFFF", "#FFE4A3", "#DDF4FF", "#FFC15A", "#FFD27D", "#FF9F6E", "#FF8B8B", "#FFB3D1",
    "#D7C4FF", "#A8BEFF", "#8FE3F2", "#9BE7B4",
];
const TEXT_NAMES: [&str; 12] = [
    "纯白", "奶油黄", "冰蓝", "琥珀", "浅金", "杏橙", "珊瑚", "樱粉", "薰衣草", "雾蓝", "天青", "薄荷",
];
const SHADOW_PALETTE: [&str; 12] = [
    "#000000", "#0B0E17", "#161A22", "#1F1A18", "#2A1D1D", "#241C2E", "#15263A", "#11302C",
    "#16291F", "#3A2A16", "#4B3622", "#2D2D2D",
];
const SHADOW_NAMES: [&str; 12] = [
    "纯黑", "墨夜", "炭黑", "暖黑", "暗红", "暗紫", "暗蓝", "暗青", "暗绿", "暗琥珀", "棕褐", "中性灰",
];

const MODES: [CaptionMode; 4] = [
    CaptionMode::Bilingual,
    CaptionMode::ZhOnly,
    CaptionMode::ZhPriority,
    CaptionMode::SourceOnly,
];

/// Per-region "延迟消失" (linger after the cue ends) stepper.
/// `linger_ms` is stored as whole milliseconds, stepped by 100 ms and shown as
/// seconds with one decimal (0.0 s … 60.0 s).
const LINGER_STEP_MS: i64 = 100;
const LINGER_MAX_MS: i64 = 60_000;
const LINGER_LABEL_W: f32 = 48.0;
const LINGER_W: f32 = 108.0;

/// Music-only "显示歌词条数" stepper (`lyric_lines`, 1..=7). Only drawn in the
/// music region's toolbar while that region is selected; hidden otherwise.
const LYRIC_LABEL_W: f32 = 72.0;
const LYRIC_VALUE_W: f32 = 36.0;
const LYRIC_STEP_W: f32 = 28.0;
const LYRIC_W: f32 = LYRIC_STEP_W * 2.0 + LYRIC_VALUE_W;

/// "识别类别" multi-select group (radio/music/npc/police), first row of the
/// bottom bar, in the free space between the subtitle and the right buttons.
const CAT_LABEL_W: f32 = 46.0;
const CAT_GAP: f32 = 8.0;
const CAT_CHIP_W: f32 = 42.0;
const CAT_CHIP_GAP: f32 = 5.0;
const CAT_CHIP_H: f32 = 28.0;
const CAT_GROUP_W: f32 = CAT_LABEL_W + CAT_GAP + 4.0 * CAT_CHIP_W + 3.0 * CAT_CHIP_GAP;
const CAT_HINT: &str = "停止识别后可切换模式和类别";

// ---- public API ------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum EditorOutcome {
    Saved(Config),
    Cancelled,
}

/// Open the editor for `cfg` over `work_area` (screen points, Cocoa bottom-left
/// origin, e.g. `MacWindow::work_area()` / `main_work_area()`). The window is
/// `work_area` points big; `dpi_scale` is physical pixels per point (the window's
/// backing scale, `MacWindow::scale()`). `categories_locked` is true while
/// recognition is active: the four "识别类别" toggles then show the current
/// selection but are disabled. If an unsubmitted editor is already open this is
/// a no-op (`Ok(())`). Must be called on the main thread.
pub fn open(
    cfg: Config,
    work_area: ScreenRect,
    dpi_scale: f32,
    categories_locked: bool,
) -> Result<(), String> {
    let Some(mtm) = MainThreadMarker::new() else {
        return Err("编辑器：必须在主线程打开".to_string());
    };
    let ww = work_area.width;
    let wh = work_area.height;
    if !ww.is_finite() || !wh.is_finite() || ww < 64.0 || wh < 64.0 || ww > 32000.0 || wh > 32000.0 {
        return Err("编辑器：工作区尺寸无效".to_string());
    }
    let scale = if dpi_scale.is_finite() && (0.25..=4.0).contains(&dpi_scale) { dpi_scale } else { 1.0 };

    // Already open: ignore. A submitted-but-not-yet-closed editor is replaced.
    {
        let mut slot = lock_slot();
        if slot.editor.as_ref().is_some_and(|e| e.open) {
            return Ok(());
        }
        slot.editor = None;
        slot.outcome = None;
        slot.close_req = false;
        slot.focus_req = false;
    }
    // Destroy a previously submitted editor window that is still hidden.
    destroy_ui();

    let lw = ww.round() as u32;
    let lh = wh.round() as u32;
    let opts = WindowOptions::borderless(lw, lh, WIN_TITLE)
        .with_timer_ms(TIMER_MS)
        .with_poll_hotkeys(false)
        .with_frame_origin(work_area.x, work_area.y)
        .with_level(WindowLevel::Floating);
    let Some(win) = MacWindow::new(mtm, opts) else {
        return Err("创建编辑器窗口失败".to_string());
    };
    // Let the desktop show through the per-pixel translucent surface.
    make_window_translucent(mtm);

    let (px_w, px_h) = win.content_px();
    let cw = if px_w > 0 { px_w as f32 } else { (ww * scale as f64) as f32 };
    let ch = if px_h > 0 { px_h as f32 } else { (wh * scale as f64) as f32 };
    let target = Target::from_pixels(cw.round().max(1.0) as u32, ch.round().max(1.0) as u32, scale);

    let mut draft = cfg;
    draft.sanitize();
    clamp_all_geometry(&mut draft, cw / scale, ch / scale);

    let id = HWND_BASE.wrapping_add(NEXT_ID.fetch_add(1, Ordering::Relaxed));
    let editor = Editor {
        id,
        draft,
        cw,
        ch,
        scale,
        selected: RegionKey::Talk,
        popover: None,
        drag: None,
        hover: None,
        input: None,
        folded: false,
        cursor: CursorKind::Arrow,
        name_w: measure_name_widths(scale),
        open: true,
        categories_locked,
        rect_px: frame_rect_px(win.frame(), scale),
    };

    // First frame before the window is shown (no white flash).
    {
        let mut slot = lock_slot();
        slot.outcome = None;
        slot.editor = Some(editor);
        if let Some(ed) = slot.editor.as_ref() {
            gfx::draw_editor(&target, ed);
        }
    }
    win.present(&target);
    UI.with(|cell| {
        *cell.borrow_mut() = Some(UiState { id, win: win.clone(), target });
    });
    win.set_handler(move |w, ev| on_event(id, w, ev));
    win.show_and_activate();
    Ok(())
}

/// True while the editor window is open and has not submitted a result yet.
pub fn is_open() -> bool {
    let Some(m) = STATE.get() else { return false };
    match m.try_lock() {
        Ok(slot) => slot.editor.as_ref().is_some_and(|e| e.open),
        // A poisoned lock still holds valid state; read it rather than
        // reporting a phantom open editor.
        Err(std::sync::TryLockError::Poisoned(p)) => {
            p.into_inner().editor.as_ref().is_some_and(|e| e.open)
        }
        // Lock is momentarily held (e.g. the UI thread is mid-dispatch):
        // the editor exists and is open.
        Err(std::sync::TryLockError::WouldBlock) => true,
    }
}

/// Destroy the editor window and clear all state (including a pending outcome).
/// Safe from any thread; off the main thread the AppKit window is torn down on
/// the next main-thread timer tick (state is cleared immediately).
pub fn close() {
    let on_main = MainThreadMarker::new().is_some();
    {
        let mut slot = lock_slot();
        slot.editor = None;
        slot.outcome = None;
        slot.focus_req = false;
        slot.close_req = !on_main;
    }
    if on_main {
        destroy_ui();
    }
}

/// Take the pending result, if any (Saved carries the sanitised working copy).
pub fn take_outcome() -> Option<EditorOutcome> {
    lock_slot().outcome.take()
}

/// Bring the (already open) editor back to the foreground and give it focus.
/// Safe from any thread; off the main thread the request is handled on the next
/// timer tick.
pub fn focus() {
    if MainThreadMarker::new().is_none() {
        lock_slot().focus_req = true;
        return;
    }
    let open_id = {
        let slot = lock_slot();
        slot.editor.as_ref().filter(|e| e.open).map(|e| e.id)
    };
    let Some(id) = open_id else { return };
    let win = UI.with(|cell| cell.borrow().as_ref().filter(|u| u.id == id).map(|u| u.win.clone()));
    if let Some(win) = win {
        win.show_and_activate();
    }
}

/// JSON snapshot for the main window's test API (`/api/gui-state`), in physical
/// pixels like Windows. Returns `None` when no editor is open or after it has
/// submitted its outcome.
pub fn snapshot_json() -> Option<Value> {
    let slot = lock_slot();
    let ed = slot.editor.as_ref()?;
    if !ed.open {
        return None;
    }
    Some(snapshot(ed))
}

// ---- macOS window plumbing -------------------------------------------------

struct UiState {
    id: i64,
    win: MacWindow,
    target: Target,
}

thread_local! {
    /// Main-thread-only AppKit objects of the current editor window.
    static UI: RefCell<Option<UiState>> = const { RefCell::new(None) };
}

struct Editor {
    /// Synthetic window id (reported as `editor_hwnd`; no HWND on macOS).
    id: i64,
    draft: Config,
    /// Physical client size (px).
    cw: f32,
    ch: f32,
    /// Physical pixels per logical (96-DPI) pixel.
    scale: f32,
    selected: RegionKey,
    popover: Option<PopoverState>,
    drag: Option<DragState>,
    hover: Option<String>,
    input: Option<NumberEdit>,
    folded: bool,
    cursor: CursorKind,
    /// Measured widths (physical px) of the four toolbar name texts.
    name_w: [f32; 4],
    open: bool,
    /// Recognition is running: the category toggles show their state but
    /// cannot be changed.
    categories_locked: bool,
    /// Window frame in physical "screen px" (top-left origin, y down, primary
    /// screen top-left = 0,0) for `window_rect` / `editor_rect`.
    rect_px: [i64; 4],
}

struct Slot {
    editor: Option<Editor>,
    outcome: Option<EditorOutcome>,
    /// Off-thread `close()` / teardown request for the main-thread timer.
    close_req: bool,
    /// Off-thread `focus()` request.
    focus_req: bool,
}

static STATE: OnceLock<Mutex<Slot>> = OnceLock::new();

fn slot() -> &'static Mutex<Slot> {
    STATE.get_or_init(|| {
        Mutex::new(Slot { editor: None, outcome: None, close_req: false, focus_req: false })
    })
}

fn lock_slot() -> MutexGuard<'static, Slot> {
    slot().lock().unwrap_or_else(|e| e.into_inner())
}

/// Switch our freshly created editor NSWindow to non-opaque with a clear
/// background so alpha in the presented bitmap composites over the desktop
/// (the base `MacWindow` creates opaque windows for the solid main window).
fn make_window_translucent(mtm: MainThreadMarker) {
    use objc2_app_kit::{NSApplication, NSColor};
    let app = NSApplication::sharedApplication(mtm);
    let windows = app.windows();
    for w in windows.iter() {
        if w.title().to_string() == WIN_TITLE {
            w.setOpaque(false);
            w.setBackgroundColor(Some(&NSColor::clearColor()));
            w.setHasShadow(false);
            w.setHidesOnDeactivate(false);
        }
    }
}

fn destroy_ui() {
    UI.with(|cell| {
        let ui = cell.borrow_mut().take();
        if let Some(ui) = ui {
            ui.win.clear_handler();
            ui.win.close();
        }
    });
}

/// Window frame (Cocoa points, bottom-left origin) → physical top-left-origin
/// screen pixels relative to the primary display's top-left.
fn frame_rect_px(frame: ScreenRect, scale: f32) -> [i64; 4] {
    let sb = mac_window::main_screen_bounds();
    let left = frame.x - sb.x;
    let top = (sb.y + sb.height) - (frame.y + frame.height);
    let s = scale as f64;
    let px = |v: f64| (v * s).round() as i64;
    [px(left), px(top), px(left + frame.width), px(top + frame.height)]
}

/// Repaint into the thread-local target and present it. Never called while the
/// state lock is held.
fn repaint(id: i64, win: &MacWindow) -> bool {
    UI.with(|cell| {
        let ui = cell.borrow();
        let Some(ui) = ui.as_ref() else { return false };
        if ui.id != id {
            return false;
        }
        {
            let slot = lock_slot();
            let Some(ed) = slot.editor.as_ref() else { return false };
            if !ed.open || ed.id != id {
                return false;
            }
            gfx::draw_editor(&ui.target, ed);
        }
        win.present(&ui.target)
    })
}

fn refresh_rect(id: i64, win: &MacWindow) {
    let f = win.frame();
    let mut slot = lock_slot();
    if let Some(ed) = slot.editor.as_mut() {
        if ed.id == id {
            ed.rect_px = frame_rect_px(f, ed.scale);
        }
    }
}

fn hide_submitted(id: i64, win: &MacWindow) {
    // The submitted window stays alive but hidden until close() / next open(),
    // like the Windows editor after ShowWindow(SW_HIDE).
    let same = UI.with(|cell| cell.borrow().as_ref().is_some_and(|u| u.id == id));
    if same {
        win.hide();
    }
}

/// The editor's own event handler (replaces the Windows window procedure).
fn on_event(id: i64, win: &MacWindow, ev: UiEvent) {
    match ev {
        UiEvent::Tick => on_tick(id),
        UiEvent::MouseDown { button: MouseButton::Left, x, y, .. } => {
            let (finished, cursor) = {
                let mut slot = lock_slot();
                let Some(ed) = slot.editor.as_mut() else { return };
                if !ed.open || ed.id != id {
                    return;
                }
                ed.rect_px = frame_rect_px(win.frame(), ed.scale);
                let out = on_mouse_down(ed, x, y);
                if let Some(o) = out {
                    let cur = ed.cursor;
                    slot.outcome = Some(o);
                    (true, cur)
                } else {
                    // Like Windows: after the click action, refresh cursor and
                    // hover from the (new) state under the pointer; disabled
                    // controls never count as hovered.
                    let hit = hit_test(ed, x, y);
                    ed.hover = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                    let cur = set_cursor_for(ed, hit.as_ref());
                    (false, cur)
                }
            };
            apply_cursor(cursor);
            if finished {
                hide_submitted(id, win);
            } else {
                repaint(id, win);
            }
        }
        UiEvent::MouseMove { x, y } => {
            let (changed, cursor) = {
                let mut slot = lock_slot();
                let Some(ed) = slot.editor.as_mut() else { return };
                if !ed.open || ed.id != id {
                    return;
                }
                if ed.drag.is_some() {
                    // A plain move means no button is down: the gesture ended
                    // without a mouse-up inside the view (Windows: no MK_LBUTTON).
                    end_drag(ed);
                    let cur = set_cursor_for(ed, hit_test(ed, x, y).as_ref());
                    (true, cur)
                } else {
                    let hit = hit_test(ed, x, y);
                    let new_hover = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                    let mut repaint = false;
                    if new_hover != ed.hover {
                        ed.hover = new_hover;
                        repaint = true;
                    }
                    let cur = set_cursor_for(ed, hit.as_ref());
                    (repaint, cur)
                }
            };
            apply_cursor(cursor);
            if changed {
                repaint(id, win);
            }
        }
        UiEvent::MouseDrag { button: MouseButton::Left, x, y, .. } => {
            let (changed, cursor) = {
                let mut slot = lock_slot();
                let Some(ed) = slot.editor.as_mut() else { return };
                if !ed.open || ed.id != id {
                    return;
                }
                if ed.drag.is_some() {
                    // Dragging: only move/resize the grabbed region (Windows
                    // WM_MOUSEMOVE with MK_LBUTTON leaves hover/cursor alone).
                    let moved = update_drag(ed, x, y);
                    (moved, ed.cursor)
                } else {
                    let hit = hit_test(ed, x, y);
                    let new_hover = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                    let mut repaint = false;
                    if new_hover != ed.hover {
                        ed.hover = new_hover;
                        repaint = true;
                    }
                    let cur = set_cursor_for(ed, hit.as_ref());
                    (repaint, cur)
                }
            };
            apply_cursor(cursor);
            if changed {
                repaint(id, win);
            }
        }
        UiEvent::MouseUp { button: MouseButton::Left, x, y, .. } => {
            let (changed, cursor) = {
                let mut slot = lock_slot();
                let Some(ed) = slot.editor.as_mut() else { return };
                if !ed.open || ed.id != id {
                    return;
                }
                if end_drag(ed) {
                    let hit = hit_test(ed, x, y);
                    ed.hover = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                    let cur = set_cursor_for(ed, hit.as_ref());
                    (true, cur)
                } else {
                    (false, ed.cursor)
                }
            };
            if changed {
                apply_cursor(cursor);
                repaint(id, win);
            }
        }
        UiEvent::MouseLeave => {
            let (changed, cursor, dragging) = {
                let mut slot = lock_slot();
                let Some(ed) = slot.editor.as_mut() else { return };
                if !ed.open || ed.id != id {
                    return;
                }
                if ed.drag.is_some() {
                    (false, ed.cursor, true)
                } else {
                    let had = ed.hover.take().is_some();
                    ed.cursor = CursorKind::Arrow;
                    (had, CursorKind::Arrow, false)
                }
            };
            if !dragging {
                apply_cursor(cursor);
            }
            if changed {
                repaint(id, win);
            }
        }
        UiEvent::KeyDown { key_code, chars, .. } => {
            let key = match key_code {
                53 => Some('\u{1b}'), 36 | 76 => Some('\r'), 48 => Some('\t'),
                51 | 117 => Some('\u{8}'), _ => chars.chars().next(),
            };
            if let Some(c) = key {
                let keep = {
                    let mut slot = lock_slot();
                    let Some(ed) = slot.editor.as_mut().filter(|ed| ed.open && ed.id == id) else { return };
                    editor_key(ed, c)
                };
                if keep { repaint(id, win); } else { finish_from_event(id, win, false); }
            }
        }
        UiEvent::SelectAll => {
            if let Some(ed) = lock_slot().editor.as_mut().filter(|ed| ed.open && ed.id == id) {
                editor_key(ed, '\u{1}');
            }
            repaint(id, win);
        }
        UiEvent::CloseRequested => {
            // ⌘W / close button: same as Windows WM_CLOSE → Cancelled.
            finish_from_event(id, win, false);
        }
        UiEvent::Closed => {
            // Closed underneath us (not via close()): drop the state.
            let mut slot = lock_slot();
            if slot.editor.as_ref().is_some_and(|e| e.id == id) {
                slot.editor = None;
                slot.outcome = None;
            }
        }
        UiEvent::Resize { scale: new_scale, .. } => on_resize(id, win, new_scale),
        // Not used by the editor: Copy/Cut/Paste,
        // Scroll (Windows ignores WM_MOUSEWHEEL), FocusChanged (WM_ACTIVATE is
        // not handled), Hotkey (poll_hotkeys = false), Tray (main window only).
        _ => {}
    }
}

fn finish_from_event(id: i64, win: &MacWindow, save: bool) {
    let done = {
        let mut slot = lock_slot();
        match slot.editor.as_mut() {
            Some(ed) if ed.open && ed.id == id => {
                let out = finish(ed, save);
                slot.outcome = Some(out);
                true
            }
            _ => false,
        }
    };
    if done {
        hide_submitted(id, win);
    }
}

fn on_tick(id: i64) {
    let (close, focus) = {
        let mut slot = lock_slot();
        let close = std::mem::take(&mut slot.close_req);
        let focus = std::mem::take(&mut slot.focus_req);
        (close, focus)
    };
    if close {
        let mut slot = lock_slot();
        slot.editor = None;
        slot.outcome = None;
        drop(slot);
        destroy_ui();
        return;
    }
    if focus {
        let open = lock_slot().editor.as_ref().is_some_and(|e| e.open && e.id == id);
        if open {
            let win = UI.with(|cell| {
                cell.borrow().as_ref().filter(|u| u.id == id).map(|u| u.win.clone())
            });
            if let Some(win) = win {
                win.show_and_activate();
            }
        }
    }
    // Keep the reported window rect fresh (window server can move the frame).
    let f = UI.with(|cell| cell.borrow().as_ref().filter(|u| u.id == id).map(|u| u.win.frame()));
    if let Some(f) = f {
        let mut slot = lock_slot();
        if let Some(ed) = slot.editor.as_mut() {
            if ed.id == id {
                ed.rect_px = frame_rect_px(f, ed.scale);
            }
        }
    }
}

fn on_resize(id: i64, win: &MacWindow, ev_scale: f32) {
    let changed = UI.with(|cell| {
        let mut cell = cell.borrow_mut();
        let Some(ui) = cell.as_mut() else { return false };
        if ui.id != id {
            return false;
        }
        ui.win.resize_target(&mut ui.target)
    });
    let (new_scale, px_w, px_h) = UI.with(|cell| {
        let cell = cell.borrow();
        match cell.as_ref().filter(|u| u.id == id) {
            Some(ui) => (ui.target.scale(), ui.target.width_px(), ui.target.height_px()),
            None => (ev_scale, 0, 0),
        }
    });
    {
        let mut slot = lock_slot();
        if let Some(ed) = slot.editor.as_mut() {
            if ed.id == id {
                let sc = if new_scale.is_finite() && new_scale > 0.0 { new_scale } else { ed.scale };
                if (sc - ed.scale).abs() > 0.001 {
                    ed.scale = sc;
                    ed.name_w = measure_name_widths(sc);
                }
                if px_w > 0 && px_h > 0 {
                    ed.cw = px_w as f32;
                    ed.ch = px_h as f32;
                }
                ed.rect_px = frame_rect_px(win.frame(), ed.scale);
            }
        }
    }
    if changed {
        repaint(id, win);
    }
}

// ---- state -----------------------------------------------------------------

include!("../../editor_model.rs");
fn col(rgb: Rgb, alpha: f32) -> Color {
    Color { r: rgb.0, g: rgb.1, b: rgb.2, a: alpha.clamp(0.0, 1.0) }
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> Color {
    Color { r, g, b, a: a.clamp(0.0, 1.0) }
}

fn hexc(hex: &str, alpha: f32) -> Color {
    let rgb = parse_hex(hex).unwrap_or((1.0, 1.0, 1.0));
    col(rgb, alpha)
}

fn accent_rgb(k: RegionKey) -> Rgb {
    match k {
        RegionKey::Talk => (1.0, 0.757, 0.353),   // #FFC15A
        RegionKey::Music => (1.0, 0.624, 0.431),  // #FF9F6E
        RegionKey::Npc => (0.616, 0.718, 1.0),    // #9DB7FF
        RegionKey::Police => (1.0, 0.549, 0.502), // #FF8C80 — warm red
    }
}

fn name_text_rgb(k: RegionKey) -> Rgb {
    match k {
        RegionKey::Talk => (1.0, 0.890, 0.690),   // #FFE3B0
        RegionKey::Music => (1.0, 0.843, 0.753),  // #FFD7C0
        RegionKey::Npc => (0.855, 0.890, 1.0),    // #DAE3FF
        RegionKey::Police => (1.0, 0.867, 0.824), // #FFDDD2
    }
}

/// Toolbar name pill text (drawing).
fn toolbar_name(k: RegionKey) -> &'static str {
    match k {
        RegionKey::Talk => "电台",
        RegionKey::Music => "音乐",
        RegionKey::Npc => "NPC",
        RegionKey::Police => "警察",
    }
}

/// Semantic pill inside the preview card.
fn semantic_label(k: RegionKey) -> &'static str {
    toolbar_name(k)
}

// ---- text width measurement used by the layout (no drawing) ----------------

fn measure_name_widths(scale: f32) -> [f32; 4] {
    let size = (11.5 * scale).max(1.0);
    let mut out = [0.0f32; 4];
    for k in RegionKey::ALL {
        let name = toolbar_name(k);
        let w = draw::measure(name, draw::bold(size));
        out[k.index()] = if w.is_finite() && w > 0.0 {
            w
        } else {
            name.chars().count() as f32 * size * 0.9
        };
    }
    out
}

fn finish(ed: &mut Editor, save: bool) -> EditorOutcome {
    ed.open = false;
    ed.drag = None;
    ed.popover = None;
    ed.hover = None;
    if save {
        let wl = ed.cw / ed.scale;
        let hl = ed.ch / ed.scale;
        clamp_all_geometry(&mut ed.draft, wl, hl);
        ed.draft.sanitize();
        EditorOutcome::Saved(ed.draft.clone())
    } else {
        EditorOutcome::Cancelled
    }
}

// ---- cursor helpers --------------------------------------------------------

/// Apply an editor cursor. AppKit has no diagonal resize cursor, so the two
/// corner diagonals use the crosshair (closest neutral resize-handle pointer).
/// `resizeUpDownCursor` / `resizeLeftRightCursor` are soft-deprecated on
/// macOS 15 in favour of the frame-resize API; they still work for a custom
/// hit-tested redraw window, so keep them for the axis handles.
#[allow(deprecated)]
fn apply_cursor(kind: CursorKind) {
    use objc2_app_kit::NSCursor;
    let cursor = match kind {
        CursorKind::Arrow => NSCursor::arrowCursor(),
        CursorKind::Hand => NSCursor::pointingHandCursor(),
        CursorKind::SizeAll => NSCursor::openHandCursor(),
        CursorKind::SizeNS => NSCursor::resizeUpDownCursor(),
        CursorKind::SizeWE => NSCursor::resizeLeftRightCursor(),
        CursorKind::SizeNWSE | CursorKind::SizeNESW => NSCursor::crosshairCursor(),
    };
    cursor.set();
}

fn cursor_for_hit(ed: &Editor, hit: Option<&Hit>) -> CursorKind {
    match hit.map(|h| &h.act) {
        Some(Act::Move(k)) => {
            if *k == ed.selected {
                CursorKind::SizeAll
            } else {
                CursorKind::Hand
            }
        }
        Some(Act::Resize(_, d)) => match (d.dx(), d.dy()) {
            (-1, -1) | (1, 1) => CursorKind::SizeNWSE,
            (1, -1) | (-1, 1) => CursorKind::SizeNESW,
            (0, _) => CursorKind::SizeNS,
            _ => CursorKind::SizeWE,
        },
        Some(Act::Toolbar(..)) | Some(Act::Pop(..)) | Some(Act::Bottom(_)) => CursorKind::Arrow,
        // Windows: buttons keep the arrow cursor.
        None => CursorKind::Arrow,
    }
}

/// Stores the cursor for the hit in `ed.cursor`; the actual `NSCursor::set` is
/// called by the event handler *after* the state lock has been dropped.
fn set_cursor_for(ed: &mut Editor, hit: Option<&Hit>) -> CursorKind {
    let c = cursor_for_hit(ed, hit);
    ed.cursor = c;
    c
}

// ---- snapshot --------------------------------------------------------------

fn num(v: f32) -> Value {
    json!(((v as f64) * 100.0).round() / 100.0)
}

fn hit_json(h: &Hit) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), json!(h.id));
    m.insert("window".into(), json!("editor"));
    m.insert("x".into(), num(h.rect.x));
    m.insert("y".into(), num(h.rect.y));
    m.insert("w".into(), num(h.rect.w));
    m.insert("h".into(), num(h.rect.h));
    if let Some(l) = &h.label {
        m.insert("label".into(), json!(l));
    }
    m.insert("kind".into(), json!(h.kind));
    if let Some(k) = h.region {
        m.insert("region".into(), json!(k.key()));
    }
    if let Some(c) = &h.color {
        m.insert("color".into(), json!(c));
    }
    if let Some(on) = h.on {
        m.insert("on".into(), json!(on));
    }
    if let Some(v) = &h.value {
        m.insert("value".into(), json!(v));
    }
    if h.disabled {
        m.insert("disabled".into(), json!(true));
    }
    Value::Object(m)
}

fn snapshot(ed: &Editor) -> Value {
    let [l, t, r, b] = ed.rect_px;
    let hits: Vec<Value> = build_hits(ed).iter().map(hit_json).collect();
    let draft = clean_json_numbers(serde_json::to_value(&ed.draft).unwrap_or(Value::Null));
    json!({
        "window_rect": [l, t, r, b],
        "editor_rect": [l, t, r, b],
        "client": [ed.cw.round() as i64, ed.ch.round() as i64],
        "draft": draft,
        "hits": hits,
        "popover": ed.popover.map(|p| p.kind.id()),
        "selected": ed.selected.key(),
        "editor_hwnd": ed.id,
        "open": true,
    })
}

/// `serde_json` widens `f32` fields to `f64`, which turns 0.81 into
/// 0.8100000023…; present tidy decimals to API consumers (integer fields and
/// the real `Config`/`draft` values stay untouched).
fn clean_json_numbers(v: Value) -> Value {
    match v {
        Value::Number(n) => {
            if n.is_i64() || n.is_u64() {
                return Value::Number(n);
            }
            match n.as_f64() {
                Some(x) => {
                    let r = (x * 10_000.0).round() / 10_000.0;
                    serde_json::Number::from_f64(r).map(Value::Number).unwrap_or(Value::Null)
                }
                None => Value::Number(n),
            }
        }
        Value::Array(a) => Value::Array(a.into_iter().map(clean_json_numbers).collect()),
        Value::Object(m) => {
            Value::Object(m.into_iter().map(|(k, v)| (k, clean_json_numbers(v))).collect())
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    // Pure geometry / hit-logic regression tests mirrored from the Windows
    // editor test module (run on macOS hosts with `cargo test`).
    use super::*;

    fn test_editor(scale: f32, cw: f32, ch: f32) -> Editor {
        let mut draft = Config::default();
        clamp_all_geometry(&mut draft, cw / scale, ch / scale);
        Editor {
            id: 1,
            draft,
            cw,
            ch,
            scale,
            selected: RegionKey::Talk,
            popover: None,
            drag: None,
            hover: None,
            input: None,
            folded: false,
            cursor: CursorKind::Arrow,
            name_w: measure_name_widths(scale),
            open: true,
            categories_locked: false,
            rect_px: [0, 0, cw as i64, ch as i64],
        }
    }

    #[test]
    fn clamp_geometry_keeps_regions_inside() {
        let mut cfg = Config::default();
        cfg.region_mut(RegionKey::Talk).x = 9999.0;
        cfg.region_mut(RegionKey::Talk).width = 5000.0;
        clamp_all_geometry(&mut cfg, 1280.0, 720.0);
        let rc = cfg.region(RegionKey::Talk);
        assert_eq!((rc.x, rc.width), (0.0, 1280.0));
        assert!(rc.y + rc.height <= 720.0);
    }

    #[test]
    fn drag_move_and_resize_clamp() {
        let (x, y, w, h) = drag_geometry(DragMode::Move, 48.0, 500.0, 1270.0, 200.0, 500.0, 500.0, 1280.0, 720.0);
        assert_eq!((x, y, w, h), (10.0, 520.0, 1270.0, 200.0));
        let (x, y, w, h) = drag_geometry(DragMode::Resize(Dir::Nw), 100.0, 100.0, 300.0, 200.0, -1000.0, -1000.0, 1280.0, 720.0);
        assert_eq!((x, y, w, h), (0.0, 0.0, 400.0, 300.0));
        let (x, _, _, _) = drag_geometry(DragMode::Resize(Dir::E), 100.0, 100.0, 300.0, 200.0, -500.0, 0.0, 1280.0, 720.0);
        assert_eq!(x, 100.0);
        let (_, _, w, h) = drag_geometry(DragMode::Resize(Dir::E), 100.0, 100.0, 300.0, 200.0, -500.0, 0.0, 1280.0, 720.0);
        assert_eq!((w, h), (200.0, 200.0));
    }

    #[test]
    fn stepper_ranges() {
        assert_eq!(linger_text(1000), "1.0 s");
        assert_eq!(linger_stepped(0, -1), 0);
        assert_eq!(linger_stepped(60000, 1), 60000);
        assert_eq!(lyric_text(3), "3 条");
        assert_eq!(lyric_stepped(1, -1), 1);
        assert_eq!(lyric_stepped(7, 1), 7);
        assert!((stepped(Field::BgOpacity, 0.76, 1) - 0.81).abs() < 1e-4);
        assert!((stepped(Field::BgOpacity, 0.02, -1) - 0.0).abs() < 1e-4);
        assert!((stepped(Field::ShOffX, 1.5, 1) - 2.0).abs() < 1e-4);
        assert!((stepped(Field::ShBlur, 2.0, 1) - 3.0).abs() < 1e-4);
        assert_eq!(field_value_text(Field::BgOpacity, &RegionConfig::default()), "76%");
        assert_eq!(field_value_text(Field::ShBlur, &RegionConfig::default()), "2 px");
        assert_eq!(field_value_text(Field::ShOffX, &RegionConfig::default()), "1.5 px");
    }

    #[test]
    fn toolbar_width_and_hits() {
        let ed = test_editor(1.0, 1280.0, 720.0);
        let tg = toolbar_geom(&ed, RegionKey::Talk);
        // 16 pad + (32 icon + name) + bg 62 + text 62 + font 112 + shadow 78
        // + more 56 + linger label 48 + linger 108, with the 9/6/4 gaps.
        let base_w = 16.0
            + 32.0
            + ed.name_w[0]
            + 9.0
            + 62.0
            + 6.0
            + 62.0
            + 9.0
            + 112.0
            + 9.0
            + 78.0
            + 6.0
            + 56.0
            + 9.0
            + LINGER_LABEL_W
            + 4.0
            + LINGER_W;
        assert!((tg.rect.w - base_w).abs() < 0.01);
        assert!(!ed.name_w[0].is_nan() && ed.name_w[0] > 0.0);
        // talk at y=500 >= 104: toolbar sits 58 logical px above the region.
        assert_eq!(tg.rect.y, 442.0);
        // music selected shows the lyrics stepper; other selections do not.
        let mut ed2 = test_editor(1.0, 1280.0, 720.0);
        ed2.selected = RegionKey::Music;
        let tgm = toolbar_geom(&ed2, RegionKey::Music);
        let lyrics_extra = 9.0 + LYRIC_LABEL_W + 4.0 + LYRIC_W;
        assert!((tgm.rect.w - (tg.rect.w + lyrics_extra)).abs() < 0.01);
        assert!(build_hits(&ed2).iter().any(|h| h.id == "toolbar.music.lyrics.plus"));
        assert!(!build_hits(&ed2).iter().any(|h| h.id == "toolbar.talk.lyrics.plus"));
    }

    #[test]
    fn hit_priority_popover_modal_and_bottom_bar() {
        let mut ed = test_editor(1.0, 1280.0, 720.0);
        let tg = toolbar_geom(&ed, RegionKey::Talk);
        let h = hit_test(&ed, tg.bg.cx(), tg.bg.cy()).unwrap();
        assert_eq!(h.id, "toolbar.talk.bg");
        assert!(dispatch(&mut ed, &h.act).is_none());
        assert!(ed.popover.is_some());
        // Clicks inside the popover outside controls hit nothing.
        let pg = pop_geom(&ed).unwrap();
        assert!(hit_test(&ed, pg.rect.x + 2.0, pg.rect.y + 2.0).is_none());
        // Clicking a swatch changes the background colour.
        let sw = hit_test(&ed, pg.swatches[2].cx(), pg.swatches[2].cy()).unwrap();
        assert_eq!(sw.id, "bgpop.swatch.2");
        assert!(dispatch(&mut ed, &sw.act).is_none());
        assert_eq!(ed.draft.region(RegionKey::Talk).background_color, "#1B2230");
        // Bottom bar: mode segment + opacity stepper. (Close the popover
        // first — it is modal and would swallow clicks outside it.)
        ed.popover = None;
        let b = bar_geom(&ed);
        let seg = hit_test(&ed, b.mode_segs[1].cx(), b.mode_segs[1].cy()).unwrap();
        assert_eq!(seg.id, "editor.mode.zh_only");
        assert!(dispatch(&mut ed, &seg.act).is_none());
        assert_eq!(ed.draft.mode, CaptionMode::ZhOnly);
        // Save finishes and returns the (sanitised) draft.
        let save = hit_test(&ed, b.save.cx(), b.save.cy()).unwrap();
        let out = dispatch(&mut ed, &save.act);
        assert!(matches!(out, Some(EditorOutcome::Saved(_))));
        assert!(!ed.open);
    }

    #[test]
    fn category_toggles_lock_and_keep_last() {
        let mut ed = test_editor(1.0, 1280.0, 720.0);
        let b = bar_geom(&ed);
        // Turning off all but one is allowed, the last cannot be switched off.
        for k in [RegionKey::Talk, RegionKey::Music, RegionKey::Npc] {
            let save = dispatch(&mut ed, &Act::Bottom(BotCtl::Category(k)));
            assert!(save.is_none());
        }
        assert!(!ed.draft.is_region_enabled(RegionKey::Npc));
        assert!(ed.draft.is_region_enabled(RegionKey::Police));
        assert!(category_toggle_disabled(&ed, RegionKey::Police));
        assert!(hit_test(&ed, b.categories[3].cx(), b.categories[3].cy()).is_none());
        // Locked: nothing toggles and a disabled hint hit is reported.
        ed.categories_locked = true;
        dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Npc)));
        assert!(!ed.draft.is_region_enabled(RegionKey::Npc));
        let hits = build_hits(&ed);
        assert!(hits.iter().any(|h| h.id == "editor.categories.hint" && h.disabled));
        // Restore keeps the category selection while locked. The talk default
        // (x=48, w=1270) is clamped into 1280: x becomes 10.
        dispatch(&mut ed, &Act::Bottom(BotCtl::Restore));
        assert_eq!(ed.draft.region(RegionKey::Talk).x, 10.0);
        assert_eq!(ed.draft.region(RegionKey::Talk).width, 1270.0);
        // Only "police" was still enabled when Restore ran, so it is kept.
        assert_eq!(ed.draft.enabled_kinds, vec!["police".to_string()]);
        assert_eq!(ed.draft.mode, CaptionMode::Bilingual);
        // Unlocked, Restore also resets the categories to all four.
        ed.categories_locked = false;
        dispatch(&mut ed, &Act::Bottom(BotCtl::Restore));
        assert_eq!(ed.draft.enabled_kinds.len(), 4);
    }
}
