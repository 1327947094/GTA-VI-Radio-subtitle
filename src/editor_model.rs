// Shared editor state, layout, hit testing and input actions.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PopoverState {
    kind: PopKind,
    anchor: R,
    toolbar: R,
    key: RegionKey,
}

#[derive(Clone, Copy, Debug)]
enum DragMode {
    Move,
    Resize(Dir),
}

#[derive(Clone, Debug)]
struct DragState {
    key: RegionKey,
    mode: DragMode,
    start_mx: f32,
    start_my: f32,
    x0: f32,
    y0: f32,
    w0: f32,
    h0: f32,
    active: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CursorKind {
    Arrow,
    Hand,
    SizeAll,
    SizeNS,
    SizeWE,
    SizeNWSE,
    SizeNESW,
}

// ---- geometry primitives ---------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl R {
    fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    fn r(&self) -> f32 {
        self.x + self.w
    }
    fn b(&self) -> f32 {
        self.y + self.h
    }
    fn cx(&self) -> f32 {
        self.x + self.w * 0.5
    }
    fn cy(&self) -> f32 {
        self.y + self.h * 0.5
    }
    fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.r() && py >= self.y && py < self.b()
    }
    fn expand(&self, d: f32) -> R {
        R::new(self.x - d, self.y - d, self.w + 2.0 * d, self.h + 2.0 * d)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dir {
    Nw,
    N,
    Ne,
    E,
    Se,
    S,
    Sw,
    W,
}

impl Dir {
    const ALL: [Dir; 8] = [Dir::Nw, Dir::N, Dir::Ne, Dir::E, Dir::Se, Dir::S, Dir::Sw, Dir::W];
    fn id(self) -> &'static str {
        match self {
            Dir::Nw => "nw",
            Dir::N => "n",
            Dir::Ne => "ne",
            Dir::E => "e",
            Dir::Se => "se",
            Dir::S => "s",
            Dir::Sw => "sw",
            Dir::W => "w",
        }
    }
    fn dx(self) -> i32 {
        match self {
            Dir::Nw | Dir::Sw | Dir::W => -1,
            Dir::Ne | Dir::Se | Dir::E => 1,
            _ => 0,
        }
    }
    fn dy(self) -> i32 {
        match self {
            Dir::Nw | Dir::N | Dir::Ne => -1,
            Dir::Sw | Dir::S | Dir::Se => 1,
            _ => 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PopKind {
    Bg,
    Text,
    Shadow,
}

impl PopKind {
    fn id(self) -> &'static str {
        match self {
            PopKind::Bg => "bgpop",
            PopKind::Text => "textpop",
            PopKind::Shadow => "shadowpop",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ctl {
    Edit(Number),
    Bg,
    Text,
    FontMinus,
    FontPlus,
    ShadowToggle,
    ShadowMore,
    LingerMinus,
    LingerPlus,
    LyricMinus,
    LyricPlus,
    EstimatedHighlight,
    #[cfg(windows)]
    HighlightColor,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    BgOpacity,
    ShOpacity,
    ShBlur,
    ShOffX,
    ShOffY,
}

impl Field {
    fn id(self) -> &'static str {
        match self {
            Field::BgOpacity => "bgpop.opacity",
            Field::ShOpacity => "shadowpop.opacity",
            Field::ShBlur => "shadowpop.blur",
            Field::ShOffX => "shadowpop.offset_x",
            Field::ShOffY => "shadowpop.offset_y",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Field::BgOpacity => "背景不透明度",
            Field::ShOpacity => "不透明度",
            Field::ShBlur => "模糊",
            Field::ShOffX => "水平偏移",
            Field::ShOffY => "垂直偏移",
        }
    }
    fn is_shadow(self) -> bool {
        !matches!(self, Field::BgOpacity)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PopCtl {
    Edit(Number),
    #[cfg(windows)]
    PickColor,
    #[cfg(not(windows))]
    Swatch(usize),
    Step(Field, i32),
    EnableShadow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BotCtl {
    Edit(Number),
    Fold,
    Restore,
    Cancel,
    Save,
    Mode(CaptionMode),
    Opacity(i32),
    Delay(i32),
    /// Toggle one recognition category in `draft.enabled_kinds`.
    Category(RegionKey),
    Preset(RecognitionPreset),
    /// Non-interactive note drawn when the categories are locked (hit kind "note").
    CategoryHint,
}

#[derive(Clone, Debug, PartialEq)]
enum Act {
    Move(RegionKey),
    Resize(RegionKey, Dir),
    Toolbar(RegionKey, Ctl),
    Pop(RegionKey, PopCtl),
    Bottom(BotCtl),
}

#[derive(Clone, Debug)]
struct Hit {
    id: String,
    rect: R,
    act: Act,
    kind: &'static str,
    label: Option<String>,
    region: Option<RegionKey>,
    color: Option<String>,
    on: Option<bool>,
    value: Option<String>,
    disabled: bool,
}

impl Hit {
    fn new(id: String, rect: R, act: Act, kind: &'static str) -> Self {
        Self {
            id,
            rect,
            act,
            kind,
            label: None,
            region: None,
            color: None,
            on: None,
            value: None,
            disabled: false,
        }
    }
    fn label(mut self, s: impl Into<String>) -> Self {
        self.label = Some(s.into());
        self
    }
    fn region(mut self, k: RegionKey) -> Self {
        self.region = Some(k);
        self
    }
    fn color(mut self, s: &str) -> Self {
        self.color = Some(s.to_string());
        self
    }
    fn on(mut self, b: bool) -> Self {
        self.on = Some(b);
        self
    }
    fn value(mut self, s: impl Into<String>) -> Self {
        self.value = Some(s.into());
        self
    }
    fn disabled(mut self, b: bool) -> Self {
        self.disabled = b;
        self
    }
}

#[derive(Clone, Debug, Default)]
struct ToolbarGeom {
    rect: R,
    name: R,
    bg: R,
    text: R,
    font: R,
    font_minus: R,
    font_plus: R,
    shadow: R,
    more: R,
    linger_label: R,
    linger: StepGeom,
    lyrics_label: R,
    lyrics: StepGeom,
    highlight: R,
}

#[derive(Clone, Copy, Debug, Default)]
struct StepGeom {
    rect: R,
    minus: R,
    plus: R,
    value: R,
}

#[derive(Clone, Copy, Debug, Default)]
struct BarGeom {
    rect: R,
    restore: R,
    cancel: R,
    save: R,
    categories_label: R,
    categories: [R; 4],
    categories_hint: R,
    mode_slot: R,
    mode_segs: [R; 4],
    opacity: StepGeom,
    delay: StepGeom,
}

#[derive(Clone, Copy, Debug, Default)]
struct StepRow {
    minus: R,
    plus: R,
}

#[derive(Clone, Debug)]
struct PopGeom {
    kind: PopKind,
    rect: R,
    #[cfg(windows)]
    color_button: R,
    #[cfg(not(windows))]
    swatches: Vec<R>,
    enabled: Option<R>,
    rows: Vec<(Field, StepRow)>,
}

// ---- small helpers ---------------------------------------------------------

fn clamp_f(v: f32, lo: f32, hi: f32) -> f32 {
    if hi < lo {
        hi
    } else if v.is_nan() {
        lo
    } else {
        v.clamp(lo, hi)
    }
}

fn round_to(v: f32, decimals: i32) -> f32 {
    let p = 10f32.powi(decimals);
    (v * p).round() / p
}

fn parse_hex(hex: &str) -> Option<Rgb> {
    let s = hex.trim().strip_prefix('#')?;
    if s.len() != 6 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some((r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0))
}

fn mode_id(m: CaptionMode) -> &'static str {
    match m {
        CaptionMode::Bilingual => "bilingual",
        CaptionMode::ZhOnly => "zh_only",
        CaptionMode::ZhPriority => "zh_priority",
        CaptionMode::SourceOnly => "source_only",
    }
}

fn mode_label(m: CaptionMode) -> &'static str {
    match m {
        CaptionMode::Bilingual => "双语",
        CaptionMode::ZhOnly => "仅中文",
        CaptionMode::ZhPriority => "中文优先",
        CaptionMode::SourceOnly => "仅原文",
    }
}

// ---- pure geometry ---------------------------------------------------------

fn region_rect(ed: &Editor, k: RegionKey) -> R {
    let rc = ed.draft.region(k);
    let s = ed.scale;
    R::new(rc.x * s, rc.y * s, rc.width * s, rc.height * s)
}

fn handle_center(reg: R, d: Dir) -> (f32, f32) {
    let x = match d.dx() {
        -1 => reg.x,
        1 => reg.r(),
        _ => reg.cx(),
    };
    let y = match d.dy() {
        -1 => reg.y,
        1 => reg.b(),
        _ => reg.cy(),
    };
    (x, y)
}

/// Z-order for drawing cards / toolbars: non-selected first, selected last.
fn paint_order(sel: RegionKey) -> [RegionKey; 4] {
    let mut out = [RegionKey::Talk; 4];
    let mut i = 0;
    for k in RegionKey::ALL {
        if k != sel {
            out[i] = k;
            i += 1;
        }
    }
    out[i] = sel;
    out
}

/// Z-order for hit testing: selected first, then the others top-most first.
fn top_hit_order(sel: RegionKey) -> [RegionKey; 4] {
    let mut out = [RegionKey::Talk; 4];
    out[0] = sel;
    let mut i = 1;
    for k in RegionKey::ALL.into_iter().rev() {
        if k != sel {
            out[i] = k;
            i += 1;
        }
    }
    out
}

fn toolbar_geom_for(
    s: f32,
    cw: f32,
    ch: f32,
    rc: &RegionConfig,
    name_text_w: f32,
    show_lyrics: bool,
) -> ToolbarGeom {
    let name_w = 32.0 * s + name_text_w;
    let mut tw = 16.0 * s + name_w + 9.0 * s + 62.0 * s + 6.0 * s + 62.0 * s + 9.0 * s
        + 112.0 * s + 9.0 * s + 78.0 * s + 6.0 * s + 56.0 * s
        + 9.0 * s + LINGER_LABEL_W * s + 4.0 * s + LINGER_W * s;
    if show_lyrics {
        // Music-only "显示歌词条数" group immediately after the linger stepper.
        tw += 9.0 * s + LYRIC_LABEL_W * s + 4.0 * s + LYRIC_W * s;
    }
    let th = if show_lyrics { 84.0 } else { 48.0 } * s;
    let (rx, ry) = (rc.x * s, rc.y * s);
    // Attach above the region when there is room (y >= 104 logical, UX §4.4),
    // otherwise sit inside the card's top-left corner.
    let (mut gx, mut gy) = if rc.y >= 104.0 {
        (rx, ry - th - 10.0 * s)
    } else {
        (rx + 10.0 * s, ry + 10.0 * s)
    };
    gx = clamp_f(gx, 8.0 * s, (cw - 8.0 * s - tw).max(8.0 * s));
    gy = clamp_f(gy, 8.0 * s, (ch - 8.0 * s - th).max(8.0 * s));
    let y0 = gy;
    let mut x = gx + 8.0 * s;
    let name = R::new(x, y0 + 6.0 * s, name_w, 36.0 * s);
    x = name.r() + 9.0 * s;
    let bg = R::new(x, y0 + 7.0 * s, 62.0 * s, 34.0 * s);
    x = bg.r() + 6.0 * s;
    let text = R::new(x, y0 + 7.0 * s, 62.0 * s, 34.0 * s);
    x = text.r() + 9.0 * s;
    let font = R::new(x, y0 + 6.0 * s, 112.0 * s, 36.0 * s);
    let font_minus = R::new(font.x, font.y, 31.0 * s, 36.0 * s);
    let font_plus = R::new(font.r() - 31.0 * s, font.y, 31.0 * s, 36.0 * s);
    x = font.r() + 9.0 * s;
    let shadow = R::new(x, y0 + 6.0 * s, 78.0 * s, 36.0 * s);
    x = shadow.r() + 6.0 * s;
    let more = R::new(x, y0 + 7.0 * s, 56.0 * s, 34.0 * s);
    x = more.r() + 9.0 * s;
    let linger_label = R::new(x, y0 + 6.0 * s, LINGER_LABEL_W * s, 36.0 * s);
    x = linger_label.r() + 4.0 * s;
    let linger = R::new(x, y0 + 6.0 * s, LINGER_W * s, 36.0 * s);
    let linger = StepGeom {
        rect: linger,
        minus: R::new(linger.x, linger.y, 28.0 * s, 36.0 * s),
        plus: R::new(linger.r() - 28.0 * s, linger.y, 28.0 * s, 36.0 * s),
        value: R::new(linger.x + 28.0 * s, linger.y, 52.0 * s, 36.0 * s),
    };
    let (lyrics_label, lyrics) = if show_lyrics {
        x = linger.rect.r() + 9.0 * s;
        let label = R::new(x, y0 + 6.0 * s, LYRIC_LABEL_W * s, 36.0 * s);
        x = label.r() + 4.0 * s;
        let lr = R::new(x, y0 + 6.0 * s, LYRIC_W * s, 36.0 * s);
        let step = StepGeom {
            rect: lr,
            minus: R::new(lr.x, lr.y, LYRIC_STEP_W * s, 36.0 * s),
            plus: R::new(lr.r() - LYRIC_STEP_W * s, lr.y, LYRIC_STEP_W * s, 36.0 * s),
            value: R::new(lr.x + LYRIC_STEP_W * s, lr.y, LYRIC_VALUE_W * s, 36.0 * s),
        };
        (label, step)
    } else {
        (R::default(), StepGeom::default())
    };
    ToolbarGeom {
        rect: R::new(gx, gy, tw, th),
        name,
        bg,
        text,
        font,
        font_minus,
        font_plus,
        shadow,
        more,
        linger_label,
        linger,
        lyrics_label,
        lyrics,
        highlight: R::new(gx + 10. * s, gy + 46. * s, 164. * s, 32. * s),
    }
}

#[cfg(windows)]
fn highlight_button(tg: &ToolbarGeom, s: f32) -> R {
    R::new(tg.highlight.r() + 4. * s, tg.highlight.y, 112. * s, tg.highlight.h)
}

fn toolbar_geom(ed: &Editor, k: RegionKey) -> ToolbarGeom {
    // The music "显示歌词条数" stepper is only offered while music is selected.
    let show_lyrics = k == RegionKey::Music && ed.selected == RegionKey::Music;
    toolbar_geom_for(
        ed.scale,
        ed.cw,
        ed.ch,
        ed.draft.region(k),
        ed.name_w[k.index()],
        show_lyrics,
    )
}

fn bar_geom_for(s: f32, cw: f32, ch: f32) -> BarGeom {
    let w = ((cw - 32.0 * s).min(1180.0 * s)).max(1.0);
    let h = 112.0 * s;
    let x = (cw - w) * 0.5;
    let y = ch - 20.0 * s - h;
    let rect = R::new(x, y, w, h);
    let save = R::new(rect.r() - 24.0 * s - 134.0 * s, y + 14.0 * s, 134.0 * s, 36.0 * s);
    let cancel = R::new(save.x - 8.0 * s - 70.0 * s, save.y, 70.0 * s, 36.0 * s);
    let restore = R::new(cancel.x - 8.0 * s - 98.0 * s, save.y, 98.0 * s, 36.0 * s);
    let mode_slot = R::new(x + 92.0 * s, y + 63.0 * s, 278.0 * s, 34.0 * s);
    let mut mode_segs = [R::default(); 4];
    let mut i = 0;
    while i < 4 {
        mode_segs[i] = R::new(
            mode_slot.x + (2.0 + 69.0 * i as f32) * s,
            mode_slot.y + 2.0 * s,
            67.0 * s,
            30.0 * s,
        );
        i += 1;
    }
    let delay = R::new(rect.r() - 24.0 * s - 152.0 * s, y + 63.0 * s, 152.0 * s, 34.0 * s);
    let opacity = R::new(delay.x - 80.0 * s - 132.0 * s, y + 63.0 * s, 132.0 * s, 34.0 * s);
    let delay_step = StepGeom {
        rect: delay,
        minus: R::new(delay.x, delay.y, 30.0 * s, 34.0 * s),
        plus: R::new(delay.r() - 30.0 * s, delay.y, 30.0 * s, 34.0 * s),
        value: R::new(delay.x + 30.0 * s, delay.y, 92.0 * s, 34.0 * s),
    };
    let opacity_step = StepGeom {
        rect: opacity,
        minus: R::new(opacity.x, opacity.y, 30.0 * s, 34.0 * s),
        plus: R::new(opacity.r() - 30.0 * s, opacity.y, 30.0 * s, 34.0 * s),
        value: R::new(opacity.x + 30.0 * s, opacity.y, 72.0 * s, 34.0 * s),
    };
    // Category toggles live in the first row's free gap: after the title /
    // subtitle block and before the right-hand button group.
    let cat_y = y + 19.0 * s;
    let free_l = rect.x + 284.0 * s;
    let free_r = restore.x - 12.0 * s;
    let group_w = CAT_GROUP_W * s;
    let cat_x = if free_r - free_l >= group_w {
        free_l + (free_r - free_l - group_w) * 0.5
    } else {
        (free_r - group_w).max(rect.x + 16.0 * s)
    };
    let categories_label = R::new(cat_x, cat_y, CAT_LABEL_W * s, CAT_CHIP_H * s);
    let mut categories = [R::default(); 4];
    for (i, slot) in categories.iter_mut().enumerate() {
        *slot = R::new(
            cat_x + (CAT_LABEL_W + CAT_GAP + i as f32 * (CAT_CHIP_W + CAT_CHIP_GAP)) * s,
            cat_y,
            CAT_CHIP_W * s,
            CAT_CHIP_H * s,
        );
    }
    // Text rect used by the "categories locked" note, which replaces the
    // subtitle while recognition is running.
    let hint_x = rect.x + 116.0 * s;
    let categories_hint = R::new(
        hint_x,
        y + 22.0 * s,
        (cat_x - 10.0 * s - hint_x).max(10.0 * s),
        20.0 * s,
    );
    BarGeom {
        rect,
        restore,
        cancel,
        save,
        categories_label,
        categories,
        categories_hint,
        mode_slot,
        mode_segs,
        opacity: opacity_step,
        delay: delay_step,
    }
}

include!("editor_controls.rs");

fn pop_geom(ed: &Editor) -> Option<PopGeom> {
    let pop = ed.popover?;
    let s = ed.scale;
    let (lw, lh) = match pop.kind {
        PopKind::Bg => (264.0, 190.0),
        PopKind::Text => (264.0, 132.0),
        PopKind::Shadow => (264.0, 312.0),
    };
    let (pw, ph) = (lw * s, lh * s);
    let min_x = 8.0 * s;
    let max_x = (ed.cw - 8.0 * s - pw).max(min_x);
    let x = clamp_f(pop.anchor.x, min_x, max_x);
    let below = pop.toolbar.b() + 8.0 * s;
    let limit = ed.ch - (20.0 + 112.0 + 8.0) * s;
    let y = if below + ph <= limit {
        below
    } else {
        let above = pop.toolbar.y - 8.0 * s - ph;
        if above >= 8.0 * s {
            above
        } else {
            clamp_f(below, 8.0 * s, (ed.ch - 8.0 * s - ph).max(8.0 * s))
        }
    };
    let rect = R::new(x, y, pw, ph);
    #[cfg(windows)]
    let color_button = R::new(x + 16. * s, y + if pop.kind == PopKind::Shadow { 69. } else { 50. } * s, 232. * s, 54. * s);
    #[cfg(not(windows))]
    let swatches = {
    let mut swatches = Vec::with_capacity(12);
    match pop.kind {
        PopKind::Bg | PopKind::Text => {
            for i in 0..12 {
                let c = (i % 6) as f32;
                let r = (i / 6) as f32;
                swatches.push(R::new(
                    x + (16.0 + c * 40.0) * s,
                    y + (44.0 + r * 40.0) * s,
                    32.0 * s,
                    32.0 * s,
                ));
            }
        }
        PopKind::Shadow => {
            // 6 columns of 28px; gaps spread so the grid spans the 232px inner width.
            let step = 28.0 + (232.0 - 6.0 * 28.0) / 5.0;
            for i in 0..12 {
                let c = (i % 6) as f32;
                let r = (i / 6) as f32;
                swatches.push(R::new(
                    x + (16.0 + c * step) * s,
                    y + (66.0 + r * 36.0) * s,
                    28.0 * s,
                    28.0 * s,
                ));
            }
        }
    }
    swatches
    };
    let mut rows = Vec::new();
    let mut enabled = None;
    match pop.kind {
        PopKind::Bg => {
            rows.push((
                Field::BgOpacity,
                StepRow {
                    minus: R::new(x + 128.0 * s, y + 142.0 * s, 30.0 * s, 30.0 * s),
                    plus: R::new(x + 218.0 * s, y + 142.0 * s, 30.0 * s, 30.0 * s),
                },
            ));
        }
        PopKind::Shadow => {
            enabled = Some(R::new(
                x + (264.0 - 16.0 - 36.0 - 4.0) * s,
                y + 13.0 * s,
                44.0 * s,
                28.0 * s,
            ));
            for (i, field) in [Field::ShOpacity, Field::ShBlur, Field::ShOffX, Field::ShOffY]
                .into_iter()
                .enumerate()
            {
                let cy = y + (170.0 + 37.0 * i as f32) * s;
                rows.push((
                    field,
                    StepRow {
                        minus: R::new(x + 128.0 * s, cy - 14.0 * s, 30.0 * s, 28.0 * s),
                        plus: R::new(x + 218.0 * s, cy - 14.0 * s, 30.0 * s, 28.0 * s),
                    },
                ));
            }
        }
        PopKind::Text => {}
    }
    Some(PopGeom { kind: pop.kind, rect, #[cfg(not(windows))] swatches, #[cfg(windows)] color_button, enabled, rows })
}

// ---- pure editing maths ----------------------------------------------------

#[cfg(any(test, not(windows)))]
fn clamp_all_geometry(cfg: &mut Config, wl: f32, hl: f32) {
    let wl = wl.max(1.0);
    let hl = hl.max(1.0);
    for k in RegionKey::ALL {
        let rc = cfg.region_mut(k);
        let w = rc.width.min(wl).max(200.0_f32.min(wl));
        let h = rc.height.min(hl).max(100.0_f32.min(hl));
        rc.width = w;
        rc.height = h;
        rc.x = clamp_f(rc.x, 0.0, (wl - w).max(0.0));
        rc.y = clamp_f(rc.y, 0.0, (hl - h).max(0.0));
    }
}

/// New (x, y, w, h) after a move / resize gesture. `dx`, `dy` are the logical
/// deltas from the gesture start; the original rectangle is `(x0,y0,w0,h0)`.
/// All results are rounded logical integers, inside `wl × hl` and at least
/// 200×100 (unless the work area itself is smaller).
#[allow(clippy::too_many_arguments)] // gesture geometry scalars, shared by both GUIs
fn drag_geometry(
    mode: DragMode,
    x0: f32,
    y0: f32,
    w0: f32,
    h0: f32,
    dx: f32,
    dy: f32,
    wl: f32,
    hl: f32,
) -> (f32, f32, f32, f32) {
    match mode {
        DragMode::Move => {
            let x = clamp_f((x0 + dx).round(), 0.0, (wl - w0).max(0.0));
            let y = clamp_f((y0 + dy).round(), 0.0, (hl - h0).max(0.0));
            (x, y, w0, h0)
        }
        DragMode::Resize(dir) => {
            let min_w = 200.0_f32.min(wl);
            let min_h = 100.0_f32.min(hl);
            let mut x = x0;
            let mut y = y0;
            let mut w = w0;
            let mut h = h0;
            match dir.dx() {
                -1 => {
                    let hi = (x0 + w0 - min_w).max(0.0);
                    let nx = clamp_f((x0 + dx).round(), 0.0, hi);
                    x = nx;
                    w = x0 + w0 - nx;
                }
                1 => {
                    let lo = min_w.min((wl - x0).max(0.0));
                    let hi = (wl - x0).max(lo);
                    w = clamp_f((w0 + dx).round(), lo, hi);
                }
                _ => {}
            }
            match dir.dy() {
                -1 => {
                    let hi = (y0 + h0 - min_h).max(0.0);
                    let ny = clamp_f((y0 + dy).round(), 0.0, hi);
                    y = ny;
                    h = y0 + h0 - ny;
                }
                1 => {
                    let lo = min_h.min((hl - y0).max(0.0));
                    let hi = (hl - y0).max(lo);
                    h = clamp_f((h0 + dy).round(), lo, hi);
                }
                _ => {}
            }
            (x, y, w, h)
        }
    }
}

fn field_value(rc: &RegionConfig, f: Field) -> f32 {
    match f {
        Field::BgOpacity => rc.background_opacity,
        Field::ShOpacity => rc.shadow_opacity,
        Field::ShBlur => rc.shadow_blur,
        Field::ShOffX => rc.shadow_offset_x,
        Field::ShOffY => rc.shadow_offset_y,
    }
}

fn set_field(rc: &mut RegionConfig, f: Field, v: f32) {
    match f {
        Field::BgOpacity => rc.background_opacity = v,
        Field::ShOpacity => rc.shadow_opacity = v,
        Field::ShBlur => rc.shadow_blur = v,
        Field::ShOffX => rc.shadow_offset_x = v,
        Field::ShOffY => rc.shadow_offset_y = v,
    }
}

/// One stepper press (`dir` = -1 or +1): rounded to sensible precision and
/// clamped. font_size is handled separately (integer, step 2).
fn stepped(f: Field, cur: f32, dir: i32) -> f32 {
    let d = dir as f32;
    match f {
        Field::BgOpacity | Field::ShOpacity => {
            round_to(clamp_f(cur + 0.05 * d, 0.0, 1.0), 2)
        }
        Field::ShBlur => clamp_f((cur + d).round(), 0.0, 16.0),
        Field::ShOffX | Field::ShOffY => round_to(clamp_f(cur + 0.5 * d, -8.0, 8.0), 1),
    }
}

fn field_disabled(rc: &RegionConfig, f: Field, dir: i32) -> bool {
    if f.is_shadow() && !rc.shadow_enabled {
        return true;
    }
    let v = field_value(rc, f);
    let eps = 1e-4;
    match f {
        Field::BgOpacity | Field::ShOpacity => {
            if dir < 0 {
                v <= eps
            } else {
                v >= 1.0 - eps
            }
        }
        Field::ShBlur => {
            if dir < 0 {
                v <= eps
            } else {
                v >= 16.0 - eps
            }
        }
        Field::ShOffX | Field::ShOffY => {
            if dir < 0 {
                v <= -8.0 + eps
            } else {
                v >= 8.0 - eps
            }
        }
    }
}

fn field_value_text(f: Field, rc: &RegionConfig) -> String {
    let v = field_value(rc, f);
    match f {
        Field::BgOpacity | Field::ShOpacity => format!("{:.0}%", (v * 100.0).round()),
        Field::ShBlur => format!("{:.0} px", v),
        Field::ShOffX | Field::ShOffY => format!("{:.1} px", v),
    }
}

fn font_disabled(rc: &RegionConfig, plus: bool) -> bool {
    if plus {
        rc.font_size.round() >= 96.0
    } else {
        rc.font_size.round() <= 16.0
    }
}

/// One press of a region's "延迟消失" stepper: +/− 100 ms, clamped to
/// 0..=60 000 ms. Kept as an integer; never touches the global `delay_ms`.
fn linger_stepped(cur_ms: u32, dir: i32) -> u32 {
    let v = cur_ms as i64 + LINGER_STEP_MS * dir as i64;
    v.clamp(0, LINGER_MAX_MS) as u32
}

fn linger_disabled(ms: u32, dir: i32) -> bool {
    if dir < 0 {
        ms == 0
    } else {
        ms as i64 >= LINGER_MAX_MS
    }
}

/// "1.0 s" style label for the linger stepper (0.1 s resolution).
fn linger_text(ms: u32) -> String {
    format!("{:.1} s", ms as f32 / 1000.0)
}

/// One press of the music-only "显示歌词条数" stepper: ±1 entry, clamped to
/// `MIN_LYRIC_LINES..=MAX_LYRIC_LINES` (1..=7).
fn lyric_stepped(cur: u32, dir: i32) -> u32 {
    let v = cur as i64 + dir as i64;
    v.clamp(MIN_LYRIC_LINES as i64, MAX_LYRIC_LINES as i64) as u32
}

fn lyric_disabled(lines: u32, dir: i32) -> bool {
    if dir < 0 {
        lines <= MIN_LYRIC_LINES
    } else {
        lines >= MAX_LYRIC_LINES
    }
}

/// "3 条" style value shown between the − / + buttons.
fn lyric_text(lines: u32) -> String {
    format!("{lines} 条")
}

/// `Config.enabled_kinds` after flipping `key`, in canonical order
/// (radio, music, npc, police). `None` means the flip would leave no category
/// enabled — the last selected category cannot be switched off.
fn toggled_kinds(cfg: &Config, key: RegionKey) -> Option<Vec<String>> {
    let mut on = [false; 4];
    for k in RegionKey::ALL {
        on[k.index()] = cfg.is_region_enabled(k);
    }
    on[key.index()] = !on[key.index()];
    if !on.iter().any(|v| *v) {
        return None;
    }
    Some(
        RegionKey::ALL
            .iter()
            .filter(|k| on[k.index()])
            .map(|k| k.kind_key().to_string())
            .collect(),
    )
}

/// Category toggles are disabled while recognition runs, and the last
/// remaining enabled category cannot be switched off even when unlocked.
fn category_toggle_disabled(ed: &Editor, key: RegionKey) -> bool {
    if ed.categories_locked {
        return true;
    }
    ed.draft.is_region_enabled(key) && ed.draft.enabled_region_keys().len() <= 1
}

// ---- hits ------------------------------------------------------------------

fn build_hits(ed: &Editor) -> Vec<Hit> {
    let mut hits: Vec<Hit> = Vec::new();
    let s = ed.scale;

    // Region bodies (always present, every region is draggable).
    for k in RegionKey::ALL {
        let r = region_rect(ed, k);
        hits.push(
            Hit::new(format!("region.{}.move", k.key()), r, Act::Move(k), "move")
                .label(toolbar_name(k))
                .region(k),
        );
    }

    // Handles: only for the selected region, 24×24 logical hit boxes.
    let sel_r = region_rect(ed, ed.selected);
    for d in Dir::ALL {
        let (cx, cy) = handle_center(sel_r, d);
        let hit_r = R::new(cx - 12.0 * s, cy - 12.0 * s, 24.0 * s, 24.0 * s);
        hits.push(
            Hit::new(
                format!("region.{}.resize.{}", ed.selected.key(), d.id()),
                hit_r,
                Act::Resize(ed.selected, d),
                "resize",
            )
            .label(format!("缩放手柄 {}", d.id()))
            .region(ed.selected),
        );
    }

    // Toolbars, in paint order (selected toolbar last / on top).
    for k in paint_order(ed.selected) {
        push_toolbar_hits(ed, k, &mut hits);
    }

    // Bottom global bar.
    push_bar_hits(ed, &mut hits);

    // Popover (top-most), only when open.
    if let Some(pg) = pop_geom(ed) {
        push_pop_hits(ed, &pg, &mut hits);
    }
    hits
}

fn push_toolbar_hits(ed: &Editor, k: RegionKey, out: &mut Vec<Hit>) {
    let tg = toolbar_geom(ed, k);
    let rc = ed.draft.region(k);
    push_region_inputs(ed, k, &tg, out);
    let p = format!("toolbar.{}.", k.key());
    out.push(
        Hit::new(format!("{p}bg"), tg.bg, Act::Toolbar(k, Ctl::Bg), "button")
            .label("背景")
            .region(k)
            .color(rc.background_color.as_str()),
    );
    out.push(
        Hit::new(format!("{p}text"), tg.text, Act::Toolbar(k, Ctl::Text), "button")
            .label("文字")
            .region(k)
            .color(rc.color.as_str()),
    );
    let fs_val = format!("{} px", rc.font_size.round() as i32);
    out.push(
        Hit::new(format!("{p}font.minus"), tg.font_minus, Act::Toolbar(k, Ctl::FontMinus), "stepper")
            .label("减小字号")
            .region(k)
            .value(fs_val.clone())
            .disabled(font_disabled(rc, false)),
    );
    out.push(
        Hit::new(format!("{p}font.plus"), tg.font_plus, Act::Toolbar(k, Ctl::FontPlus), "stepper")
            .label("增大字号")
            .region(k)
            .value(fs_val)
            .disabled(font_disabled(rc, true)),
    );
    out.push(
        Hit::new(format!("{p}shadow.toggle"), tg.shadow, Act::Toolbar(k, Ctl::ShadowToggle), "toggle")
            .label("阴影")
            .region(k)
            .on(rc.shadow_enabled),
    );
    out.push(
        Hit::new(format!("{p}shadow.more"), tg.more, Act::Toolbar(k, Ctl::ShadowMore), "button")
            .label("更多阴影选项")
            .region(k),
    );
    let lv = linger_text(rc.linger_ms);
    out.push(
        Hit::new(format!("{p}linger.minus"), tg.linger.minus, Act::Toolbar(k, Ctl::LingerMinus), "stepper")
            .label("减少延迟消失")
            .region(k)
            .value(lv.clone())
            .disabled(linger_disabled(rc.linger_ms, -1)),
    );
    out.push(
        Hit::new(format!("{p}linger.plus"), tg.linger.plus, Act::Toolbar(k, Ctl::LingerPlus), "stepper")
            .label("增加延迟消失")
            .region(k)
            .value(lv)
            .disabled(linger_disabled(rc.linger_ms, 1)),
    );
    if k == RegionKey::Music && ed.selected == RegionKey::Music {
        let lv = lyric_text(rc.lyric_lines);
        out.push(
            Hit::new(format!("{p}highlight.estimate"), tg.highlight, Act::Toolbar(k, Ctl::EstimatedHighlight), "toggle")
                .label("逐字亮起（估算）")
                .region(k)
                .on(rc.estimated_highlight),
        );
        #[cfg(windows)]
        out.push(Hit::new(format!("{p}highlight.color"), highlight_button(&tg, ed.scale),
            Act::Toolbar(k, Ctl::HighlightColor), "button")
            .label("亮起颜色").region(k).color(&rc.highlight_color));
        out.push(
            Hit::new(format!("{p}lyrics.minus"), tg.lyrics.minus, Act::Toolbar(k, Ctl::LyricMinus), "stepper")
                .label("减少显示歌词条数")
                .region(k)
                .value(lv.clone())
                .disabled(lyric_disabled(rc.lyric_lines, -1)),
        );
        out.push(
            Hit::new(format!("{p}lyrics.plus"), tg.lyrics.plus, Act::Toolbar(k, Ctl::LyricPlus), "stepper")
                .label("增加显示歌词条数")
                .region(k)
                .value(lv)
                .disabled(lyric_disabled(rc.lyric_lines, 1)),
        );
    }
}

fn push_bar_hits(ed: &Editor, out: &mut Vec<Hit>) {
    if dragging(ed) { return; }
    let b = bar_geom(ed);
    push_bar_inputs(ed, &b, out);
    if ed.folded { return; }
    out.push(Hit::new("editor.restore_defaults".into(), b.restore, Act::Bottom(BotCtl::Restore), "button").label("恢复默认"));
    out.push(Hit::new("editor.cancel".into(), b.cancel, Act::Bottom(BotCtl::Cancel), "button").label("取消"));
    out.push(Hit::new("editor.save".into(), b.save, Act::Bottom(BotCtl::Save), "button").label("保存并关闭"));
    for (i, m) in MODES.into_iter().enumerate() {
        out.push(
            Hit::new(format!("editor.mode.{}", mode_id(m)), b.mode_segs[i], Act::Bottom(BotCtl::Mode(m)), "segment")
                .label(mode_label(m))
                .on(ed.draft.mode == m),
        );
    }
    for k in RegionKey::ALL {
        out.push(
            Hit::new(
                format!("editor.category.{}", k.kind_key()),
                b.categories[k.index()],
                Act::Bottom(BotCtl::Category(k)),
                "toggle",
            )
            .label(toolbar_name(k))
            .on(ed.draft.is_region_enabled(k))
            .disabled(category_toggle_disabled(ed, k)),
        );
    }
    if ed.categories_locked {
        out.push(
            Hit::new(
                "editor.categories.hint".into(),
                b.categories_hint,
                Act::Bottom(BotCtl::CategoryHint),
                "note",
            )
            .label(CAT_HINT)
            .disabled(true),
        );
    }
    let op = ed.draft.opacity;
    let opv = format!("{:.0}%", (op * 100.0).round());
    out.push(
        Hit::new("editor.opacity.minus".into(), b.opacity.minus, Act::Bottom(BotCtl::Opacity(-1)), "stepper")
            .label("减小整体不透明度")
            .value(opv.clone())
            .disabled(op <= 0.2001),
    );
    out.push(
        Hit::new("editor.opacity.plus".into(), b.opacity.plus, Act::Bottom(BotCtl::Opacity(1)), "stepper")
            .label("增大整体不透明度")
            .value(opv)
            .disabled(op >= 0.9999),
    );
    let d = ed.draft.delay_ms;
    let dv = format!("{d} ms");
    out.push(
        Hit::new("editor.delay.minus".into(), b.delay.minus, Act::Bottom(BotCtl::Delay(-1)), "stepper")
            .label("减少字幕延迟")
            .value(dv.clone())
            .disabled(d <= 0),
    );
    out.push(
        Hit::new("editor.delay.plus".into(), b.delay.plus, Act::Bottom(BotCtl::Delay(1)), "stepper")
            .label("增加字幕延迟")
            .value(dv)
            .disabled(d >= 2000),
    );
}

fn push_pop_hits(ed: &Editor, pg: &PopGeom, out: &mut Vec<Hit>) {
    let k = ed.selected;
    let rc = ed.draft.region(k);
    #[cfg(windows)]
    out.push(Hit::new(format!("{}.color", pg.kind.id()), pg.color_button,
        Act::Pop(k, PopCtl::PickColor), "button")
        .label("选择颜色").region(k).color(color_value(rc, ColorField::Panel(pg.kind)))
        .disabled(pg.kind == PopKind::Shadow && !rc.shadow_enabled));
    #[cfg(not(windows))]
    {
    let (pal, names): (&[&str; 12], &[&str; 12]) = match pg.kind {
        PopKind::Bg => (&BG_PALETTE, &BG_NAMES),
        PopKind::Text => (&TEXT_PALETTE, &TEXT_NAMES),
        PopKind::Shadow => (&SHADOW_PALETTE, &SHADOW_NAMES),
    };
    let cur = match pg.kind {
        PopKind::Bg => rc.background_color.as_str(),
        PopKind::Text => rc.color.as_str(),
        PopKind::Shadow => rc.shadow_color.as_str(),
    };
    for i in 0..12 {
        let mut h = Hit::new(
            format!("{}.swatch.{}", pg.kind.id(), i),
            pg.swatches[i],
            Act::Pop(k, PopCtl::Swatch(i)),
            "swatch",
        )
        .label(names[i])
        .region(k)
        .color(pal[i])
        .on(cur.eq_ignore_ascii_case(pal[i]));
        if pg.kind == PopKind::Shadow && !rc.shadow_enabled {
            h = h.disabled(true);
        }
        out.push(h);
    }
    }
    if let Some(en) = pg.enabled {
        out.push(
            Hit::new("shadowpop.enabled".into(), en, Act::Pop(k, PopCtl::EnableShadow), "toggle")
                .label("启用阴影")
                .region(k)
                .on(rc.shadow_enabled),
        );
    }
    for (field, row) in &pg.rows {
        let n = Number::Style(k, *field);
        out.push(Hit::new(format!("{}.value", field.id()), between(row.minus, row.plus),
            Act::Pop(k, PopCtl::Edit(n)), "input").label(field.label()).region(k)
            .value(n.value(&ed.draft)).disabled(field.is_shadow() && !rc.shadow_enabled));
        for dir in [-1i32, 1i32] {
            let rect = if dir < 0 { row.minus } else { row.plus };
            let dis = field_disabled(rc, *field, dir);
            let mut h = Hit::new(
                format!("{}.{}", field.id(), if dir < 0 { "minus" } else { "plus" }),
                rect,
                Act::Pop(k, PopCtl::Step(*field, dir)),
                "stepper",
            )
            .label(field.label())
            .region(k)
            .value(field_value_text(*field, rc));
            if dis {
                h = h.disabled(true);
            }
            out.push(h);
        }
    }
}

/// Top-most enabled control under the pointer, respecting layer priority:
/// popover → bottom bar → selected toolbar → other toolbars → handles →
/// region bodies. `None` when the pointer is over blank space, over a
/// toolbar/bar background, over a disabled control or outside an open popover.
fn hit_test(ed: &Editor, mx: f32, my: f32) -> Option<Hit> {
    let hits = build_hits(ed);
    if let Some(pg) = pop_geom(ed) {
        if pg.rect.contains(mx, my) {
            return hits
                .iter()
                .find(|h| {
                    matches!(h.act, Act::Pop(..)) && !h.disabled && h.rect.contains(mx, my)
                })
                .cloned();
        }
        return None;
    }
    if bar_geom(ed).rect.contains(mx, my) {
        return hits
            .iter()
            .find(|h| {
                matches!(h.act, Act::Bottom(_)) && !h.disabled && h.rect.contains(mx, my)
            })
            .cloned();
    }
    for k in top_hit_order(ed.selected) {
        if toolbar_geom(ed, k).rect.contains(mx, my) {
            return hits
                .iter()
                .find(|h| {
                    matches!(h.act, Act::Toolbar(kk, _) if kk == k)
                        && !h.disabled
                        && h.rect.contains(mx, my)
                })
                .cloned();
        }
    }
    if let Some(h) = hits.iter().find(|h| {
        matches!(h.act, Act::Resize(kk, _) if kk == ed.selected) && h.rect.contains(mx, my)
    }) {
        return Some(h.clone());
    }
    for k in top_hit_order(ed.selected) {
        if region_rect(ed, k).contains(mx, my) {
            return hits
                .iter()
                .find(|h| h.act == Act::Move(k) && h.rect.contains(mx, my))
                .cloned();
        }
    }
    None
}

// ---- interactions ----------------------------------------------------------

fn start_drag(ed: &mut Editor, key: RegionKey, mode: DragMode, mx: f32, my: f32) {
    let rc = ed.draft.region(key);
    ed.drag = Some(DragState {
        key,
        mode,
        start_mx: mx,
        start_my: my,
        x0: rc.x,
        y0: rc.y,
        w0: rc.width,
        h0: rc.height,
        active: false,
    });
    ed.hover = None;
}

fn update_drag(ed: &mut Editor, mx: f32, my: f32) -> bool {
    let Some(d) = ed.drag.clone() else {
        return false;
    };
    let s = ed.scale;
    if !d.active
        && (mx - d.start_mx).abs() < 3.0 * s && (my - d.start_my).abs() < 3.0 * s {
            return false;
        }
    let wl = ed.cw / s;
    let hl = ed.ch / s;
    let dx = (mx - d.start_mx) / s;
    let dy = (my - d.start_my) / s;
    let (nx, ny, nw, nh) = drag_geometry(d.mode, d.x0, d.y0, d.w0, d.h0, dx, dy, wl, hl);
    let rc = ed.draft.region_mut(d.key);
    rc.x = nx;
    rc.y = ny;
    rc.width = nw;
    rc.height = nh;
    if let Some(st) = ed.drag.as_mut() {
        st.active = true;
    }
    ed.hover = None;
    true
}

fn toggle_pop(ed: &mut Editor, k: RegionKey, kind: PopKind) {
    if let Some(p) = ed.popover
        && p.key == k && p.kind == kind {
            ed.popover = None;
            return;
        }
    let tg = toolbar_geom(ed, k);
    let anchor = match kind {
        PopKind::Bg => tg.bg,
        PopKind::Text => tg.text,
        PopKind::Shadow => tg.more,
    };
    ed.selected = k;
    ed.popover = Some(PopoverState { kind, anchor, toolbar: tg.rect, key: k });
}

/// Apply a control action. Returns `Some(outcome)` when the editor finished.
fn dispatch(ed: &mut Editor, act: &Act) -> Option<EditorOutcome> {
    match *act {
        Act::Toolbar(k, ctl) => {
            ed.selected = k;
            match ctl {
                Ctl::Edit(n) => begin_number(ed, n),
                Ctl::Bg => toggle_pop(ed, k, PopKind::Bg),
                #[cfg(windows)]
                Ctl::HighlightColor => ed.pick = Some((k, ColorField::Highlight)),
                #[cfg(windows)]
                Ctl::Text => {
                    ed.popover = None;
                    ed.pick = Some((k, ColorField::Panel(PopKind::Text)));
                }
                #[cfg(not(windows))]
                Ctl::Text => toggle_pop(ed, k, PopKind::Text),
                Ctl::FontMinus => {
                    let rc = ed.draft.region_mut(k);
                    rc.font_size = (rc.font_size.round() - 2.0).clamp(16.0, 96.0);
                }
                Ctl::FontPlus => {
                    let rc = ed.draft.region_mut(k);
                    rc.font_size = (rc.font_size.round() + 2.0).clamp(16.0, 96.0);
                }
                Ctl::ShadowToggle => {
                    let rc = ed.draft.region_mut(k);
                    rc.shadow_enabled = !rc.shadow_enabled;
                }
                Ctl::ShadowMore => toggle_pop(ed, k, PopKind::Shadow),
                Ctl::LingerMinus => {
                    let rc = ed.draft.region_mut(k);
                    rc.linger_ms = linger_stepped(rc.linger_ms, -1);
                }
                Ctl::LingerPlus => {
                    let rc = ed.draft.region_mut(k);
                    rc.linger_ms = linger_stepped(rc.linger_ms, 1);
                }
                Ctl::EstimatedHighlight => {
                    if k == RegionKey::Music {
                        let rc = ed.draft.region_mut(k);
                        rc.estimated_highlight = !rc.estimated_highlight;
                    }
                }
                Ctl::LyricMinus => {
                    if k == RegionKey::Music {
                        let rc = ed.draft.region_mut(k);
                        rc.lyric_lines = lyric_stepped(rc.lyric_lines, -1);
                    }
                }
                Ctl::LyricPlus => {
                    if k == RegionKey::Music {
                        let rc = ed.draft.region_mut(k);
                        rc.lyric_lines = lyric_stepped(rc.lyric_lines, 1);
                    }
                }
            }
            None
        }
        Act::Pop(k, pctl) => {
            ed.selected = k;
            match pctl {
                PopCtl::Edit(n) => begin_number(ed, n),
                PopCtl::EnableShadow => {
                    let rc = ed.draft.region_mut(k);
                    rc.shadow_enabled = !rc.shadow_enabled;
                }
                #[cfg(windows)]
                PopCtl::PickColor => ed.pick = ed.popover.map(|p| (k, ColorField::Panel(p.kind))),
                #[cfg(not(windows))]
                PopCtl::Swatch(i) => {
                    let i = i.min(11);
                    match ed.popover.map(|p| p.kind) {
                        Some(PopKind::Bg) => {
                            ed.draft.region_mut(k).background_color = BG_PALETTE[i].to_string();
                        }
                        Some(PopKind::Text) => {
                            ed.draft.region_mut(k).color = TEXT_PALETTE[i].to_string();
                            ed.popover = None;
                        }
                        Some(PopKind::Shadow)
                            if ed.draft.region(k).shadow_enabled => {
                                ed.draft.region_mut(k).shadow_color = SHADOW_PALETTE[i].to_string();
                            }
                        Some(PopKind::Shadow) => {}
                        None => {}
                    }
                }
                PopCtl::Step(field, dir) => {
                    if !field_disabled(ed.draft.region(k), field, dir) {
                        let rc = ed.draft.region_mut(k);
                        let nv = stepped(field, field_value(rc, field), dir);
                        set_field(rc, field, nv);
                    }
                }
            }
            None
        }
        Act::Bottom(ctl) => {
            match ctl {
                BotCtl::Edit(n) => begin_number(ed, n),
                BotCtl::Fold => ed.folded = !ed.folded,
                BotCtl::Restore => {
                    let wl = ed.cw / ed.scale;
                    let hl = ed.ch / ed.scale;
                    // While recognition runs the category selection is locked,
                    // so "恢复默认" resets everything else but keeps it.
                    let locked_kinds = if ed.categories_locked {
                        Some(ed.draft.enabled_kinds.clone())
                    } else {
                        None
                    };
                    ed.draft = Config { sharing: ed.draft.sharing.clone(), ..Config::default() };
                    #[cfg(windows)]
                    ed.draft.fit_layout(wl, hl);
                    #[cfg(not(windows))]
                    clamp_all_geometry(&mut ed.draft, wl, hl);
                    if let Some(kinds) = locked_kinds {
                        ed.draft.enabled_kinds = kinds;
                    }
                    ed.popover = None;
                    ed.drag = None;
                    ed.hover = None;
                }
                BotCtl::Cancel => return Some(finish(ed, false)),
                BotCtl::Save => return Some(finish(ed, true)),
                BotCtl::Mode(m) => ed.draft.mode = m,
                BotCtl::Opacity(d) => {
                    ed.draft.opacity = round_to((ed.draft.opacity + 0.05 * d as f32).clamp(0.20, 1.0), 2);
                }
                BotCtl::Delay(d) => {
                    ed.draft.delay_ms = (ed.draft.delay_ms + 50 * d).clamp(0, 2000);
                }
                BotCtl::Category(k) => {
                    if !ed.categories_locked
                        && let Some(next) = toggled_kinds(&ed.draft, k) {
                            ed.draft.enabled_kinds = next;
                        }
                }
                BotCtl::Preset(preset) => {
                    if !ed.categories_locked {
                        ed.draft.enabled_kinds = preset.kinds().iter().map(|k| k.to_string()).collect();
                    }
                }
                BotCtl::CategoryHint => {}
            }
            None
        }
        _ => None,
    }
}

fn on_mouse_down(ed: &mut Editor, mx: f32, my: f32) -> Option<EditorOutcome> {
    commit_number(ed);
    let hits = build_hits(ed);

    // 1. An open popover is modal: clicks inside it go to its controls only;
    //    clicks outside close it and are consumed — except toolbar and global buttons,
    //    which close the old popover and perform their own action.
    if let Some(pg) = pop_geom(ed) {
        if pg.rect.contains(mx, my) {
            if let Some(h) = hits
                .iter()
                .find(|h| matches!(h.act, Act::Pop(..)) && h.rect.contains(mx, my))
                && !h.disabled {
                    return dispatch(ed, &h.act);
                }
            return None;
        }
        ed.popover = None;
        if !bar_geom(ed).rect.contains(mx, my) {
            return toolbar_button_at(&hits, ed.selected, mx, my)
                .filter(|h| !h.disabled)
                .and_then(|h| dispatch(ed, &h.act));
        }
    }

    // 2. Bottom bar (it sits above cards/handles).
    if bar_geom(ed).rect.contains(mx, my) {
        if let Some(h) = hits
            .iter()
            .find(|h| matches!(h.act, Act::Bottom(_)) && h.rect.contains(mx, my))
            && !h.disabled {
                return dispatch(ed, &h.act);
            }
        return None;
    }

    // 3. Toolbars: selected one first, then the others.
    for k in top_hit_order(ed.selected) {
        if toolbar_geom(ed, k).rect.contains(mx, my) {
            if let Some(h) = hits
                .iter()
                .find(|h| matches!(h.act, Act::Toolbar(kk, _) if kk == k) && h.rect.contains(mx, my))
                && !h.disabled {
                    return dispatch(ed, &h.act);
                }
            return None;
        }
    }

    // 4. Handles of the selected region.
    if let Some(h) = hits
        .iter()
        .find(|h| matches!(h.act, Act::Resize(kk, _) if kk == ed.selected) && h.rect.contains(mx, my))
    {
        if let Act::Resize(k, d) = h.act {
            ed.selected = k;
            start_drag(ed, k, DragMode::Resize(d), mx, my);
        }
        return None;
    }

    // 5. Region bodies, top-most first (selected region first).
    for k in top_hit_order(ed.selected) {
        if region_rect(ed, k).contains(mx, my) {
            ed.selected = k;
            start_drag(ed, k, DragMode::Move, mx, my);
            return None;
        }
    }
    None
}

fn toolbar_button_at(hits: &[Hit], selected: RegionKey, mx: f32, my: f32) -> Option<&Hit> {
    for k in top_hit_order(selected) {
        if let Some(h) = hits
            .iter()
            .find(|h| matches!(h.act, Act::Toolbar(kk, _) if kk == k) && h.rect.contains(mx, my))
        {
            return Some(h);
        }
    }
    None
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
mod model_tests {
    include!("editor_model_tests.rs");
}
