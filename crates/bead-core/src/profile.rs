// SPDX-License-Identifier: MIT
//! Opt-in numeric timing; never records text, keys or user content.
use std::sync::OnceLock;
/// Per-frame/per-commit diagnostics (`PROFILE`, `UI_COMMIT`, `BUFFER`, ...) are
/// off in production so normal use writes nothing per frame. Harnesses opt in
/// with `BEAD_VERBOSE_LOG=1` (or any `BEAD_PROFILE_INPUT`).
pub fn verbose() -> bool {
    static VERBOSE: OnceLock<bool> = OnceLock::new();
    *VERBOSE.get_or_init(|| {
        std::env::var_os("BEAD_VERBOSE_LOG")
            .is_some_and(|v| v.as_os_str() != std::ffi::OsStr::new("0"))
            || enabled()
    })
}
/// Per-rendered-frame timing (`UI_FRAME`); harness-only, via `BEAD_FRAME_TRACE=1`.
pub fn frame_trace() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| {
        std::env::var_os("BEAD_FRAME_TRACE")
            .is_some_and(|v| v.as_os_str() != std::ffi::OsStr::new("0"))
    })
}
/// One `PANEL_GEOM` line per presented panel, lip or tab frame (B0497), via `BEAD_PANEL_FRAMES=1`.
pub fn panel_frames() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var_os("BEAD_PANEL_FRAMES").is_some_and(|v| v != "0"))
}
/// `println!` that only writes when [`verbose`] logging is enabled.
#[macro_export]
macro_rules! vprintln {
    ($($arg:tt)*) => {
        if $crate::profile::verbose() {
            println!($($arg)*);
        }
    };
}
pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("BEAD_PROFILE_INPUT").is_some())
}
// Keep exact input/presentation clocks usable without per-stage logging cost.
fn stages_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var_os("BEAD_PROFILE_INPUT")
            .is_some_and(|value| value.as_os_str() != std::ffi::OsStr::new("clocks"))
    })
}
pub fn clock(id: libc::clockid_t) -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if unsafe { libc::clock_gettime(id, &mut time) } == 0 {
        time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
    } else {
        0
    }
}
pub fn monotonic_ns() -> u64 {
    clock(libc::CLOCK_MONOTONIC)
}
/// An `eprintln!` in one write(2): unbuffered stderr writes each format piece on its own,
/// so a stdout line sharing the log could land inside a marker line (B0411).
pub fn eline(args: std::fmt::Arguments) {
    use std::io::Write;
    let _ = std::io::stderr().write_all(format!("{args}\n").as_bytes());
}
pub fn process_cpu_ns() -> u64 {
    clock(libc::CLOCK_PROCESS_CPUTIME_ID)
}
/// CPU time of the calling thread: unaffected by suspend, scheduling or CPU starvation.
pub fn thread_cpu_ns() -> u64 {
    clock(libc::CLOCK_THREAD_CPUTIME_ID)
}
/// The process's resident bytes (`/proc/self/statm`), if readable.
pub fn resident_bytes() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: plain libc call.
    Some(pages * unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as u64)
}
/// B0475: the run-queue wait (ns) in a `schedstat` line: runnable, but not on a CPU.
fn schedstat_wait(line: &[u8]) -> Option<u64> {
    std::str::from_utf8(line)
        .ok()?
        .split_whitespace()
        .nth(1)?
        .parse()
        .ok()
}
pub struct Span {
    stage: &'static str,
    start: Option<(u64, u64)>,
}
impl Span {
    pub fn new(stage: &'static str) -> Self {
        Self {
            stage,
            start: stages_enabled().then(|| (monotonic_ns(), clock(libc::CLOCK_THREAD_CPUTIME_ID))),
        }
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        if let Some((wall, cpu)) = self.start {
            println!(
                "INPUT_PROFILE stage={} wall_ms={:.4} cpu_ms={:.4}",
                self.stage,
                monotonic_ns().saturating_sub(wall) as f64 / 1e6,
                clock(libc::CLOCK_THREAD_CPUTIME_ID).saturating_sub(cpu) as f64 / 1e6
            );
        }
    }
}

/// B0388: always-on CPU attribution for `WORKER_BUSY`. A guard adds the calling thread's CPU
/// time to one of four named phases; [`take_phases`] drains them as nanoseconds in the order
/// session, luau, layout, mirror. Guards must not nest within the same phase or overlap.
pub struct Phase(usize, u64);
const PHASES: [&str; 4] = ["session", "luau", "layout", "mirror"];
thread_local! {
    static PHASE_NS: std::cell::Cell<[u64; 4]> = const { std::cell::Cell::new([0; 4]) };
}
impl Phase {
    pub fn new(name: &'static str) -> Self {
        let slot = PHASES.iter().position(|p| *p == name).expect("known phase");
        Self(slot, thread_cpu_ns())
    }
}
impl Drop for Phase {
    fn drop(&mut self) {
        let spent = thread_cpu_ns().saturating_sub(self.1);
        PHASE_NS.with(|p| {
            let mut ns = p.get();
            ns[self.0] += spent;
            p.set(ns);
        });
    }
}
/// The calling thread's phase nanoseconds since the last call, then reset.
pub fn take_phases() -> [u64; 4] {
    PHASE_NS.with(|p| p.replace([0; 4]))
}

/// Opt-in cross-thread timeline; no clock read or allocation when profiling is off.
pub fn mark(stage: &'static str) {
    if enabled() {
        println!(
            "UI_TIMELINE stage={stage} monotonic_ns={} thread={:?}",
            monotonic_ns(),
            std::thread::current().id()
        );
    }
}

/// Opt-in numeric pointer positions associate coalesced input with rendered updates.
pub fn position(stage: &'static str, x: f32, y: f32) {
    if enabled() {
        println!(
            "UI_POINTER stage={stage} x={x:.3} y={y:.3} monotonic_ns={} thread={:?}",
            monotonic_ns(),
            std::thread::current().id()
        );
    }
}

/// B0205, always on since B0382: main-thread attribution. A guard charges its own
/// (exclusive) wall and thread-CPU time to `stage`; [`busy_iteration`] prints the
/// loop iterations that spent at least `BEAD_FRAME_TRACE_BUSY_MS` (default 4) of
/// either under [`frame_trace`], else at least 16 ms, at most one line per 250 ms.
/// A guard costs two monotonic reads, two thread-CPU reads and a small Vec entry
/// (plus the label: `named` closures run every time, so keep them cheap).
pub struct Busy;
struct BusyFrame {
    stage: std::borrow::Cow<'static, str>,
    wall: u64,
    cpu: u64,
    child_wall: u64,
    child_cpu: u64,
}
#[derive(Default)]
struct BusyState {
    stack: Vec<BusyFrame>,
    totals: Vec<(std::borrow::Cow<'static, str>, u64, u64, u32)>,
    last_cpu: u64,
    last_print: u64,
    /// The thread's schedstat file (opened once; `Some(None)` where there is none) and its last wait.
    schedstat: Option<Option<std::fs::File>>,
    last_wait: Option<u64>,
}
thread_local! {
    static BUSY: std::cell::RefCell<BusyState> = Default::default();
}
impl Busy {
    pub fn new(stage: &'static str) -> Self {
        Self::named(|| stage.into())
    }
    /// A stage with a built label.
    pub fn named(stage: impl FnOnce() -> std::borrow::Cow<'static, str>) -> Self {
        let frame = BusyFrame {
            stage: stage(),
            wall: monotonic_ns(),
            cpu: thread_cpu_ns(),
            child_wall: 0,
            child_cpu: 0,
        };
        BUSY.with(|b| b.borrow_mut().stack.push(frame));
        Self
    }
}
impl Drop for Busy {
    fn drop(&mut self) {
        let (wall, cpu) = (monotonic_ns(), thread_cpu_ns());
        BUSY.with(|b| {
            let mut b = b.borrow_mut();
            let Some(frame) = b.stack.pop() else {
                return;
            };
            let (w, c) = (wall - frame.wall, cpu.saturating_sub(frame.cpu));
            if let Some(parent) = b.stack.last_mut() {
                parent.child_wall += w;
                parent.child_cpu += c;
            }
            let (own_w, own_c) = (
                w.saturating_sub(frame.child_wall),
                c.saturating_sub(frame.child_cpu),
            );
            if let Some(total) = b.totals.iter_mut().find(|t| t.0 == frame.stage) {
                total.1 += own_w;
                total.2 += own_c;
                total.3 += 1;
            } else {
                b.totals.push((frame.stage, own_w, own_c, 1));
            }
        });
    }
}
/// Always-on threshold (B0382) and the minimum spacing of its lines.
const BUSY_LIVE_NS: u64 = 16_000_000;
const BUSY_SPACING_NS: u64 = 250_000_000;
/// Whether an iteration of `spent` CPU and `wall` attributed ns prints. Under tracing every
/// iteration over `threshold` does; otherwise at most one per `BUSY_SPACING_NS` after `last`.
/// shortcut: one global spacing, so a burst hides its later stalls; upgrade to a per-stage limit.
fn busy_prints(
    trace: bool,
    threshold: u64,
    spent: u64,
    wall: u64,
    now: u64,
    last: &mut u64,
) -> bool {
    if spent < threshold && wall < threshold {
        return false;
    }
    if !trace {
        if *last != 0 && now.saturating_sub(*last) < BUSY_SPACING_NS {
            return false;
        }
        *last = now;
    }
    true
}
/// Call once per event-loop iteration (after dispatch) on the thread that uses [`Busy`].
pub fn busy_iteration() {
    let trace = frame_trace();
    static THRESHOLD_NS: OnceLock<u64> = OnceLock::new();
    let threshold = if trace {
        *THRESHOLD_NS.get_or_init(|| {
            std::env::var("BEAD_FRAME_TRACE_BUSY_MS")
                .ok()
                .and_then(|v| v.parse::<f64>().ok())
                .map_or(4_000_000, |ms| (ms * 1e6) as u64)
        })
    } else {
        BUSY_LIVE_NS
    };
    let cpu = thread_cpu_ns();
    BUSY.with(|b| {
        let mut b = b.borrow_mut();
        // One pread per iteration: the wait since the last one, wake-up latency included.
        let wait = b
            .schedstat
            .get_or_insert_with(|| std::fs::File::open("/proc/thread-self/schedstat").ok())
            .as_ref()
            .and_then(|file| {
                let mut line = [0u8; 64];
                let n = std::os::unix::fs::FileExt::read_at(file, &mut line, 0).ok()?;
                schedstat_wait(&line[..n])
            });
        let previous_wait = std::mem::replace(&mut b.last_wait, wait);
        let previous = std::mem::replace(&mut b.last_cpu, cpu);
        let spent = cpu.saturating_sub(previous);
        let wall: u64 = b.totals.iter().map(|t| t.1).sum();
        let now = monotonic_ns();
        if previous != 0 && busy_prints(trace, threshold, spent, wall, now, &mut b.last_print) {
            let attributed: u64 = b.totals.iter().map(|t| t.2).sum();
            let mut totals = std::mem::take(&mut b.totals);
            totals.sort_by_key(|t| std::cmp::Reverse(t.1.max(t.2)));
            let stages = totals
                .iter()
                .map(|(stage, w, c, n)| {
                    format!("{stage}:{:.2}/{:.2}x{n}", *w as f64 / 1e6, *c as f64 / 1e6)
                })
                .collect::<Vec<_>>()
                .join(",");
            let runq = wait
                .zip(previous_wait)
                .map(|(w, p)| format!(" runq_wait_ms={:.2}", w.saturating_sub(p) as f64 / 1e6))
                .unwrap_or_default();
            println!(
                "MAIN_BUSY monotonic_ns={} cpu_ms={:.2} attributed_wall_ms={:.2} other_cpu_ms={:.2} stages={stages}{runq}",
                now,
                spent as f64 / 1e6,
                wall as f64 / 1e6,
                spent.saturating_sub(attributed) as f64 / 1e6
            );
        } else {
            b.totals.clear();
        }
    });
}
/// Most phases one frame can mark; later marks are dropped.
pub const MAX_SPLITS: usize = 16;
/// A frame's phases as (stage, seconds); unused slots are `("", 0.)`.
pub type Splits = [(&'static str, f64); MAX_SPLITS];
pub const NO_SPLITS: Splits = [("", 0.); MAX_SPLITS];
thread_local! {
    static MARKS: std::cell::RefCell<(usize, [(&'static str, u64); MAX_SPLITS])> =
        const { std::cell::RefCell::new((0, [("", 0); MAX_SPLITS])) };
}
/// Starts a frame's splits (B0310): clears the marks and returns the start clock.
pub fn begin_splits() -> u64 {
    MARKS.with(|m| m.borrow_mut().0 = 0);
    monotonic_ns()
}
/// A phase boundary of the frame (always on: one clock read, no allocation).
pub fn split(stage: &'static str) {
    let now = monotonic_ns();
    MARKS.with(|m| {
        let mut m = m.borrow_mut();
        let n = m.0;
        if n < MAX_SPLITS {
            m.1[n] = (stage, now);
            m.0 = n + 1;
        }
    });
}
/// The phases marked since `begin`, as deltas in seconds.
pub fn splits(begin: u64) -> Splits {
    let mut out = NO_SPLITS;
    MARKS.with(|m| {
        let m = m.borrow();
        let mut previous = begin;
        for (slot, (stage, at)) in out.iter_mut().zip(&m.1[..m.0]) {
            *slot = (stage, at.saturating_sub(previous) as f64 / 1e9);
            previous = *at;
        }
    });
    out
}
/// The splits since `begin` as `stage:ms` deltas; empty when tracing is off.
pub fn take_splits(begin: u64) -> String {
    if !frame_trace() {
        return String::new();
    }
    splits(begin)
        .iter()
        .filter(|(stage, _)| !stage.is_empty())
        .map(|(stage, s)| format!("{stage}:{:.3}", s * 1000.))
        .collect::<Vec<_>>()
        .join(",")
}
/// One timeline line (`PANEL_TRACE`) under [`frame_trace`], with the caller's numeric fields.
pub fn trace(stage: &'static str, fields: impl FnOnce() -> String) {
    if frame_trace() {
        println!(
            "PANEL_TRACE stage={stage} monotonic_ns={} thread={:?} {}",
            monotonic_ns(),
            std::thread::current().id(),
            fields()
        );
    }
}
/// The leading identifier of a `Debug` rendering (an enum variant's name) without
/// formatting the rest of the value.
pub fn variant_name(value: &dyn std::fmt::Debug) -> String {
    struct Head(String);
    impl std::fmt::Write for Head {
        fn write_str(&mut self, s: &str) -> std::fmt::Result {
            let end = s
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(s.len());
            self.0.push_str(&s[..end]);
            if end < s.len() {
                Err(std::fmt::Error)
            } else {
                Ok(())
            }
        }
    }
    let mut head = Head(String::new());
    let _ = std::fmt::write(&mut head, format_args!("{value:?}"));
    head.0
}
#[cfg(test)]
mod tests {
    use super::{BUSY_LIVE_NS, Phase, busy_prints, schedstat_wait, take_phases, thread_cpu_ns};
    #[test]
    fn a_schedstat_line_gives_its_run_queue_wait() {
        assert_eq!(schedstat_wait(b"5821000 1250000 42\n"), Some(1_250_000));
        assert_eq!(schedstat_wait(b""), None);
    }
    #[test]
    fn phases_add_thread_cpu_to_their_slot_and_reset_when_taken() {
        take_phases();
        let start = thread_cpu_ns();
        {
            let _layout = Phase::new("layout");
            std::hint::black_box((0..200_000u64).sum::<u64>());
        }
        let spent = thread_cpu_ns() - start;
        let phases = take_phases();
        assert!(phases[2] > 0 && phases[2] <= spent, "{phases:?} {spent}");
        assert_eq!((phases[0], phases[1], phases[3]), (0, 0, 0));
        assert_eq!(take_phases(), [0; 4]);
    }
    #[test]
    fn live_busy_lines_need_16_ms_and_are_spaced_250_ms() {
        let (mut last, ms) = (0, 1_000_000);
        assert!(busy_prints(
            false,
            BUSY_LIVE_NS,
            20 * ms,
            0,
            1000 * ms,
            &mut last
        ));
        assert!(!busy_prints(
            false,
            BUSY_LIVE_NS,
            20 * ms,
            0,
            1100 * ms,
            &mut last
        ));
        assert!(!busy_prints(
            false,
            BUSY_LIVE_NS,
            15 * ms,
            15 * ms,
            1400 * ms,
            &mut last
        ));
        assert!(busy_prints(
            false,
            BUSY_LIVE_NS,
            0,
            16 * ms,
            1250 * ms,
            &mut last
        ));
        assert!(busy_prints(true, 4 * ms, 5 * ms, 0, 1251 * ms, &mut last));
    }
    #[test]
    fn variant_name_stops_at_the_first_field() {
        #[derive(Debug)]
        #[allow(dead_code)]
        enum Event {
            Plain,
            Tuple(String),
            Fields { x: u32 },
        }
        assert_eq!(super::variant_name(&Event::Plain), "Plain");
        assert_eq!(super::variant_name(&Event::Tuple("x".repeat(9))), "Tuple");
        assert_eq!(super::variant_name(&Event::Fields { x: 1 }), "Fields");
    }
}
