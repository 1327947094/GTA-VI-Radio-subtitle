use super::{Observation, State};
use std::time::{Duration, Instant};
use veyra_dsp::native::Profile;

pub(super) struct Policy {
    pub current: Profile,
    adaptive: bool,
    light: u8,
    slow: u8,
}

impl Policy {
    pub fn new(profile: Profile) -> Self {
        let adaptive = profile == Profile::Adaptive;
        Self {
            current: if adaptive { Profile::Balanced } else { profile },
            adaptive,
            light: 0,
            slow: 0,
        }
    }

    pub fn adjust(&mut self, us: u64, lag: u64) -> bool {
        if !self.adaptive {
            return false;
        }
        let old = self.current;
        self.slow = if us > 50_000 { self.slow + 1 } else { 0 };
        self.light = if lag < 40_000 && us < 35_000 {
            self.light + 1
        } else {
            0
        };
        if lag >= 100_000 || self.slow >= 3 {
            self.current = Profile::Eco;
            self.slow = 0;
            self.light = 0;
        } else if self.light >= 12 {
            self.current = Profile::Balanced;
            self.light = 0;
        }
        old != self.current
    }
}

#[derive(Default)]
pub(super) struct Monitor {
    last: Option<Instant>,
    samples: [u64; 30],
    cursor: usize,
    count: usize,
    states: [Option<State>; 4],
    pub dropped: u64,
}

impl Monitor {
    pub fn reset_stream(&mut self) {
        *self = Self {
            dropped: self.dropped,
            ..Default::default()
        };
    }

    pub fn observe(&mut self, row: &Observation) {
        let index = match row.channel.as_str() {
            "radio" => 0,
            "music" => 1,
            "npc" => 2,
            "police_unified" => 3,
            _ => return,
        };
        self.states[index] = row.timeline.as_ref().map(|t| t.state);
    }

    pub fn record(&mut self, us: u64) {
        self.samples[self.cursor] = us;
        self.cursor = (self.cursor + 1) % self.samples.len();
        self.count = (self.count + 1).min(self.samples.len());
    }

    pub fn due(&self) -> bool {
        self.count > 0
            && self
                .last
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1))
    }

    pub fn summary(&mut self, lag: u64, profile: Profile) -> String {
        self.last = Some(Instant::now());
        let mut sorted = self.samples;
        sorted[..self.count].sort_unstable();
        let p95 = sorted[(self.count * 95).div_ceil(100).saturating_sub(1)];
        let latest = self.samples[(self.cursor + self.samples.len() - 1) % self.samples.len()];
        let [radio, music, npc, police] = self.states.map(|state| match state {
            None => "—",
            Some(State::Locked) => "锁定",
            Some(State::Switching) => "切换",
            Some(State::Lost | State::Searching) => "搜索",
        });
        let mode = match profile {
            Profile::Eco => "节能",
            Profile::Accurate => "高精准",
            _ => "均衡",
        };
        format!(
            "积压 {:.0} ms   查询 {:.1} ms   P95 {:.1} ms   丢帧 {}   {}\n{}   电台 {}   音乐 {}   NPC {}   警频 {}",
            lag as f64 / 1000.,
            latest as f64 / 1000.,
            p95 as f64 / 1000.,
            self.dropped,
            memory(),
            mode,
            radio,
            music,
            npc,
            police
        )
    }
}

#[cfg(windows)]
fn memory() -> String {
    use windows::Win32::System::{
        ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
        Threading::GetCurrentProcess,
    };
    let mut counters = PROCESS_MEMORY_COUNTERS::default();
    let size = std::mem::size_of_val(&counters) as u32;
    // The pseudo-handle refers to this core process and needs no close.
    if unsafe { GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, size) }.is_ok() {
        format!("内存 {:.1} MiB", counters.WorkingSetSize as f64 / 1048576.)
    } else {
        "内存 —".into()
    }
}

#[cfg(target_os = "macos")]
fn memory() -> String {
    let mut info = std::mem::MaybeUninit::<libc::mach_task_basic_info>::uninit();
    let mut count = libc::MACH_TASK_BASIC_INFO_COUNT;
    // SAFETY: the buffer and word count match MACH_TASK_BASIC_INFO. Only
    // read the resident size after the kernel reports a complete result.
    unsafe {
        // libc deprecates its Mach bindings in favor of a separate crate.
        #[allow(deprecated)]
        let task = libc::mach_task_self();
        let result = libc::task_info(
            task,
            libc::MACH_TASK_BASIC_INFO,
            info.as_mut_ptr().cast(),
            &mut count,
        );
        if result == libc::KERN_SUCCESS && count == libc::MACH_TASK_BASIC_INFO_COUNT {
            let bytes = info.assume_init().resident_size;
            return format!("内存 {:.1} MiB", bytes as f64 / 1048576.);
        }
    }
    "内存 —".into()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn memory() -> String {
    String::new()
}

#[test]
fn adaptive_profile_waits_for_sustained_recovery() {
    let mut policy = Policy::new(Profile::Adaptive);
    assert!(policy.adjust(1000, 100_000));
    for _ in 0..11 {
        assert!(!policy.adjust(20_000, 0));
    }
    assert!(policy.adjust(20_000, 0));
    assert_eq!(policy.current, Profile::Balanced);
    for _ in 0..2 {
        assert!(!policy.adjust(51_000, 0));
    }
    assert!(policy.adjust(51_000, 0));
    assert_eq!(policy.current, Profile::Eco);
    assert!(!Policy::new(Profile::Accurate).adjust(90_000, 300_000));
}

#[test]
fn monitor_rolls_over_without_mutating_query_order() {
    let mut m = Monitor::default();
    assert!(!m.due());
    for _ in 0..30 {
        m.record(100_000);
    }
    for i in 1..=30 {
        m.record(i * 1000);
    }
    assert!(m.due());
    let summary = m.summary(12_000, Profile::Eco);
    assert!(summary.contains("积压 12 ms   查询 30.0 ms   P95 29.0 ms"));
    assert!(!m.due());
}
