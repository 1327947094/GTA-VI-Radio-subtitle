use super::*;
use crate::config::DEFAULT_LYRIC_LINES;

fn region(rc: RegionConfig) -> RegionConfig {
    rc
}

#[test]
fn hex_colors_parse_and_fall_back() {
    let amber = parse_hex("#FFC15A").unwrap();
    assert!((amber.0 - 1.0).abs() < 1e-6 && (amber.1 - 0.757).abs() < 1e-3 && (amber.2 - 0.353).abs() < 1e-3);
    let night = parse_hex(" #0B0E17 ").unwrap();
    assert!((night.0 - 11.0 / 255.0).abs() < 1e-6 && (night.1 - 14.0 / 255.0).abs() < 1e-6 && (night.2 - 23.0 / 255.0).abs() < 1e-6);
    assert_eq!(parse_hex("#GGGGGG"), None);
    assert_eq!(parse_hex("FFC15A"), None);
    assert_eq!(parse_hex("#12345"), None);
}

#[test]
fn open_clamp_keeps_regions_inside_the_work_area() {
    let mut cfg = Config::default();
    cfg.regions.talk.x = 5000.0;
    cfg.regions.talk.y = 5000.0;
    cfg.regions.talk.width = 5000.0;
    cfg.regions.talk.height = 5000.0;
    cfg.regions.music.x = -100.0;
    cfg.regions.music.y = -50.0;
    clamp_all_geometry(&mut cfg, 1366.0, 768.0);
    let t = &cfg.regions.talk;
    assert_eq!((t.x, t.y, t.width, t.height), (0.0, 0.0, 1366.0, 768.0));
    let m = &cfg.regions.music;
    assert_eq!((m.x, m.y), (0.0, 0.0));
    assert_eq!(m.width, 1270.0);
    assert_eq!(m.height, 300.0);
    // police (888,340,430,145) already fits a 1366x768 work area
    let p = &cfg.regions.police;
    assert_eq!((p.x, p.y, p.width, p.height), (888.0, 340.0, 430.0, 145.0));
    // 1024-wide work area: 1270-wide defaults get clamped down.
    let mut cfg = Config::default();
    clamp_all_geometry(&mut cfg, 1024.0, 768.0);
    let t = &cfg.regions.talk;
    assert!(t.x + t.width <= 1024.0 && t.y + t.height <= 768.0);
    assert_eq!(t.width, 1024.0);
    let p = &cfg.regions.police;
    assert_eq!((p.x, p.y, p.width, p.height), (594.0, 340.0, 430.0, 145.0));
    assert!(p.x + p.width <= 1024.0);
    // tiny work area never panics or exceeds bounds
    let mut cfg = Config::default();
    clamp_all_geometry(&mut cfg, 150.0, 80.0);
    assert_eq!(cfg.regions.talk.width, 150.0);
    assert_eq!(cfg.regions.talk.height, 80.0);
    assert_eq!((cfg.regions.talk.x, cfg.regions.talk.y), (0.0, 0.0));
    let p = &cfg.regions.police;
    assert_eq!((p.x, p.y, p.width, p.height), (0.0, 0.0, 150.0, 80.0));
    // four regions are clamped: all of them stay inside the work area
    assert_eq!(RegionKey::ALL.len(), 4);
    for k in RegionKey::ALL {
        let rc = cfg.region(k);
        assert!(rc.x >= 0.0 && rc.y >= 0.0 && rc.x + rc.width <= 150.0 && rc.y + rc.height <= 80.0);
    }
}

#[test]
fn drag_move_clamps_rounds_and_never_changes_size() {
    let (x, y, w, h) = drag_geometry(DragMode::Move, 48.0, 500.0, 300.0, 120.0, 10.4, -20.6, 1366.0, 768.0);
    assert_eq!((x, y, w, h), (58.0, 479.0, 300.0, 120.0));
    let (x, y, w, h) = drag_geometry(DragMode::Move, 48.0, 500.0, 300.0, 120.0, -9999.0, 9999.0, 1366.0, 768.0);
    assert_eq!((x, y, w, h), (0.0, 648.0, 300.0, 120.0));
    let (x, y, _, _) = drag_geometry(DragMode::Move, 48.0, 500.0, 300.0, 120.0, 9999.0, 9999.0, 1366.0, 768.0);
    assert_eq!((x, y), (1066.0, 648.0));
}

#[test]
fn drag_edges_resize_from_the_start_rectangle() {
    let (x, y, w, h) = drag_geometry(DragMode::Resize(Dir::Se), 48.0, 500.0, 300.0, 120.0, 20.0, 30.0, 1366.0, 768.0);
    assert_eq!((x, y, w, h), (48.0, 500.0, 320.0, 150.0));
    let (x, y, w, h) = drag_geometry(DragMode::Resize(Dir::Nw), 48.0, 500.0, 300.0, 120.0, -20.0, -30.0, 1366.0, 768.0);
    assert_eq!((x, y, w, h), (28.0, 470.0, 320.0, 150.0));
    // left edge stays anchored while the opposite edge is fixed
    let (x, _, w, _) = drag_geometry(DragMode::Resize(Dir::W), 100.0, 0.0, 400.0, 100.0, 50.0, 0.0, 1366.0, 768.0);
    assert_eq!((x, w), (150.0, 350.0));
    // east/north single-axis
    let (_, y, w, h) = drag_geometry(DragMode::Resize(Dir::E), 100.0, 100.0, 200.0, 100.0, -50.0, 999.0, 1366.0, 768.0);
    assert_eq!((y, w, h), (100.0, 200.0, 100.0));
    let (_, y, _, h) = drag_geometry(DragMode::Resize(Dir::N), 100.0, 100.0, 200.0, 150.0, 999.0, 30.0, 1366.0, 768.0);
    assert_eq!((y, h), (130.0, 120.0));
}

#[test]
fn drag_resize_respects_min_size_and_work_area_bounds() {
    // shrinking below 200x100 stops at the minimum
    let (x, y, w, h) = drag_geometry(DragMode::Resize(Dir::Se), 48.0, 500.0, 300.0, 120.0, -999.0, -999.0, 1366.0, 768.0);
    assert_eq!((x, y, w, h), (48.0, 500.0, 200.0, 100.0));
    let (x, _, w, _) = drag_geometry(DragMode::Resize(Dir::Nw), 48.0, 500.0, 300.0, 120.0, 999.0, 0.0, 1366.0, 768.0);
    assert_eq!((x, w), (148.0, 200.0));
    // cannot leave the work area: west/north clamp at 0, east/south at W/H
    let (x, y, w, h) = drag_geometry(DragMode::Resize(Dir::Nw), 48.0, 24.0, 300.0, 120.0, -500.0, -500.0, 1366.0, 768.0);
    assert_eq!((x, y, w, h), (0.0, 0.0, 348.0, 144.0));
    let (_, _, w, h) = drag_geometry(DragMode::Resize(Dir::Se), 48.0, 500.0, 300.0, 120.0, 9999.0, 9999.0, 1366.0, 768.0);
    assert_eq!((w, h), (1318.0, 268.0));
    let (_, y, _, h) = drag_geometry(DragMode::Resize(Dir::S), 0.0, 500.0, 300.0, 120.0, 0.0, 9999.0, 1366.0, 768.0);
    assert_eq!((y, h), (500.0, 268.0));
}

#[test]
fn steppers_step_round_and_clamp() {
    let mut rc = region(RegionConfig::default());
    rc.background_opacity = 0.76;
    assert_eq!(stepped(Field::BgOpacity, rc.background_opacity, 1), 0.81);
    assert_eq!(stepped(Field::BgOpacity, 0.99, 1), 1.0);
    assert_eq!(stepped(Field::BgOpacity, 0.01, -1), 0.0);
    rc.shadow_opacity = 0.86;
    assert_eq!(stepped(Field::ShOpacity, rc.shadow_opacity, 1), 0.91);
    assert_eq!(stepped(Field::ShBlur, 2.0, 1), 3.0);
    assert_eq!(stepped(Field::ShBlur, 16.0, 1), 16.0);
    assert_eq!(stepped(Field::ShBlur, 0.0, -1), 0.0);
    assert_eq!(stepped(Field::ShOffX, 1.5, 1), 2.0);
    assert_eq!(stepped(Field::ShOffX, -8.0, -1), -8.0);
    assert_eq!(stepped(Field::ShOffY, 2.0, -1), 1.5);
    assert_eq!(stepped(Field::ShOffY, 7.5, 1), 8.0);
    assert_eq!(field_value_text(Field::ShOpacity, &rc), "86%");
    assert_eq!(field_value_text(Field::ShBlur, &rc), "2 px");
    assert_eq!(field_value_text(Field::ShOffX, &rc), "1.5 px");
    assert_eq!(field_value_text(Field::ShOffY, &rc), "2.0 px");
    assert_eq!(field_value_text(Field::BgOpacity, &rc), "76%");
}

#[test]
fn shadow_fields_are_disabled_while_shadow_is_off() {
    let mut rc = region(RegionConfig::default());
    assert!(rc.shadow_enabled);
    assert!(!field_disabled(&rc, Field::ShOpacity, 1));
    rc.shadow_enabled = false;
    assert!(field_disabled(&rc, Field::ShOpacity, 1));
    assert!(field_disabled(&rc, Field::ShBlur, -1));
    assert!(field_disabled(&rc, Field::ShOffX, 1));
    assert!(field_disabled(&rc, Field::ShOffY, 1));
    // background opacity is not affected by the shadow switch
    assert!(!field_disabled(&rc, Field::BgOpacity, -1));
    rc.shadow_enabled = true;
    rc.shadow_opacity = 0.0;
    assert!(field_disabled(&rc, Field::ShOpacity, -1));
    assert!(!field_disabled(&rc, Field::ShOpacity, 1));
    rc.shadow_opacity = 1.0;
    assert!(field_disabled(&rc, Field::ShOpacity, 1));
    rc.shadow_blur = 16.0;
    assert!(field_disabled(&rc, Field::ShBlur, 1));
    rc.shadow_offset_x = -8.0;
    assert!(field_disabled(&rc, Field::ShOffX, -1));
    rc.shadow_offset_y = 8.0;
    assert!(field_disabled(&rc, Field::ShOffY, 1));
}

#[test]
fn font_stepper_is_integer_two_step_and_bounded() {
    let mut cfg = Config::default();
    let rc = cfg.region_mut(RegionKey::Talk);
    assert!(!font_disabled(rc, false) && !font_disabled(rc, true));
    rc.font_size = 16.0;
    assert!(font_disabled(rc, false));
    rc.font_size = 96.0;
    assert!(font_disabled(rc, true));
    rc.font_size = 32.0;
    // simulated dispatch math
    rc.font_size = (rc.font_size.round() + 2.0).clamp(16.0, 96.0);
    assert_eq!(rc.font_size, 34.0);
    rc.font_size = (rc.font_size.round() - 2.0).clamp(16.0, 96.0);
    assert_eq!(rc.font_size, 32.0);
    rc.font_size = 17.4;
    rc.font_size = (rc.font_size.round() + 2.0).clamp(16.0, 96.0);
    assert_eq!(rc.font_size, 19.0);
}

#[test]
fn toolbar_layout_matches_ux_widths_and_attaches_above_or_inside() {
    // All four region names measure ~23px at 11.5px bold ("电台", "音乐",
    // "NPC", "警察"). Base toolbar 480 + linger group (9 + 48 + 4 + 108) = 649.
    let s = 1.0;
    let cw = 1920.0;
    let ch = 1080.0;
    let music = RegionConfig::music_default();
    let tg = toolbar_geom_for(s, cw, ch, &music, 23.0, false);
    assert!((tg.rect.w - 649.0).abs() < 0.01, "music toolbar width {}", tg.rect.w);
    assert!((tg.rect.h - 48.0).abs() < 0.01);
    assert!((tg.name.w - 55.0).abs() < 0.01);
    // y = 24 < 104 -> inside the card's top-left corner
    assert_eq!((tg.rect.x, tg.rect.y), (58.0, 34.0));
    assert!((tg.bg.w - 62.0).abs() < 0.01 && (tg.bg.h - 34.0).abs() < 0.01);
    assert!((tg.font.w - 112.0).abs() < 0.01);
    assert!((tg.font_minus.w - 31.0).abs() < 0.01);
    assert!((tg.font_plus.w - 31.0).abs() < 0.01);
    assert!((tg.shadow.w - 78.0).abs() < 0.01);
    assert!((tg.more.w - 56.0).abs() < 0.01);
    // linger group: label 48 wide, then a 108 wide stepper (28 | 52 | 28)
    assert!((tg.linger_label.w - 48.0).abs() < 0.01);
    assert!((tg.linger.rect.w - 108.0).abs() < 0.01);
    assert!((tg.linger.minus.w - 28.0).abs() < 0.01);
    assert!((tg.linger.value.w - 52.0).abs() < 0.01);
    assert!((tg.linger.plus.w - 28.0).abs() < 0.01);
    assert!(tg.linger_label.r() <= tg.linger.rect.x + 0.01);
    assert!(tg.linger.minus.r() <= tg.linger.value.x + 0.01);
    assert!(tg.linger.value.r() <= tg.linger.plus.x + 0.01);
    assert!(tg.linger_label.x > tg.more.r(), "linger group must not cover 更多");
    // all children stay inside the toolbar
    for c in [
        tg.name,
        tg.bg,
        tg.text,
        tg.font,
        tg.shadow,
        tg.more,
        tg.linger_label,
        tg.linger.rect,
        tg.linger.minus,
        tg.linger.value,
        tg.linger.plus,
    ] {
        assert!(c.x >= tg.rect.x && c.r() <= tg.rect.r() + 0.01 && c.y >= tg.rect.y && c.b() <= tg.rect.b() + 0.01);
    }
    assert!((tg.rect.r() - (tg.linger.plus.r() + 8.0)).abs() < 0.01, "8px right padding");

    let talk = RegionConfig::talk_default();
    let tg = toolbar_geom_for(s, cw, ch, &talk, 23.0, false);
    assert!((tg.rect.w - 649.0).abs() < 0.01, "talk toolbar width {}", tg.rect.w);
    // y = 500 >= 104 -> above the region: 500 - 58 = 442
    assert_eq!((tg.rect.x, tg.rect.y), (48.0, 442.0));

    let police = RegionConfig::police_default();
    let tg = toolbar_geom_for(s, cw, ch, &police, 23.0, false);
    assert_eq!((tg.rect.x, tg.rect.y), (888.0, 282.0));
    assert!((tg.rect.w - 649.0).abs() < 0.01);

    // 1366x768: NPC (48..697) and police (clamped to 709..1358) sit side by side
    let npc = toolbar_geom_for(s, 1366.0, 768.0, &RegionConfig::npc_default(), 23.0, false);
    let police = toolbar_geom_for(s, 1366.0, 768.0, &RegionConfig::police_default(), 23.0, false);
    assert!((npc.rect.r() - 697.0).abs() < 0.01);
    assert!((police.rect.x - 709.0).abs() < 0.01);
    assert!(npc.rect.r() <= police.rect.x, "npc/police toolbars must not overlap at 1366x768");

    // clamped to the right edge when the region sits near the right side
    let mut rc = RegionConfig::talk_default();
    rc.x = 1900.0;
    let tg = toolbar_geom_for(s, cw, ch, &rc, 23.0, false);
    assert!(tg.rect.r() <= cw - 8.0 + 0.01);
    assert_eq!(tg.rect.r(), 1912.0);
    assert!((tg.rect.x - (cw - 8.0 - 649.0)).abs() < 0.01);
    // clamped to the top edge for a region moved against the top (above branch)
    let mut rc = RegionConfig::talk_default();
    rc.y = 104.0;
    let tg = toolbar_geom_for(s, cw, ch, &rc, 23.0, false);
    assert_eq!(tg.rect.y, 104.0 - 58.0);
    let mut rc = RegionConfig::npc_default();
    rc.y = 1000.0;
    let tg = toolbar_geom_for(s, cw, ch, &rc, 23.0, false);
    assert!(tg.rect.b() <= ch - 8.0 + 0.01);
}

#[test]
fn toolbar_scales_with_dpi() {
    let s = 1.5;
    let rc = RegionConfig::music_default();
    let tg = toolbar_geom_for(s, 2880.0, 1620.0, &rc, 23.0 * s, false);
    assert!((tg.rect.w - 649.0 * s).abs() < 0.01);
    assert!((tg.rect.x - 58.0 * s).abs() < 0.01);
    assert!((tg.rect.y - 34.0 * s).abs() < 0.01);
    assert!((tg.font_minus.w - 31.0 * s).abs() < 0.01);
    assert!((tg.linger.rect.w - 108.0 * s).abs() < 0.01);
    assert!((tg.linger.minus.w - 28.0 * s).abs() < 0.01);
}

#[test]
fn music_lyrics_stepper_geometry_is_music_only_and_fits_common_widths() {
    let s = 1.0;
    let music = RegionConfig::music_default();
    let tg = toolbar_geom_for(s, 1920.0, 1080.0, &music, 23.0, true);
    // base 649 + separator 9 + label 72 + gap 4 + stepper 92 = 826
    assert!((tg.rect.w - 826.0).abs() < 0.01, "music+lyrics toolbar width {}", tg.rect.w);
    assert_eq!((tg.rect.x, tg.rect.y), (58.0, 34.0));
    assert!((tg.lyrics_label.w - 72.0).abs() < 0.01);
    assert!((tg.lyrics.rect.w - 92.0).abs() < 0.01);
    assert!((tg.lyrics.minus.w - 28.0).abs() < 0.01);
    assert!((tg.lyrics.value.w - 36.0).abs() < 0.01);
    assert!((tg.lyrics.plus.w - 28.0).abs() < 0.01);
    // the lyric group sits after linger, left-to-right, with no gap overlap
    assert!((tg.lyrics_label.x - (tg.linger.rect.r() + 9.0)).abs() < 0.01);
    assert!((tg.lyrics.rect.x - (tg.lyrics_label.r() + 4.0)).abs() < 0.01);
    assert!(tg.linger.rect.r() <= tg.lyrics_label.x + 0.01);
    assert!(tg.lyrics_label.r() <= tg.lyrics.rect.x + 0.01);
    assert!(tg.lyrics.minus.r() <= tg.lyrics.value.x + 0.01);
    assert!(tg.lyrics.value.r() <= tg.lyrics.plus.x + 0.01);
    for c in [tg.lyrics_label, tg.lyrics.rect, tg.lyrics.minus, tg.lyrics.value, tg.lyrics.plus] {
        assert!(
            c.x >= tg.rect.x
                && c.r() <= tg.rect.r() + 0.01
                && c.y >= tg.rect.y
                && c.b() <= tg.rect.b() + 0.01
        );
    }
    assert!((tg.rect.r() - tg.lyrics.plus.r() - 8.0).abs() < 0.01, "8px right padding");
    // existing controls keep their positions: linger still follows 更多
    assert!((tg.linger_label.x - (tg.more.r() + 9.0)).abs() < 0.01);

    // Common window sizes: the widened music toolbar stays inside the
    // client area and never collides with another region's toolbar.
    for (cw, ch) in [
        (1024.0f32, 768.0f32),
        (1040.0, 690.0),
        (1280.0, 720.0),
        (1366.0, 768.0),
        (1920.0, 1080.0),
    ] {
        let mut draft = Config::default();
        clamp_all_geometry(&mut draft, cw, ch);
        let mut ed = test_editor(RegionKey::Music);
        ed.cw = cw;
        ed.ch = ch;
        ed.draft = draft;
        let tgm = toolbar_geom(&ed, RegionKey::Music);
        assert!((tgm.rect.w - 826.0).abs() < 0.01, "{cw}x{ch}: width {}", tgm.rect.w);
        assert!(
            tgm.rect.x >= 8.0 - 0.01 && tgm.rect.r() <= cw - 8.0 + 0.01,
            "music lyrics toolbar overflows at {cw}x{ch}: {:?}",
            tgm.rect
        );
        assert!(tgm.rect.y >= 8.0 - 0.01 && tgm.rect.b() <= ch - 8.0 + 0.01);
        assert!(tgm.lyrics.plus.r() <= tgm.rect.r() - 8.0 + 0.01);
        for k in [RegionKey::Talk, RegionKey::Npc, RegionKey::Police] {
            let other = toolbar_geom(&ed, k);
            assert!(
                (other.rect.w - 649.0).abs() < 0.01,
                "{k:?} toolbar must not grow for lyrics"
            );
            let (a, b) = (tgm.rect, other.rect);
            assert!(
                a.r() <= b.x + 0.01
                    || b.r() <= a.x + 0.01
                    || a.b() <= b.y + 0.01
                    || b.b() <= a.y + 0.01,
                "{cw}x{ch}: music lyrics toolbar overlaps {k:?} toolbar: {a:?} vs {b:?}"
            );
        }
        // With any other region selected the music toolbar keeps the base width.
        for sel in [RegionKey::Talk, RegionKey::Npc, RegionKey::Police] {
            let mut ed2 = test_editor(sel);
            ed2.cw = cw;
            ed2.ch = ch;
            ed2.draft = ed.draft.clone();
            assert!((toolbar_geom(&ed2, RegionKey::Music).rect.w - 649.0).abs() < 0.01);
        }
    }

    // DPI: 826 * s overall and 92 * s for the lyric stepper.
    let s = 1.5;
    let tgs = toolbar_geom_for(s, 2880.0, 1620.0, &music, 23.0 * s, true);
    assert!((tgs.rect.w - 826.0 * s).abs() < 0.01);
    assert!((tgs.rect.x - 58.0 * s).abs() < 0.01);
    assert!((tgs.lyrics_label.w - 72.0 * s).abs() < 0.01);
    assert!((tgs.lyrics.rect.w - 92.0 * s).abs() < 0.01);
    assert!((tgs.lyrics.minus.w - 28.0 * s).abs() < 0.01);
}

#[test]
fn lyrics_hits_only_exist_for_the_selected_music_toolbar() {
    assert_eq!(RegionConfig::default().lyric_lines, DEFAULT_LYRIC_LINES);
    assert_eq!(DEFAULT_LYRIC_LINES, 3);
    assert_eq!((MIN_LYRIC_LINES, MAX_LYRIC_LINES), (1, 7));
    assert_eq!(lyric_text(3), "3 条");
    assert_eq!(lyric_text(1), "1 条");
    assert_eq!(lyric_stepped(1, -1), 1);
    assert_eq!(lyric_stepped(7, 1), 7);
    assert_eq!(lyric_stepped(3, 1), 4);
    assert_eq!(lyric_stepped(3, -1), 2);
    assert_eq!(lyric_stepped(0, -1), 1);
    assert_eq!(lyric_stepped(99, 1), 7);
    assert!(lyric_disabled(1, -1) && !lyric_disabled(1, 1));
    assert!(lyric_disabled(7, 1) && !lyric_disabled(7, -1));

    for sel in RegionKey::ALL {
        let hits = build_hits(&test_editor(sel));
        let lyric_ids: Vec<&str> =
            hits.iter().filter(|h| h.id.contains("lyrics")).map(|h| h.id.as_str()).collect();
        if sel == RegionKey::Music {
            assert_eq!(
                lyric_ids,
                vec!["toolbar.music.lyrics.value", "toolbar.music.lyrics.minus", "toolbar.music.lyrics.plus"]
            );
        } else {
            assert!(
                lyric_ids.is_empty(),
                "lyrics hits must not exist when {sel:?} is selected: {lyric_ids:?}"
            );
        }
    }

    let mut ed = test_editor(RegionKey::Music);
    let hits = build_hits(&ed);
    let minus = hit_by(&hits, "toolbar.music.lyrics.minus").clone();
    let plus = hit_by(&hits, "toolbar.music.lyrics.plus").clone();
    assert_eq!(minus.kind, "stepper");
    assert_eq!(minus.label.as_deref(), Some("减少显示歌词条数"));
    assert_eq!(minus.value.as_deref(), Some("3 条"));
    assert_eq!(minus.region, Some(RegionKey::Music));
    assert!(!minus.disabled);
    assert_eq!(plus.kind, "stepper");
    assert_eq!(plus.label.as_deref(), Some("增加显示歌词条数"));
    assert_eq!(plus.value.as_deref(), Some("3 条"));
    assert_eq!(plus.region, Some(RegionKey::Music));
    assert!(!plus.disabled);
    let tg = toolbar_geom(&ed, RegionKey::Music);
    assert_eq!(minus.rect, tg.lyrics.minus);
    assert_eq!(plus.rect, tg.lyrics.plus);
    assert!(minus.rect.r() <= plus.rect.x && plus.rect.r() <= tg.rect.r() - 8.0 + 0.01);
    assert!(minus.rect.w >= 24.0 && plus.rect.w >= 24.0 && minus.rect.h == 36.0);

    // decrement: 3 -> 2 -> 1, then clamped at 1 (disabled)
    for want in [2u32, 1, 1] {
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::LyricMinus));
        assert_eq!(ed.draft.regions.music.lyric_lines, want);
    }
    let hits = build_hits(&ed);
    assert!(hit_by(&hits, "toolbar.music.lyrics.minus").disabled);
    assert!(!hit_by(&hits, "toolbar.music.lyrics.plus").disabled);
    assert_eq!(hit_by(&hits, "toolbar.music.lyrics.minus").value.as_deref(), Some("1 条"));
    // increment: 1 -> 7, then clamped at 7 (disabled)
    for want in [2u32, 3, 4, 5, 6, 7, 7, 7] {
        dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::LyricPlus));
        assert_eq!(ed.draft.regions.music.lyric_lines, want);
    }
    let hits = build_hits(&ed);
    assert!(hit_by(&hits, "toolbar.music.lyrics.plus").disabled);
    assert!(!hit_by(&hits, "toolbar.music.lyrics.minus").disabled);
    assert_eq!(hit_by(&hits, "toolbar.music.lyrics.plus").value.as_deref(), Some("7 条"));
    assert_eq!(build_hits(&ed).iter().filter(|h| h.id.contains("lyrics")).count(), 3);

    // a stray lyric action on another region never touches music
    let before = ed.draft.regions.music.lyric_lines;
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Talk, Ctl::LyricPlus));
    assert_eq!(ed.selected, RegionKey::Talk);
    assert_eq!(ed.draft.regions.music.lyric_lines, before);
    assert_eq!(build_hits(&ed).iter().filter(|h| h.id.contains("lyrics")).count(), 0);
    // selecting music again brings the stepper back with the same value
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::ShadowToggle));
    assert_eq!(build_hits(&ed).iter().filter(|h| h.id.contains("lyrics")).count(), 3);
    assert_eq!(
        hit_by(&build_hits(&ed), "toolbar.music.lyrics.plus").value.as_deref(),
        Some("7 条")
    );
}

#[test]
fn estimated_highlight_is_music_only_default_off_and_saved() {
    let mut ed = test_editor(RegionKey::Music);
    let id = "toolbar.music.highlight.estimate";
    let control = hit_by(&build_hits(&ed), id).clone();
    assert!(!ed.draft.regions.music.estimated_highlight);
    let tg = toolbar_geom(&ed, RegionKey::Music);
    assert!(tg.highlight.y > tg.lyrics.rect.b() && tg.highlight.b() <= tg.rect.b());
    dispatch(&mut ed, &control.act);
    assert!(ed.draft.regions.music.estimated_highlight);
    let Some(EditorOutcome::Saved(cfg)) = dispatch(&mut ed, &Act::Bottom(BotCtl::Save)) else { panic!() };
    let loaded: Config = serde_json::from_value(serde_json::to_value(cfg).unwrap()).unwrap();
    assert!(loaded.regions.music.estimated_highlight);
    let mut ed = test_editor(RegionKey::Music);
    ed.draft = loaded;
    dispatch(&mut ed, &Act::Bottom(BotCtl::Restore));
    assert!(!ed.draft.regions.music.estimated_highlight);
    ed.selected = RegionKey::Police;
    assert!(!build_hits(&ed).iter().any(|h| h.id == id));
    let old: Config = serde_json::from_str(r#"{"regions":{"music":{"lyric_lines":5}}}"#).unwrap();
    assert!(!old.regions.music.estimated_highlight);
}

#[test]
fn lyrics_draft_value_survives_save_reset_and_cancel() {
    let mut ed = test_editor(RegionKey::Music);
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::LyricPlus));
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::LyricPlus));
    assert_eq!(ed.draft.regions.music.lyric_lines, 5);
    // lyric_lines is a music-only value: other regions keep the default 3
    assert_eq!(ed.draft.regions.talk.lyric_lines, DEFAULT_LYRIC_LINES);
    assert_eq!(ed.draft.regions.npc.lyric_lines, DEFAULT_LYRIC_LINES);
    assert_eq!(ed.draft.regions.police.lyric_lines, DEFAULT_LYRIC_LINES);
    let v = serde_json::to_value(&ed.draft).unwrap();
    assert_eq!(v["regions"]["music"]["lyric_lines"], 5);
    match dispatch(&mut ed, &Act::Bottom(BotCtl::Save)) {
        Some(EditorOutcome::Saved(cfg)) => {
            assert_eq!(cfg.regions.music.lyric_lines, 5);
            assert_eq!(cfg.regions.talk.lyric_lines, 3);
            assert_eq!(cfg.regions.npc.lyric_lines, 3);
            assert_eq!(cfg.regions.police.lyric_lines, 3);
        }
        other => panic!("expected Saved, got {other:?}"),
    }
    assert!(!ed.open);

    // 恢复默认 resets lyric_lines to the config default 3
    let mut ed = test_editor(RegionKey::Music);
    ed.draft.regions.music.lyric_lines = 7;
    assert!(hit_by(&build_hits(&ed), "toolbar.music.lyrics.plus").disabled);
    dispatch(&mut ed, &Act::Bottom(BotCtl::Restore));
    assert_eq!(ed.draft.regions.music.lyric_lines, 3);
    assert_eq!(ed.draft.regions.talk.lyric_lines, 3);
    let hits = build_hits(&ed);
    assert_eq!(hit_by(&hits, "toolbar.music.lyrics.plus").value.as_deref(), Some("3 条"));
    assert!(!hit_by(&hits, "toolbar.music.lyrics.plus").disabled);

    // 取消 after an edit never yields a Saved config
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Music, Ctl::LyricMinus));
    assert_eq!(ed.draft.regions.music.lyric_lines, 2);
    assert!(matches!(
        dispatch(&mut ed, &Act::Bottom(BotCtl::Cancel)),
        Some(EditorOutcome::Cancelled)
    ));
    assert!(!ed.open);
}

#[test]
fn bottom_bar_fits_at_1366_and_1024() {
    for (cw, ch) in [(1366.0, 768.0), (1024.0, 768.0), (1920.0, 1080.0)] {
        let b = bar_geom_for(1.0, cw, ch);
        assert!(b.rect.x >= 0.0 && b.rect.r() <= cw + 0.01);
        assert!(b.rect.y >= 0.0 && b.rect.b() <= ch + 0.01);
        assert!((b.rect.w - 1180.0f32.min(cw - 32.0)).abs() < 0.01);
        assert!((b.rect.h - 112.0).abs() < 0.01);
        assert!((b.rect.b() - (ch - 20.0)).abs() < 0.01);
        // restore < cancel < save, all inside the bar and non-overlapping
        assert!(b.restore.r() <= b.cancel.x + 0.01 && b.cancel.r() <= b.save.x + 0.01);
        assert!(b.restore.x >= b.rect.x + 0.01 && b.save.r() <= b.rect.r() - 23.0);
        // mode segments inside their slot, in order
        for i in 0..4 {
            let sg = b.mode_segs[i];
            assert!(sg.x >= b.mode_slot.x && sg.r() <= b.mode_slot.r());
            if i > 0 {
                assert!(b.mode_segs[i - 1].r() <= sg.x);
            }
        }
        // right steppers inside the bar and non-overlapping with the left group
        assert!(b.opacity.rect.r() < b.delay.rect.x);
        assert!(b.delay.rect.r() <= b.rect.r() - 23.0);
        assert!(b.mode_slot.r() < b.opacity.rect.x, "left/right groups overlap at width {cw}");
        // no overlap of top-row buttons with the title block at 1024 too
        assert!(b.restore.x > b.rect.x + 200.0);
        assert!(b.opacity.minus.r() <= b.opacity.plus.x);
        assert!(b.opacity.rect.r() + 56.0 <= b.delay.rect.x);
        assert!(b.delay.minus.r() <= b.delay.plus.x);
    }
}

#[test]
fn selected_region_is_last_in_paint_order_and_first_in_hit_order() {
    for sel in RegionKey::ALL {
        let po = paint_order(sel);
        assert_eq!(po.len(), 4);
        assert_eq!(po[3], sel);
        let ho = top_hit_order(sel);
        assert_eq!(ho.len(), 4);
        assert_eq!(ho[0], sel);
        for k in ho.iter().skip(1) {
            assert_ne!(*k, sel);
        }
        // the non-selected toolbars are visited top-most first (reverse ALL)
        let rest: Vec<RegionKey> = RegionKey::ALL.into_iter().rev().filter(|k| *k != sel).collect();
        assert_eq!(&ho[1..], rest.as_slice());
        let mut sorted = po;
        sorted.sort_by_key(|k| k.index());
        assert_eq!(sorted, RegionKey::ALL);
    }
}

#[test]
fn handle_centres_and_hit_boxes_are_24px_at_the_regions_extents() {
    let reg = R::new(48.0, 500.0, 1270.0, 200.0);
    assert_eq!(handle_center(reg, Dir::Nw), (48.0, 500.0));
    assert_eq!(handle_center(reg, Dir::N), (683.0, 500.0));
    assert_eq!(handle_center(reg, Dir::Ne), (1318.0, 500.0));
    assert_eq!(handle_center(reg, Dir::E), (1318.0, 600.0));
    assert_eq!(handle_center(reg, Dir::Se), (1318.0, 700.0));
    assert_eq!(handle_center(reg, Dir::S), (683.0, 700.0));
    assert_eq!(handle_center(reg, Dir::Sw), (48.0, 700.0));
    assert_eq!(handle_center(reg, Dir::W), (48.0, 600.0));
    for d in Dir::ALL {
        let (dx, dy) = (d.dx(), d.dy());
        assert!(matches!(dx, -1..=1) && matches!(dy, -1..=1) && (dx != 0 || dy != 0));
    }
    assert_eq!(Dir::ALL.len(), 8);
    let (cx, cy) = handle_center(reg, Dir::E);
    let s: f32 = 1.25;
    let hit = R::new(cx * s - 12.0 * s, cy * s - 12.0 * s, 24.0 * s, 24.0 * s);
    assert!((hit.w - 30.0).abs() < 0.01 && (hit.x + hit.w * 0.5 - cx * s).abs() < 0.01);
}

#[test]
fn ro_handler_helpers_round_to_sensible_precision() {
    assert_eq!(round_to(0.76 + 0.05, 2), 0.81);
    assert_eq!(round_to(0.86 - 0.05, 2), 0.81);
    assert_eq!(round_to(1.5 + 0.5, 1), 2.0);
    assert_eq!(clamp_f(5.0, 10.0, 2.0), 2.0);
    assert_eq!(clamp_f(5.0, 2.0, 10.0), 5.0);
    assert_eq!(round_to(32.4, 0), 32.0);
}

#[test]
fn popover_geometry_flips_above_near_the_bottom_bar() {
    // Build a synthetic popup position test using the same formulas as pop_geom.
    let s = 1.0f32;
    let cw = 1366.0;
    let ch = 768.0;
    let (pw, ph) = (264.0, 312.0);
    let bar_top = ch - 20.0 - 112.0;
    let below_limit = bar_top - 8.0;
    // talk toolbar at y=442 (above region y=500): below = 442+48+8 = 498; 498+312=810 > 628 -> flip above
    let toolbar = R::new(48.0, 442.0, 550.0, 48.0);
    let below = toolbar.b() + 8.0 * s;
    assert!(below + ph > below_limit);
    let above = toolbar.y - 8.0 * s - ph;
    assert!(above >= 8.0 * s);
    assert_eq!(above, 122.0);
    // a toolbar near the top has room below: 34+48+8=90, 90+312=402 <= 628
    let toolbar = R::new(58.0, 34.0, 480.0, 48.0);
    let below = toolbar.b() + 8.0 * s;
    assert!(below + ph <= below_limit);
    // horizontal clamp
    let x = clamp_f(1250.0, 8.0, cw - 8.0 - pw);
    assert_eq!(x, cw - 8.0 - pw);
}

fn test_editor(selected: RegionKey) -> Editor {
    let mut draft = Config::default();
    clamp_all_geometry(&mut draft, 1366.0, 768.0);
    Editor {
        #[cfg(windows)]
        hwnd: HWND::default(),
        #[cfg(windows)]
        pick: None,
        #[cfg(target_os = "macos")]
        id: 1,
        #[cfg(target_os = "macos")]
        rect_px: [0, 0, 1366, 768],
        draft,
        #[cfg(windows)]
        work: RECT { left: 0, top: 0, right: 1366, bottom: 768 },
        cw: 1366.0,
        ch: 768.0,
        scale: 1.0,
        selected,
        popover: None,
        drag: None,
        hover: None,
        input: None,
        folded: false,
        cursor: CursorKind::Arrow,
        name_w: [23.0; 4],
        #[cfg(windows)]
        render: None,
        open: true,
        categories_locked: false,
        #[cfg(windows)]
        _app: HWND::default(),
    }
}

#[test]
fn editor_input_avoids_dragged_region_and_restores_panel() {
    let k = RegionKey::Npc;
    let mut ed = test_editor(k);
    let panel = bar_geom(&ed).rect;
    start_drag(&mut ed, k, DragMode::Move, 300., 400.);
    assert!(update_drag(&mut ed, 550., 760.));
    assert!(dragging(&ed));
    assert!(!build_hits(&ed).iter().any(|h| matches!(h.act, Act::Bottom(_))));
    assert!(end_drag(&mut ed));
    let card = region_rect(&ed, k);
    assert!(ed.folded && overlaps(panel, card));
    assert!(!overlaps(bar_geom(&ed).rect, card));
    assert_eq!(hit_test(&ed, card.cx(), card.cy()).unwrap().act, Act::Move(k));
    let tab = fold_rect(&ed, &bar_geom(&ed));
    on_mouse_down(&mut ed, tab.cx(), tab.cy());
    assert!(!ed.folded);
    assert!(editor_key(&mut ed, '\t') && ed.folded);
    let save = bar_geom(&ed).save;
    assert!(matches!(on_mouse_down(&mut ed, save.cx(), save.cy()), Some(EditorOutcome::Saved(_))));
}

#[test]
fn editor_input_click_type_commit_and_cancel() {
    let mut ed = test_editor(RegionKey::Music);
    for (id, text) in [
        ("toolbar.music.font.value", "43"),
        ("toolbar.music.linger.value", "2.7"),
        ("toolbar.music.lyrics.value", "6"),
        ("editor.opacity.value", "83"),
        ("editor.delay.value", "175"),
    ] {
        let rect = hit_by(&build_hits(&ed), id).rect;
        on_mouse_down(&mut ed, rect.cx(), rect.cy());
        assert!(ed.input.is_some(), "{id}");
        for c in text.chars() { editor_key(&mut ed, c); }
        editor_key(&mut ed, '\r');
        assert!(ed.input.is_none());
    }
    assert_eq!(ed.draft.regions.music.font_size, 43.);
    assert_eq!(ed.draft.regions.music.linger_ms, 2700);
    assert_eq!(ed.draft.regions.music.lyric_lines, 6);
    assert_eq!(ed.draft.opacity, 0.83);
    assert_eq!(ed.draft.delay_ms, 175);
    begin_number(&mut ed, Number::Delay);
    for c in "2001\r".chars() { editor_key(&mut ed, c); }
    assert!(ed.input.is_some());
    assert!(editor_key(&mut ed, '\u{1b}'));
    assert_eq!(ed.draft.delay_ms, 175);
    begin_number(&mut ed, Number::Delay);
    for c in "121\u{8}5".chars() { editor_key(&mut ed, c); }
    let save = bar_geom(&ed).save;
    match on_mouse_down(&mut ed, save.cx(), save.cy()) {
        Some(EditorOutcome::Saved(cfg)) => assert_eq!(cfg.delay_ms, 125),
        _ => panic!("expected a saved draft"),
    }
}

#[test]
fn editor_input_popover_values_and_disabled_shadow() {
    let k = RegionKey::Talk;
    let mut ed = test_editor(k);
    ed.draft.region_mut(k).shadow_enabled = true;
    for (kind, field, text, expected) in [
        (PopKind::Bg, Field::BgOpacity, "37", 0.37),
        (PopKind::Shadow, Field::ShOpacity, "79", 0.79),
        (PopKind::Shadow, Field::ShBlur, "11", 11.),
        (PopKind::Shadow, Field::ShOffX, "-3.7", -3.7),
        (PopKind::Shadow, Field::ShOffY, "2.4", 2.4),
    ] {
        ed.popover = None;
        toggle_pop(&mut ed, k, kind);
        let rect = hit_by(&build_hits(&ed), &format!("{}.value", field.id())).rect;
        on_mouse_down(&mut ed, rect.cx(), rect.cy());
        for c in text.chars() { editor_key(&mut ed, c); }
        editor_key(&mut ed, '\r');
        assert_eq!(field_value(ed.draft.region(k), field), expected);
    }
    let blur = hit_by(&build_hits(&ed), "shadowpop.blur.value").rect;
    on_mouse_down(&mut ed, blur.cx(), blur.cy());
    editor_key(&mut ed, '7');
    let save = bar_geom(&ed).save;
    match on_mouse_down(&mut ed, save.cx(), save.cy()) {
        Some(EditorOutcome::Saved(cfg)) => assert_eq!(field_value(cfg.region(k), Field::ShBlur), 7.),
        _ => panic!("expected save directly from popover"),
    }
    toggle_pop(&mut ed, k, PopKind::Shadow);
    ed.draft.region_mut(k).shadow_enabled = false;
    let hit = hit_by(&build_hits(&ed), "shadowpop.blur.value").clone();
    assert!(hit.disabled);
    on_mouse_down(&mut ed, hit.rect.cx(), hit.rect.cy());
    assert!(ed.input.is_none());
}

#[test]
fn linger_stepper_steps_100ms_rounds_and_clamps() {
    assert_eq!(RegionConfig::default().linger_ms, 1000);
    assert_eq!(linger_text(1000), "1.0 s");
    assert_eq!(linger_stepped(1000, 1), 1100);
    assert_eq!(linger_stepped(1000, -1), 900);
    assert_eq!(linger_text(1100), "1.1 s");
    assert_eq!(linger_stepped(0, -1), 0);
    assert_eq!(linger_stepped(0, 1), 100);
    assert_eq!(linger_stepped(60_000, 1), 60_000);
    assert_eq!(linger_stepped(59_950, 1), 60_000);
    assert_eq!(linger_stepped(50, -1), 0);
    assert_eq!(linger_stepped(60_000, -1), 59_900);
    assert_eq!(linger_text(0), "0.0 s");
    assert_eq!(linger_text(60_000), "60.0 s");
    assert!(linger_disabled(0, -1) && !linger_disabled(0, 1));
    assert!(linger_disabled(60_000, 1) && !linger_disabled(60_000, -1));
    assert!(!linger_disabled(1000, -1) && !linger_disabled(1000, 1));
    // it is the per-region field, not the global appearance delay
    let cfg = Config {
        delay_ms: 250,
        ..Config::default()
    };
    assert_eq!(cfg.regions.police.linger_ms, 1000);
    assert_eq!(cfg.delay_ms, 250);
}

#[test]
fn police_region_has_its_own_labels_palette_and_defaults() {
    assert_eq!(toolbar_name(RegionKey::Police), "警察");
    assert_eq!(semantic_label(RegionKey::Police), "警察");
    assert_eq!(toolbar_name(RegionKey::Talk), "电台");
    assert_eq!(semantic_label(RegionKey::Talk), "电台");
    assert_eq!(toolbar_name(RegionKey::Music), "音乐");
    assert_eq!(toolbar_name(RegionKey::Npc), "NPC");
    let mut seen: Vec<Rgb> = Vec::new();
    for k in RegionKey::ALL {
        let c = accent_rgb(k);
        assert!(
            !seen.iter().any(|o| (o.0 - c.0).abs() < 1e-6 && (o.1 - c.1).abs() < 1e-6 && (o.2 - c.2).abs() < 1e-6),
            "each region needs its own accent"
        );
        seen.push(c);
        assert!(name_text_rgb(k).0 >= accent_rgb(k).0 - 0.01);
    }
    // police accent is a warm red, distinct from talk's amber
    let (pr, _, pb) = accent_rgb(RegionKey::Police);
    let (tr, _, tb) = accent_rgb(RegionKey::Talk);
    assert!(pr - pb > 0.35 && tr - tb > 0.35);
    let p = RegionConfig::police_default();
    assert_eq!((p.x, p.y, p.width, p.height, p.font_size), (888.0, 340.0, 430.0, 145.0, 30.0));
    assert_eq!(p.color.to_ascii_uppercase(), "#FFE4D6");
    assert_eq!(p.linger_ms, 1000);
}

#[test]
fn four_region_hits_cover_police_and_each_toolbar_linger_stepper() {
    for sel in RegionKey::ALL {
        let ed = test_editor(sel);
        let hits = build_hits(&ed);
        for k in RegionKey::ALL {
            assert!(
                hits.iter().any(|h| h.id == format!("region.{}.move", k.key())),
                "missing body hit for {}",
                k.key()
            );
            for suffix in [
                "bg",
                "text",
                "font.minus",
                "font.plus",
                "shadow.toggle",
                "shadow.more",
                "linger.minus",
                "linger.plus",
            ] {
                let id = format!("toolbar.{}.{}", k.key(), suffix);
                assert!(hits.iter().any(|h| h.id == id), "missing {id}");
            }
            let minus = hits.iter().find(|h| h.id == format!("toolbar.{}.linger.minus", k.key())).unwrap();
            let plus = hits.iter().find(|h| h.id == format!("toolbar.{}.linger.plus", k.key())).unwrap();
            assert_eq!(plus.value.as_deref(), Some("1.0 s"));
            assert_eq!(minus.kind, "stepper");
            assert_eq!(minus.region, Some(k));
            assert!(!minus.disabled && !plus.disabled);
            assert!(minus.rect.r() <= plus.rect.x + 0.01 && minus.rect.w > 0.0);
        }
        // only the selected region exposes handles (8)
        let handles: Vec<&Hit> = hits.iter().filter(|h| h.kind == "resize").collect();
        assert_eq!(handles.len(), 8);
        assert!(handles.iter().all(|h| h.region == Some(sel)));
        assert!(hits.iter().any(|h| h.id == format!("region.{}.resize.nw", sel.key())));
        if sel != RegionKey::Police {
            assert!(!hits.iter().any(|h| h.id == "region.police.resize.nw"));
        }
        // global appearance-delay stepper is still there and separate from linger
        assert!(hits.iter().any(|h| h.id == "editor.delay.plus"));
        assert!(hits.iter().any(|h| h.id == "editor.delay.minus"));
        assert_eq!(ed.draft.delay_ms, 0);
        assert!(pop_geom(&ed).is_none());
        assert_eq!(paint_order(sel)[3], sel);
        assert_eq!(top_hit_order(sel)[0], sel);
    }
}

#[test]
fn dispatch_linger_edits_selected_region_and_save_carries_four_regions() {
    let mut ed = test_editor(RegionKey::Talk);
    // clicking the police linger + selects Police and only edits police's draft
    let out = dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerPlus));
    assert!(out.is_none());
    assert_eq!(ed.selected, RegionKey::Police);
    assert_eq!(ed.draft.regions.police.linger_ms, 1100);
    assert_eq!(ed.draft.regions.talk.linger_ms, 1000);
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerMinus));
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerMinus));
    assert_eq!(ed.draft.regions.police.linger_ms, 900);
    assert_eq!(ed.draft.regions.music.linger_ms, 1000);
    // clamping through the real dispatch path
    ed.draft.regions.police.linger_ms = 60_000;
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerPlus));
    assert_eq!(ed.draft.regions.police.linger_ms, 60_000);
    ed.draft.regions.police.linger_ms = 40;
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerMinus));
    assert_eq!(ed.draft.regions.police.linger_ms, 0);
    // per-region for every key, including talk/music/npc
    for (i, k) in RegionKey::ALL.into_iter().enumerate() {
        ed.draft.region_mut(k).linger_ms = 1000;
        for _ in 0..i {
            dispatch(&mut ed, &Act::Toolbar(k, Ctl::LingerPlus));
        }
        assert_eq!(ed.draft.region(k).linger_ms, 1000 + 100 * i as u32);
    }
    // global appearance delay is a different field and is untouched
    assert_eq!(ed.draft.delay_ms, 0);
    assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Delay(1))).is_none());
    assert_eq!(ed.draft.delay_ms, 50);
    assert_eq!(ed.draft.regions.police.linger_ms, 1300);
    // save: Saved(cfg) carries all four regions and their linger_ms values
    ed.draft.regions.police.x = 900.0;
    ed.draft.regions.police.linger_ms = 2500;
    ed.draft.regions.talk.linger_ms = 0;
    match dispatch(&mut ed, &Act::Bottom(BotCtl::Save)) {
        Some(EditorOutcome::Saved(cfg)) => {
            assert_eq!(RegionKey::ALL.len(), 4);
            assert_eq!(cfg.regions.talk.linger_ms, 0);
            assert_eq!(cfg.regions.music.linger_ms, 1100);
            assert_eq!(cfg.regions.npc.linger_ms, 1200);
            assert_eq!(cfg.regions.police.linger_ms, 2500);
            assert_eq!(
                (cfg.regions.police.x, cfg.regions.police.y, cfg.regions.police.width, cfg.regions.police.height),
                (900.0, 340.0, 430.0, 145.0)
            );
            assert_eq!(cfg.regions.police.font_size, 30.0);
            assert_eq!(cfg.delay_ms, 50);
        }
        other => panic!("expected Saved, got {other:?}"),
    }
    assert!(!ed.open);
}

#[test]
fn restore_defaults_resets_all_four_regions_and_lingers() {
    let mut ed = test_editor(RegionKey::Npc);
    for k in RegionKey::ALL {
        ed.draft.region_mut(k).linger_ms = 5000;
        ed.draft.region_mut(k).x += 3.0;
    }
    ed.draft.delay_ms = 700;
    ed.selected = RegionKey::Police;
    assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Restore)).is_none());
    assert!(ed.open);
    let d = Config::default();
    for k in RegionKey::ALL {
        assert_eq!(ed.draft.region(k).linger_ms, 1000);
        assert_eq!(ed.draft.region(k).linger_ms, d.region(k).linger_ms);
        assert_eq!((ed.draft.region(k).x, ed.draft.region(k).y), (d.region(k).x, d.region(k).y));
        assert_eq!(
            (ed.draft.region(k).width, ed.draft.region(k).height),
            (d.region(k).width, d.region(k).height)
        );
    }
    assert_eq!(ed.draft.regions.police.x, 888.0);
    assert_eq!(ed.draft.delay_ms, d.delay_ms);
    // cancel after edits -> Cancelled (not Saved)
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerPlus));
    assert_eq!(ed.draft.regions.police.linger_ms, 1100);
    assert!(matches!(dispatch(&mut ed, &Act::Bottom(BotCtl::Cancel)), Some(EditorOutcome::Cancelled)));
    assert!(!ed.open);
}

fn hit_by<'a>(hits: &'a [Hit], id: &str) -> &'a Hit {
    hits.iter().find(|h| h.id == id).unwrap_or_else(|| panic!("missing hit {id}"))
}

#[test]
fn category_chips_fit_the_bottom_bar_at_1024_1040_1366_and_1920() {
    for (cw, ch) in [
        (1024.0f32, 768.0f32),
        (1040.0, 690.0),
        (1366.0, 768.0),
        (1920.0, 1080.0),
    ] {
        let b = bar_geom_for(1.0, cw, ch);
        assert!(b.rect.x >= 0.0 && b.rect.r() <= cw && b.rect.y >= 0.0 && b.rect.b() <= ch);
        // the group lives in row 1: right of the title block, left of 恢复默认
        assert!(b.categories_label.x >= b.rect.x + 250.0, "cw {cw}");
        assert!(b.categories_label.r() <= b.categories[0].x);
        let mut right = b.categories_label.r();
        for i in 0..4 {
            let c = b.categories[i];
            assert!(c.w >= 40.0 && c.h >= 26.0, "chip {i} too small at {cw}");
            assert!(
                c.x > right && c.y >= b.rect.y + 12.0 && c.b() <= b.rect.y + 60.0,
                "chip {i} is not in row 1 at {cw}: {c:?}"
            );
            assert!(
                c.r() <= b.restore.x - 8.0,
                "chip {i} collides with the buttons at {cw}: {} > {}",
                c.r(),
                b.restore.x
            );
            right = c.r();
        }
        for sg in b.mode_segs {
            assert!(b.categories_label.b() < sg.y, "category row overlaps the mode row at {cw}");
        }
        let mut ed = test_editor(RegionKey::Talk);
        ed.cw = cw;
        ed.ch = ch;
        let hits = build_hits(&ed);
        let cat: Vec<&Hit> = hits.iter().filter(|h| h.id.starts_with("editor.category.")).collect();
        assert_eq!(cat.len(), 4);
        for i in 0..4 {
            for j in i + 1..4 {
                let a = cat[i].rect;
                let o = cat[j].rect;
                assert!(
                    a.r() <= o.x + 0.01 || o.r() <= a.x + 0.01 || a.b() <= o.y + 0.01 || o.b() <= a.y + 0.01,
                    "category hit {i} overlaps {j} at {cw}"
                );
            }
        }
    }
}

#[test]
fn recognition_presets_round_trip_and_respect_running_lock() {
    let mut ed = test_editor(RegionKey::Talk);
    for cw in [1024., 1366., 1920.] {
        ed.cw = cw;
        let bar = bar_geom(&ed);
        let buttons = preset_buttons(&ed, &bar);
        assert!(buttons[0].2.x > fold_rect(&ed, &bar).r());
        assert!(buttons[1].2.r() < bar.categories_label.x);
        assert!(buttons[0].2.w >= 64.);
    }
    ed.cw = 1366.;
    for preset in [RecognitionPreset::Music, RecognitionPreset::Game] {
        let (_, id, rect) = preset_buttons(&ed, &bar_geom(&ed)).into_iter()
            .find(|b| b.0 == preset).unwrap();
        on_mouse_down(&mut ed, rect.cx(), rect.cy());
        assert_eq!(hit_by(&build_hits(&ed), id).on, Some(true));
        let saved: Config = serde_json::from_value(serde_json::to_value(&ed.draft).unwrap()).unwrap();
        assert_eq!(saved.recognition_preset(), Some(preset));
        assert_eq!(saved.enabled_kinds.len(), if preset == RecognitionPreset::Music { 2 } else { 4 });
    }
    ed.categories_locked = true;
    dispatch(&mut ed, &Act::Bottom(BotCtl::Preset(RecognitionPreset::Music)));
    assert_eq!(ed.draft.recognition_preset(), Some(RecognitionPreset::Game));
    assert!(!build_hits(&ed).iter().any(|h| h.id.starts_with("editor.preset.")));
}

#[test]
fn category_toggles_edit_enabled_kinds_canonically_and_keep_one_enabled() {
    let mut ed = test_editor(RegionKey::Talk);
    let hits = build_hits(&ed);
    for k in RegionKey::ALL {
        let h = hit_by(&hits, &format!("editor.category.{}", k.kind_key()));
        assert_eq!(h.kind, "toggle");
        assert_eq!(h.on, Some(true));
        assert!(!h.disabled);
        assert_eq!(h.label.as_deref(), Some(toolbar_name(k)));
        assert!(h.rect.w > 0.0 && h.rect.h > 0.0);
    }
    assert_eq!(ed.draft.enabled_kinds, vec!["radio", "music", "npc", "police"]);
    assert!(hits.iter().all(|h| h.id != "editor.categories.hint"));

    // turning Music and Npc off leaves radio + police, in canonical order
    assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Music))).is_none());
    assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Npc))).is_none());
    assert_eq!(ed.draft.enabled_kinds, vec!["radio", "police"]);
    assert_eq!(ed.selected, RegionKey::Talk, "category toggles do not change the selected region");
    let hits = build_hits(&ed);
    assert_eq!(hit_by(&hits, "editor.category.music").on, Some(false));
    assert_eq!(hit_by(&hits, "editor.category.npc").on, Some(false));
    assert_eq!(hit_by(&hits, "editor.category.radio").on, Some(true));
    assert!(!hit_by(&hits, "editor.category.music").disabled);

    // radio off -> only police remains; its chip becomes the protected last one
    dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Talk)));
    assert_eq!(ed.draft.enabled_kinds, vec!["police"]);
    let hits = build_hits(&ed);
    assert!(hit_by(&hits, "editor.category.police").disabled);
    assert_eq!(hit_by(&hits, "editor.category.police").on, Some(true));
    assert!(!hit_by(&hits, "editor.category.radio").disabled);
    // removing the last category is a no-op through dispatch as well
    dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Police)));
    assert_eq!(ed.draft.enabled_kinds, vec!["police"]);
    // adding Music restores canonical order (music before police)
    dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Music)));
    assert_eq!(ed.draft.enabled_kinds, vec!["music", "police"]);
    assert!(!hit_by(&build_hits(&ed), "editor.category.police").disabled);

    // the pure helper mirrors the UI rule
    let only_police = Config {
        enabled_kinds: vec!["police".into()],
        ..Config::default()
    };
    assert_eq!(toggled_kinds(&only_police, RegionKey::Police), None);
    assert_eq!(
        toggled_kinds(&only_police, RegionKey::Npc),
        Some(vec!["npc".to_string(), "police".to_string()])
    );

    // the saved config carries the toggled categories
    match dispatch(&mut ed, &Act::Bottom(BotCtl::Save)) {
        Some(EditorOutcome::Saved(cfg)) => assert_eq!(cfg.enabled_kinds, vec!["music", "police"]),
        other => panic!("expected Saved, got {other:?}"),
    }
}

#[test]
fn locked_categories_show_state_but_are_disabled_with_a_hint() {
    let mut ed = test_editor(RegionKey::Talk);
    ed.draft.enabled_kinds = vec!["radio".into(), "police".into()];
    ed.categories_locked = true;
    let hits = build_hits(&ed);
    for k in RegionKey::ALL {
        let h = hit_by(&hits, &format!("editor.category.{}", k.kind_key()));
        assert!(h.disabled, "{} must be disabled while recognition runs", k.kind_key());
        assert_eq!(h.kind, "toggle");
        assert_eq!(h.on, Some(k == RegionKey::Talk || k == RegionKey::Police));
    }
    let hint = hit_by(&hits, "editor.categories.hint");
    assert_eq!(hint.kind, "note");
    assert_eq!(hint.label.as_deref(), Some("停止识别后可切换模式和类别"));
    assert!(hint.disabled);
    assert!(hint.rect.w >= 150.0 && hint.rect.h > 0.0);
    // the bar sits above the region cards: the hint area is not clickable
    assert!(hit_test(&ed, hint.rect.cx(), hint.rect.cy()).is_none());
    let mut ed_hint_click = test_editor(RegionKey::Talk);
    ed_hint_click.categories_locked = true;
    assert!(on_mouse_down(&mut ed_hint_click, hint.rect.cx(), hint.rect.cy()).is_none());
    assert_eq!(ed_hint_click.selected, RegionKey::Talk);
    let before = ed.draft.enabled_kinds.clone();
    for k in RegionKey::ALL {
        assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Category(k))).is_none());
        assert_eq!(
            ed.draft.enabled_kinds, before,
            "locked toggle {k:?} must not change enabled_kinds"
        );
    }
    // the lock only covers categories: layout / style / linger edits still work
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Police, Ctl::LingerPlus));
    assert_eq!(ed.draft.regions.police.linger_ms, 1100);
    dispatch(&mut ed, &Act::Toolbar(RegionKey::Talk, Ctl::FontPlus));
    assert_eq!(ed.draft.regions.talk.font_size, 34.0);
    dispatch(&mut ed, &Act::Bottom(BotCtl::Mode(CaptionMode::ZhOnly)));
    assert_eq!(ed.draft.mode, CaptionMode::ZhOnly);
    // Save carries the unchanged category set alongside the new edits
    match dispatch(&mut ed, &Act::Bottom(BotCtl::Save)) {
        Some(EditorOutcome::Saved(cfg)) => {
            assert_eq!(cfg.enabled_kinds, vec!["radio", "police"]);
            assert_eq!(cfg.regions.police.linger_ms, 1100);
            assert_eq!(cfg.regions.talk.font_size, 34.0);
            assert_eq!(cfg.mode, CaptionMode::ZhOnly);
        }
        other => panic!("expected Saved, got {other:?}"),
    }

    // unlocked: no hint, toggles enabled again, categories can be changed
    let mut ed = test_editor(RegionKey::Talk);
    let hits = build_hits(&ed);
    assert!(hits.iter().all(|h| h.id != "editor.categories.hint"));
    assert!(hits
        .iter()
        .filter(|h| h.id.starts_with("editor.category."))
        .all(|h| !h.disabled));
    dispatch(&mut ed, &Act::Bottom(BotCtl::Category(RegionKey::Talk)));
    assert_eq!(ed.draft.enabled_kinds, vec!["music", "npc", "police"]);
}

#[test]
fn restore_defaults_keeps_locked_categories_and_resets_everything_else() {
    let mut ed = test_editor(RegionKey::Talk);
    ed.draft.enabled_kinds = vec!["music".into()];
    ed.draft.regions.police.x = 100.0;
    ed.draft.regions.police.linger_ms = 2500;
    ed.draft.opacity = 0.5;
    ed.draft.delay_ms = 500;
    ed.categories_locked = true;
    assert!(dispatch(&mut ed, &Act::Bottom(BotCtl::Restore)).is_none());
    assert!(ed.open);
    assert_eq!(ed.draft.enabled_kinds, vec!["music"], "locked categories survive 恢复默认");
    assert_eq!(ed.draft.regions.police.x, 888.0);
    assert_eq!(ed.draft.regions.police.linger_ms, 1000);
    assert_eq!(ed.draft.opacity, Config::default().opacity);
    assert_eq!(ed.draft.delay_ms, 0);
    // unlocked: restore brings the default category set back (all four)
    ed.categories_locked = false;
    ed.draft.enabled_kinds = vec!["music".into()];
    dispatch(&mut ed, &Act::Bottom(BotCtl::Restore));
    assert_eq!(ed.draft.enabled_kinds, vec!["radio", "music", "npc", "police"]);
}

#[test]
fn snapshot_rounding_preserves_ids_and_nested_values() {
    let raw = json!({"id": u64::MAX, "values": [0.81_f32, -0.12567, null, false]});
    assert_eq!(
        clean_json_numbers(raw),
        json!({"id": u64::MAX, "values": [0.81, -0.1257, null, false]})
    );
    assert_eq!(num(123.456), json!(123.46));
}

#[cfg(windows)]
#[test]
fn windows_color_picker_targets_and_save() {
    let k = RegionKey::Music;
    let mut ed = test_editor(k);
    for (id, field, hex) in [
        ("toolbar.music.highlight.color", ColorField::Highlight, "#1A2B3C"),
        ("toolbar.music.text", ColorField::Panel(PopKind::Text), "#154A98"),
        ("bgpop.color", ColorField::Panel(PopKind::Bg), "#0000FF"),
        ("shadowpop.color", ColorField::Panel(PopKind::Shadow), "#FF0000"),
    ] {
        ed.popover = None;
        if let ColorField::Panel(kind @ (PopKind::Bg | PopKind::Shadow)) = field {
            toggle_pop(&mut ed, k, kind);
        }
        let button = hit_by(&build_hits(&ed), id).rect;
        let before = ed.draft.clone();
        on_mouse_down(&mut ed, button.cx(), button.cy());
        assert_eq!(ed.pick.take(), Some((k,field)));
        assert_eq!(ed.draft, before);
        apply_color(ed.draft.region_mut(k), field, color_ref(hex));
        assert_eq!(color_value(ed.draft.region(k), field), hex);
    }
    assert_eq!(color_ref("#123456").0, 0x563412);
    let EditorOutcome::Saved(saved) = finish(&mut ed, true) else { panic!() };
    assert_eq!(saved.regions.music.highlight_color, "#1A2B3C");
    assert_eq!(saved.regions.music.color, "#154A98");
    assert_eq!(saved.regions.music.background_color, "#0000FF");
    assert_eq!(saved.regions.music.shadow_color, "#FF0000");
}

#[cfg(windows)]
#[test]
fn windows_refit_preserves_relative_layout_and_draft() {
    let mut ed = test_editor(RegionKey::Music);
    ed.draft.fit_layout(1366.,768.);
    ed.draft.regions.music.estimated_highlight = true;
    let before = ed.draft.clone();
    let work = RECT {left:0,top:0,right:2732,bottom:1536};
    assert!(refit_editor(&mut ed,work,1.));
    for k in RegionKey::ALL {
        let r = before.region(k);
        let next = ed.draft.region(k);
        assert_eq!([next.x,next.y,next.width,next.height], [2.*r.x,2.*r.y,2.*r.width,2.*r.height]);
        assert_eq!(next.font_size,r.font_size);
    }
    let saved = crate::config::merge_edit(&Config::default(), &Config::default(), &ed.draft).unwrap();
    assert_eq!(saved.layout_size,Some([2732.,1536.]));
    ed.draft = saved;
    assert!(refit_editor(&mut ed,work,2.));
    assert_eq!(ed.draft,before);
    let mut old = Config::default();
    old.fit_layout(1024.,600.);
    for k in RegionKey::ALL {
        let r = old.region(k);
        assert!(r.x+r.width <= 1024. && r.y+r.height <= 600.);
    }
}
