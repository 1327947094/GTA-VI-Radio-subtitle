// Shared main-window layout, command selection and configuration lifecycle.
fn phys(r: (f32, f32, f32, f32), s: f32) -> (f32, f32, f32, f32) {
    (r.0 * s, r.1 * s, r.2 * s, r.3 * s)
}

fn option_index(id: &str) -> Option<usize> {
    id.strip_prefix("main.device.option.")?.parse::<usize>().ok()
}

/// Hit id of a recognition-category chip (`main.kind.radio|music|npc|police`).
fn kind_hit_id(key: config::RegionKey) -> String {
    format!("main.kind.{}", key.kind_key())
}

/// Region for a category-chip hit id.
fn kind_from_hit(id: &str) -> Option<config::RegionKey> {
    id.strip_prefix("main.kind.").and_then(config::RegionKey::from_kind_key)
}

/// 主窗口动作行里的识别模式预设按钮：`main.preset.music|game`。
fn preset_hit_id(preset: config::RecognitionPreset) -> &'static str {
    match preset {
        config::RecognitionPreset::Music => "main.preset.music",
        config::RecognitionPreset::Game => "main.preset.game",
    }
}

/// 主窗口“亮起颜色”色块点击循环的调色板（`#RRGGBB`）。
#[cfg(target_os = "macos")]
const HIGHLIGHT_PALETTE: [&str; 8] = [
    "#FFD166", "#FF9F6E", "#FF6B9D", "#7BDDF2", "#9DB7FF", "#8CE99A", "#FFFFFF", "#FFE4A3",
];

/// 调色板中的下一个颜色；当前值不在表内（编辑器里自定义过）则回到第一个。
#[cfg(target_os = "macos")]
fn next_highlight_color(current: &str) -> &'static str {
    match HIGHLIGHT_PALETTE.iter().position(|c| c.eq_ignore_ascii_case(current.trim())) {
        Some(i) => HIGHLIGHT_PALETTE[(i + 1) % HIGHLIGHT_PALETTE.len()],
        None => HIGHLIGHT_PALETTE[0],
    }
}

fn preset_from_hit(id: &str) -> Option<config::RecognitionPreset> {
    match id {
        "main.preset.music" => Some(config::RecognitionPreset::Music),
        "main.preset.game" => Some(config::RecognitionPreset::Game),
        _ => None,
    }
}

include!("performance_controls.rs");
include!("sharing_controls.rs");

fn preset_rect(preset: config::RecognitionPreset) -> (f32, f32, f32, f32) {
    match preset {
        config::RecognitionPreset::Music => theme::BTN_PRESET_MUSIC,
        config::RecognitionPreset::Game => theme::BTN_PRESET_GAME,
    }
}

/// Chinese label shown on the chip; the same names are used by the editor
/// and the settings editor for the four regions.
fn kind_label(key: config::RegionKey) -> &'static str {
    match key {
        config::RegionKey::Talk => "电台",
        config::RegionKey::Music => "音乐",
        config::RegionKey::Npc => "NPC",
        config::RegionKey::Police => "警察",
    }
}

/// Category accent as a hit `color` string (matches `theme::RESOURCE_DOTS`).
fn kind_color_hex(key: config::RegionKey) -> &'static str {
    match key {
        config::RegionKey::Talk => "#FFC15A",
        config::RegionKey::Music => "#FF9F6E",
        config::RegionKey::Npc => "#9DB7FF",
        config::RegionKey::Police => "#7BDDF2",
    }
}

/// `Config.enabled_kinds` after toggling `key`, in canonical order. `None`
/// means the toggle would leave no category enabled, which is not allowed:
/// the last remaining chip cannot be switched off.
fn toggled_kinds(cfg: &config::Config, key: config::RegionKey) -> Option<Vec<String>> {
    let mut on = [false; 4];
    for k in config::RegionKey::ALL {
        on[k.index()] = cfg.is_region_enabled(k);
    }
    on[key.index()] = !on[key.index()];
    if !on.iter().any(|v| *v) {
        return None;
    }
    Some(
        config::RegionKey::ALL
            .iter()
            .filter(|k| on[k.index()])
            .map(|k| k.kind_key().to_string())
            .collect(),
    )
}

fn is_default_selected(ctx: &AppCtx) -> bool {
    matches!(ctx.snapshot.selected_device.as_deref(), None | Some(""))
}

fn device_label_text(ctx: &AppCtx) -> String {
    let snap = &ctx.snapshot;
    if snap.selected_device.is_none() || snap.selected_device_name.trim().is_empty() {
        DEFAULT_DEVICE_LABEL.to_string()
    } else {
        snap.selected_device_name.clone()
    }
}

/// Single line shown in the error bar slot: `(title, message)`.
fn error_bar(ctx: &AppCtx) -> Option<(String, String)> {
    match &ctx.snapshot.status {
        BackendStatus::Starting | BackendStatus::Stopping => None,
        BackendStatus::Error(m) => {
            let detail = if !m.trim().is_empty() {
                m.clone()
            } else if let Some(e) = ctx.snapshot.last_error.as_deref().filter(|e| !e.trim().is_empty()) {
                e.to_string()
            } else {
                "核心进程未能启动，请检查本地运行环境".to_string()
            };
            Some(("启动失败".to_string(), detail))
        }
        _ => {
            if let Some(e) = ctx.local_error.as_deref().filter(|e| !e.trim().is_empty()) {
                Some(("需要注意".to_string(), e.to_string()))
            } else { ctx.snapshot.last_error.as_deref().filter(|e| !e.trim().is_empty()).map(|e| ("需要注意".to_string(), e.to_string())) }
        }
    }
}

fn effective_error(ctx: &AppCtx) -> Option<String> {
    if let Some(e) = ctx.local_error.as_ref().filter(|e| !e.trim().is_empty()) {
        return Some(e.clone());
    }
    if let BackendStatus::Error(m) = &ctx.snapshot.status
        && !m.trim().is_empty() {
            return Some(m.clone());
        }
    ctx.snapshot.last_error.as_ref().filter(|e| !e.trim().is_empty()).cloned()
}

// ---------------------------------------------------------------------------
// UI state: hit-testing, shared QA state, invalidation fingerprint
// ---------------------------------------------------------------------------

fn fhit(
    id: &str,
    r: (f32, f32, f32, f32),
    label: &str,
    kind: &str,
    color: Option<&str>,
    on: Option<bool>,
    disabled: bool,
) -> Hit {
    let l = r.0.round() as i32;
    let t = r.1.round() as i32;
    let rr = (r.0 + r.2).round() as i32;
    let bb = (r.1 + r.3).round() as i32;
    let mut h = Hit::new(id, l, t, (rr - l).max(1), (bb - t).max(1), label, kind, color, disabled);
    h.on = on;
    h
}

#[allow(clippy::too_many_arguments)] // hit-test geometry + label/state scalars
fn scaled_hit(
    id: &str,
    r: (f32, f32, f32, f32),
    s: f32,
    label: &str,
    kind: &str,
    color: Option<&str>,
    on: Option<bool>,
    disabled: bool,
) -> Hit {
    let (x, y, w, h) = phys(r, s);
    fhit(id, (x, y, w, h), label, kind, color, on, disabled)
}

fn hit_at_enabled(hits: &[Hit], x: impl Into<f64>, y: impl Into<f64>) -> Option<&Hit> {
    let (x, y) = (x.into(), y.into());
    hits.iter().rev().find(|h| h.disabled != Some(true)
        && x >= f64::from(h.x) && x < f64::from(h.x + h.w)
        && y >= f64::from(h.y) && y < f64::from(h.y + h.h))
}

fn build_hits(ctx: &AppCtx) -> Vec<Hit> {
    let s = ctx.scale;
    let snap = &ctx.snapshot;
    let busy = matches!(snap.status, BackendStatus::Starting | BackendStatus::Stopping) || ctx.resource_import.is_some();
    let running = matches!(snap.status, BackendStatus::Running) && !ctx.share_only;
    let device_enabled =
        matches!(snap.status, BackendStatus::Idle | BackendStatus::Error(_)) && !ctx.exiting;
    let exiting = ctx.exiting;
    let mut hits: Vec<Hit> = Vec::with_capacity(24);

    // Window buttons: canonical ids plus the dotted aliases, same rectangle.
    // Aliases first, canonical (QA-facing) ids last: hit_at_enabled walks the
    // list in reverse, so hover/press always report the canonical id.
    hits.push(scaled_hit("main.win.minimize", theme::WIN_MIN, s, "最小化", "icon", None, None, false));
    hits.push(scaled_hit("main.win_min", theme::WIN_MIN, s, "最小化", "icon", None, None, false));
    hits.push(scaled_hit("main.win.close", theme::WIN_CLOSE, s, "关闭", "icon", None, None, false));
    hits.push(scaled_hit("main.win_close", theme::WIN_CLOSE, s, "关闭", "icon", None, None, false));

    let scroll_start = hits.len();
    let dev_label = device_label_text(ctx);
    hits.push(scaled_hit(
        "main.device",
        theme::DEVICE_SELECT,
        s,
        &dev_label,
        "device_trigger",
        None,
        Some(ctx.drop_open && device_enabled),
        !device_enabled,
    ));
    hits.push(scaled_hit(
        "main.device.refresh",
        theme::DEVICE_REFRESH,
        s,
        "刷新设备",
        "icon",
        None,
        None,
        !device_enabled,
    ));

    let main_label = match snap.status {
        BackendStatus::Starting => "启动中…",
        BackendStatus::Stopping => "停止中…",
        BackendStatus::Running if running => "停止字幕",
        _ => "启动字幕",
    };
    let main_disabled = busy || exiting || ctx.pending_edit.is_some();
    hits.push(scaled_hit(
        "main.start_stop",
        theme::BTN_MAIN,
        s,
        main_label,
        "primary",
        Some("#FFC15A"),
        None,
        main_disabled,
    ));
    if running {
        // Alias with the same rectangle while running (the stable id remains
        // `main.start_stop`; QA may also look for `main.stop`).
        hits.push(scaled_hit(
            "main.stop",
            theme::BTN_MAIN,
            s,
            "停止字幕",
            "primary",
            Some("#FFC15A"),
            None,
            main_disabled,
        ));
    }
    hits.push(scaled_hit(
        "main.settings",
        theme::BTN_SETTINGS,
        s,
        "设置",
        "button",
        None,
        None,
        busy || exiting || ctx.pending_edit.is_some(),
    ));
    #[cfg(target_os = "macos")]
    {
        let highlight_disabled = !highlight_editable(ctx);
        hits.push(scaled_hit(
            "main.highlight",
            theme::BTN_HIGHLIGHT,
            s,
            "逐字亮起",
            "segment",
            Some(&ctx.config.regions.music.highlight_color),
            Some(ctx.config.regions.music.estimated_highlight),
            highlight_disabled,
        ));
        hits.push(scaled_hit(
            "main.highlight.color",
            theme::BTN_HIGHLIGHT_COLOR,
            s,
            "亮起颜色",
            "swatch",
            Some(&ctx.config.regions.music.highlight_color),
            None,
            highlight_disabled,
        ));
    }
    hits.push(scaled_hit(
        "main.exit",
        theme::BTN_EXIT,
        s,
        "退出",
        "button",
        Some("#FF7A7A"),
        None,
        exiting,
    ));
    // 0.6.0: "隐藏到托盘" sits directly left of exit. `main.hide_tray` is an
    // alias; `main.tray` is canonical (pushed last so hover reports it).
    hits.push(scaled_hit(
        "main.hide_tray",
        theme::BTN_TRAY,
        s,
        "隐藏到托盘",
        "button",
        None,
        None,
        exiting,
    ));
    hits.push(scaled_hit(
        "main.tray",
        theme::BTN_TRAY,
        s,
        "隐藏到托盘",
        "button",
        None,
        None,
        exiting,
    ));
    let resources_enabled = matches!(snap.status, BackendStatus::Idle | BackendStatus::Error(_))
        && !exiting
        && !ctx.editor_open && ctx.pending_edit.is_none()
        && ctx.resource_import.is_none();
    // 识别模式预设：与下方类别芯片同一套可编辑门控（仅静止时），始终显示，
    // 不可用时置灰；点击后直接改写 enabled_kinds 并保存，与编辑器里选预设等价。
    let active_preset = ctx.config.recognition_preset();
    for preset in [config::RecognitionPreset::Music, config::RecognitionPreset::Game] {
        hits.push(scaled_hit(
            preset_hit_id(preset),
            preset_rect(preset),
            s,
            preset.label(),
            "segment",
            None,
            Some(active_preset == Some(preset)),
            !resources_enabled,
        ));
    }
    hits.push(scaled_hit(
        "main.resources.choose",
        theme::RESOURCES_CHOOSE,
        s,
        "选择目录",
        "button",
        None,
        None,
        !resources_enabled,
    ));
    hits.push(scaled_hit(
        "main.resources.import",
        theme::RESOURCES_IMPORT,
        s,
        "导入 ZIP",
        "button",
        None,
        None,
        !resources_enabled,
    ));
    // Recognition category chips. They share the resource buttons' gating:
    // only at rest (Idle/Error), not exiting, not while the editor is open
    // and not while an import is running. `on` always reports the configured
    // selection (from Config.enabled_kinds), so a disabled chip still shows
    // what the next Start will use.
    for key in config::RegionKey::ALL {
        hits.push(scaled_hit(
            &kind_hit_id(key),
            theme::KIND_CHIPS[key.index()],
            s,
            kind_label(key),
            "kind_option",
            Some(kind_color_hex(key)),
            Some(ctx.config.is_region_enabled(key)),
            !resources_enabled,
        ));
    }

    push_share_hits(ctx, &mut hits);
    if ctx.drop_open && device_enabled {
        let g = compute_dropdown(s, snap.devices.len(), ctx.drop_scroll);
        let (ox, oy, ow, oh) = g.option0;
        let sel0 = is_default_selected(ctx);
        hits.push(fhit(
            "main.device.option.0",
            (ox, oy, ow, oh),
            DEFAULT_DEVICE_LABEL,
            "device_option",
            None,
            Some(sel0),
            false,
        ));
        for row in &g.rows {
            if let Some(dev) = snap.devices.get(row.dev_index) {
                let sel = match snap.selected_device.as_deref() {
                    Some(v) if !v.is_empty() => v == dev.id.as_str(),
                    _ => false,
                };
                let id = format!("main.device.option.{}", row.abs_index);
                hits.push(fhit(
                    &id,
                    (row.x, row.y, row.w, row.h),
                    &dev.name,
                    "device_option",
                    None,
                    Some(sel),
                    false,
                ));
            }
        }
    }
    let offset = page_offset(ctx).round() as i32;
    let top = (theme::TITLEBAR_H * s).round() as i32;
    let footer = footer_top(ctx.client_h as f32, s);
    scroll_hits(&mut hits[scroll_start..], offset, top, footer.round() as i32);
    for (id, rect, label) in performance_buttons(ctx.config.performance, footer / s) {
        hits.push(scaled_hit(id, rect, s, label, "button", None, None, !resources_editable(ctx)));
    }

    hits.retain(|hit| hit.h > 0);
    hits
}

fn fingerprint(ctx: &AppCtx) -> u64 {
    let mut h = DefaultHasher::new();
    let snap = &ctx.snapshot;
    snap.status.label().hash(&mut h);
    if let BackendStatus::Error(m) = &snap.status {
        m.hash(&mut h);
    }
    snap.last_error.hash(&mut h);
    snap.devices_loading.hash(&mut h);
    for d in &snap.devices {
        d.id.hash(&mut h);
        d.name.hash(&mut h);
        d.is_default.hash(&mut h);
    }
    snap.selected_device.hash(&mut h);
    snap.selected_device_name.hash(&mut h);
    snap.resources_loaded.hash(&mut h);
    snap.resources_total.hash(&mut h);
    snap.packets_sent.hash(&mut h);
    snap.worker.hash(&mut h);
    snap.worker_detail.hash(&mut h);
    snap.generation.hash(&mut h);
    ctx.pending_edit.is_some().hash(&mut h);
    ctx.local_error.hash(&mut h);
    ctx.config.resource_dir.hash(&mut h);
    ctx.config.enabled_kinds.hash(&mut h);
    ctx.config.performance.hash(&mut h);
    ctx.config.regions.music.estimated_highlight.hash(&mut h);
    ctx.config.regions.music.highlight_color.hash(&mut h);
    snap.performance.hash(&mut h);
    ctx.resource_import.is_some().hash(&mut h);
    if ctx.resource_import.is_some() { ctx.import_progress.lock().unwrap_or_else(|e| e.into_inner()).hash(&mut h); }
    ctx.drop_open.hash(&mut h);
    ctx.share_only.hash(&mut h);
    ctx.config.visible.hash(&mut h);
    ctx.config.sharing.enabled.hash(&mut h);
    ctx.config.sharing.resources.hash(&mut h);
    ctx.page_scroll.to_bits().hash(&mut h);
    snap.backend_url.hash(&mut h);
    copy_recent(ctx).hash(&mut h);
    ctx.drop_scroll.hash(&mut h);
    ctx.hover.hash(&mut h);
    ctx.exiting.hash(&mut h);
    ctx.editor_open.hash(&mut h);
    ctx.scale.to_bits().hash(&mut h);
    ctx.client_w.hash(&mut h);
    ctx.client_h.hash(&mut h);
    h.finish()
}

// ---------------------------------------------------------------------------
// Self-drawn device dropdown geometry (shared by painting and hit testing)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct DropRow {
    abs_index: usize,
    dev_index: usize,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

struct DropdownGeom {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    option0: (f32, f32, f32, f32),
    sep_y: f32,
    rows: Vec<DropRow>,
    status: Option<(f32, f32, f32, f32)>,
    track: Option<(f32, f32, f32, f32)>,
    thumb: Option<(f32, f32, f32, f32)>,
    #[allow(dead_code)]
    scroll: usize,
    #[allow(dead_code)]
    total: usize,
}

fn compute_dropdown(s: f32, device_count: usize, scroll: usize) -> DropdownGeom {
    let x = theme::DEVICE_DROPDOWN_X * s;
    let w = theme::DEVICE_DROPDOWN_W * s;
    let y = (theme::DEVICE_SELECT.1 + theme::DEVICE_SELECT.3 + theme::DEVICE_DROPDOWN_Y_OFFSET) * s;
    let pad = 6.0 * s;
    let row_h = theme::DEVICE_ROW_H * s;
    let sep_h = 1.0 * s;
    let n = device_count;
    let max_scroll = n.saturating_sub(theme::DEVICE_VISIBLE_ROWS);
    let scroll = scroll.min(max_scroll);
    let shown = n.min(theme::DEVICE_VISIBLE_ROWS);
    let content_h = if n == 0 { 44.0 * s } else { shown as f32 * row_h };
    let h = (pad + row_h + sep_h + content_h + pad).min(theme::DEVICE_DROPDOWN_MAX_H * s);
    let option0 = (x + pad, y + pad, w - 2.0 * pad, row_h);
    let sep_y = y + pad + row_h;
    let rows_start = sep_y + sep_h;
    let mut rows = Vec::with_capacity(shown);
    for k in 0..shown {
        let di = scroll + k;
        rows.push(DropRow {
            abs_index: di + 1,
            dev_index: di,
            x: x + pad,
            y: rows_start + k as f32 * row_h,
            w: w - 2.0 * pad,
            h: row_h,
        });
    }
    let status = if n == 0 { Some((x + pad, rows_start, w - 2.0 * pad, 44.0 * s)) } else { None };
    let (track, thumb) = if n > theme::DEVICE_VISIBLE_ROWS {
        let tw = 3.0 * s;
        let tx = x + w - 6.0 * s - tw;
        let ty = rows_start + 3.0 * s;
        let th = (shown as f32 * row_h - 6.0 * s).max(8.0 * s);
        let ratio = shown as f32 / n as f32;
        let thumb_h = (th * ratio).max(16.0 * s).min(th);
        let pos = if max_scroll == 0 { 0.0 } else { scroll as f32 / max_scroll as f32 };
        let thumb_y = ty + (th - thumb_h) * pos;
        (Some((tx, ty, tw, th)), Some((tx, thumb_y, tw, thumb_h)))
    } else {
        (None, None)
    };
    DropdownGeom { x, y, w, h, option0, sep_y, rows, status, track, thumb, scroll, total: n }
}

fn dropdown_geom(ctx: &AppCtx) -> DropdownGeom {
    compute_dropdown(ctx.scale, ctx.snapshot.devices.len(), ctx.drop_scroll)
}

fn resources_editable(ctx: &AppCtx) -> bool {
    matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_))
        && !ctx.exiting
        && !ctx.editor_open && ctx.pending_edit.is_none()
        && ctx.resource_import.is_none()
}

fn apply_resource_dir(window: MainWindow<'_>, root: PathBuf) {
    let (mut cfg, app_dir) = with_ctx(|ctx| (ctx.config.clone(), ctx.app_dir.clone()));
    // 0.6.0: the default root (app_dir\data) is stored as the relative value
    // "data", so moving the whole app folder keeps resolving to its own data.
    // A user-chosen external directory is still stored as its absolute path.
    cfg.resource_dir = resources::config_value_for_root(&app_dir, &root);
    submit_edit(window, cfg, EditSource::Resource(root));
}

/// Flip one recognition category in `Config.enabled_kinds` and persist it.
///
/// Takes effect at the next Start: the worker is never restarted from here
/// (and the chips are only clickable while Idle/Error anyway). The last
/// enabled category cannot be switched off — the toggle is then a no-op.
fn toggle_kind(window: MainWindow<'_>, key: config::RegionKey) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let Some(next) = with_ctx(|ctx| toggled_kinds(&ctx.config, key)) else {
        return;
    };
    let mut cfg = with_ctx(|ctx| ctx.config.clone());
    cfg.enabled_kinds = next;
    submit_edit(window, cfg, EditSource::Main);
}

/// 主窗口直接切换识别模式预设（音乐模式 / 游戏模式）：只改 enabled_kinds
/// 并保存，和设置里选同一个预设等价；运行中不可编辑（与类别芯片同一门控）。
fn set_preset(window: MainWindow<'_>, preset: config::RecognitionPreset) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let next: Vec<String> = preset.kinds().iter().map(|k| k.to_string()).collect();
    if with_ctx(|ctx| ctx.config.enabled_kinds == next) {
        return;
    }
    let mut cfg = with_ctx(|ctx| ctx.config.clone());
    cfg.enabled_kinds = next;
    submit_edit(window, cfg, EditSource::Main);
}

fn change_performance(window: MainWindow<'_>, monitor: bool) {
    if !with_ctx(|ctx| resources_editable(ctx)) {
        return;
    }
    let mut cfg = with_ctx(|ctx| ctx.config.clone());
    toggle_performance(&mut cfg, monitor);
    submit_edit(window, cfg, EditSource::Main);
}

#[cfg(target_os = "macos")]
fn highlight_editable(ctx: &AppCtx) -> bool {
    !ctx.exiting && !ctx.editor_open && ctx.pending_edit.is_none() && ctx.resource_import.is_none()
}

/// 主窗口逐字亮起开关：翻转 music 区域的 estimated_highlight 并保存；
/// 运行中通过 apply_config 实时生效，不重启核心。
#[cfg(target_os = "macos")]
fn toggle_highlight(window: MainWindow<'_>) {
    if with_ctx(|ctx| !highlight_editable(ctx)) {
        return;
    }
    let mut cfg = with_ctx(|ctx| ctx.config.clone());
    cfg.regions.music.estimated_highlight = !cfg.regions.music.estimated_highlight;
    submit_edit(window, cfg, EditSource::Main);
}

/// 主窗口亮起颜色色块：在调色板中切到下一个颜色并保存，运行中实时生效。
#[cfg(target_os = "macos")]
fn cycle_highlight_color(window: MainWindow<'_>) {
    if with_ctx(|ctx| !highlight_editable(ctx)) {
        return;
    }
    let mut cfg = with_ctx(|ctx| ctx.config.clone());
    cfg.regions.music.highlight_color =
        next_highlight_color(&cfg.regions.music.highlight_color).to_string();
    submit_edit(window, cfg, EditSource::Main);
}

enum EditSource {
    Outputs(OutputChange),
    Main,
    Editor,
    Resource(PathBuf),
}

struct PendingEdit {
    source: EditSource,
    reply: std::sync::mpsc::Receiver<super::backend::ConfigReply>,
    retry: Option<config::Config>,
}

fn submit_edit(window: MainWindow<'_>, draft: config::Config, source: EditSource) {
    with_ctx(|ctx| {
        if ctx.pending_edit.is_some() { return; }
        let reply = ctx.backend.apply_config(ctx.config.clone(), draft.clone());
        ctx.pending_edit = Some(PendingEdit {
            reply,
            retry: matches!(source, EditSource::Editor).then_some(draft),
            source,
        });
        ctx.local_error = None;
    });
    refresh_settings(window);
}

fn finish_edit(window: MainWindow<'_>) {
    use std::sync::mpsc::TryRecvError;
    let retry = with_ctx(|ctx| {
        let pending = ctx.pending_edit.as_ref()?;
        let result = match pending.reply.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("后台已停止".into()),
        };
        let pending = ctx.pending_edit.take()?;
        match result {
            Ok((cfg, applied)) => {
                if let EditSource::Outputs(change) = pending.source {
                    ctx.share_only = change.share_only;
                    if !ctx.exiting {
                        match change.core {
                            CoreChange::Start => ctx.backend.start(),
                            CoreChange::Stop => ctx.backend.stop(),
                            CoreChange::Keep => {}
                        }
                    }
                }
                if let EditSource::Resource(root) = pending.source {
                    ctx.drop_open = false;
                    ctx.backend.set_resource_dir(Some(root));
                } else if ctx.config.resource_dir != cfg.resource_dir {
                    let dir = cfg.resource_dir.trim();
                    ctx.backend.set_resource_dir((!dir.is_empty()).then(|| PathBuf::from(dir)));
                }
                ctx.config = cfg;
                ctx.config_stamp = None; // Reconcile any subsequent hotkey write.
                ctx.local_error = (!applied).then(|| "配置已保存，核心尚未确认应用".to_owned());
                None
            }
            Err(err) => {
                ctx.local_error = Some(format!("保存配置失败：{err}"));
                pending.retry.filter(|_| !ctx.exiting)
            }
        }
    });
    if let Some(cfg) = retry {
        let locked = with_ctx(|ctx| !matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_)));
        match reopen_editor(window, cfg, locked) {
            Ok(()) => editor::focus(),
            Err(err) => with_ctx(|ctx| ctx.local_error = Some(format!("保存失败，无法重新打开设置：{err}"))),
        }
    }
}

fn poll_external_config() -> bool {
    let due = with_ctx(|ctx| ctx.config_checked.elapsed() >= Duration::from_millis(350));
    if !due {
        return false;
    }
    let (path, stamp, skip) = with_ctx(|ctx| {
        ctx.config_checked = Instant::now();
        (
            ctx.config_path.clone(),
            ctx.config_stamp,
            ctx.editor_open || ctx.exiting || ctx.pending_edit.is_some() || ctx.resource_import.is_some(),
        )
    });
    if skip {
        return false;
    }
    let Some(current) = file_stamp(&path) else {
        return false;
    };
    if stamp == Some(current) {
        return false;
    }
    // A foreign write that does not parse (or breaks a validation rule) is
    // ignored until the next change instead of replacing the working config
    // with defaults.
    let Ok(cfg) = config::load(&path) else {
        return false;
    };
    let mut changed = false;
    let mut dir_change: Option<Option<PathBuf>> = None;
    with_ctx(|ctx| {
        ctx.config_stamp = Some(current);
        if ctx.config == cfg {
            return;
        }
        changed = true;
        let old_dir = ctx.config.resource_dir.trim().to_string();
        let new_dir = cfg.resource_dir.trim().to_string();
        // Showing the overlay via the hotkey also activates desktop captions.
        if cfg.visible { ctx.share_only = false; }
        ctx.config = cfg;
        // A resource directory changed elsewhere must also refresh the
        // backend's manifest totals, exactly like picking one here does.
        if old_dir != new_dir {
            dir_change = Some(if new_dir.is_empty() { None } else { Some(PathBuf::from(new_dir)) });
        }
    });
    if let Some(dir) = dir_change {
        let backend = with_ctx(|ctx| ctx.backend.clone());
        backend.set_resource_dir(dir);
    }
    changed
}


// Keep transitional states responsive. Idle snapshots need fewer redraw checks.
fn update_window(window: MainWindow<'_>) -> (bool, bool, bool, bool) {
    let snap = with_ctx(|ctx| ctx.backend.clone()).snapshot();
    with_ctx(|ctx| { if ctx.snapshot != snap { ctx.snapshot = snap; } });
    if let Some(outcome) = editor::take_outcome() {
        handle_editor_outcome(window, outcome);
    }
    finish_edit(window);
    let editor_open = editor::is_open();
    let mut animating = false;
    let mut post_destroy = false;
    let mut need_focus = false;
    with_ctx(|ctx| {
        if ctx.editor_open != editor_open {
            ctx.editor_open = editor_open;
            if !editor_open {
                // The editor closed itself (e.g. Esc handled in its window
                // procedure): return the foreground to the main window.
                need_focus = true;
            }
        }
        animating = matches!(ctx.snapshot.status, BackendStatus::Starting | BackendStatus::Stopping)
            || ctx.snapshot.devices_loading;
        if ctx.exiting && !ctx.exit_posted {
            let elapsed = ctx.exit_started.map(|t| t.elapsed()).unwrap_or(Duration::ZERO);
            let timed_out = elapsed >= Duration::from_secs(12);
            // Give the matching button-up message time to arrive before the
            // window is destroyed; a core that is still stopping usually takes
            // longer than this anyway, so the extra wait is not noticeable.
            let settled = matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_))
                && elapsed >= Duration::from_millis(180);
            if settled || timed_out {
                post_destroy = true;
            }
        }
    });
    let relaxed = !animating && with_ctx(|ctx| !ctx.exiting && !ctx.editor_open
        && ctx.pending_edit.is_none() && ctx.resource_import.is_none() && !ctx.drop_open);
    (animating, post_destroy, need_focus, relaxed)
}

fn choose_device_option(window: MainWindow<'_>, idx: usize) {
    with_ctx(|ctx| {
        ctx.drop_open = false;
        ctx.drop_scroll = 0;
        ctx.hover = None;
        if idx == 0 {
            ctx.backend.select_device(None, Some(DEFAULT_DEVICE_LABEL.to_string()));
        } else if let Some(dev) = ctx.snapshot.devices.get(idx - 1).cloned() {
            ctx.backend.select_device(Some(dev.id), Some(dev.name));
        }
    });
    refresh_settings(window);
}

fn primary_click(window: MainWindow<'_>) {
    change_output(window, false);
}

fn toggle_dropdown(window: MainWindow<'_>) {
    with_ctx(|ctx| {
        if ctx.drop_open {
            ctx.drop_open = false;
            ctx.drop_scroll = 0;
            ctx.hover = None;
        } else if !ctx.exiting && matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_)) {
            ctx.drop_open = true;
            ctx.drop_scroll = 0;
        }
    });
    refresh_settings(window);
}

fn on_mouse_leave(win: MainWindow<'_>) {
    let changed = with_ctx(|ctx| {
        if ctx.hover.is_some() {
            ctx.hover = None;
            true
        } else {
            false
        }
    });
    if changed {
        redraw(win);
    }
}

fn on_mouse_wheel(win: MainWindow<'_>, dy: f32) {
    if dy == 0.0 {
        return;
    }
    let scrolled = with_ctx(|ctx| {
        if !ctx.drop_open {
            let before = page_offset(ctx);
            ctx.page_scroll = (before - dy.signum()*48.*ctx.scale).clamp(0.,page_limit(ctx));
            ctx.hover = None;
            return ctx.page_scroll != before;
        }
        if !matches!(ctx.snapshot.status, BackendStatus::Idle | BackendStatus::Error(_))
        {
            return false;
        }
        let max_scroll = ctx.snapshot.devices.len().saturating_sub(theme::DEVICE_VISIBLE_ROWS);
        let before = ctx.drop_scroll;
        if dy > 0.0 {
            ctx.drop_scroll = ctx.drop_scroll.saturating_sub(1);
        } else {
            ctx.drop_scroll = (ctx.drop_scroll + 1).min(max_scroll);
        }
        ctx.drop_scroll = ctx.drop_scroll.min(max_scroll);
        ctx.hover = None;
        ctx.drop_scroll != before
    });
    if scrolled {
        redraw(win);
    }
}

fn on_escape(win: MainWindow<'_>) {
    let changed = with_ctx(|ctx| {
        if ctx.drop_open {
            ctx.drop_open = false;
            ctx.drop_scroll = 0;
            ctx.hover = None;
            true
        } else {
            false
        }
    });
    if changed {
        redraw(win);
    }
}

enum ClickAction {
    None,
    Hit(String),
    ToggleDevice,
    Drag,
    Consumed,
}

fn dispatch_click(win: MainWindow<'_>, x: f32, y: f32, drag: impl FnOnce()) {
    let action = with_ctx(|ctx| -> ClickAction {
        if ctx.exiting {
            return ClickAction::None;
        }
        let hit = hit_at_enabled(&ctx.hits, x, y).map(|h| h.id.clone());
        if ctx.drop_open {
            if let Some(id) = &hit {
                if option_index(id).is_some() {
                    return ClickAction::Hit(id.clone());
                }
                if id == "main.device" {
                    return ClickAction::ToggleDevice;
                }
            }
            // Clicking anywhere outside the menu closes it and consumes the click.
            ctx.drop_open = false;
            ctx.drop_scroll = 0;
            ctx.hover = None;
            return ClickAction::Consumed;
        }
        if let Some(id) = hit {
            return ClickAction::Hit(id);
        }
        if y < theme::TITLEBAR_H * ctx.scale {
            return ClickAction::Drag;
        }
        ClickAction::Consumed
    });
    match action {
        ClickAction::Hit(id) => {
            if let Some(idx) = option_index(&id) {
                choose_device_option(win, idx);
            } else {
                match id.as_str() {
                    "main.win_min" | "main.win.minimize" => minimize_main_window(win),
                    "main.win_close" | "main.win.close" | "main.exit" => exit_from_click(win),
                    "main.tray" | "main.hide_tray" => hide_to_tray(win),
                    "main.start_stop" | "main.stop" => primary_click(win),
                    "main.settings" => open_settings(win),
                    "main.share.copy" => copy_share_url(win),
                    id if id.starts_with("main.share.") => change_sharing(win, id),
                    #[cfg(target_os = "macos")]
                    "main.highlight" => toggle_highlight(win),
                    #[cfg(target_os = "macos")]
                    "main.highlight.color" => cycle_highlight_color(win),
                    "main.device" => toggle_dropdown(win),
                    "main.resources.choose" => choose_resource_dir(win),
                    "main.profile" | "main.monitor" => change_performance(win, id == "main.monitor"),
                    "main.resources.import" => import_resource_zip(win),
                    "main.device.refresh" => {
                        let b = with_ctx(|ctx| ctx.backend.clone());
                        b.refresh_devices();
                    }
                    _ => {
                        if let Some(key) = kind_from_hit(&id) {
                            toggle_kind(win, key);
                        } else if let Some(preset) = preset_from_hit(&id) {
                            set_preset(win, preset);
                        }
                    }
                }
            }
            redraw(win);
        }
        ClickAction::ToggleDevice => toggle_dropdown(win),
        ClickAction::Drag => drag(),
        ClickAction::Consumed | ClickAction::None => {
            redraw(win);
        }
    }
}

fn poll_resource_import(win: MainWindow<'_>) {
    let outcome = import_result();
    if let Some(result) = outcome {
        match result {
            Ok(info) => apply_resource_dir(win, info.root),
            Err(err) => {
                with_ctx(|ctx| {
                    ctx.local_error = Some(format!("导入识别资源失败：{err}"));
                });
                redraw(win);
            }
        }
    }
}

fn handle_editor_outcome(win: MainWindow<'_>, outcome: EditorOutcome) {
    match outcome {
        EditorOutcome::Cancelled => {
            editor::close();
        }
        EditorOutcome::Saved(cfg) => {
            editor::close();
            submit_edit(win, cfg, EditSource::Editor);
        }
    }
    // The editor just closed: give the main window the foreground back.
    focus_main_window(win);
    redraw(win);
}

#[cfg(test)]
mod dropdown_tests {
    use super::*;

    #[test]
    fn refresh_clamps_scroll_and_keeps_default_device_separate() {
        for scale in [1.0, 1.25, 2.0] {
            let count = theme::DEVICE_VISIBLE_ROWS + 3;
            let menu = compute_dropdown(scale, count, usize::MAX);
            assert_eq!(menu.scroll, 3);
            assert_eq!(menu.rows[0].dev_index, 3);
            assert_eq!(menu.rows.last().unwrap().abs_index, count);
            let (_, top, _, height) = menu.track.unwrap();
            let (_, y, _, h) = menu.thumb.unwrap();
            assert!((y + h - (top + height)).abs() < 0.001);

            let empty = compute_dropdown(scale, 0, menu.scroll);
            assert_eq!(empty.scroll, 0);
            assert!(empty.rows.is_empty() && empty.status.is_some());
            assert!(empty.thumb.is_none() && empty.track.is_none());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn highlight_palette_cycles_and_wraps() {
        assert_eq!(next_highlight_color("#FFD166"), "#FF9F6E");
        assert_eq!(next_highlight_color("#ffd166"), "#FF9F6E");
        assert_eq!(next_highlight_color("#FFE4A3"), "#FFD166");
        // 走完一整圈回到起点。
        let mut c = HIGHLIGHT_PALETTE[0];
        for _ in 0..HIGHLIGHT_PALETTE.len() {
            c = next_highlight_color(c);
        }
        assert_eq!(c, HIGHLIGHT_PALETTE[0]);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn highlight_palette_unknown_value_resets_to_first() {
        assert_eq!(next_highlight_color("#123456"), HIGHLIGHT_PALETTE[0]);
        assert_eq!(next_highlight_color(""), HIGHLIGHT_PALETTE[0]);
        assert_eq!(next_highlight_color("gold"), HIGHLIGHT_PALETTE[0]);
    }
}
