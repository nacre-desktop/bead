// SPDX-License-Identifier: MIT
//! Bounded UI recovery data. Reports contain fixed codes, never source/user text.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
static SERIAL: AtomicU64 = AtomicU64::new(0);
const MAX_FILE: u64 = 32 * 1024 * 1024;
fn relative(path: &Path) -> bool {
    !path.as_os_str().is_empty() && path.components().all(|p| matches!(p, Component::Normal(_)))
}
fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err("recovery file exceeds budget".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}
fn write_json(writer: &mut impl Write, value: &impl Serialize) -> serde_json::Result<()> {
    let bytes = serde_json::to_vec(value)?;
    writer.write_all(&bytes).map_err(serde_json::Error::io)?;
    Ok(())
}
fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let parent = path.parent().ok_or("recovery parent missing")?;
    std::fs::create_dir_all(parent)?;
    let meta = std::fs::symlink_metadata(parent)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err("recovery parent must be directory".into());
    }
    std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    let temporary = parent.join(format!(
        ".ui-{}-{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        write_json(&mut file, value)?;
        file.flush()?;
        if file.metadata()?.len() > MAX_FILE {
            return Err("encoded recovery exceeds budget".into());
        }
        file.sync_all()?;
        std::fs::rename(&temporary, path)?;
        std::fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(temporary);
    }
    result
}
fn existing_private_bundle_matches(path: &Path, value: &Bundle) -> bool {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let Some(parent) = path.parent() else {
        return false;
    };
    let (Ok(parent_meta), Ok(file_meta)) = (
        std::fs::symlink_metadata(parent),
        std::fs::symlink_metadata(path),
    ) else {
        return false;
    };
    // SAFETY: geteuid has no preconditions and does not access memory.
    let euid = unsafe { libc::geteuid() };
    if !parent_meta.is_dir()
        || parent_meta.file_type().is_symlink()
        || parent_meta.uid() != euid
        || parent_meta.permissions().mode() & 0o7777 != 0o700
        || !file_meta.is_file()
        || file_meta.file_type().is_symlink()
        || file_meta.uid() != euid
        || file_meta.permissions().mode() & 0o7777 != 0o600
    {
        return false;
    }
    Bundle::load(path).is_ok_and(|saved| saved == *value)
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub version: u32,
    pub entry: PathBuf,
    pub palette: Vec<u8>,
    pub files: BTreeMap<PathBuf, Vec<u8>>,
}
impl Bundle {
    pub fn validate(&self) -> Result<()> {
        if self.version != 1
            || !relative(&self.entry)
            || !self.files.contains_key(&self.entry)
            || self.files.len() > 512
            || self.palette.len() > 1024 * 1024
            || self.files.iter().any(|(p, b)| {
                !relative(p)
                    || p == Path::new(".bead-recovery-palette.json")
                    || b.len() > 2 * 1024 * 1024
            })
            || self.files.values().map(Vec::len).sum::<usize>() + self.palette.len()
                > 8 * 1024 * 1024
        {
            return Err("invalid or oversized recovery bundle".into());
        }
        Ok(())
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        self.validate()?;
        if existing_private_bundle_matches(path, self) {
            // A prior rename may have succeeded before its directory sync failed.
            // Reaffirm durability on retries without rewriting identical data.
            std::fs::File::open(path)?.sync_all()?;
            std::fs::File::open(path.parent().ok_or("recovery parent missing")?)?.sync_all()?;
            return Ok(());
        }
        write(path, self)
    }
    pub fn load(path: &Path) -> Result<Self> {
        let value: Self = read(path)?;
        value.validate()?;
        Ok(value)
    }
    pub fn restore(&self, parent: &Path) -> Result<Restored> {
        use std::os::unix::fs::DirBuilderExt;
        self.validate()?;
        // Reap only this cache's dead-process restore directories, never live owners.
        use std::os::unix::fs::MetadataExt;
        for item in std::fs::read_dir(parent)? {
            let item = item?;
            let name = item.file_name();
            let Some(name) = name.to_str() else {
                continue;
            };
            let Some((pid, serial)) = name
                .strip_prefix(".restored-")
                .and_then(|n| n.split_once('-'))
            else {
                continue;
            };
            let (Ok(pid), Ok(_)) = (pid.parse::<i32>(), serial.parse::<u64>()) else {
                continue;
            };
            let meta = std::fs::symlink_metadata(item.path())?;
            // SAFETY: signal zero probes liveness without delivering a signal.
            if pid > 0
                && meta.is_dir()
                && meta.uid() == unsafe { libc::geteuid() }
                && unsafe { libc::kill(pid, 0) } < 0
                && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            {
                let _ = std::fs::remove_dir_all(item.path());
            }
        }
        let path = parent.join(format!(
            ".restored-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        let mut restored = Restored { path };
        restored.path = restored.path.canonicalize()?;
        for (name, bytes) in self.files.iter().chain(std::iter::once((
            &PathBuf::from(".bead-recovery-palette.json"),
            &self.palette,
        ))) {
            let target = restored.path.join(name);
            std::fs::create_dir_all(target.parent().ok_or("bundle parent missing")?)?;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(target)?;
            file.write_all(bytes)?;
        }
        Ok(restored)
    }
}
pub struct Restored {
    pub path: PathBuf,
}
impl Drop for Restored {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    version: u32,
    failures: Vec<u64>,
    running: Option<u64>,
}
pub struct Run {
    path: PathBuf,
    history: History,
    pub safe_mode: bool,
    lock: std::fs::File,
    finished: bool,
}
impl Run {
    pub fn begin(path: PathBuf, now_ms: u64) -> Result<Self> {
        use std::os::fd::AsRawFd;
        let parent = path.parent().ok_or("crash history parent missing")?;
        std::fs::create_dir_all(parent)?;
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path.with_extension("lock"))?;
        // SAFETY: a live owned descriptor, nonblocking exclusive process lock.
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("UI crash history already owned".into());
        }
        let mut history = match read::<History>(&path) {
            Ok(h) if h.version == 1 && h.failures.len() <= 3 => h,
            Ok(_) => return Err("invalid crash history".into()),
            Err(e) if !path.exists() => {
                let _ = e;
                History {
                    version: 1,
                    ..Default::default()
                }
            }
            Err(e) => return Err(e),
        };
        if let Some(started) = history.running.take() {
            history.failures.push(started);
        }
        history
            .failures
            .retain(|t| now_ms.saturating_sub(*t) <= 120_000);
        if history.failures.len() > 3 {
            history.failures.drain(..history.failures.len() - 3);
        }
        let safe_mode = history.failures.len() >= 3;
        history.running = Some(now_ms);
        write(&path, &history)?;
        Ok(Self {
            path,
            history,
            safe_mode,
            lock,
            finished: false,
        })
    }
    pub fn finish(&mut self) -> Result<()> {
        use std::os::fd::AsRawFd;
        if self.finished {
            return Ok(());
        }
        self.history.running = None;
        write(&self.path, &self.history)?;
        // SAFETY: release only this run's descriptor lock after its durable clean marker.
        if unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_UN) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        self.finished = true;
        Ok(())
    }
}
impl Drop for Run {
    // A fork()ed child holds a dup of the descriptor until it execs, so closing it is not
    // enough to release the lock: unlock explicitly.
    fn drop(&mut self) {
        use std::os::fd::AsRawFd;
        // SAFETY: a live owned descriptor; releases only this run's lock.
        unsafe { libc::flock(self.lock.as_raw_fd(), libc::LOCK_UN) };
    }
}
/// Pure deadline policy, also used by deterministic headless replay tests.
pub fn stalled(last_ns: u64, now_ns: u64, limit_ns: u64) -> bool {
    now_ns.saturating_sub(last_ns) > limit_ns
}
/// Aborts the process when one main-loop wake runs longer than the limit. The loop calls
/// `idle()` right before it blocks waiting for events and `active()` right after (B0514):
/// while it waits this thread sleeps with no timeout, so an idle process wakes neither thread.
/// The thread that starts it is the one watched: while that thread is blocked in IO (state D)
/// the abort waits, up to 20 limits (B0621).
pub struct Watchdog {
    shared: Arc<Shared>,
    origin: Instant,
    thread: Option<std::thread::JoinHandle<()>>,
}
#[derive(Default)]
struct Shared {
    heartbeat: AtomicU64,
    idle: AtomicBool,
    /// The thread waits with no timeout; the next `active()` wakes it.
    parked: AtomicBool,
    /// Watchdog thread loop iterations (tests count them).
    wakes: AtomicU64,
    /// `main_loop_io_wait` lines logged (tests count them).
    io_waits: AtomicU64,
    /// Tests: the watched thread's state letter in place of /proc's; 0 reads /proc.
    #[cfg(test)]
    fake_state: std::sync::atomic::AtomicU8,
    stop: Mutex<bool>,
    wake: Condvar,
}
impl Shared {
    fn state(&self, tid: libc::pid_t) -> Option<u8> {
        #[cfg(test)]
        if let state @ 1.. = self.fake_state.load(Ordering::SeqCst) {
            return Some(state);
        }
        std::fs::read(format!("/proc/self/task/{tid}/stat"))
            .ok()
            .and_then(|stat| stat_state(&stat))
    }
}
/// Field 3 of a /proc stat line, the state letter. The comm before it is parenthesised and may
/// hold spaces and ')', so it is read after the last ')'.
fn stat_state(stat: &[u8]) -> Option<u8> {
    let comm_end = stat.iter().rposition(|&b| b == b')')?;
    stat.get(comm_end + 2).copied()
}
impl Watchdog {
    pub fn start(timeout: Duration) -> std::io::Result<Self> {
        if timeout.is_zero() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "zero watchdog timeout",
            ));
        }
        // Core images could contain private UI/source data. Preserve the hard limit.
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: valid initialized limit pointer; affects only this UI process.
        if unsafe { libc::getrlimit(libc::RLIMIT_CORE, &mut limit) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        limit.rlim_cur = 0;
        if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
        Self::spawn(timeout, || std::process::abort())
    }
    fn spawn(timeout: Duration, abort: impl FnOnce() + Send + 'static) -> std::io::Result<Self> {
        let origin = Instant::now();
        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        let limit = timeout.as_nanos().min(u64::MAX as u128) as u64;
        // The watched thread: the runtime starts the watchdog on the loop's own thread.
        // SAFETY: gettid has no preconditions.
        let tid = unsafe { libc::gettid() };
        let thread = std::thread::Builder::new()
            .name("bead-ui-watchdog".into())
            .spawn(move || {
                let Ok(mut lock) = s.stop.lock() else {
                    return;
                };
                // After a park it watches one limit before it may park again, so a loop that
                // idles between busy frames wakes it at most once per limit, not every frame.
                let mut woken = false;
                // The stalled beat and when its thread was last seen in an IO wait.
                let mut io: Option<(u64, u64)> = None;
                while !*lock {
                    s.wakes.fetch_add(1, Ordering::Relaxed);
                    let idle = s.idle.load(Ordering::SeqCst);
                    if idle && !woken {
                        s.parked.store(true, Ordering::SeqCst);
                        // Re-read after `parked` is published: an `active()` in between notifies.
                        if s.idle.load(Ordering::SeqCst) {
                            let Ok(next) = s.wake.wait(lock) else {
                                return;
                            };
                            lock = next;
                        }
                        woken = true;
                        continue;
                    }
                    woken = false;
                    let now = origin.elapsed().as_nanos().min(u64::MAX as u128) as u64;
                    let last = s.heartbeat.load(Ordering::Relaxed);
                    let stall = now.saturating_sub(last);
                    let mut wait = limit.saturating_sub(stall);
                    if !idle && stalled(last, now, limit) {
                        // B0621: a thread blocked in IO (state D, as on a frozen filesystem) is not
                        // hung. Re-checked every limit/6, it is waited on until it has been out of D
                        // for a limit or the stall reaches 20 limits (1 s and 120 s at 6 s).
                        let state = s.state(tid);
                        let in_io = state == Some(b'D');
                        let seen = io.filter(|&(beat, _)| beat == last).map(|(_, at)| at);
                        if in_io && seen.is_none() {
                            crate::profile::eline(format_args!(
                                "WATCHDOG code=main_loop_io_wait stalled_ms={} monotonic_ns={}",
                                stall / 1_000_000,
                                crate::profile::monotonic_ns()
                            ));
                            s.io_waits.fetch_add(1, Ordering::Relaxed);
                        }
                        // The out-of-D window restarts at each sighting of D.
                        let seen = if in_io { Some(now) } else { seen };
                        io = seen.map(|at| (last, at));
                        let cap = limit.saturating_mul(20);
                        let Some(at) = seen.filter(|&at| {
                            state.is_some() && !stalled(at, now, limit) && !stalled(last, now, cap)
                        }) else {
                            eprintln!(
                                "WATCHDOG code=main_loop_timeout stalled_ms={} monotonic_ns={}",
                                stall / 1_000_000,
                                crate::profile::monotonic_ns()
                            );
                            abort();
                            return;
                        };
                        wait = (limit / 6).min(limit - (now - at)).min(cap - stall);
                    }
                    match s.wake.wait_timeout(lock, Duration::from_nanos(wait.max(1))) {
                        Ok((next, _)) => lock = next,
                        Err(_) => return,
                    }
                }
            })?;
        Ok(Self {
            shared,
            origin,
            thread: Some(thread),
        })
    }
    pub fn beat(&self) {
        self.shared.heartbeat.store(
            self.origin.elapsed().as_nanos().min(u64::MAX as u128) as u64,
            Ordering::Relaxed,
        );
    }
    /// The loop is about to block waiting for events: no wait, however long, is a stall.
    pub fn idle(&self) {
        self.shared.idle.store(true, Ordering::SeqCst);
    }
    /// The loop woke: its handlers must finish within the limit.
    pub fn active(&self) {
        self.beat();
        self.shared.idle.store(false, Ordering::SeqCst);
        if self.shared.parked.swap(false, Ordering::SeqCst) {
            // Under the lock, so the notify cannot fall between the thread's re-read and its wait.
            let _stop = self.shared.stop.lock();
            self.shared.wake.notify_one();
        }
    }
}
impl Drop for Watchdog {
    fn drop(&mut self) {
        if let Ok(mut stopped) = self.shared.stop.lock() {
            *stopped = true;
            self.shared.wake.notify_one();
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Bundle, Run, Shared, Watchdog, stat_state, write_json};
    use std::io::{self, Write};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering::*},
    };
    use std::time::{Duration, Instant};

    fn watchdog(limit_ms: u64) -> (Watchdog, Arc<AtomicBool>) {
        let aborted = Arc::new(AtomicBool::new(false));
        let flag = aborted.clone();
        let watch = Watchdog::spawn(Duration::from_millis(limit_ms), move || {
            flag.store(true, SeqCst)
        });
        (watch.unwrap(), aborted)
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(5), "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn watchdog_sleeps_while_the_loop_waits_and_aborts_a_stalled_handler() {
        let (watch, aborted) = watchdog(100);
        watch.idle();
        until("never parked", || watch.shared.parked.load(SeqCst));
        let wakes = watch.shared.wakes.load(SeqCst);
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(watch.shared.wakes.load(SeqCst), wakes, "woke while idle");
        assert!(!aborted.load(SeqCst), "aborted while idle");
        // A handler starts and blocks past the limit.
        let stalled = Instant::now();
        watch.active();
        until("a stalled handler did not abort", || aborted.load(SeqCst));
        assert!(stalled.elapsed() >= Duration::from_millis(100));
    }

    #[test]
    fn watchdog_wakes_once_for_a_busy_loop() {
        let (watch, aborted) = watchdog(2000);
        watch.idle();
        until("never parked", || watch.shared.parked.load(SeqCst));
        let wakes = watch.shared.wakes.load(SeqCst);
        for _ in 0..1000 {
            watch.active();
            watch.idle();
        }
        std::thread::sleep(Duration::from_millis(100));
        assert!(watch.shared.wakes.load(SeqCst) - wakes <= 1);
        assert!(!aborted.load(SeqCst));
    }

    #[test]
    fn watchdog_waits_out_an_io_wait_and_logs_it_once() {
        let (watch, aborted) = watchdog(50);
        watch.shared.fake_state.store(b'D', SeqCst);
        // Eight limits, short of the cap of 20.
        std::thread::sleep(Duration::from_millis(400));
        assert!(!aborted.load(SeqCst), "aborted a stall in an IO wait");
        assert_eq!(watch.shared.io_waits.load(SeqCst), 1, "io wait lines");
    }

    #[test]
    fn watchdog_aborts_a_busy_stall_at_the_limit() {
        let (watch, aborted) = watchdog(50);
        watch.shared.fake_state.store(b'R', SeqCst);
        let start = Instant::now();
        until("a busy stall did not abort", || aborted.load(SeqCst));
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "{:?}",
            start.elapsed()
        );
        assert_eq!(watch.shared.io_waits.load(SeqCst), 0);
    }

    #[test]
    fn watchdog_aborts_a_limit_after_the_io_wait_ends() {
        let (watch, aborted) = watchdog(50);
        let start = Instant::now();
        watch.shared.fake_state.store(b'D', SeqCst);
        until("never logged the IO wait", || {
            watch.shared.io_waits.load(SeqCst) == 1
        });
        watch.shared.fake_state.store(b'R', SeqCst);
        until("leaving the IO wait did not abort", || aborted.load(SeqCst));
        // A limit after the thread left D, long before the cap (20 limits, 1 s).
        let at = start.elapsed();
        assert!(
            at < Duration::from_millis(600),
            "aborted at {at:?}, not a limit after D"
        );
    }

    #[test]
    fn watchdog_aborts_an_io_wait_at_the_cap() {
        let (watch, aborted) = watchdog(50);
        let start = Instant::now();
        watch.shared.fake_state.store(b'D', SeqCst);
        until("an IO wait up to the cap did not abort", || {
            aborted.load(SeqCst)
        });
        let at = start.elapsed();
        assert!(
            at >= Duration::from_millis(950),
            "aborted at {at:?}, before the cap"
        );
        assert_eq!(watch.shared.io_waits.load(SeqCst), 1);
    }

    #[test]
    fn watchdog_beat_ends_an_io_wait_and_the_next_stall_starts_fresh() {
        let (watch, aborted) = watchdog(50);
        watch.shared.fake_state.store(b'D', SeqCst);
        std::thread::sleep(Duration::from_millis(700));
        watch.beat();
        // Past the first stall's cap (1 s), short of the second's.
        std::thread::sleep(Duration::from_millis(700));
        assert!(!aborted.load(SeqCst), "the beat did not restart the cap");
        assert_eq!(
            watch.shared.io_waits.load(SeqCst),
            2,
            "the next stall was not logged"
        );
    }

    #[test]
    fn watchdog_reads_the_state_after_the_last_parenthesis() {
        // SAFETY: gettid has no preconditions.
        let tid = unsafe { libc::gettid() };
        // A thread reading its own stat is running; a thread that is gone reads as None.
        assert_eq!(Shared::default().state(tid), Some(b'R'));
        assert_eq!(Shared::default().state(-1), None);
        let stat = b"4242 (a) b (c)) D 1 4242 4242 0 -1 4194560 0 0";
        assert_eq!(stat_state(stat), Some(b'D'), "a comm with spaces and ')'");
    }

    #[test]
    fn watchdog_hooks_keep_calloop_timers_on_time() {
        use calloop::{
            EventLoop, EventSource,
            timer::{TimeoutAction, Timer},
        };
        // The runtime's hook source: idle right before calloop's poll, active right after it.
        struct Hooks(Arc<Watchdog>);
        impl EventSource for Hooks {
            type Event = ();
            type Metadata = ();
            type Ret = ();
            type Error = std::convert::Infallible;
            const NEEDS_EXTRA_LIFECYCLE_EVENTS: bool = true;
            fn process_events<F>(
                &mut self,
                _: calloop::Readiness,
                _: calloop::Token,
                _: F,
            ) -> Result<calloop::PostAction, Self::Error>
            where
                F: FnMut(Self::Event, &mut Self::Metadata) -> Self::Ret,
            {
                Ok(calloop::PostAction::Continue)
            }
            fn register(
                &mut self,
                _: &mut calloop::Poll,
                _: &mut calloop::TokenFactory,
            ) -> calloop::Result<()> {
                Ok(())
            }
            fn reregister(
                &mut self,
                _: &mut calloop::Poll,
                _: &mut calloop::TokenFactory,
            ) -> calloop::Result<()> {
                Ok(())
            }
            fn unregister(&mut self, _: &mut calloop::Poll) -> calloop::Result<()> {
                Ok(())
            }
            fn before_sleep(
                &mut self,
            ) -> calloop::Result<Option<(calloop::Readiness, calloop::Token)>> {
                self.0.idle();
                Ok(None)
            }
            fn before_handle_events(&mut self, _: calloop::EventIterator<'_>) {
                self.0.active();
            }
        }
        let watch = Arc::new(watchdog(1000).0);
        let mut loop_ = EventLoop::<Option<(Duration, bool)>>::try_new().unwrap();
        loop_
            .handle()
            .insert_source(Hooks(watch.clone()), |_, _, _| {})
            .unwrap();
        let start = Instant::now();
        let seen = watch.clone();
        loop_
            .handle()
            .insert_source(
                Timer::from_duration(Duration::from_millis(80)),
                move |_, _, fired| {
                    *fired = Some((start.elapsed(), seen.shared.idle.load(SeqCst)));
                    TimeoutAction::Drop
                },
            )
            .unwrap();
        let mut fired = None;
        // No dispatch timeout, as in the runtime: calloop's own poll wakes for the timer.
        loop_.dispatch(None, &mut fired).unwrap();
        let (at, idle) = fired.expect("the timer fired in the first wake");
        assert!(
            at >= Duration::from_millis(80) && at < Duration::from_millis(400),
            "{at:?}"
        );
        assert!(
            !idle,
            "the timer's handler ran while the watchdog counted the loop idle"
        );
    }

    struct CountingWriter {
        writes: usize,
        bytes: usize,
        fail_write: bool,
    }

    impl Write for CountingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.writes += 1;
            if self.fail_write {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "write failed"));
            }
            self.bytes += bytes.len();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn dropping_a_run_releases_the_lock_even_while_the_descriptor_is_duplicated() {
        let dir = std::env::temp_dir().join(format!("bead-run-drop-{}", std::process::id()));
        let path = dir.join("health.json");
        for now in 0..50 {
            let run = Run::begin(path.clone(), now).unwrap();
            let child_copy = run.lock.try_clone().unwrap(); // what a forked child holds
            assert!(Run::begin(path.clone(), now).is_err());
            drop(run);
            let again = Run::begin(path.clone(), now).unwrap();
            drop((again, child_copy));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn recovery_json_writer_reduces_write_calls_independent_of_size() {
        for size in [1024, 128 * 1024] {
            let bundle = Bundle {
                version: 1,
                entry: "main.luau".into(),
                palette: vec![b'p'; 128],
                files: [
                    ("main.luau".into(), vec![b'x'; size]),
                    ("behavior.luau".into(), vec![b'y'; 128]),
                ]
                .into(),
            };
            let mut old = CountingWriter {
                writes: 0,
                bytes: 0,
                fail_write: false,
            };
            serde_json::to_writer(&mut old, &bundle).unwrap();
            let old_writes = old.writes;
            let mut buffered = CountingWriter {
                writes: 0,
                bytes: 0,
                fail_write: false,
            };
            write_json(&mut buffered, &bundle).unwrap();
            assert_eq!(buffered.writes, 1);
            assert_eq!(buffered.bytes, old.bytes);
            eprintln!(
                "recovery writer bytes={} old_write_calls={} buffered_write_calls={}",
                buffered.bytes, old_writes, buffered.writes
            );
        }
    }

    #[test]
    fn json_writer_preserves_data_write_error_kind() {
        let mut writer = CountingWriter {
            writes: 0,
            bytes: 0,
            fail_write: true,
        };
        let error = write_json(&mut writer, &vec![1, 2, 3]).unwrap_err();
        assert!(error.is_io());
        assert_eq!(error.io_error_kind(), Some(io::ErrorKind::BrokenPipe));
    }
}
