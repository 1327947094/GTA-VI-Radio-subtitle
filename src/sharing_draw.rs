// Both native backends paint the same logical rectangles used by hit testing.
fn draw_sharing_card(
    #[cfg(windows)] rt: &ID2D1HwndRenderTarget,
    #[cfg(windows)] dwrite: &IDWriteFactory,
    #[cfg(target_os = "macos")] rt: &Target,
    ctx: &AppCtx,
) {
    let s = ctx.scale;
    let share = &ctx.config.sharing;
    let hot = |id: &str| ctx.hover.as_deref() == Some(id);
    let label = |s1: &str, x: f32, y: f32, width: f32, size: f32, color, align| {
        #[cfg(windows)]
        draw::draw_text(
            rt,
            dwrite,
            s1,
            x * s,
            y * s,
            width * s,
            24. * s,
            draw::reg(size * s),
            color,
            align,
            true,
        );
        #[cfg(target_os = "macos")]
        draw::draw_text(
            rt,
            s1,
            x * s,
            y * s,
            width * s,
            24. * s,
            draw::reg(size * s),
            color,
            align,
            true,
        );
    };
    draw::fill_rr(
        rt,
        36. * s,
        570. * s,
        968. * s,
        106. * s,
        20. * s,
        theme::CARD,
    );
    draw::stroke_rr(
        rt,
        36. * s,
        570. * s,
        968. * s,
        106. * s,
        20. * s,
        theme::white(0.08),
        s,
    );
    let url = share_url(ctx);
    let editable = share_editable(ctx);
    label(
        "字幕分享",
        58.,
        581.,
        140.,
        12.,
        theme::CARD_HEAD,
        draw::ALIGN_LEFT,
    );
    label(
        if share.resources.is_empty() {
            "分享类型 · 未选择"
        } else {
            "分享类型 · 可多选"
        },
        218.,
        581.,
        280.,
        12.,
        theme::CARD_HEAD,
        draw::ALIGN_LEFT,
    );
    label(
        "接口地址",
        540.,
        581.,
        100.,
        12.,
        theme::CARD_HEAD,
        draw::ALIGN_LEFT,
    );
    label(
        if copy_recent(ctx) {
            "地址已复制"
        } else {
            "本机只读 · 无需令牌"
        },
        675.,
        581.,
        297.,
        12.,
        theme::CARD_HEAD,
        draw::ALIGN_RIGHT,
    );
    #[cfg(windows)]
    let on = sharing_on(ctx);
    #[cfg(target_os = "macos")]
    let on = super::sharing_on(ctx);
    let (x, y, _, _) = phys(SHARE_TOGGLE, s);
    let active = if on { theme::AMBER } else { theme::white(0.23) };
    draw::fill_rr(rt, x, y + 9. * s, 46. * s, 24. * s, 12. * s, active);
    if editable && hot("main.share.enabled") {
        draw::stroke_rr(
            rt,
            x,
            y + 9. * s,
            46. * s,
            24. * s,
            12. * s,
            theme::white(0.62),
            s,
        );
    }
    draw::fill_circle(
        rt,
        x + if on { 34. } else { 12. } * s,
        y + 21. * s,
        9. * s,
        if on { theme::black(0.85) } else { theme::TEXT1 },
    );
    label(
        if on { "已开启" } else { "已关闭" },
        116.,
        619.,
        76.,
        14.,
        if on { theme::AMBER_TEXT } else { theme::TEXT2 },
        draw::ALIGN_LEFT,
    );
    for k in config::RegionKey::ALL {
        let (x, y, w, h) = phys(share_chip(k), s);
        let selected = share.selected(k);
        let accent = theme::RESOURCE_DOTS[k.index()];
        let tint = if selected { accent } else { theme::TEXT2 };
        let hovered = editable && hot(&format!("main.share.{}", k.resource_id()));
        draw::fill_rr(
            rt,
            x,
            y,
            w,
            h,
            10. * s,
            theme::with_a(
                tint,
                if hovered {
                    0.23
                } else if selected {
                    0.13
                } else {
                    0.035
                },
            ),
        );
        draw::stroke_rr(
            rt,
            x,
            y,
            w,
            h,
            10. * s,
            theme::with_a(tint, if selected { 0.52 } else { 0.15 }),
            s,
        );
        label(
            kind_label(k),
            x / s,
            619.,
            w / s,
            13.,
            tint,
            draw::ALIGN_CENTER,
        );
    }
    draw::fill_rr(
        rt,
        538. * s,
        610. * s,
        444. * s,
        42. * s,
        11. * s,
        theme::black(0.24),
    );
    draw::stroke_rr(
        rt,
        538. * s,
        610. * s,
        444. * s,
        42. * s,
        11. * s,
        theme::white(0.10),
        s,
    );
    label(
        url.as_deref().unwrap_or("开启分享后显示接口地址"),
        552.,
        619.,
        382.,
        13.,
        if url.is_some() {
            theme::TEXT1
        } else {
            theme::TEXT2
        },
        draw::ALIGN_LEFT,
    );
    let (x, y, w, h) = phys(SHARE_COPY, s);
    let hover = url.is_some() && hot("main.share.copy");
    if hover {
        draw::fill_rr(rt, x, y, w, h, 10. * s, theme::white(0.09));
    }
    let ink = if url.is_none() {
        theme::white(0.25)
    } else if hover || copy_recent(ctx) {
        theme::AMBER
    } else {
        theme::TEXT2
    };
    draw::stroke_rr(
        rt,
        x + 13. * s,
        y + 11. * s,
        13. * s,
        15. * s,
        3. * s,
        ink,
        1.5 * s,
    );
    draw::fill_rr(
        rt,
        x + 18. * s,
        y + 16. * s,
        13. * s,
        15. * s,
        3. * s,
        theme::CARD,
    );
    draw::stroke_rr(
        rt,
        x + 18. * s,
        y + 16. * s,
        13. * s,
        15. * s,
        3. * s,
        ink,
        1.5 * s,
    );
}
