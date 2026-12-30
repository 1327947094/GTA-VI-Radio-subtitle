fn footer_top(height: f32, scale: f32) -> f32 {
    (height - theme::FOOTER_HEIGHT * scale).max(0.)
}

type PerfButton = (&'static str, (f32, f32, f32, f32), &'static str);

fn performance_buttons(settings: config::PerformanceSettings, top: f32) -> [PerfButton; 2] {
    use veyra_dsp::native::Profile;
    let profile = match settings.profile {
        Profile::Eco => "性能 · 节能  ↻",
        Profile::Balanced => "性能 · 均衡  ↻",
        Profile::Accurate => "性能 · 高精准  ↻",
        Profile::Adaptive => "性能 · 自适应  ↻",
    };
    [
        ("main.profile", (210., top + 7., 114., 30.), profile),
        (
            "main.monitor",
            (332., top + 7., 106., 30.),
            if settings.monitor {
                "性能监控 · 开"
            } else {
                "性能监控 · 关"
            },
        ),
    ]
}

fn toggle_performance(cfg: &mut config::Config, monitor: bool) {
    use veyra_dsp::native::Profile;
    if monitor {
        cfg.performance.monitor = !cfg.performance.monitor;
    } else {
        cfg.performance.profile = match cfg.performance.profile {
            Profile::Balanced => Profile::Accurate,
            Profile::Accurate => Profile::Adaptive,
            Profile::Adaptive => Profile::Eco,
            Profile::Eco => Profile::Balanced,
        };
    }
}

#[test]
fn profile_cycle_keeps_monitor_independent() {
    use veyra_dsp::native::Profile::*;
    let mut cfg = config::Config::default();
    toggle_performance(&mut cfg, true);
    for expected in [Accurate, Adaptive, Eco, Balanced] {
        toggle_performance(&mut cfg, false);
        assert_eq!(cfg.performance.profile, expected);
        assert!(cfg.performance.monitor);
    }
}
