//! VeyraSub 0.5.0 — transparent visual region editor (layered Direct2D window).
//!
//! A full-work-area, per-pixel translucent topmost window that previews the
//! four subtitle regions (radio/talk, music, NPC, police) with their real style
//! (background colour/opacity, text colour/size, soft text shadow), offers
//! floating per-region toolbars (background / text / shadow popovers, font-size
//! stepper, shadow toggle, per-region "延迟消失" linger stepper), eight resize
//! handles, drag-to-move and a bottom global bar (caption mode, overall opacity,
//! appearance delay, restore defaults, cancel, save).
//!
//! Public API (agreed with the main window / test API):
//! `open`, `is_open`, `close`, `take_outcome`, `snapshot_json`, `focus`,
//! [`EditorOutcome`]. The editor never writes config files and never talks to
//! the backend: "保存并关闭" sanitises the working copy, hides the window and
//! publishes `EditorOutcome::Saved(cfg)`; the main window persists it and
//! calls [`close`]. "取消" / Esc / WM_CLOSE publish `Cancelled`.
//!
//! Geometry: config region x/y/width/height are logical (96-DPI) pixels
//! relative to the work-area top-left; the editor scales them by the
//! `dpi_scale` handed to [`open`] and draws in physical client pixels.
//! `snapshot_json()` hits are physical client pixels.

use crate::config::{
    CaptionMode, Config, MAX_LYRIC_LINES, MIN_LYRIC_LINES, RegionConfig, RegionKey,
};
use serde_json::{Map, Value, json};
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::{Mutex, MutexGuard, OnceLock};
use windows::Win32::Foundation::{
    COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_CAP_STYLE_ROUND, D2D1_DASH_STYLE_SOLID, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_FEATURE_LEVEL_DEFAULT,
    D2D1_GAMMA_2_2, D2D1_LINE_JOIN_ROUND, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE,
    D2D1_ROUNDED_RECT, D2D1_STROKE_STYLE_PROPERTIES, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_LINE_SPACING_METHOD_UNIFORM,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, DWRITE_WORD_WRAPPING_WRAP, DWriteCreateFactory, IDWriteFactory,
    IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, BeginPaint,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, GetDC,
    HBITMAP, HDC, HGDIOBJ, PAINTSTRUCT, ReleaseDC, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowRect, GetWindowThreadProcessId,
    HTCLIENT, IDC_ARROW, IDC_HAND, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
    LoadCursorW, PostMessageW, RegisterClassExW, SW_HIDE, SW_SHOW, SetCursor, SetForegroundWindow,
    ShowWindow, ULW_ALPHA, UpdateLayeredWindow, WM_CHAR, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MOUSEMOVE, WM_SETCURSOR, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};
use windows_numerics::Vector2;

const CLASS_NAME: &str = "VeyraSubEditorClass";
const FONT_FAMILY: &str = "Microsoft YaHei UI";
/// `WM_MOUSELEAVE` is not re-exported by the windows crate's WindowsAndMessaging module.
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_PAINT: u32 = 0x000F;
/// Private message: destroy the editor window on its owning thread.
const WM_EDITOR_DESTROY: u32 = 0x8000 + 0x71;

/// `DestroyWindow` only works from the thread that created the window. When
/// `close()` is called from another thread, hand the request to the owner's
/// message queue instead of silently failing.
unsafe fn destroy_editor_window(hwnd: HWND) {
    unsafe {
        let tid = GetWindowThreadProcessId(hwnd, None);
        if tid == 0 || tid == GetCurrentThreadId() {
            let _ = DestroyWindow(hwnd);
        } else {
            let _ = PostMessageW(Some(hwnd), WM_EDITOR_DESTROY, WPARAM(0), LPARAM(0));
        }
    }
}

// ---- design tokens (sRGB 0..1 triples) ------------------------------------
type Rgb = (f32, f32, f32);
const AMBER: Rgb = (1.0, 0.757, 0.353); // #FFC15A
const AMBER_HOVER: Rgb = (1.0, 0.824, 0.490); // #FFD27D
const AMBER_TEXT: Rgb = (1.0, 0.890, 0.690); // #FFE3B0
const TEXT1: Rgb = (0.957, 0.969, 0.988); // #F4F7FC
const TEXT2: Rgb = (0.659, 0.702, 0.780); // #A8B3C7
const DARK_INK: Rgb = (0.129, 0.082, 0.024); // #211506
const BAR_LABEL: Rgb = (0.561, 0.608, 0.690); // #8F9BB0

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColorField {
    Highlight,
    Panel(PopKind),
}

fn color_value(rc: &RegionConfig, field: ColorField) -> &str {
    match field {
        ColorField::Highlight => &rc.highlight_color,
        ColorField::Panel(PopKind::Text) => &rc.color,
        ColorField::Panel(PopKind::Bg) => &rc.background_color,
        ColorField::Panel(PopKind::Shadow) => &rc.shadow_color,
    }
}

fn apply_color(rc: &mut RegionConfig, field: ColorField, rgb: COLORREF) {
    let [r, g, b, _] = rgb.0.to_le_bytes();
    let value = format!("#{r:02X}{g:02X}{b:02X}");
    match field {
        ColorField::Highlight => rc.highlight_color = value,
        ColorField::Panel(PopKind::Text) => rc.color = value,
        ColorField::Panel(PopKind::Bg) => rc.background_color = value,
        ColorField::Panel(PopKind::Shadow) => rc.shadow_color = value,
    }
}

fn color_ref(hex: &str) -> COLORREF {
    let [_, r, g, b] = u32::from_str_radix(hex.trim_start_matches('#'), 16)
        .unwrap_or_default()
        .to_be_bytes();
    COLORREF(u32::from_le_bytes([r, g, b, 0]))
}

#[derive(Clone, Copy)]
struct PickerAnchor {
    click: POINT,
    work: RECT,
    gap: i32,
}

impl PickerAnchor {
    fn origin(self, width: i32, height: i32) -> (i32, i32) {
        let axis = |click: i32, start: i32, end: i32, size: i32| {
            let last = (end - size).max(start);
            let after = click + self.gap;
            let before = click - self.gap - size;
            if after <= last {
                after.max(start)
            } else if before >= start {
                before.min(last)
            } else {
                (click - size / 2).clamp(start, last)
            }
        };
        (
            axis(self.click.x, self.work.left, self.work.right, width),
            axis(self.click.y, self.work.top, self.work.bottom, height),
        )
    }
}

unsafe extern "system" fn position_picker(hwnd: HWND, msg: u32, _: WPARAM, lp: LPARAM) -> usize {
    use windows::Win32::UI::Controls::Dialogs::CHOOSECOLORW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WM_INITDIALOG,
    };
    if msg == WM_INITDIALOG && lp.0 != 0 {
        // ChooseColorW supplies the dialog parameters and runs synchronously,
        // so the caller's anchor stays alive until this callback returns.
        unsafe {
            let data = (*(lp.0 as *const CHOOSECOLORW)).lCustData;
            let mut rect = RECT::default();
            if let Some(anchor) = (data.0 as *const PickerAnchor).as_ref()
                && GetWindowRect(hwnd, &mut rect).is_ok()
            {
                let (x, y) = anchor.origin(rect.right - rect.left, rect.bottom - rect.top);
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }
    0
}

// The common dialog pumps messages. Never hold the editor mutex across it.
fn choose_color(
    hwnd: HWND,
    key: RegionKey,
    field: ColorField,
    initial: COLORREF,
    anchor: PickerAnchor,
) {
    use windows::Win32::UI::Controls::Dialogs::{
        CC_ENABLEHOOK, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW, ChooseColorW,
    };
    let mut custom = [COLORREF(0xffffff); 16];
    let mut dialog = CHOOSECOLORW {
        lStructSize: size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        rgbResult: initial,
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT | CC_ENABLEHOOK,
        lpfnHook: Some(position_picker),
        lCustData: LPARAM(std::ptr::from_ref(&anchor) as isize),
        ..Default::default()
    };
    if unsafe { ChooseColorW(&mut dialog) }.as_bool()
        && let Some(ed) = lock_slot().editor.as_mut()
        && ed.open
        && ed.hwnd == hwnd
    {
        apply_color(ed.draft.region_mut(key), field, dialog.rgbResult);
        let _ = paint(ed);
    }
}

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

// Saved carries the whole Config once per save; boxing churns all callers.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum EditorOutcome {
    Saved(Config),
    Cancelled,
}

/// Open the editor for `cfg` on the work area of the display that hosts the
/// main window. `work_area` is in physical screen coordinates; `dpi_scale` is
/// physical pixels per 96-DPI logical pixel. `categories_locked` is true while
/// recognition is active: the four "识别类别" toggles then show the current
/// selection but are disabled (geometries, styles and linger stay editable).
/// If an unsubmitted editor is already open this is a no-op (`Ok(())`).
pub fn open(
    app_hwnd: HWND,
    cfg: Config,
    work_area: RECT,
    dpi_scale: f32,
    categories_locked: bool,
) -> Result<(), String> {
    let ww = (work_area.right - work_area.left) as i64;
    let wh = (work_area.bottom - work_area.top) as i64;
    if ww < 64 || wh < 64 || ww > 32000 || wh > 32000 {
        return Err("编辑器：工作区尺寸无效".to_string());
    }
    let scale = if dpi_scale.is_finite() && (0.25..=4.0).contains(&dpi_scale) {
        dpi_scale
    } else {
        1.0
    };

    // Already open: ignore. A submitted-but-not-yet-closed editor is replaced.
    let stale = {
        let mut slot = lock_slot();
        if slot.editor.as_ref().is_some_and(|e| e.open) {
            return Ok(());
        }
        let old = slot.editor.take().map(|e| e.hwnd);
        slot.outcome = None;
        old
    };
    if let Some(h) = stale {
        unsafe {
            destroy_editor_window(h);
        }
    }

    unsafe {
        let instance = GetModuleHandleW(None).map_err(|e| format!("GetModuleHandleW 失败：{e}"))?;
        let hinstance = HINSTANCE(instance.0);
        let class_w = wide(CLASS_NAME);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: PCWSTR(class_w.as_ptr()),
            ..Default::default()
        };
        let atom = RegisterClassExW(&wc);
        if atom == 0 {
            let err = windows::core::Error::from_thread();
            if err.code() != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS.to_hresult() {
                return Err(format!("注册编辑器窗口类失败：{err}"));
            }
        }
        let title = wide("VeyraSub · 布局与样式");
        let ex_style = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
        let hwnd = CreateWindowExW(
            ex_style,
            PCWSTR(class_w.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            work_area.left,
            work_area.top,
            ww as i32,
            wh as i32,
            None,
            None,
            Some(hinstance),
            None,
        )
        .map_err(|e| format!("创建编辑器窗口失败：{e}"))?;

        let mut draft = cfg;
        draft.sanitize();
        let wl = ww as f32 / scale;
        let hl = wh as f32 / scale;
        draft.fit_layout(wl, hl);
        let name_w = match measure_name_widths(scale) {
            Ok(w) => w,
            Err(e) => {
                destroy_editor_window(hwnd);
                return Err(e);
            }
        };
        let editor = Editor {
            pick: None,
            hwnd,
            draft,
            work: work_area,
            cw: ww as f32,
            ch: wh as f32,
            scale,
            selected: RegionKey::Talk,
            popover: None,
            drag: None,
            hover: None,
            input: None,
            folded: false,
            cursor: CursorKind::Arrow,
            name_w,
            render: None,
            open: true,
            categories_locked,
            _app: app_hwnd,
        };
        {
            let mut slot = lock_slot();
            slot.outcome = None;
            slot.editor = Some(editor);
        }
        let painted = {
            let mut slot = lock_slot();
            match slot.editor.as_mut() {
                Some(ed) if ed.hwnd == hwnd => paint(ed),
                _ => Ok(()),
            }
        };
        if let Err(e) = painted {
            let mut slot = lock_slot();
            slot.editor = None;
            drop(slot);
            destroy_editor_window(hwnd);
            return Err(format!("绘制编辑器失败：{e}"));
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
    Ok(())
}

/// True while the editor window is open and has not submitted a result yet.
pub fn is_open() -> bool {
    match STATE.get() {
        Some(m) => match m.try_lock() {
            Ok(slot) => slot.editor.as_ref().is_some_and(|e| e.open),
            Err(_) => true,
        },
        None => false,
    }
}

/// Destroy the editor window and clear all state (including a pending outcome).
pub fn close() {
    let hwnd = {
        let mut slot = lock_slot();
        let old = slot.editor.take().map(|e| e.hwnd);
        slot.outcome = None;
        old
    };
    if let Some(h) = hwnd {
        unsafe {
            destroy_editor_window(h);
        }
    }
}

/// Take the pending result, if any (Saved carries the sanitised working copy).
pub fn take_outcome() -> Option<EditorOutcome> {
    lock_slot().outcome.take()
}

/// Bring the (already open) editor back to the foreground and give it focus.
pub fn focus() {
    let hwnd = {
        let slot = lock_slot();
        slot.editor.as_ref().filter(|e| e.open).map(|e| e.hwnd)
    };
    if let Some(h) = hwnd {
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
            let _ = SetForegroundWindow(h);
            let _ = SetFocus(Some(h));
        }
    }
}

/// JSON snapshot for the main window's test API (`/api/gui-state`). Returns
/// `None` when no editor is open or after it has submitted its outcome.
pub fn snapshot_json() -> Option<Value> {
    let slot = lock_slot();
    let ed = slot.editor.as_ref()?;
    if !ed.open {
        return None;
    }
    Some(snapshot(ed))
}

// ---- state -----------------------------------------------------------------

struct Editor {
    pick: Option<(RegionKey, ColorField)>,
    hwnd: HWND,
    draft: Config,
    work: RECT,
    cw: f32,
    ch: f32,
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
    /// Cached layered-window surface (DIB + Direct2D DC render target);
    /// recreated only when the client size changes, so a redraw is cheap.
    render: Option<RenderCache>,
    open: bool,
    /// Recognition is running: the category toggles show their state but
    /// cannot be changed.
    categories_locked: bool,
    _app: HWND,
}

// HWND is just a handle owned by the GUI thread; the state is only ever used
// from the UI thread and (read-only, short) from the HTTP timer thread.
unsafe impl Send for Editor {}

struct Slot {
    editor: Option<Editor>,
    outcome: Option<EditorOutcome>,
}

static STATE: OnceLock<Mutex<Slot>> = OnceLock::new();

fn slot() -> &'static Mutex<Slot> {
    STATE.get_or_init(|| {
        Mutex::new(Slot {
            editor: None,
            outcome: None,
        })
    })
}

fn lock_slot() -> MutexGuard<'static, Slot> {
    slot().lock().unwrap_or_else(|e| e.into_inner())
}

include!("../editor_model.rs");
fn col(rgb: Rgb, alpha: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: rgb.0,
        g: rgb.1,
        b: rgb.2,
        a: alpha.clamp(0.0, 1.0),
    }
}

fn rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r,
        g,
        b,
        a: a.clamp(0.0, 1.0),
    }
}

fn hexc(hex: &str, alpha: f32) -> D2D1_COLOR_F {
    let rgb = parse_hex(hex).unwrap_or((1.0, 1.0, 1.0));
    col(rgb, alpha)
}

fn wide(s: &str) -> Vec<u16> {
    // NUL-terminated UTF-16 for the Win32 / DirectWrite / Direct2D W APIs.
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// UTF-16 without a terminator, for DirectWrite layout calls that take a length.
fn utext(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Semantic pill inside the preview card.
fn semantic_label(k: RegionKey) -> &'static str {
    match k {
        RegionKey::Talk => "电台",
        RegionKey::Music => "音乐",
        RegionKey::Npc => "NPC",
        RegionKey::Police => "警察",
    }
}

// ---- text width measurement used by the layout (no drawing) ----------------

fn measure_name_widths(scale: f32) -> Result<[f32; 4], String> {
    unsafe {
        let dw = &globals()?.dw;
        let mut out = [0.0f32; 4];
        for k in RegionKey::ALL {
            out[k.index()] = measure_text(dw, toolbar_name(k), 11.5 * scale, true);
        }
        Ok(out)
    }
}

unsafe fn measure_text(dw: &IDWriteFactory, text: &str, size: f32, bold: bool) -> f32 {
    unsafe {
        let fam = wide(FONT_FAMILY);
        let Ok(fmt) = dw.CreateTextFormat(
            PCWSTR(fam.as_ptr()),
            None,
            if bold {
                DWRITE_FONT_WEIGHT_BOLD
            } else {
                DWRITE_FONT_WEIGHT_NORMAL
            },
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size.max(1.0),
            w!("zh-CN"),
        ) else {
            return text.chars().count() as f32 * size * 0.9;
        };
        let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
        let units = utext(text);
        let Ok(lay) = dw.CreateTextLayout(&units, &fmt, 4000.0, size * 4.0) else {
            return text.chars().count() as f32 * size * 0.9;
        };
        let mut m = DWRITE_TEXT_METRICS::default();
        let _ = lay.GetMetrics(&mut m);
        if m.width.is_finite() && m.width > 0.0 {
            m.width
        } else {
            text.chars().count() as f32 * size * 0.9
        }
    }
}

fn finish(ed: &mut Editor, save: bool) -> EditorOutcome {
    ed.open = false;
    ed.drag = None;
    ed.popover = None;
    ed.hover = None;
    ed.render = None;
    if save {
        let wl = ed.cw / ed.scale;
        let hl = ed.ch / ed.scale;
        ed.draft.fit_layout(wl, hl);
        ed.draft.sanitize();
        EditorOutcome::Saved(ed.draft.clone())
    } else {
        EditorOutcome::Cancelled
    }
}

// ---- cursor helpers --------------------------------------------------------

fn apply_cursor(kind: CursorKind) {
    let name = match kind {
        CursorKind::Arrow => IDC_ARROW,
        CursorKind::Hand => IDC_HAND,
        CursorKind::SizeAll => IDC_SIZEALL,
        CursorKind::SizeNS => IDC_SIZENS,
        CursorKind::SizeWE => IDC_SIZEWE,
        CursorKind::SizeNWSE => IDC_SIZENWSE,
        CursorKind::SizeNESW => IDC_SIZENESW,
    };
    unsafe {
        if let Ok(h) = LoadCursorW(None, name) {
            SetCursor(Some(h));
        }
    }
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
        _ => CursorKind::Arrow,
    }
}

/// Stores the cursor for the hit in `ed.cursor`. The actual `SetCursor` call is
/// made by the window procedure *after* the state lock has been dropped
/// (`SetCursor` can synchronously send `WM_SETCURSOR` back to the window).
fn set_cursor_for(ed: &mut Editor, hit: Option<&Hit>) -> CursorKind {
    let c = cursor_for_hit(ed, hit);
    ed.cursor = c;
    c
}

// ---- snapshot --------------------------------------------------------------

fn snapshot(ed: &Editor) -> Value {
    let mut wr = RECT::default();
    let got = unsafe { GetWindowRect(ed.hwnd, &mut wr) }.is_ok()
        && wr.right > wr.left
        && wr.bottom > wr.top;
    let (l, t, r, b) = if got {
        (wr.left, wr.top, wr.right, wr.bottom)
    } else {
        (ed.work.left, ed.work.top, ed.work.right, ed.work.bottom)
    };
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
        "editor_hwnd": ed.hwnd.0 as isize as i64,
        "open": true,
    })
}

// ---- Direct2D canvas helpers ----------------------------------------------

struct Txt {
    layout: IDWriteTextLayout,
    w: f32,
    h: f32,
}

struct Canvas<'a> {
    rt: &'a ID2D1DCRenderTarget,
    dw: &'a IDWriteFactory,
    brush: ID2D1SolidColorBrush,
    stroke: ID2D1StrokeStyle,
    s: f32,
    w: f32,
    h: f32,
}

impl<'a> Canvas<'a> {
    fn set(&self, c: D2D1_COLOR_F) {
        unsafe {
            self.brush.SetColor(&c);
        }
    }
    fn fill_rect(&self, r: R, c: D2D1_COLOR_F) {
        unsafe {
            self.set(c);
            let d = D2D_RECT_F {
                left: r.x,
                top: r.y,
                right: r.r(),
                bottom: r.b(),
            };
            self.rt.FillRectangle(&d, &self.brush);
        }
    }
    fn fill_rr(&self, r: R, radius: f32, c: D2D1_COLOR_F) {
        unsafe {
            self.set(c);
            let rad = radius.max(0.0).min(r.w * 0.5).min(r.h * 0.5);
            let rr = rr(r, rad);
            self.rt.FillRoundedRectangle(&rr, &self.brush);
        }
    }
    fn stroke_rr(&self, r: R, radius: f32, c: D2D1_COLOR_F, width: f32) {
        unsafe {
            self.set(c);
            let rad = radius.max(0.0).min(r.w * 0.5).min(r.h * 0.5);
            let rr = rr(r, rad);
            self.rt.DrawRoundedRectangle(&rr, &self.brush, width, None);
        }
    }
    fn fill_circle(&self, cx: f32, cy: f32, radius: f32, c: D2D1_COLOR_F) {
        unsafe {
            self.set(c);
            let e = D2D1_ELLIPSE {
                point: Vector2::new(cx, cy),
                radiusX: radius.max(0.0),
                radiusY: radius.max(0.0),
            };
            self.rt.FillEllipse(&e, &self.brush);
        }
    }
    fn stroke_circle(&self, cx: f32, cy: f32, radius: f32, width: f32, c: D2D1_COLOR_F) {
        unsafe {
            self.set(c);
            let e = D2D1_ELLIPSE {
                point: Vector2::new(cx, cy),
                radiusX: radius.max(0.0),
                radiusY: radius.max(0.0),
            };
            self.rt.DrawEllipse(&e, &self.brush, width, None);
        }
    }
    fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, c: D2D1_COLOR_F, width: f32) {
        unsafe {
            self.set(c);
            self.rt.DrawLine(
                Vector2::new(x1, y1),
                Vector2::new(x2, y2),
                &self.brush,
                width,
                &self.stroke,
            );
        }
    }
    fn polyline(&self, pts: &[(f32, f32)], c: D2D1_COLOR_F, width: f32) {
        for w in pts.windows(2) {
            self.line(w[0].0, w[0].1, w[1].0, w[1].1, c, width);
        }
    }

    /// Soft shadow approximated by nested translucent rounded rectangles.
    fn soft_shadow(&self, r: R, radius: f32, dy: f32, blur: f32, rgb: Rgb, alpha: f32) {
        let layers = 7;
        for i in (0..layers).rev() {
            let t = (i as f32 + 1.0) / layers as f32;
            let grow = blur * t * 0.5;
            let a = alpha * 0.22 * (1.0 - 0.55 * t);
            let rr = R::new(
                r.x - grow,
                r.y - grow + dy,
                r.w + grow * 2.0,
                r.h + grow * 2.0,
            );
            self.fill_rr(rr, radius + grow, col(rgb, a));
        }
    }

    fn fill_grad_rr(&self, r: R, radius: f32, top: D2D1_COLOR_F, bottom: D2D1_COLOR_F) {
        unsafe {
            let stops = [
                D2D1_GRADIENT_STOP {
                    position: 0.0,
                    color: top,
                },
                D2D1_GRADIENT_STOP {
                    position: 1.0,
                    color: bottom,
                },
            ];
            let Ok(coll) = self.rt.CreateGradientStopCollection(
                &stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            ) else {
                self.fill_rr(r, radius, top);
                return;
            };
            let props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(r.x, r.y),
                endPoint: Vector2::new(r.x, r.b()),
            };
            let Ok(gb) = self.rt.CreateLinearGradientBrush(&props, None, &coll) else {
                self.fill_rr(r, radius, top);
                return;
            };
            let rad = radius.max(0.0).min(r.w * 0.5).min(r.h * 0.5);
            let rr = rr(r, rad);
            self.rt.FillRoundedRectangle(&rr, &gb);
        }
    }

    fn format(
        &self,
        size: f32,
        bold: bool,
        align: DWRITE_TEXT_ALIGNMENT,
        wrap: bool,
    ) -> Result<IDWriteTextFormat, String> {
        unsafe {
            let fam = wide(FONT_FAMILY);
            let fmt = self
                .dw
                .CreateTextFormat(
                    PCWSTR(fam.as_ptr()),
                    None,
                    if bold {
                        DWRITE_FONT_WEIGHT_BOLD
                    } else {
                        DWRITE_FONT_WEIGHT_NORMAL
                    },
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size.max(1.0),
                    w!("zh-CN"),
                )
                .map_err(|e| format!("CreateTextFormat: {e}"))?;
            let _ = fmt.SetTextAlignment(align);
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = fmt.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            let _ = fmt.SetLineSpacing(
                DWRITE_LINE_SPACING_METHOD_UNIFORM,
                (size * 1.34).max(1.0),
                size * 1.04,
            );
            Ok(fmt)
        }
    }

    #[allow(clippy::too_many_arguments)] // drawing primitive: geometry + style scalars
    fn layout_with(
        &self,
        text: &str,
        size: f32,
        bold: bool,
        max_w: f32,
        max_h: f32,
        center: bool,
        wrap: bool,
    ) -> Result<Txt, String> {
        unsafe {
            let align = if center {
                DWRITE_TEXT_ALIGNMENT_CENTER
            } else {
                DWRITE_TEXT_ALIGNMENT_LEADING
            };
            let fmt = self.format(size, bold, align, wrap)?;
            // Preview layouts are measured from their top edge (their max
            // height is effectively unbounded); `format` centres vertically
            // only for the fixed-height single-line labels drawn by `text_in`.
            let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
            let units = utext(text);
            let lay = self
                .dw
                .CreateTextLayout(&units, &fmt, max_w.max(1.0), max_h.max(1.0))
                .map_err(|e| format!("CreateTextLayout: {e}"))?;
            if let Ok(ell) = self.dw.CreateEllipsisTrimmingSign(&fmt) {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = lay.SetTrimming(&trim, &ell);
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = lay.GetMetrics(&mut m);
            Ok(Txt {
                layout: lay,
                w: m.width,
                h: m.height,
            })
        }
    }

    /// Single-line text vertically centred in `rect`.
    fn text_in(
        &self,
        text: &str,
        rect: R,
        size: f32,
        bold: bool,
        color: D2D1_COLOR_F,
        align: DWRITE_TEXT_ALIGNMENT,
    ) -> Result<(), String> {
        unsafe {
            let fmt = self.format(size, bold, align, false)?;
            let units = utext(text);
            let lay = self
                .dw
                .CreateTextLayout(&units, &fmt, rect.w.max(1.0), rect.h.max(1.0))
                .map_err(|e| format!("CreateTextLayout: {e}"))?;
            if let Ok(ell) = self.dw.CreateEllipsisTrimmingSign(&fmt) {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = lay.SetTrimming(&trim, &ell);
            }
            self.set(color);
            self.rt.DrawTextLayout(
                Vector2::new(rect.x, rect.y),
                &lay,
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            Ok(())
        }
    }

    fn measure(&self, text: &str, size: f32, bold: bool) -> f32 {
        match self.layout_with(text, size, bold, 4000.0, size * 4.0, false, false) {
            Ok(t) => t.w,
            Err(_) => text.chars().count() as f32 * size * 0.9,
        }
    }
}

use windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE;

fn rr(r: R, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect: D2D_RECT_F {
            left: r.x,
            top: r.y,
            right: r.r(),
            bottom: r.b(),
        },
        radiusX: radius,
        radiusY: radius,
    }
}

// ---- shadow sampling -------------------------------------------------------

#[derive(Clone, Copy, Debug)]
struct ShSample {
    dx: f32,
    dy: f32,
    alpha: f32,
}

/// Same centre + ring sampling as `overlay.rs::shadow_samples` so the preview
/// matches the real overlay.
fn shadow_samples(rc: &RegionConfig) -> Vec<ShSample> {
    if !rc.shadow_enabled {
        return Vec::new();
    }
    let opacity = if rc.shadow_opacity.is_finite() {
        rc.shadow_opacity.clamp(0.0, 1.0)
    } else {
        0.86
    };
    if opacity <= 0.0 {
        return Vec::new();
    }
    let blur = if rc.shadow_blur.is_finite() {
        rc.shadow_blur.clamp(0.0, 16.0)
    } else {
        2.0
    };
    let ox = if rc.shadow_offset_x.is_finite() {
        rc.shadow_offset_x.clamp(-8.0, 8.0)
    } else {
        1.5
    };
    let oy = if rc.shadow_offset_y.is_finite() {
        rc.shadow_offset_y.clamp(-8.0, 8.0)
    } else {
        2.0
    };
    let ring_count: usize = if blur <= 0.0 {
        4
    } else if blur <= 4.0 {
        8
    } else if blur <= 9.0 {
        12
    } else {
        16
    };
    const CENTRE_WEIGHT: f32 = 1.0;
    const RING_WEIGHT: f32 = 0.35;
    let total_weight = CENTRE_WEIGHT + RING_WEIGHT * ring_count as f32;
    let alpha_for = |w: f32| 1.0 - (1.0 - opacity).powf(w / total_weight);
    let mut out = Vec::with_capacity(ring_count + 1);
    out.push(ShSample {
        dx: ox,
        dy: oy,
        alpha: alpha_for(CENTRE_WEIGHT),
    });
    let step = std::f32::consts::TAU / ring_count as f32;
    for i in 0..ring_count {
        let a = step * i as f32;
        out.push(ShSample {
            dx: ox + blur * a.cos(),
            dy: oy + blur * a.sin(),
            alpha: alpha_for(RING_WEIGHT),
        });
    }
    out
}

#[allow(clippy::too_many_arguments)] // drawing primitive: geometry + style scalars
fn draw_preview_text(
    cv: &Canvas,
    layout: &IDWriteTextLayout,
    x: f32,
    y: f32,
    rgb: Rgb,
    text_alpha: f32,
    rc: &RegionConfig,
    opa: f32,
    samples: &[ShSample],
) {
    unsafe {
        if !samples.is_empty() {
            let srgb = parse_hex(&rc.shadow_color).unwrap_or((0.0, 0.0, 0.0));
            for sm in samples {
                cv.set(col(srgb, sm.alpha * opa));
                cv.rt.DrawTextLayout(
                    Vector2::new(x + sm.dx * cv.s, y + sm.dy * cv.s),
                    layout,
                    &cv.brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
            }
        }
        cv.set(col(rgb, text_alpha * opa));
        cv.rt.DrawTextLayout(
            Vector2::new(x, y),
            layout,
            &cv.brush,
            D2D1_DRAW_TEXT_OPTIONS_NONE,
        );
    }
}

// ---- preview cards ---------------------------------------------------------

fn region_pill(
    cv: &Canvas,
    rc: &RegionConfig,
    x: f32,
    y: f32,
    label: &str,
    opa: f32,
) -> (f32, f32) {
    let s = cv.s;
    let fs = 13.0 * s;
    let rgb = parse_hex(&rc.color).unwrap_or((1.0, 1.0, 1.0));
    let tw = cv.measure(label, fs, true);
    let pw = tw + 18.0 * s;
    let ph = fs * 1.45 + 2.0 * s;
    cv.fill_rr(R::new(x, y, pw, ph), ph * 0.5, col(rgb, 0.17 * opa));
    let _ = cv.text_in(
        label,
        R::new(x + 9.0 * s, y + 1.0 * s, (pw - 10.0 * s).max(1.0), ph),
        fs,
        true,
        col(rgb, opa),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    (pw, ph)
}

fn draw_region(cv: &Canvas, ed: &Editor, k: RegionKey) -> Result<(), String> {
    let s = cv.s;
    let rc = ed.draft.region(k);
    let r = region_rect(ed, k);
    let opa = if ed.draft.opacity.is_finite() {
        ed.draft.opacity.clamp(0.2, 1.0)
    } else {
        0.94
    };
    let rad = 18.0 * s;
    cv.soft_shadow(r, rad, 5.0 * s, 18.0 * s, (0.0, 0.0, 0.0), 0.26);
    cv.fill_rr(
        r,
        rad,
        hexc(
            &rc.background_color,
            rc.background_opacity.clamp(0.0, 1.0) * opa,
        ),
    );
    let hovered = k != ed.selected
        && ed.hover.as_deref() == Some(format!("region.{}.move", k.key()).as_str());
    cv.stroke_rr(
        r,
        rad,
        rgba(1.0, 1.0, 1.0, if hovered { 0.20 } else { 0.10 } * opa),
        1.0 * s,
    );
    match k {
        RegionKey::Talk => draw_caption_preview(
            cv,
            rc,
            r,
            semantic_label(k),
            "跟我上楼，别出声。",
            "Stay quiet. Follow me.",
            opa,
        )?,
        RegionKey::Npc => draw_caption_preview(
            cv,
            rc,
            r,
            semantic_label(k),
            "你也听见了吗？楼上有动静。",
            "Did you hear that? Something's upstairs.",
            opa,
        )?,
        RegionKey::Police => draw_caption_preview(
            cv,
            rc,
            r,
            semantic_label(k),
            "站住，别动！",
            "Police. Stay right there.",
            opa,
        )?,
        RegionKey::Music => {
            // The floating toolbar is painted above every region. When it sits
            // inside this card's top edge, keep the lyric column below it so
            // the extra 5/7 rows are not hidden behind the toolbar.
            let tb = toolbar_geom(ed, k);
            let mut guard = r.y;
            if tb.rect.b() > r.y
                && tb.rect.b() < r.y + r.h
                && tb.rect.x < r.r()
                && tb.rect.r() > r.x
            {
                guard = tb.rect.b() + 8.0 * s;
            }
            draw_music_preview(cv, rc, r, opa, guard)?
        }
    }
    Ok(())
}

fn draw_caption_preview(
    cv: &Canvas,
    rc: &RegionConfig,
    r: R,
    label: &str,
    main: &str,
    sec: &str,
    opa: f32,
) -> Result<(), String> {
    let s = cv.s;
    let pad_x = (30.0 * s).min(r.w * 0.10).max(4.0);
    let pad_y = (17.0 * s).min(r.h * 0.09).max(3.0);
    let text_w = (r.w - 2.0 * pad_x).max(10.0);
    let (_, pill_h) = region_pill(cv, rc, r.x + pad_x, r.y + pad_y, label, opa);
    let top = r.y + pad_y + pill_h + 7.0 * s;
    let bottom = r.y + r.h - pad_y;
    let avail = (bottom - top).max(0.0);
    if avail < 5.0 * s {
        return Ok(());
    }
    let rgb = parse_hex(&rc.color).unwrap_or((1.0, 1.0, 1.0));
    let fs0 = (rc.font_size * s).max(6.0);
    let gap = 9.0 * s;
    let mut f = 1.0f32;
    let mut main_l: Option<Txt> = None;
    let mut sec_l: Option<Txt> = None;
    for _ in 0..24 {
        let fs = (fs0 * f).max(5.0);
        let sfs = (fs * 0.72).max(4.0);
        let ml = cv.layout_with(main, fs, true, text_w, 100000.0, true, true)?;
        let sl = cv.layout_with(sec, sfs, false, text_w, 100000.0, true, true)?;
        let fits = ml.h + gap + sl.h <= avail;
        main_l = Some(ml);
        sec_l = Some(sl);
        if fits || f <= 0.34 {
            break;
        }
        f -= 0.05;
    }
    let (Some(ml), Some(sl)) = (main_l, sec_l) else {
        return Ok(());
    };
    let samples = shadow_samples(rc);
    if ml.h + gap + sl.h <= avail {
        draw_preview_text(
            cv,
            &ml.layout,
            r.x + pad_x,
            top,
            rgb,
            0.98,
            rc,
            opa,
            &samples,
        );
        draw_preview_text(
            cv,
            &sl.layout,
            r.x + pad_x,
            top + ml.h + gap,
            rgb,
            0.80,
            rc,
            opa,
            &samples,
        );
    } else {
        // Extremely small card: clip the main line to the available height.
        let fs = (fs0 * f).max(5.0);
        let ml2 = cv.layout_with(main, fs, true, text_w, avail.max(1.0), true, true)?;
        draw_preview_text(
            cv,
            &ml2.layout,
            r.x + pad_x,
            top,
            rgb,
            0.98,
            rc,
            opa,
            &samples,
        );
    }
    Ok(())
}

/// Preview slot counts for the music sample column: the highlighted MAIN+SEC
/// entry sits at slot `N / 2` (same rule as `music::focus_slot`), so
/// `above = N / 2` neighbours precede it and the rest follow below.
fn music_preview_slots(lines: u32) -> (usize, usize) {
    let n = (lines as usize).clamp(MIN_LYRIC_LINES as usize, MAX_LYRIC_LINES as usize);
    let above = n / 2;
    (above, n - 1 - above)
}

/// Vertical boxes for the preview column, in client pixels. `focus_h` is the
/// MAIN+SEC block; `above_h` is in top-to-bottom draw order (nearest last),
/// `below_h` is nearest first. The focused block stays centred on `center_y`
/// and every neighbour is stacked with its actual measured height and `gap`
/// between blocks (mirrors `overlay::lyric_slot_layout`).
/// Returns `(main_top, above_tops, below_tops)`.
fn music_preview_boxes(
    center_y: f32,
    focus_h: f32,
    above_h: &[f32],
    below_h: &[f32],
    gap: f32,
) -> (f32, Vec<f32>, Vec<f32>) {
    let main_top = center_y - focus_h * 0.5;
    let mut above_tops = vec![0.0; above_h.len()];
    let mut cursor = main_top;
    for i in (0..above_h.len()).rev() {
        let bottom = cursor - gap;
        above_tops[i] = bottom - above_h[i];
        cursor = above_tops[i];
    }
    let mut below_tops = vec![0.0; below_h.len()];
    let mut cursor = main_top + focus_h;
    for i in 0..below_h.len() {
        below_tops[i] = cursor + gap;
        cursor = below_tops[i] + below_h[i];
    }
    (main_top, above_tops, below_tops)
}

// Neighbour sample pool for the music preview (nearest first). MAIN + SEC is
// always the focus entry; only as many neighbours as `lyric_lines` asks for
// are drawn. `MAX_LYRIC_LINES / 2 == 3`, so three samples each way cover 1..=7.
const MUSIC_PREVIEW_ABOVE: [&str; 3] = [
    "把旧街的灯，留在身后",
    "雨声把站台，写得漫长",
    "谁在路灯下，等一句晚安",
];
const MUSIC_PREVIEW_BELOW: [&str; 3] = [
    "下一站，仍是未熄灭的夜",
    "心事被折成一张旧车票",
    "天亮之前，谁也没有说再见",
];

fn draw_music_preview(
    cv: &Canvas,
    rc: &RegionConfig,
    r: R,
    opa: f32,
    safe_top: f32,
) -> Result<(), String> {
    const MAIN: &str = "晚风刚好，替我说了再见";
    const SEC: &str = "The evening breeze said goodbye for me";
    let s = cv.s;
    let rgb = parse_hex(&rc.color).unwrap_or((1.0, 0.75, 0.64));
    let pad_x = (30.0 * s).min(r.w * 0.10).max(4.0);
    let pad_y = (17.0 * s).min(r.h * 0.09).max(3.0);
    let text_w = (r.w - 2.0 * pad_x).max(10.0);
    let (pill_w, pill_h) = region_pill(cv, rc, r.x + pad_x, r.y + pad_y, "音乐", opa);
    let tfs = 13.0 * s;
    let title = "夜航 · 林屿";
    let tw = cv.measure(title, tfs, false);
    let tx = r.x + pad_x + pill_w + 10.0 * s;
    let avail_tw = (r.x + r.w - pad_x - tx).max(0.0);
    if avail_tw > 4.0 * s {
        let _ = cv.text_in(
            title,
            R::new(
                tx,
                r.y + pad_y + 1.0 * s,
                avail_tw.min(tw + 8.0 * s),
                pill_h,
            ),
            tfs,
            false,
            col(rgb, 0.62 * opa),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }
    let top = (r.y + pad_y + pill_h + 8.0 * s).max(safe_top);
    let bottom = r.y + r.h - pad_y;
    if bottom - top < 8.0 * s {
        return Ok(());
    }
    let center = (top + bottom) * 0.5;
    let avail = bottom - top;
    let (n_above, n_below) = music_preview_slots(rc.lyric_lines);
    // `ABOVE` is nearest-first, while draw order is top-to-bottom: reverse the
    // selected prefix so the closest previous line sits directly above MAIN.
    let above_texts: Vec<&str> = MUSIC_PREVIEW_ABOVE[..n_above]
        .iter()
        .rev()
        .copied()
        .collect();
    let below_texts: Vec<&str> = MUSIC_PREVIEW_BELOW[..n_below].to_vec();
    let fs0 = (rc.font_size * s).max(6.0);
    let gap4 = 4.0 * s;
    // Same 8 px role gap as overlay.rs's rolling lyric column.
    let role_gap = 8.0 * s;
    let eps = 2.0 * s;
    let mut f = 1.0f32;
    // (main layout, secondary layout, above layouts top→bottom, below layouts
    // nearest-first, chosen font size)
    // (main, secondary, above, below, chosen font size); local to the fit loop.
    #[allow(clippy::type_complexity)]
    let mut built: Option<(Txt, Txt, Vec<Txt>, Vec<Txt>, f32)> = None;
    for _ in 0..24 {
        let fs = (fs0 * f).max(5.0);
        let sfs = (fs * 0.66).max(4.0);
        let nfs = (fs * 0.72).max(4.0);
        let ml = cv.layout_with(MAIN, fs, true, text_w, 100000.0, true, false)?;
        let sl = cv.layout_with(SEC, sfs, false, text_w, 100000.0, true, false)?;
        let mut above: Vec<Txt> = Vec::with_capacity(above_texts.len());
        for t in &above_texts {
            above.push(cv.layout_with(t, nfs, false, text_w, 100000.0, true, false)?);
        }
        let mut below: Vec<Txt> = Vec::with_capacity(below_texts.len());
        for t in &below_texts {
            below.push(cv.layout_with(t, nfs, false, text_w, 100000.0, true, false)?);
        }
        let block_h = ml.h + gap4 + sl.h;
        let above_extent: f32 = above.iter().map(|l| l.h + role_gap).sum();
        let below_extent: f32 = below.iter().map(|l| l.h + role_gap).sum();
        // Focus block centred: measure how far the neighbours reach from it.
        let fits_h = block_h * 0.5 + above_extent <= avail * 0.5 + eps
            && block_h * 0.5 + below_extent <= avail * 0.5 + eps;
        // Keep the single-line neighbour samples on one line while there is
        // room; shrink everything in 5% steps when the stack does not fit.
        let mut widest = cv.measure(MAIN, fs, true).max(cv.measure(SEC, sfs, false));
        for t in above_texts.iter().chain(below_texts.iter()) {
            widest = widest.max(cv.measure(t, nfs, false));
        }
        let fits_w = widest <= text_w + 0.5;
        let at_floor = f <= 0.34;
        built = Some((ml, sl, above, below, fs));
        if (fits_h && fits_w) || at_floor {
            break;
        }
        f -= 0.05;
    }
    let Some((ml, sl, above, below, fs)) = built else {
        return Ok(());
    };
    let block_h = ml.h + gap4 + sl.h;
    let main_top = center - block_h * 0.5;
    let main_bottom = main_top + block_h;
    let samples = shadow_samples(rc);
    if main_top < top - eps || main_bottom > bottom + eps {
        // Extremely small card: keep only the clipped main line, like the talk
        // preview's height guard. No neighbour can be visible in this case.
        let ml2 = cv.layout_with(MAIN, fs, true, text_w, avail.max(1.0), true, false)?;
        if ml2.h <= avail + eps {
            draw_preview_text(
                cv,
                &ml2.layout,
                r.x + pad_x,
                top,
                rgb,
                0.98,
                rc,
                opa,
                &samples,
            );
        }
        return Ok(());
    }
    let above_h: Vec<f32> = above.iter().map(|l| l.h).collect();
    let below_h: Vec<f32> = below.iter().map(|l| l.h).collect();
    let (main_top, above_tops, below_tops) =
        music_preview_boxes(center, block_h, &above_h, &below_h, role_gap);
    // Neighbours first (same layer order as before), then the bright focus.
    // Rows that would leave the lyric box at the tiny-card floor are skipped;
    // none are ever drawn past it.
    for (i, l) in above.iter().enumerate() {
        let y = above_tops[i];
        if y >= top - eps && y + l.h <= bottom + eps {
            draw_preview_text(cv, &l.layout, r.x + pad_x, y, rgb, 0.42, rc, opa, &samples);
        }
    }
    for (i, l) in below.iter().enumerate() {
        let y = below_tops[i];
        if y >= top - eps && y + l.h <= bottom + eps {
            draw_preview_text(cv, &l.layout, r.x + pad_x, y, rgb, 0.42, rc, opa, &samples);
        }
    }
    draw_preview_text(
        cv,
        &ml.layout,
        r.x + pad_x,
        main_top,
        rgb,
        0.98,
        rc,
        opa,
        &samples,
    );
    draw_preview_text(
        cv,
        &sl.layout,
        r.x + pad_x,
        main_top + ml.h + gap4,
        rgb,
        0.80,
        rc,
        opa,
        &samples,
    );
    Ok(())
}

fn draw_selection(cv: &Canvas, ed: &Editor) {
    let s = cv.s;
    let r = region_rect(ed, ed.selected);
    let rad = 18.0 * s;
    cv.stroke_rr(r.expand(2.5 * s), rad + 2.5 * s, col(AMBER, 0.16), 5.0 * s);
    cv.stroke_rr(r.expand(2.5 * s), rad + 2.5 * s, col(AMBER, 1.0), 2.0 * s);
    for d in Dir::ALL {
        let (cx, cy) = handle_center(r, d);
        let hovered = ed.hover.as_deref()
            == Some(format!("region.{}.resize.{}", ed.selected.key(), d.id()).as_str());
        if hovered {
            cv.fill_circle(cx, cy, 10.0 * s, col(AMBER, 0.22));
        }
        cv.fill_circle(cx, cy + 0.5 * s, 6.0 * s, rgba(0.0, 0.0, 0.0, 0.36));
        cv.fill_circle(cx, cy, 6.0 * s, rgba(1.0, 0.973, 0.918, 1.0));
        cv.stroke_circle(cx, cy, 5.0 * s, 2.0 * s, rgba(1.0, 0.710, 0.282, 1.0));
    }
}

include!("../editor_controls_draw.rs");

fn draw_hint(cv: &Canvas, ed: &Editor) {
    let s = cv.s;
    let hint = &editor_hint(ed);
    let fs = 11.5 * s;
    let tw = cv.measure(hint, fs, false);
    let w = tw + 30.0 * s;
    let h = 24.0 * s;
    if w > cv.w - 16.0 * s {
        return;
    }
    let r = R::new((cv.w - w) * 0.5, 10.0 * s, w, h);
    cv.fill_rr(r, h * 0.5, rgba(0.039, 0.063, 0.098, 0.80));
    cv.stroke_rr(r, h * 0.5, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    let _ = cv.text_in(
        hint,
        r,
        fs,
        false,
        col(TEXT2, 1.0),
        DWRITE_TEXT_ALIGNMENT_CENTER,
    );
}

// ---- toolbars --------------------------------------------------------------

fn draw_toolbar_button(cv: &Canvas, r: R, hot: bool, active: bool) {
    let s = cv.s;
    let (fill, edge) = if active {
        (col(AMBER, 0.12), col(AMBER, 0.36))
    } else if hot {
        (rgba(1.0, 1.0, 1.0, 0.06), rgba(1.0, 1.0, 1.0, 0.14))
    } else {
        (rgba(1.0, 1.0, 1.0, 0.035), rgba(1.0, 1.0, 1.0, 0.075))
    };
    cv.fill_rr(r, 10.0 * s, fill);
    cv.stroke_rr(r, 10.0 * s, edge, 1.0 * s);
}

fn draw_shadow_icon(cv: &Canvas, x: f32, y: f32, size: f32, color: Rgb) {
    let u = size / 14.0;
    cv.fill_rr(
        R::new(x + 4.0 * u, y + 4.0 * u, 10.0 * u, 10.0 * u),
        2.5 * u,
        col(color, 0.45),
    );
    cv.fill_rr(R::new(x, y, 10.0 * u, 10.0 * u), 2.5 * u, col(color, 1.0));
}

fn draw_toolbar(cv: &Canvas, ed: &Editor, k: RegionKey) -> Result<(), String> {
    let s = cv.s;
    let tg = toolbar_geom(ed, k);
    let rc = ed.draft.region(k);
    let sel = k == ed.selected;
    let pop_here = ed.popover.filter(|p| p.key == k).map(|p| p.kind);
    let accent = accent_rgb(k);
    let nrgb = name_text_rgb(k);

    cv.soft_shadow(tg.rect, 16.0 * s, 10.0 * s, 26.0 * s, (0.0, 0.0, 0.0), 0.45);
    cv.fill_rr(tg.rect, 16.0 * s, hexc("#101722", 0.97));
    let edge = if sel {
        col(AMBER, 0.28)
    } else {
        rgba(1.0, 1.0, 1.0, 0.125)
    };
    cv.stroke_rr(tg.rect, 16.0 * s, edge, 1.0 * s);

    // name pill
    cv.fill_rr(tg.name, 10.0 * s, col(accent, 0.105));
    cv.stroke_rr(tg.name, 10.0 * s, col(accent, 0.22), 1.0 * s);
    cv.fill_circle(
        tg.name.x + 13.0 * s,
        tg.name.cy(),
        3.1 * s,
        col(accent, 0.95),
    );
    let _ = cv.text_in(
        toolbar_name(k),
        R::new(
            tg.name.x + 22.0 * s,
            tg.name.y,
            (tg.name.w - 26.0 * s).max(1.0),
            tg.name.h,
        ),
        11.5 * s,
        true,
        col(nrgb, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // separators
    for x in [
        tg.name.r() + 4.5 * s,
        tg.text.r() + 4.5 * s,
        tg.font.r() + 4.5 * s,
        tg.more.r() + 4.5 * s,
    ] {
        cv.line(
            x,
            tg.rect.y + 16.0 * s,
            x,
            tg.rect.y + 32.0 * s,
            rgba(1.0, 1.0, 1.0, 0.09),
            1.0 * s,
        );
    }

    let pfx = format!("toolbar.{}.", k.key());
    let hv = ed.hover.as_deref();

    // 背景
    let hot = hv == Some(format!("{pfx}bg").as_str());
    let act = pop_here == Some(PopKind::Bg);
    draw_toolbar_button(cv, tg.bg, hot, act);
    let sw = R::new(tg.bg.x + 9.0 * s, tg.bg.y + 10.0 * s, 14.0 * s, 14.0 * s);
    cv.fill_rr(sw, 4.5 * s, hexc(&rc.background_color, 1.0));
    cv.stroke_rr(sw, 4.5 * s, rgba(1.0, 1.0, 1.0, 0.30), 1.0 * s);
    let _ = cv.text_in(
        "背景",
        R::new(tg.bg.x + 29.0 * s, tg.bg.y, 30.0 * s, tg.bg.h),
        12.0 * s,
        false,
        if act {
            col(AMBER_TEXT, 1.0)
        } else {
            col(TEXT1, 0.90)
        },
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // 文字
    let hot = hv == Some(format!("{pfx}text").as_str());
    let act = pop_here == Some(PopKind::Text);
    draw_toolbar_button(cv, tg.text, hot, act);
    let sw = R::new(
        tg.text.x + 9.0 * s,
        tg.text.y + 10.0 * s,
        14.0 * s,
        14.0 * s,
    );
    cv.fill_rr(sw, 4.5 * s, hexc(&rc.color, 1.0));
    cv.stroke_rr(sw, 4.5 * s, rgba(1.0, 1.0, 1.0, 0.30), 1.0 * s);
    let trgb = parse_hex(&rc.color).unwrap_or((1.0, 1.0, 1.0));
    let lum = 0.2126 * trgb.0 + 0.7152 * trgb.1 + 0.0722 * trgb.2;
    let ink = if lum > 0.60 {
        (0.043, 0.055, 0.090)
    } else {
        (1.0, 0.973, 0.918)
    };
    let _ = cv.text_in(
        "A",
        sw,
        9.5 * s,
        true,
        col(ink, 1.0),
        DWRITE_TEXT_ALIGNMENT_CENTER,
    );
    let _ = cv.text_in(
        "文字",
        R::new(tg.text.x + 29.0 * s, tg.text.y, 30.0 * s, tg.text.h),
        12.0 * s,
        false,
        if act {
            col(AMBER_TEXT, 1.0)
        } else {
            col(TEXT1, 0.90)
        },
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // 字号 stepper
    cv.fill_rr(tg.font, 11.0 * s, hexc("#0A1019", 1.0));
    cv.stroke_rr(tg.font, 11.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    let minus_dis = font_disabled(rc, false);
    let plus_dis = font_disabled(rc, true);
    let hot_minus = hv == Some(format!("{pfx}font.minus").as_str()) && !minus_dis;
    let hot_plus = hv == Some(format!("{pfx}font.plus").as_str()) && !plus_dis;
    if hot_minus {
        cv.fill_rr(
            R::new(
                tg.font_minus.x + 0.5 * s,
                tg.font.y + 3.0 * s,
                30.0 * s,
                30.0 * s,
            ),
            8.0 * s,
            rgba(1.0, 1.0, 1.0, 0.06),
        );
    }
    if hot_plus {
        cv.fill_rr(
            R::new(tg.font_plus.x, tg.font.y + 3.0 * s, 30.0 * s, 30.0 * s),
            8.0 * s,
            rgba(1.0, 1.0, 1.0, 0.06),
        );
    }
    let cy = tg.font.cy();
    let half = 4.5 * s;
    let mc = if minus_dis {
        rgba(0.275, 0.322, 0.392, 1.0)
    } else {
        rgba(0.765, 0.808, 0.867, 1.0)
    };
    let pc = if plus_dis {
        rgba(0.275, 0.322, 0.392, 1.0)
    } else {
        rgba(0.945, 0.961, 0.984, 1.0)
    };
    cv.line(
        tg.font_minus.cx() - half,
        cy,
        tg.font_minus.cx() + half,
        cy,
        mc,
        1.6 * s,
    );
    cv.line(
        tg.font_plus.cx() - half,
        cy,
        tg.font_plus.cx() + half,
        cy,
        pc,
        1.6 * s,
    );
    cv.line(
        tg.font_plus.cx(),
        cy - half,
        tg.font_plus.cx(),
        cy + half,
        pc,
        1.6 * s,
    );
    let _ = cv.text_in(
        &format!("{} px", rc.font_size.round() as i32),
        R::new(tg.font.x + 31.0 * s, tg.font.y, 50.0 * s, tg.font.h),
        12.0 * s,
        true,
        rgba(0.929, 0.949, 0.980, 1.0),
        DWRITE_TEXT_ALIGNMENT_CENTER,
    );

    // 阴影 toggle
    let on = rc.shadow_enabled;
    if on {
        cv.fill_rr(tg.shadow, 10.0 * s, col(AMBER, 0.10));
        cv.stroke_rr(tg.shadow, 10.0 * s, col(AMBER, 0.28), 1.0 * s);
    } else {
        cv.fill_rr(tg.shadow, 10.0 * s, rgba(1.0, 1.0, 1.0, 0.03));
        cv.stroke_rr(tg.shadow, 10.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    }
    let icon_rgb = if on {
        (1.0, 0.827, 0.541)
    } else {
        (0.549, 0.600, 0.678)
    };
    draw_shadow_icon(
        cv,
        tg.shadow.x + 9.0 * s,
        tg.shadow.y + 11.0 * s,
        14.0 * s,
        icon_rgb,
    );
    let _ = cv.text_in(
        "阴影",
        R::new(tg.shadow.x + 29.0 * s, tg.shadow.y, 26.0 * s, tg.shadow.h),
        12.0 * s,
        false,
        if on {
            col((1.0, 0.886, 0.690), 1.0)
        } else {
            rgba(0.729, 0.776, 0.847, 1.0)
        },
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    let _ = cv.text_in(
        if on { "开" } else { "关" },
        R::new(
            tg.shadow.x + 52.0 * s,
            tg.shadow.y,
            (tg.shadow.w - 61.0 * s).max(1.0),
            tg.shadow.h,
        ),
        11.0 * s,
        true,
        if on {
            col(AMBER_HOVER, 1.0)
        } else {
            rgba(0.459, 0.510, 0.596, 1.0)
        },
        DWRITE_TEXT_ALIGNMENT_TRAILING,
    );

    // 更多
    let hot = hv == Some(format!("{pfx}shadow.more").as_str());
    let act = pop_here == Some(PopKind::Shadow);
    draw_toolbar_button(cv, tg.more, hot, act);
    let mcol: Rgb = if act {
        AMBER_TEXT
    } else {
        (0.659, 0.702, 0.780)
    };
    let _ = cv.text_in(
        "更多",
        R::new(tg.more.x + 9.0 * s, tg.more.y, 26.0 * s, tg.more.h),
        12.0 * s,
        false,
        col(mcol, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    let cxc = tg.more.x + 42.0 * s;
    let cyc = tg.more.cy();
    cv.polyline(
        &[
            (cxc - 4.5 * s, cyc - 2.2 * s),
            (cxc, cyc + 2.4 * s),
            (cxc + 4.5 * s, cyc - 2.2 * s),
        ],
        col(mcol, 1.0),
        1.6 * s,
    );

    // 延迟消失 — per-region linger_ms stepper (0.0 s … 60.0 s, 100 ms steps)
    let lr = tg.linger;
    cv.fill_rr(lr.rect, 11.0 * s, hexc("#0A1019", 1.0));
    cv.stroke_rr(lr.rect, 11.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    let lminus_dis = linger_disabled(rc.linger_ms, -1);
    let lplus_dis = linger_disabled(rc.linger_ms, 1);
    let hot_lminus = hv == Some(format!("{pfx}linger.minus").as_str()) && !lminus_dis;
    let hot_lplus = hv == Some(format!("{pfx}linger.plus").as_str()) && !lplus_dis;
    if hot_lminus {
        cv.fill_rr(
            R::new(
                lr.minus.x + 1.0 * s,
                lr.minus.y + 4.0 * s,
                lr.minus.w - 2.0 * s,
                lr.minus.h - 8.0 * s,
            ),
            8.0 * s,
            rgba(1.0, 1.0, 1.0, 0.06),
        );
    }
    if hot_lplus {
        cv.fill_rr(
            R::new(
                lr.plus.x + 1.0 * s,
                lr.plus.y + 4.0 * s,
                lr.plus.w - 2.0 * s,
                lr.plus.h - 8.0 * s,
            ),
            8.0 * s,
            rgba(1.0, 1.0, 1.0, 0.06),
        );
    }
    let lcy = lr.rect.cy();
    let lmcol = if lminus_dis {
        rgba(0.275, 0.322, 0.392, 1.0)
    } else {
        rgba(0.765, 0.808, 0.867, 1.0)
    };
    let lpcol = if lplus_dis {
        rgba(0.275, 0.322, 0.392, 1.0)
    } else {
        rgba(0.945, 0.961, 0.984, 1.0)
    };
    draw_plus_minus(cv, lr.minus.cx(), lcy, false, lmcol, s);
    draw_plus_minus(cv, lr.plus.cx(), lcy, true, lpcol, s);
    let _ = cv.text_in(
        &linger_text(rc.linger_ms),
        lr.value,
        12.0 * s,
        true,
        rgba(0.929, 0.949, 0.980, 1.0),
        DWRITE_TEXT_ALIGNMENT_CENTER,
    );
    let _ = cv.text_in(
        "延迟消失",
        tg.linger_label,
        11.5 * s,
        false,
        col(BAR_LABEL, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // 显示歌词条数 — music-only stepper (1..=7 entries). Only present in the
    // music toolbar while music is the selected region; other regions and
    // unselected toolbars never reserve the space or draw the controls.
    if k == RegionKey::Music && sel {
        let yr = tg.lyrics;
        cv.line(
            tg.linger.rect.r() + 4.5 * s,
            tg.rect.y + 16.0 * s,
            tg.linger.rect.r() + 4.5 * s,
            tg.rect.y + 32.0 * s,
            rgba(1.0, 1.0, 1.0, 0.09),
            1.0 * s,
        );
        cv.fill_rr(yr.rect, 11.0 * s, hexc("#0A1019", 1.0));
        cv.stroke_rr(yr.rect, 11.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
        let yminus_dis = lyric_disabled(rc.lyric_lines, -1);
        let yplus_dis = lyric_disabled(rc.lyric_lines, 1);
        let hot_yminus = hv == Some(format!("{pfx}lyrics.minus").as_str()) && !yminus_dis;
        let hot_yplus = hv == Some(format!("{pfx}lyrics.plus").as_str()) && !yplus_dis;
        if hot_yminus {
            cv.fill_rr(
                R::new(
                    yr.minus.x + 1.0 * s,
                    yr.minus.y + 4.0 * s,
                    yr.minus.w - 2.0 * s,
                    yr.minus.h - 8.0 * s,
                ),
                8.0 * s,
                rgba(1.0, 1.0, 1.0, 0.06),
            );
        }
        if hot_yplus {
            cv.fill_rr(
                R::new(
                    yr.plus.x + 1.0 * s,
                    yr.plus.y + 4.0 * s,
                    yr.plus.w - 2.0 * s,
                    yr.plus.h - 8.0 * s,
                ),
                8.0 * s,
                rgba(1.0, 1.0, 1.0, 0.06),
            );
        }
        let ycy = yr.rect.cy();
        let ymcol = if yminus_dis {
            rgba(0.275, 0.322, 0.392, 1.0)
        } else {
            rgba(0.765, 0.808, 0.867, 1.0)
        };
        let ypcol = if yplus_dis {
            rgba(0.275, 0.322, 0.392, 1.0)
        } else {
            rgba(0.945, 0.961, 0.984, 1.0)
        };
        draw_plus_minus(cv, yr.minus.cx(), ycy, false, ymcol, s);
        draw_plus_minus(cv, yr.plus.cx(), ycy, true, ypcol, s);
        let _ = cv.text_in(
            &lyric_text(rc.lyric_lines),
            yr.value,
            12.0 * s,
            true,
            rgba(0.929, 0.949, 0.980, 1.0),
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        let _ = cv.text_in(
            "显示歌词条数",
            tg.lyrics_label,
            11.5 * s,
            false,
            col(BAR_LABEL, 1.0),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let row = tg.highlight;
        let track = R::new(row.x + 4. * s, row.y + 5. * s, 38. * s, 22. * s);
        draw_switch(cv, track, rc.estimated_highlight, 1.);
        let _ = cv.text_in(
            "逐字亮起（估算）",
            R::new(track.r() + 8. * s, row.y, 114. * s, row.h),
            12. * s,
            true,
            col(AMBER, 1.),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let button = highlight_button(&tg, s);
        draw_toolbar_button(
            cv,
            button,
            hv == Some("toolbar.music.highlight.color"),
            false,
        );
        let chip = R::new(button.x + 10. * s, button.y + 7. * s, 18. * s, 18. * s);
        cv.fill_rr(chip, 4. * s, hexc(&rc.highlight_color, 1.));
        cv.stroke_rr(chip, 4. * s, col(TEXT1, 0.5), s);
        let _ = cv.text_in(
            "亮起颜色",
            R::new(chip.r() + 8. * s, row.y, 70. * s, row.h),
            12. * s,
            false,
            col(TEXT1, 1.),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let _ = cv.text_in(
            "按歌词时长估算进度，可能与演唱不同步。",
            R::new(
                button.r() + 12. * s,
                row.y,
                tg.rect.r() - button.r() - 20. * s,
                row.h,
            ),
            12. * s,
            false,
            col(BAR_LABEL, 1.),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }
    Ok(())
}

// ---- bottom global bar -----------------------------------------------------

fn draw_plus_minus(cv: &Canvas, cx: f32, cy: f32, plus: bool, color: D2D1_COLOR_F, unit: f32) {
    let h = 4.5 * unit;
    cv.line(cx - h, cy, cx + h, cy, color, 1.6 * unit);
    if plus {
        cv.line(cx, cy - h, cx, cy + h, color, 1.6 * unit);
    }
}

fn draw_reset_icon(cv: &Canvas, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F) {
    let rad = size * 0.34;
    let start = -50.0f32.to_radians();
    let end = 235.0f32.to_radians();
    let n = 16;
    let mut pts: Vec<(f32, f32)> = Vec::new();
    for i in 0..=n {
        let a = start + (end - start) * i as f32 / n as f32;
        pts.push((cx + rad * a.cos(), cy + rad * a.sin()));
    }
    cv.polyline(&pts, color, 1.6 * size / 14.0);
    // arrowhead at the start of the arc, pointing back along the tangent
    let e = pts[0];
    let tangent = (e.0 - pts[1].0, e.1 - pts[1].1);
    let tl = (tangent.0 * tangent.0 + tangent.1 * tangent.1)
        .sqrt()
        .max(0.001);
    let tx = tangent.0 / tl;
    let ty = tangent.1 / tl;
    let nx = -ty;
    let ny = tx;
    let l = size * 0.30;
    let w = size * 0.22;
    cv.line(
        e.0,
        e.1,
        e.0 + tx * l + nx * w,
        e.1 + ty * l + ny * w,
        color,
        1.6 * size / 14.0,
    );
    cv.line(
        e.0,
        e.1,
        e.0 + tx * l - nx * w,
        e.1 + ty * l - ny * w,
        color,
        1.6 * size / 14.0,
    );
}

fn draw_check(cv: &Canvas, cx: f32, cy: f32, size: f32, color: D2D1_COLOR_F) {
    let s = size / 14.0;
    cv.polyline(
        &[
            (cx - 6.5 * s, cy + 0.4 * s),
            (cx - 2.0 * s, cy + 4.8 * s),
            (cx + 6.5 * s, cy - 4.6 * s),
        ],
        color,
        1.9 * s,
    );
}

fn draw_bar_step(cv: &Canvas, ed: &Editor, sg: &StepGeom, value: &str, is_opacity: bool) {
    let s = cv.s;
    cv.fill_rr(sg.rect, 10.0 * s, hexc("#0A1019", 1.0));
    cv.stroke_rr(sg.rect, 10.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    let hv = ed.hover.as_deref();
    let minus_dis = if is_opacity {
        ed.draft.opacity <= 0.2001
    } else {
        ed.draft.delay_ms <= 0
    };
    let plus_dis = if is_opacity {
        ed.draft.opacity >= 0.9999
    } else {
        ed.draft.delay_ms >= 2000
    };
    let pre = if is_opacity {
        "editor.opacity"
    } else {
        "editor.delay"
    };
    let hot_m = hv == Some(format!("{pre}.minus").as_str()) && !minus_dis;
    let hot_p = hv == Some(format!("{pre}.plus").as_str()) && !plus_dis;
    if hot_m {
        cv.fill_rr(
            R::new(
                sg.minus.x + 2.0 * s,
                sg.minus.y + 2.0 * s,
                sg.minus.w - 4.0 * s,
                sg.minus.h - 4.0 * s,
            ),
            8.0 * s,
            rgba(1.0, 1.0, 1.0, 0.07),
        );
    }
    if hot_p {
        cv.fill_rr(
            R::new(
                sg.plus.x + 2.0 * s,
                sg.plus.y + 2.0 * s,
                sg.plus.w - 4.0 * s,
                sg.plus.h - 4.0 * s,
            ),
            8.0 * s,
            rgba(1.0, 1.0, 1.0, 0.07),
        );
    }
    let cy = sg.rect.cy();
    let mcol = if minus_dis {
        rgba(0.275, 0.322, 0.392, 1.0)
    } else {
        rgba(0.765, 0.808, 0.867, 1.0)
    };
    let pcol = if plus_dis {
        rgba(0.275, 0.322, 0.392, 1.0)
    } else {
        rgba(0.945, 0.961, 0.984, 1.0)
    };
    draw_plus_minus(cv, sg.minus.cx(), cy, false, mcol, s);
    draw_plus_minus(cv, sg.plus.cx(), cy, true, pcol, s);
    let _ = cv.text_in(
        value,
        sg.value,
        12.5 * s,
        true,
        rgba(0.945, 0.961, 0.984, 1.0),
        DWRITE_TEXT_ALIGNMENT_CENTER,
    );
}

fn draw_bottom_bar(cv: &Canvas, ed: &Editor) -> Result<(), String> {
    let s = cv.s;
    if dragging(ed) {
        return Ok(());
    }
    let bg = bar_geom(ed);
    if ed.folded {
        draw_fold_button(cv, ed, &bg);
        return Ok(());
    }
    let r = bg.rect;
    let hv = ed.hover.as_deref();

    cv.soft_shadow(r, 24.0 * s, 18.0 * s, 38.0 * s, (0.0, 0.0, 0.0), 0.55);
    cv.fill_grad_rr(r, 24.0 * s, hexc("#111925", 0.975), hexc("#0C121D", 0.975));
    cv.stroke_rr(r, 24.0 * s, rgba(1.0, 1.0, 1.0, 0.105), 1.0 * s);

    draw_fold_button(cv, ed, &bg);
    let sub_x = r.x + 122.0 * s;
    let sub_w = (bg.categories_label.x - 8.0 * s - sub_x).max(10.0 * s);
    if ed.categories_locked {
        // The subtitle slot becomes the lock notice while recognition runs.
        let _ = cv.text_in(
            CAT_HINT,
            R::new(sub_x, r.y + 22.0 * s, sub_w, 20.0 * s),
            11.0 * s,
            false,
            col((1.0, 0.78, 0.55), 0.95),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    } else {
        draw_presets(cv, ed, &bg);
    }

    // 识别类别: four multi-select toggles (radio / music / npc / police) in
    // the first row's free space. Locked (recognition running) they keep
    // showing the current selection but are dimmed and not interactive.
    let locked = ed.categories_locked;
    let _ = cv.text_in(
        "识别类别",
        bg.categories_label,
        11.5 * s,
        false,
        col(BAR_LABEL, if locked { 0.62 } else { 1.0 }),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    for k in RegionKey::ALL {
        let cr = bg.categories[k.index()];
        let on = ed.draft.is_region_enabled(k);
        let id = format!("editor.category.{}", k.kind_key());
        let hot = ed.hover.as_deref() == Some(id.as_str()) && !category_toggle_disabled(ed, k);
        let a = accent_rgb(k);
        let dim = if locked { 0.55 } else { 1.0 };
        if on {
            cv.fill_rr(cr, 9.0 * s, col(a, (if hot { 0.24 } else { 0.12 }) * dim));
            cv.stroke_rr(
                cr,
                9.0 * s,
                col(a, (if hot { 0.72 } else { 0.36 }) * dim),
                1.0 * s,
            );
            cv.fill_circle(cr.x + 9.5 * s, cr.cy(), 2.6 * s, col(a, 0.95 * dim));
        } else if hot {
            cv.fill_rr(cr, 9.0 * s, rgba(1.0, 1.0, 1.0, 0.085));
            cv.stroke_rr(cr, 9.0 * s, rgba(1.0, 1.0, 1.0, 0.26), 1.0 * s);
            cv.fill_circle(cr.x + 9.5 * s, cr.cy(), 2.6 * s, rgba(1.0, 1.0, 1.0, 0.42));
        } else {
            cv.fill_rr(cr, 9.0 * s, rgba(1.0, 1.0, 1.0, 0.03 * dim));
            cv.stroke_rr(cr, 9.0 * s, rgba(1.0, 1.0, 1.0, 0.08 * dim), 1.0 * s);
            cv.fill_circle(
                cr.x + 9.5 * s,
                cr.cy(),
                2.6 * s,
                rgba(1.0, 1.0, 1.0, 0.26 * dim),
            );
        }
        let tc: Rgb = if on {
            if hot {
                (1.0, 0.98, 0.94)
            } else {
                name_text_rgb(k)
            }
        } else {
            (0.66, 0.70, 0.78)
        };
        let ta = if locked {
            0.58
        } else if on {
            1.0
        } else {
            0.96
        };
        let _ = cv.text_in(
            toolbar_name(k),
            R::new(cr.x + 15.5 * s, cr.y, cr.w - 17.0 * s, cr.h),
            11.0 * s,
            on,
            col(tc, ta),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }

    // 恢复默认 (ghost)
    let hot = hv == Some("editor.restore_defaults");
    if hot {
        cv.fill_rr(bg.restore, 11.0 * s, col(AMBER, 0.08));
    }
    let label = "恢复默认";
    let rfs = 12.5 * s;
    let lw = cv.measure(label, rfs, false);
    let total = 14.0 * s + 5.0 * s + lw;
    let sx = bg.restore.x + (bg.restore.w - total) * 0.5;
    let c: Rgb = if hot {
        (1.0, 0.851, 0.557)
    } else {
        (0.706, 0.749, 0.820)
    };
    draw_reset_icon(cv, sx + 7.0 * s, bg.restore.cy(), 14.0 * s, col(c, 1.0));
    let _ = cv.text_in(
        label,
        R::new(sx + 19.0 * s, bg.restore.y, lw + 6.0 * s, bg.restore.h),
        rfs,
        false,
        col(c, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // 取消
    let hot = hv == Some("editor.cancel");
    cv.fill_rr(
        bg.cancel,
        11.0 * s,
        rgba(1.0, 1.0, 1.0, if hot { 0.075 } else { 0.04 }),
    );
    cv.stroke_rr(
        bg.cancel,
        11.0 * s,
        rgba(1.0, 1.0, 1.0, if hot { 0.16 } else { 0.085 }),
        1.0 * s,
    );
    let _ = cv.text_in(
        "取消",
        bg.cancel,
        13.0 * s,
        false,
        rgba(0.847, 0.878, 0.933, 1.0),
        DWRITE_TEXT_ALIGNMENT_CENTER,
    );

    // 保存并关闭 (amber primary)
    let hot = hv == Some("editor.save");
    cv.soft_shadow(
        bg.save,
        11.0 * s,
        6.0 * s,
        16.0 * s,
        (1.0, 0.658, 0.259),
        0.22,
    );
    if hot {
        cv.fill_grad_rr(
            bg.save,
            11.0 * s,
            hexc("#FFE0A0", 1.0),
            hexc("#FFC767", 1.0),
        );
    } else {
        cv.fill_grad_rr(
            bg.save,
            11.0 * s,
            hexc("#FFD27D", 1.0),
            hexc("#FFB84D", 1.0),
        );
    }
    cv.stroke_rr(bg.save, 11.0 * s, rgba(1.0, 1.0, 1.0, 0.16), 1.0 * s);
    let label = "保存并关闭";
    let sfs = 13.0 * s;
    let lw = cv.measure(label, sfs, true);
    let total = 14.0 * s + 6.0 * s + lw;
    let sx = bg.save.cx() - total * 0.5;
    draw_check(cv, sx + 7.0 * s, bg.save.cy(), 14.0 * s, col(DARK_INK, 1.0));
    let _ = cv.text_in(
        label,
        R::new(sx + 20.0 * s, bg.save.y, lw + 6.0 * s, bg.save.h),
        sfs,
        true,
        col(DARK_INK, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // subtitle: 字幕模式 + segmented slot
    let _ = cv.text_in(
        "字幕模式",
        R::new(r.x + 24.0 * s, bg.mode_slot.y, 64.0 * s, 34.0 * s),
        12.0 * s,
        false,
        col(BAR_LABEL, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    cv.fill_rr(bg.mode_slot, 10.0 * s, hexc("#0A1019", 1.0));
    cv.stroke_rr(bg.mode_slot, 10.0 * s, rgba(1.0, 1.0, 1.0, 0.08), 1.0 * s);
    for (i, m) in MODES.into_iter().enumerate() {
        let sr = bg.mode_segs[i];
        let on = ed.draft.mode == m;
        let id = format!("editor.mode.{}", mode_id(m));
        let hot = hv == Some(id.as_str());
        let (fill, edge, tc, bold) = if on {
            (
                col(AMBER, 0.14),
                col(AMBER, 0.32),
                (1.0, 0.886, 0.690),
                true,
            )
        } else if hot {
            (
                rgba(1.0, 1.0, 1.0, 0.04),
                rgba(1.0, 1.0, 1.0, 0.0),
                TEXT1,
                false,
            )
        } else {
            (
                rgba(1.0, 1.0, 1.0, 0.0),
                rgba(1.0, 1.0, 1.0, 0.0),
                TEXT2,
                false,
            )
        };
        cv.fill_rr(sr, 8.0 * s, fill);
        if on {
            cv.stroke_rr(sr, 8.0 * s, edge, 1.0 * s);
        }
        let _ = cv.text_in(
            mode_label(m),
            sr,
            12.0 * s,
            bold,
            col(tc, 1.0),
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
    }

    // right group: opacity stepper + delay stepper, labels to their left
    let op = ed.draft.opacity;
    let op_val = format!("{:.0}%", (op * 100.0).round());
    let label_w = 72.0 * s;
    let _ = cv.text_in(
        "整体不透明度",
        R::new(
            bg.opacity.rect.x - 8.0 * s - label_w,
            bg.opacity.rect.y,
            label_w,
            bg.opacity.rect.h,
        ),
        12.0 * s,
        false,
        col(BAR_LABEL, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    draw_bar_step(cv, ed, &bg.opacity, &op_val, true);
    let d = ed.draft.delay_ms;
    let d_val = format!("{d} ms");
    let dl_w = 48.0 * s;
    let _ = cv.text_in(
        "字幕延迟",
        R::new(
            bg.delay.rect.x - 8.0 * s - dl_w,
            bg.delay.rect.y,
            dl_w,
            bg.delay.rect.h,
        ),
        12.0 * s,
        false,
        col(BAR_LABEL, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    draw_bar_step(cv, ed, &bg.delay, &d_val, false);
    Ok(())
}

// ---- popovers --------------------------------------------------------------

fn draw_switch(cv: &Canvas, track: R, on: bool, dim: f32) {
    let s = cv.s;
    cv.fill_rr(
        track,
        track.h * 0.5,
        if on {
            col(AMBER, dim)
        } else {
            rgba(1.0, 1.0, 1.0, 0.13 * dim)
        },
    );
    let kr = 8.0 * s;
    let kx = if on {
        track.r() - 10.0 * s
    } else {
        track.x + 10.0 * s
    };
    let kc = if on {
        col(DARK_INK, dim)
    } else {
        rgba(0.659, 0.702, 0.780, dim)
    };
    cv.fill_circle(kx, track.cy(), kr, kc);
}

fn draw_pop_step_btn(cv: &Canvas, r: R, plus: bool, hot: bool, enabled: bool, dim: f32) {
    let s = cv.s;
    let a = if dim < 0.999 { dim } else { 1.0 };
    let fill = rgba(
        1.0,
        1.0,
        1.0,
        (if hot && enabled { 0.09 } else { 0.045 }) * a,
    );
    cv.fill_rr(r, 8.0 * s, fill);
    cv.stroke_rr(r, 8.0 * s, rgba(1.0, 1.0, 1.0, 0.085 * a), 1.0 * s);
    let c = if enabled {
        if plus {
            rgba(0.945, 0.961, 0.984, 1.0)
        } else {
            rgba(0.765, 0.808, 0.867, 1.0)
        }
    } else {
        rgba(0.275, 0.322, 0.392, a)
    };
    draw_plus_minus(cv, r.cx(), r.cy(), plus, c, s);
}

fn draw_popover(cv: &Canvas, ed: &Editor, pg: &PopGeom) -> Result<(), String> {
    let s = cv.s;
    let r = pg.rect;
    let k = ed.selected;
    let rc = ed.draft.region(k);
    let hv = ed.hover.as_deref();

    cv.soft_shadow(r, 16.0 * s, 18.0 * s, 36.0 * s, (0.0, 0.0, 0.0), 0.55);
    cv.fill_rr(r, 16.0 * s, hexc("#141B27", 0.985));
    cv.stroke_rr(r, 16.0 * s, rgba(1.0, 1.0, 1.0, 0.14), 1.0 * s);

    let (title, hex): (&str, &str) = match pg.kind {
        PopKind::Bg => ("卡片背景", rc.background_color.as_str()),
        PopKind::Text => ("文字颜色", rc.color.as_str()),
        PopKind::Shadow => ("文字阴影", rc.shadow_color.as_str()),
    };
    let _ = cv.text_in(
        title,
        R::new(r.x + 16.0 * s, r.y + 13.0 * s, 170.0 * s, 24.0 * s),
        13.0 * s,
        true,
        col(TEXT1, 1.0),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );
    let hexs = hex.to_uppercase();
    let hex_y = if pg.kind == PopKind::Shadow { 42. } else { 13. };
    let _ = cv.text_in(
        &hexs,
        R::new(
            r.x + 150.0 * s,
            r.y + hex_y * s,
            (r.w - 150.0 * s - 16.0 * s).max(1.0),
            24.0 * s,
        ),
        11.0 * s,
        false,
        hexc("#8E9BAF", 1.0),
        DWRITE_TEXT_ALIGNMENT_TRAILING,
    );

    let button = pg.color_button;
    let dim = if pg.kind == PopKind::Shadow && !rc.shadow_enabled {
        0.36
    } else {
        1.
    };
    let hot = hv == Some(format!("{}.color", pg.kind.id()).as_str());
    draw_toolbar_button(cv, button, hot, false);
    let chip = R::new(button.x + 10. * s, button.y + 9. * s, 68. * s, 36. * s);
    cv.fill_rr(chip, 6. * s, hexc(hex, dim));
    cv.stroke_rr(chip, 6. * s, col(TEXT1, 0.4 * dim), s);
    let _ = cv.text_in(
        "点击选择颜色",
        R::new(chip.r() + 16. * s, button.y, 130. * s, button.h),
        13. * s,
        true,
        col(TEXT1, dim),
        DWRITE_TEXT_ALIGNMENT_LEADING,
    );

    // 阴影 popover: enabled row + colour label + divider (above the rows)
    if pg.kind == PopKind::Shadow {
        let track = R::new(
            r.r() - 16.0 * s - 36.0 * s,
            r.y + 17.0 * s,
            36.0 * s,
            20.0 * s,
        );
        draw_switch(cv, track, rc.shadow_enabled, 1.0);
        let _ = cv.text_in(
            "启用",
            R::new(
                track.x - 8.0 * s - 42.0 * s,
                r.y + 16.0 * s,
                42.0 * s,
                22.0 * s,
            ),
            11.5 * s,
            false,
            col(TEXT2, 1.0),
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );
        let dim = if rc.shadow_enabled { 1.0 } else { 0.36 };
        let _ = cv.text_in(
            "阴影颜色",
            R::new(r.x + 16.0 * s, r.y + 44.0 * s, 120.0 * s, 20.0 * s),
            12.0 * s,
            false,
            col(TEXT2, dim),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        cv.line(
            r.x + 16.0 * s,
            r.y + 144.0 * s,
            r.r() - 16.0 * s,
            r.y + 144.0 * s,
            rgba(1.0, 1.0, 1.0, 0.075 * dim),
            1.0 * s,
        );
    }

    // stepper rows (bgpop opacity / shadowpop 4 rows)
    let dim = if pg.kind == PopKind::Shadow && !rc.shadow_enabled {
        0.36
    } else {
        1.0
    };
    for (field, row) in &pg.rows {
        let cy = row.minus.cy();
        let _ = cv.text_in(
            field.label(),
            R::new(r.x + 16.0 * s, cy - 10.0 * s, 104.0 * s, 20.0 * s),
            12.0 * s,
            false,
            col(TEXT2, dim),
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let val = field_value_text(*field, rc);
        let _ = cv.text_in(
            &val,
            R::new(
                row.minus.r(),
                row.minus.y,
                row.plus.x - row.minus.r(),
                row.minus.h,
            ),
            12.5 * s,
            true,
            col((0.945, 0.961, 0.984), dim),
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
        for dir in [-1i32, 1i32] {
            let rect = if dir < 0 { row.minus } else { row.plus };
            let enabled = dim >= 0.999 && !field_disabled(rc, *field, dir);
            let id = format!("{}.{}", field.id(), if dir < 0 { "minus" } else { "plus" });
            let hot = enabled && hv == Some(id.as_str());
            draw_pop_step_btn(cv, rect, dir > 0, hot, enabled, dim);
        }
    }
    Ok(())
}

// ---- top-level paint -------------------------------------------------------

fn draw_editor(cv: &Canvas, ed: &Editor) -> Result<(), String> {
    // 1. full-screen scrim: the desktop/game stays visible underneath.
    cv.fill_rect(
        R::new(0.0, 0.0, cv.w, cv.h),
        rgba(4.0 / 255.0, 7.0 / 255.0, 12.0 / 255.0, 0.60),
    );
    // 2. preview cards (selected last, on top)
    for k in paint_order(ed.selected) {
        draw_region(cv, ed, k)?;
    }
    // 3. selection ring + 8 handles, then the hint capsule
    draw_selection(cv, ed);
    if dragging(ed) {
        return Ok(());
    }
    draw_hint(cv, ed);
    // 4. toolbars (selected last, on top)
    for k in paint_order(ed.selected) {
        draw_toolbar(cv, ed, k)?;
    }
    // 5. bottom global bar
    draw_bottom_bar(cv, ed)?;
    // 6. popover, top-most
    if let Some(pg) = pop_geom(ed) {
        draw_popover(cv, ed, &pg)?;
    }
    draw_number_focus(cv, ed);
    Ok(())
}

// ---- cached rendering resources --------------------------------------------

/// Process-wide Direct2D / DirectWrite objects. Creating any of these costs
/// tens to hundreds of milliseconds, so they are created once and reused.
struct Globals {
    d2d: ID2D1Factory,
    dw: IDWriteFactory,
    stroke: ID2D1StrokeStyle,
}

// COM interface pointers owned by this process; only used on the UI thread
// (under the `STATE` lock or during `GLOBALS` initialisation).
unsafe impl Send for Globals {}
unsafe impl Sync for Globals {}

static GLOBALS: OnceLock<Result<Globals, String>> = OnceLock::new();

fn globals() -> Result<&'static Globals, String> {
    let r = GLOBALS.get_or_init(|| unsafe {
        let d2d: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .map_err(|e| format!("D2D1CreateFactory: {e}"))?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
            .map_err(|e| format!("DWriteCreateFactory: {e}"))?;
        let sp = D2D1_STROKE_STYLE_PROPERTIES {
            startCap: D2D1_CAP_STYLE_ROUND,
            endCap: D2D1_CAP_STYLE_ROUND,
            dashCap: D2D1_CAP_STYLE_ROUND,
            lineJoin: D2D1_LINE_JOIN_ROUND,
            miterLimit: 10.0,
            dashStyle: D2D1_DASH_STYLE_SOLID,
            dashOffset: 0.0,
        };
        let stroke: ID2D1StrokeStyle = d2d
            .CreateStrokeStyle(&sp, None)
            .map_err(|e| format!("CreateStrokeStyle: {e}"))?;
        Ok(Globals { d2d, dw, stroke })
    });
    r.as_ref().map_err(|e| e.clone())
}

/// A layered-window surface that can be redrawn many times: a top-down
/// 32-bpp DIB section selected into a memory DC, plus a Direct2D DC render
/// target and one reusable solid brush bound to it.
struct RenderCache {
    w: i32,
    h: i32,
    memdc: HDC,
    hbmp: HBITMAP,
    old: HGDIOBJ,
    target: Option<(ID2D1DCRenderTarget, ID2D1SolidColorBrush)>,
}

impl RenderCache {
    unsafe fn new(d2d: &ID2D1Factory, w: i32, h: i32) -> Result<Self, String> {
        unsafe {
            let memdc = CreateCompatibleDC(None);
            if memdc.is_invalid() {
                return Err("CreateCompatibleDC 失败".into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let hbmp = match CreateDIBSection(Some(memdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(memdc);
                    return Err(format!("CreateDIBSection 失败：{e}"));
                }
            };
            let old = SelectObject(memdc, HGDIOBJ(hbmp.0));
            let mut rc = Self {
                w,
                h,
                memdc,
                hbmp,
                old,
                target: None,
            };
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                minLevel: D2D1_FEATURE_LEVEL_DEFAULT,
            };
            let rt: ID2D1DCRenderTarget = d2d
                .CreateDCRenderTarget(&props)
                .map_err(|e| format!("CreateDCRenderTarget: {e}"))?;
            let brush = rt
                .CreateSolidColorBrush(
                    &D2D1_COLOR_F {
                        r: 1.0,
                        g: 1.0,
                        b: 1.0,
                        a: 1.0,
                    },
                    None,
                )
                .map_err(|e| format!("CreateSolidColorBrush: {e}"))?;
            rc.target = Some((rt, brush));
            Ok(rc)
        }
    }

    fn target(&self) -> (&ID2D1DCRenderTarget, &ID2D1SolidColorBrush) {
        let (rt, brush) = self.target.as_ref().expect("RenderCache target");
        (rt, brush)
    }
}

impl Drop for RenderCache {
    fn drop(&mut self) {
        unsafe {
            // Release the Direct2D objects while the DC and bitmap are alive.
            drop(self.target.take());
            let _ = SelectObject(self.memdc, self.old);
            let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
            let _ = DeleteDC(self.memdc);
        }
    }
}

fn paint(ed: &mut Editor) -> Result<(), String> {
    unsafe {
        let g = globals()?;
        let w = ed.cw.max(1.0) as i32;
        let h = ed.ch.max(1.0) as i32;
        let needs_new = match ed.render.as_ref() {
            Some(r) => r.w != w || r.h != h,
            None => true,
        };
        if needs_new {
            ed.render = None;
            ed.render = Some(RenderCache::new(&g.d2d, w, h)?);
        }
        let rc = ed.render.as_ref().expect("render cache");
        let (rt, brush) = rc.target();
        let bind = RECT {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        };
        rt.BindDC(rc.memdc, &bind)
            .map_err(|e| format!("BindDC: {e}"))?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        rt.BeginDraw();
        let transparent = D2D1_COLOR_F {
            r: 0.0,
            g: 0.0,
            b: 0.0,
            a: 0.0,
        };
        rt.Clear(Some(&transparent));
        let cv = Canvas {
            rt,
            dw: &g.dw,
            brush: brush.clone(),
            stroke: g.stroke.clone(),
            s: ed.scale,
            w: w as f32,
            h: h as f32,
        };
        let drawn = draw_editor(&cv, ed);
        let ended = if drawn.is_ok() {
            rt.EndDraw(None, None)
                .map_err(|e| format!("Direct2D EndDraw 失败：{e}"))
        } else {
            // Close the Direct2D frame even when drawing bailed out early.
            let _ = rt.EndDraw(None, None);
            Ok(())
        };
        drop(cv);
        if let Err(e) = drawn.and(ended) {
            // Start from a fresh target next time (e.g. D2DERR_RECREATE_TARGET).
            ed.render = None;
            return Err(e);
        }
        let rc = ed.render.as_ref().expect("render cache");
        let screen_dc = GetDC(None);
        let dst = POINT {
            x: ed.work.left,
            y: ed.work.top,
        };
        let size = SIZE { cx: w, cy: h };
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let up = UpdateLayeredWindow(
            ed.hwnd,
            Some(screen_dc),
            Some(&dst),
            Some(&size),
            Some(rc.memdc),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        );
        let _ = ReleaseDC(None, screen_dc);
        up.map_err(|e| format!("UpdateLayeredWindow 失败：{e}"))
    }
}

// ---- window procedure ------------------------------------------------------

#[derive(Default)]
struct Post {
    pick: Option<(RegionKey, ColorField, COLORREF, PickerAnchor)>,
    hide: bool,
    set_capture: bool,
    release_capture: bool,
}

fn lp_xy(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x, y)
}

fn track_leave(hwnd: HWND) {
    unsafe {
        let mut t = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        let _ = TrackMouseEvent(&mut t);
    }
}

fn handle_ui_message(
    ed: &mut Editor,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> (Option<EditorOutcome>, Post) {
    let mut post = Post::default();
    match msg {
        WM_LBUTTONDOWN => {
            let (x, y) = lp_xy(lparam);
            if let Some(o) = on_mouse_down(ed, x, y) {
                post.hide = true;
                post.release_capture = true;
                return (Some(o), post);
            }
            if ed.drag.is_some() {
                post.set_capture = true;
            }
            let hit = hit_test(ed, x, y);
            let nh = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
            set_cursor_for(ed, hit.as_ref());
            ed.hover = nh;
            let _ = paint(ed);
        }
        WM_MOUSEMOVE => {
            let (x, y) = lp_xy(lparam);
            let left = (wparam.0 & 0x0001) != 0;
            if ed.drag.is_some() {
                if left {
                    if update_drag(ed, x, y) {
                        let _ = paint(ed);
                    }
                } else {
                    end_drag(ed);
                    let _ = paint(ed);
                }
            } else {
                let hit = hit_test(ed, x, y);
                let nh = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                set_cursor_for(ed, hit.as_ref());
                if nh != ed.hover {
                    ed.hover = nh;
                    let _ = paint(ed);
                }
            }
            track_leave(ed.hwnd);
        }
        WM_LBUTTONUP => {
            if end_drag(ed) {
                post.release_capture = true;
                let (x, y) = lp_xy(lparam);
                let hit = hit_test(ed, x, y);
                let nh = hit.as_ref().filter(|h| !h.disabled).map(|h| h.id.clone());
                set_cursor_for(ed, hit.as_ref());
                ed.hover = nh;
                let _ = paint(ed);
            }
        }
        WM_CHAR => {
            if let Some(c) = char::from_u32(wparam.0 as u32)
                && c != '\u{1b}'
                && (ed.input.is_some() || c == '\t')
            {
                editor_key(ed, c);
                let _ = paint(ed);
            }
        }
        WM_KEYDOWN => {
            if wparam.0 == 0x2E && ed.input.is_some() {
                editor_key(ed, '\u{7f}');
                let _ = paint(ed);
            }
            if wparam.0 == 0x1B {
                if editor_key(ed, '\u{1b}') {
                    let _ = paint(ed);
                    return (None, post);
                }
                let o = finish(ed, false);
                post.hide = true;
                post.release_capture = true;
                return (Some(o), post);
            }
        }
        WM_CLOSE => {
            let o = finish(ed, false);
            post.hide = true;
            post.release_capture = true;
            return (Some(o), post);
        }
        WM_MOUSELEAVE if ed.drag.is_none() => {
            if ed.hover.take().is_some() {
                let _ = paint(ed);
            }
            set_cursor_for(ed, None);
        }
        _ => {}
    }
    post.pick = ed.pick.take().map(|(k, field)| {
        let (x, y) = lp_xy(lparam);
        let anchor = PickerAnchor {
            click: POINT {
                x: ed.work.left + x as i32,
                y: ed.work.top + y as i32,
            },
            work: ed.work,
            gap: (12. * ed.scale).round() as i32,
        };
        (
            k,
            field,
            color_ref(color_value(ed.draft.region(k), field)),
            anchor,
        )
    });
    (None, post)
}

const WM_REFIT_EDITOR: u32 = 0x8000 + 0x72;

fn refit_editor(ed: &mut Editor, work: RECT, scale: f32) -> bool {
    let (w, h) = (work.right - work.left, work.bottom - work.top);
    if !(64..=32000).contains(&w)
        || !(64..=32000).contains(&h)
        || (ed.work == work && ed.scale == scale)
    {
        return false;
    }
    commit_number(ed);
    ed.drag = None;
    ed.hover = None;
    ed.popover = None;
    ed.work = work;
    ed.cw = w as f32;
    ed.ch = h as f32;
    ed.scale = scale;
    ed.draft.fit_layout(ed.cw / scale, ed.ch / scale);
    ed.render = None;
    true
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{
            WM_DISPLAYCHANGE, WM_DPICHANGED, WM_SETTINGCHANGE,
        };
        if matches!(msg, WM_DISPLAYCHANGE | WM_SETTINGCHANGE | WM_DPICHANGED) {
            let _ = PostMessageW(Some(hwnd), WM_REFIT_EDITOR, WPARAM(0), LPARAM(0));
        }
        if msg == WM_REFIT_EDITOR {
            let work = super::main_window::primary_work_area();
            let scale = super::main_window::system_scale();
            let mut slot = lock_slot();
            if let Some(ed) = slot.editor.as_mut()
                && ed.hwnd == hwnd
                && ed.open
            {
                let dragging = ed.drag.is_some();
                if refit_editor(ed, work, scale) {
                    if let Ok(widths) = measure_name_widths(scale) {
                        ed.name_w = widths;
                    }
                    let _ = paint(ed);
                    drop(slot);
                    if dragging {
                        let _ = ReleaseCapture();
                    }
                }
            }
            return LRESULT(0);
        }
        if msg == WM_EDITOR_DESTROY {
            let _ = DestroyWindow(hwnd);
            return LRESULT(0);
        }
        if msg == WM_PAINT {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            {
                let mut slot = lock_slot();
                if let Some(ed) = slot.editor.as_mut()
                    && ed.hwnd == hwnd
                    && ed.open
                {
                    let _ = paint(ed);
                }
            }
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        if msg == WM_SETCURSOR {
            if ((lparam.0 & 0xFFFF) as u32) != HTCLIENT {
                return DefWindowProcW(hwnd, msg, wparam, lparam);
            }
            let cursor = {
                let slot = lock_slot();
                slot.editor
                    .as_ref()
                    .filter(|e| e.hwnd == hwnd && e.open)
                    .map(|e| e.cursor)
            };
            return match cursor {
                Some(c) => {
                    apply_cursor(c);
                    LRESULT(1)
                }
                None => DefWindowProcW(hwnd, msg, wparam, lparam),
            };
        }
        let is_ui = matches!(
            msg,
            WM_LBUTTONDOWN
                | WM_MOUSEMOVE
                | WM_LBUTTONUP
                | WM_CHAR
                | WM_KEYDOWN
                | WM_CLOSE
                | WM_MOUSELEAVE
        );
        if !is_ui {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        // Blocking lock, NOT try_lock: while the API thread is serialising a
        // snapshot, a user's click must wait a millisecond, not be dropped.
        // Nothing in this critical section calls a public function that locks
        // the same mutex, and every message-sending side effect (ShowWindow,
        // SetCursor, SetCapture, ReleaseCapture) runs after the guard is gone,
        // so a nested WM_SETCURSOR/WM_PAINT sent from inside those calls can
        // take the lock again without deadlocking.
        let mut outcome: Option<EditorOutcome> = None;
        let mut post = Post::default();
        let mut cursor = CursorKind::Arrow;
        let mut matched = false;
        {
            let mut guard = lock_slot();
            if let Some(ed) = guard.editor.as_mut()
                && ed.hwnd == hwnd
                && ed.open
            {
                matched = true;
                let (o, p) = handle_ui_message(ed, msg, wparam, lparam);
                outcome = o;
                post = p;
                cursor = ed.cursor;
            }
            if let Some(o) = outcome {
                guard.outcome = Some(o);
            }
        }
        if post.hide {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        if post.release_capture {
            let _ = ReleaseCapture();
        }
        if post.set_capture {
            SetCapture(hwnd);
        }
        if let Some((k, field, initial, anchor)) = post.pick {
            choose_color(hwnd, k, field, initial, anchor);
        }
        if matched {
            if matches!(
                msg,
                WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_LBUTTONUP | WM_MOUSELEAVE
            ) {
                apply_cursor(cursor);
            }
            return LRESULT(0);
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

// ---- tests -----------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "opens and automatically cancels a native Windows color dialog"]
    fn picker_native_window_position() {
        use windows::Win32::UI::Controls::Dialogs::{
            CC_ENABLEHOOK, CC_FULLOPEN, CHOOSECOLORW, ChooseColorW,
        };
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, WM_APP, WM_INITDIALOG};
        thread_local! { static OBSERVED: std::cell::Cell<Option<RECT>> = const { std::cell::Cell::new(None) }; }
        unsafe extern "system" fn probe(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> usize {
            unsafe {
                if msg == WM_INITDIALOG {
                    position_picker(hwnd, msg, wp, lp);
                    let _ = PostMessageW(Some(hwnd), WM_APP + 15, WPARAM(0), LPARAM(0));
                } else if msg == WM_APP + 15 {
                    let mut rect = RECT::default();
                    if GetWindowRect(hwnd, &mut rect).is_ok() {
                        OBSERVED.set(Some(rect));
                    }
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                    return 1;
                }
            }
            0
        }
        let work = crate::gui::main_window::primary_work_area();
        let anchor = PickerAnchor {
            click: POINT {
                x: work.left + 60,
                y: work.top + 80,
            },
            work,
            gap: 12,
        };
        let mut custom = [COLORREF(0); 16];
        let mut dialog = CHOOSECOLORW {
            lStructSize: size_of::<CHOOSECOLORW>() as u32,
            Flags: CC_ENABLEHOOK | CC_FULLOPEN,
            lpfnHook: Some(probe),
            lpCustColors: custom.as_mut_ptr(),
            lCustData: LPARAM(std::ptr::from_ref(&anchor) as isize),
            ..Default::default()
        };
        unsafe {
            let _ = ChooseColorW(&mut dialog);
        }
        let rect = OBSERVED.get().unwrap();
        assert_eq!(
            (rect.left, rect.top),
            anchor.origin(rect.right - rect.left, rect.bottom - rect.top)
        );
    }

    #[test]
    fn picker_anchor_respects_edges_and_taskbar() {
        let mut anchor = PickerAnchor {
            click: POINT { x: -950, y: 60 },
            work: RECT {
                left: -1000,
                top: 40,
                right: 0,
                bottom: 740,
            },
            gap: 18,
        };
        assert_eq!(anchor.origin(420, 300), (-932, 78));
        anchor.click = POINT { x: -10, y: 730 };
        assert_eq!(anchor.origin(420, 300), (-448, 412));
        anchor.click = POINT { x: -500, y: 390 };
        assert_eq!(anchor.origin(800, 600), (-900, 90));
        assert_eq!(anchor.origin(1200, 900), (-1000, 40));
    }

    #[test]
    fn music_preview_slots_and_boxes_follow_lyric_lines_1_3_5_7() {
        // Sample pool is big enough for the 7-line maximum: 3 above + 3 below
        // (+ the MAIN/SEC focus entry); 1 and 3 still use the original pair.
        assert_eq!(MUSIC_PREVIEW_ABOVE.len(), 3);
        assert_eq!(MUSIC_PREVIEW_BELOW.len(), 3);
        assert_eq!(MUSIC_PREVIEW_ABOVE[0], "把旧街的灯，留在身后");
        assert_eq!(MUSIC_PREVIEW_BELOW[0], "下一站，仍是未熄灭的夜");
        assert!(MAX_LYRIC_LINES as usize / 2 <= MUSIC_PREVIEW_ABOVE.len());
        assert!(MAX_LYRIC_LINES as usize / 2 <= MUSIC_PREVIEW_BELOW.len());

        // 1 / 3 / 5 / 7 entries: focus slot = N/2 → above = N/2 neighbours,
        // the focus block, then N-1-above below. All N slots are visible.
        let mut spans = Vec::new();
        for n in [1u32, 3, 5, 7] {
            let (above, below) = music_preview_slots(n);
            assert_eq!(above, n as usize / 2);
            assert_eq!(above + 1 + below, n as usize, "n={n} must show all N slots");
            assert_eq!(
                above + below,
                n as usize - 1,
                "one focus slot + N-1 dim neighbours"
            );
            let h_nb = 22.0f32;
            let focus_h = 64.0f32;
            let gap = 8.0f32;
            let center = 120.0f32;
            let ab = vec![h_nb; above];
            let bl = vec![h_nb; below];
            let (main_top, at, bt) = music_preview_boxes(center, focus_h, &ab, &bl, gap);
            assert_eq!(at.len(), above);
            assert_eq!(bt.len(), below);
            assert_eq!(
                main_top + focus_h * 0.5,
                center,
                "focus block stays centred"
            );
            // Actual heights + gap, walking upward from the focus block.
            let mut cursor = main_top;
            for i in (0..above).rev() {
                assert_eq!(at[i] + ab[i], cursor - gap);
                assert!(at[i] < cursor);
                cursor = at[i];
            }
            let stack_top = cursor;
            // ... and downward below the focus block.
            let mut cursor = main_top + focus_h;
            for i in 0..below {
                assert_eq!(bt[i], cursor + gap);
                assert!(bt[i] + bl[i] > cursor);
                cursor = bt[i] + bl[i];
            }
            let stack_bottom = cursor;
            // Exactly N visible entry boxes, in increasing y order, no overlap.
            let mut boxes = Vec::new();
            for i in 0..above {
                boxes.push((at[i], at[i] + ab[i]));
            }
            boxes.push((main_top, main_top + focus_h));
            for i in 0..below {
                boxes.push((bt[i], bt[i] + bl[i]));
            }
            assert_eq!(boxes.len(), n as usize);
            for w in boxes.windows(2) {
                assert!(w[0].1 + gap <= w[1].0 + 0.001, "boxes overlap for n={n}");
            }
            // All N rows fit in this symmetric 300-tall box.
            assert!(stack_top >= center - 150.0 && stack_bottom <= center + 150.0);
            spans.push(stack_bottom - stack_top);
        }
        // More visible slots ⇒ a taller column ⇒ visibly different layout.
        assert_eq!(spans, vec![64.0, 124.0, 184.0, 244.0]);
        // N=1 is exactly the centred focus block, no neighbours.
        let (top, at, bt) = music_preview_boxes(100.0, 64.0, &[], &[], 8.0);
        assert_eq!(top, 68.0);
        assert!(at.is_empty() && bt.is_empty());
        // Uneven, actual neighbour heights are honoured (not a fixed row step).
        let (mt, at, bt) = music_preview_boxes(200.0, 40.0, &[10.0, 25.0], &[15.0], 6.0);
        assert_eq!(mt, 180.0);
        assert_eq!(at[1], 180.0 - 6.0 - 25.0);
        assert_eq!(at[0], at[1] - 6.0 - 10.0);
        assert_eq!(bt[0], 220.0 + 6.0);
        // Defensive clamp: 0 → 1 slot; anything > 7 → 7 slots. Slicing the
        // pools with the returned counts can never panic for any input.
        assert_eq!(music_preview_slots(0), (0, 0));
        assert_eq!(music_preview_slots(99), (3, 3));
        for n in 0..=12u32 {
            let (a, b) = music_preview_slots(n);
            assert!((1..=7).contains(&(a + 1 + b)));
            assert!(a <= MUSIC_PREVIEW_ABOVE.len() && b <= MUSIC_PREVIEW_BELOW.len());
        }
    }

    #[test]
    fn shadow_samples_follow_switch_opacity_and_blur() {
        let mut rc = RegionConfig::default();
        let base = shadow_samples(&rc);
        assert!(
            base.len() >= 5,
            "centre + ring samples expected, got {}",
            base.len()
        );
        rc.shadow_enabled = false;
        assert!(shadow_samples(&rc).is_empty());
        rc.shadow_enabled = true;
        rc.shadow_opacity = 0.0;
        assert!(shadow_samples(&rc).is_empty());
        rc.shadow_opacity = 0.86;
        rc.shadow_blur = 12.0;
        let wide = shadow_samples(&rc);
        assert!(wide.len() > base.len());
        let far = wide
            .iter()
            .map(|s| (s.dx * s.dx + s.dy * s.dy).sqrt())
            .fold(0.0, f32::max);
        let near = base
            .iter()
            .map(|s| (s.dx * s.dx + s.dy * s.dy).sqrt())
            .fold(0.0, f32::max);
        assert!(far > near);
        for s in &wide {
            assert!(s.alpha > 0.0 && s.alpha <= 0.86 + 1e-5);
        }
    }
}
