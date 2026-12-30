const SHARE_TOGGLE: (f32, f32, f32, f32) = (56., 610., 135., 42.);
const SHARE_COPY: (f32, f32, f32, f32) = (938., 610., 44., 42.);

fn share_chip(k: config::RegionKey) -> (f32, f32, f32, f32) {
    (218. + k.index() as f32 * 76., 612., 68., 38.)
}
fn share_url(ctx: &AppCtx) -> Option<String> {
    ctx.snapshot
        .backend_url
        .as_deref()
        .map(|base| format!("{}/api/subtitles", base.trim_end_matches('/')))
}
// The viewport can be shorter than the full page, including the footer.
const PAGE_HEIGHT: f32 = 816.0;

fn page_limit(ctx: &AppCtx) -> f32 {
    ((PAGE_HEIGHT * ctx.scale).round() - ctx.client_h as f32).max(0.)
}
fn page_offset(ctx: &AppCtx) -> f32 {
    ctx.page_scroll.min(page_limit(ctx))
}
fn copy_recent(ctx: &AppCtx) -> bool {
    ctx.copied_at
        .is_some_and(|at| at.elapsed() < Duration::from_secs(2))
}
fn sharing_on(ctx: &AppCtx) -> bool {
    ctx.config.sharing.enabled
        && matches!(
            ctx.snapshot.status,
            BackendStatus::Starting | BackendStatus::Running
        )
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum CoreChange {
    Start,
    Keep,
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OutputChange {
    core: CoreChange,
    share_only: bool,
}

// A temporarily hidden caption session still owns the core. Only an explicit
// stop releases it. The first requested output determines the startup mode.
fn plan_output(
    cfg: &mut config::Config,
    running: bool,
    share_only: bool,
    toggle_sharing: bool,
) -> OutputChange {
    let mut captions = running && !share_only;
    let mut sharing = running && cfg.sharing.enabled;
    if toggle_sharing {
        sharing = !sharing;
    } else {
        captions = !captions;
    }
    cfg.sharing.enabled = sharing;
    if !running || !toggle_sharing {
        cfg.visible = captions;
    }
    let core = if !running {
        CoreChange::Start
    } else if captions || sharing {
        CoreChange::Keep
    } else {
        CoreChange::Stop
    };
    OutputChange {
        core,
        share_only: sharing && !captions,
    }
}

fn change_output(win: MainWindow<'_>, toggle_sharing: bool) {
    let Some((mut cfg, running, only)) = with_ctx(|ctx| {
        if !share_editable(ctx) {
            return None;
        }
        Some((
            ctx.config.clone(),
            matches!(ctx.snapshot.status, BackendStatus::Running),
            ctx.share_only,
        ))
    }) else {
        return;
    };
    // Preserve the regular start/stop path when no sharing transition is needed.
    if !toggle_sharing && running && !cfg.sharing.enabled {
        with_ctx(|ctx| ctx.backend.clone()).stop();
        refresh_settings(win);
        return;
    }
    let change = plan_output(&mut cfg, running, only, toggle_sharing);
    if change.core == CoreChange::Start && with_ctx(|ctx| ctx.config == cfg) {
        with_ctx(|ctx| {
            ctx.share_only = change.share_only;
            ctx.backend.start();
        });
        refresh_settings(win);
    } else {
        submit_edit(win, cfg, EditSource::Outputs(change));
    }
}

fn share_editable(ctx: &AppCtx) -> bool {
    !matches!(
        ctx.snapshot.status,
        BackendStatus::Starting | BackendStatus::Stopping
    ) && !ctx.exiting
        && !ctx.editor_open
        && ctx.pending_edit.is_none()
        && ctx.resource_import.is_none()
}
fn push_share_hits(ctx: &AppCtx, hits: &mut Vec<Hit>) {
    let disabled = !share_editable(ctx);
    let sharing = &ctx.config.sharing;
    hits.push(scaled_hit(
        "main.share.enabled",
        SHARE_TOGGLE,
        ctx.scale,
        "本机字幕分享",
        "toggle",
        None,
        Some(sharing_on(ctx)),
        disabled,
    ));
    for k in config::RegionKey::ALL {
        hits.push(scaled_hit(
            &format!("main.share.{}", k.resource_id()),
            share_chip(k),
            ctx.scale,
            kind_label(k),
            "toggle",
            Some(kind_color_hex(k)),
            Some(sharing.selected(k)),
            disabled,
        ));
    }
    hits.push(scaled_hit(
        "main.share.copy",
        SHARE_COPY,
        ctx.scale,
        "复制接口地址",
        "icon",
        None,
        None,
        share_url(ctx).is_none(),
    ));
}
fn toggle_share(cfg: &mut config::Config, id: &str) {
    let sharing = &mut cfg.sharing;
    if let Some(key) = config::RegionKey::ALL
        .into_iter()
        .find(|k| Some(k.resource_id()) == id.strip_prefix("main.share."))
    {
        if sharing.selected(key) {
            sharing.resources.retain(|r| r != key.resource_id());
        } else {
            sharing.resources.push(key.resource_id().into());
        }
    }
}
fn change_sharing(win: MainWindow<'_>, id: &str) {
    if id == "main.share.enabled" {
        change_output(win, true);
        return;
    }
    if !with_ctx(|ctx| share_editable(ctx)) {
        return;
    }
    let mut cfg = with_ctx(|ctx| ctx.config.clone());
    toggle_share(&mut cfg, id);
    submit_edit(win, cfg, EditSource::Main);
}
fn copy_share_url(win: MainWindow<'_>) {
    let Some(url) = with_ctx(|ctx| share_url(ctx)) else {
        return;
    };
    #[cfg(windows)]
    let ok = clipboard_write(win, &url);
    #[cfg(target_os = "macos")]
    let ok = {
        mac_window::set_clipboard_text(&url);
        mac_window::clipboard_text().as_deref() == Some(url.as_str())
    };
    with_ctx(|ctx| {
        ctx.copied_at = ok.then(Instant::now);
        if !ok {
            ctx.local_error = Some("无法复制接口地址，请重试".into());
        }
    });
    redraw(win);
}

#[cfg(windows)]
fn clipboard_write(hwnd: HWND, text: &str) -> bool {
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock},
        },
    };
    let data: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let Ok(mem) = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2) else {
            return false;
        };
        let ptr = GlobalLock(mem).cast::<u16>();
        if ptr.is_null() {
            let _ = GlobalFree(Some(mem));
            return false;
        }
        std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len());
        let _ = GlobalUnlock(mem);
        let success = if OpenClipboard(Some(hwnd)).is_ok() {
            let ok = EmptyClipboard().is_ok() && SetClipboardData(13, Some(HANDLE(mem.0))).is_ok(); // CF_UNICODETEXT
            let _ = CloseClipboard();
            ok
        } else {
            false
        };
        // Ownership transfers to the clipboard only on success.
        if !success {
            let _ = GlobalFree(Some(mem));
        }
        success
    }
}

#[test]
fn main_share_selection_is_independent() {
    let mut cfg = config::Config::default();
    let kinds = cfg.enabled_kinds.clone();
    plan_output(&mut cfg, false, false, true);
    for id in ["radio", "npc"] {
        toggle_share(&mut cfg, &format!("main.share.{id}"));
    }
    assert!(cfg.sharing.enabled);
    assert_eq!(cfg.sharing.resources, ["music", "police_unified"]);
    plan_output(&mut cfg, true, true, true);
    assert!(!cfg.sharing.enabled);
    assert_eq!(cfg.sharing.resources, ["music", "police_unified"]);
    assert_eq!(cfg.enabled_kinds, kinds);
}

fn scroll_hits(hits: &mut [Hit], offset: i32, top: i32, height: i32) {
    for hit in hits {
        hit.y -= offset;
        let end = (hit.y + hit.h).min(height);
        hit.y = hit.y.max(top);
        hit.h = (end - hit.y).max(0);
    }
}

#[test]
fn share_copy_scroll_matches_clipped_card() {
    let mut hits = [scaled_hit(
        "main.share.copy",
        SHARE_COPY,
        1.5,
        "复制",
        "icon",
        None,
        None,
        false,
    )];
    scroll_hits(&mut hits, 270, 66, 954);
    assert!(hit_at_enabled(&hits, 1440, 676).is_some());
    assert!(hit_at_enabled(&hits, 1440, 946).is_none());
    scroll_hits(&mut hits, 620, 66, 954);
    assert_eq!(hits[0].y, 66);
    assert!(hit_at_enabled(&hits, 1440, 60).is_none());
}

#[test]
fn main_share_core_lifecycle() {
    use CoreChange::*;
    let mut cfg = config::Config::default();
    let mut running = false;
    let mut only = false;
    for (share_click, expected, visible, sharing) in [
        (true, Start, false, true),
        (false, Keep, true, true),
        (false, Keep, false, true),
        (true, Stop, false, false),
        (false, Start, true, false),
        (true, Keep, true, true),
        (true, Keep, true, false),
    ] {
        let change = plan_output(&mut cfg, running, only, share_click);
        assert_eq!(
            (change.core, cfg.visible, cfg.sharing.enabled),
            (expected, visible, sharing)
        );
        running = change.core != Stop;
        only = change.share_only;
        assert_eq!(only, sharing && !visible);
    }
    cfg.visible = false; // temporarily hidden via hotkey
    for _ in 0..2 {
        let change = plan_output(&mut cfg, true, false, true);
        assert_eq!(
            change,
            OutputChange {
                core: Keep,
                share_only: false
            }
        );
        assert!(!cfg.visible);
    }
}
