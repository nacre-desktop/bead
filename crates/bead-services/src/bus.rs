// SPDX-License-Identifier: MIT
use crate::{
    Action, Battery, Bluetooth, MenuEntry, Network, Session, TrayItem,
    runtime::{Command, Shared},
};
use futures_util::StreamExt;
use std::{
    collections::HashMap,
    future::Future,
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use system_tray::{
    client::Client,
    menu::{MenuItem, MenuType, ToggleState},
};
use tokio::sync::mpsc;
use zbus::{
    Connection, MessageStream, Proxy,
    zvariant::{OwnedObjectPath, OwnedValue},
};
type Properties = HashMap<String, OwnedValue>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Properties>>;

pub fn run(shared: Arc<Shared>, mut receiver: mpsc::Receiver<Command>, tray_watcher: bool) {
    super::runtime::block_worker_signals();
    let mut retry = crate::runtime::Retry::new();
    while !shared.stop.load(Ordering::SeqCst) {
        let started = Instant::now();
        // A bus disconnect ends this executor, cancelling the tray client's owned
        // signal tasks before a replacement connection starts.
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                eprintln!("SERVICE_BUS runtime unavailable: {error}");
                break;
            }
        };
        let result = runtime.block_on(connect(&shared, &mut receiver, tray_watcher));
        drop(runtime);
        let error = match result {
            Ok(()) => break,
            Err(error) => error.to_string(),
        };
        // A connection that stayed up for a while was live: pace its loss from the start.
        if started.elapsed() >= crate::runtime::Retry::CAP {
            retry = crate::runtime::Retry::new();
        }
        let (delay, log) = retry.next(Some(error));
        if let Some(error) = log {
            eprintln!("SERVICE_BUS disconnected: {error} (retrying with backoff)");
        }
        shared.change(|s| {
            s.battery = Battery::default();
            s.session = Session::default();
            s.network = Network::default();
            s.bluetooth = Bluetooth::default();
            s.tray.clear();
        });
        while let Ok(command) = receiver.try_recv() {
            match command {
                Command::Stop => return,
                Command::Tasks(reply) => {
                    let _ = reply.send((0, 0));
                }
                Command::Action(_, reply) => {
                    let _ = reply.send(Err("D-Bus disconnected".into()));
                }
            }
        }
        shared.wait_retry(delay);
    }
}
/// The system bus, or `DBUS_SYSTEM_BUS_ADDRESS` when set.
pub(crate) fn system_bus() -> zbus::Result<zbus::connection::Builder<'static>> {
    match std::env::var("DBUS_SYSTEM_BUS_ADDRESS") {
        Ok(address) => zbus::connection::Builder::address(address.as_str()),
        Err(_) => zbus::connection::Builder::system(),
    }
}
pub(crate) fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
}
/// Every method call on a service's own connection gives up after this, as the desktop worker's
/// actions do: zbus has no default bound, so a peer that keeps its name but stops answering (a
/// player stopped with Ctrl+Z) would block an action or the worker's refresh for good. It bounds
/// `call`/`call_method` only, not the connection's handshake nor zbus's property cache (whose
/// `GetAll` skips it: read properties with a call) nor `call_with_flags` (`call_slow`).
const METHOD_TIMEOUT: Duration = Duration::from_secs(2);
/// A call a peer answers only once a device or a polkit prompt has, past `METHOD_TIMEOUT`:
/// `call_with_flags` skips the connection's bound, so it gets `bound` instead. The reply is
/// checked as `R`, then dropped.
pub(crate) async fn call_slow<B, R>(
    proxy: &Proxy<'_>,
    method: &str,
    body: &B,
    bound: Duration,
) -> Result<(), String>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
{
    let call = proxy.call_with_flags::<_, _, R>(method, Default::default(), body);
    tokio::time::timeout(bound, call)
        .await
        .map_err(|_| format!("{method} timed out"))?
        .map(drop)
        .map_err(|e| e.to_string())
}
/// Build a connection on a fresh runtime and hand both back: zbus's reader task lives on the
/// runtime that built the connection, so the worker must keep driving it (`spawn_worker`).
pub(crate) fn connect_blocking(
    bus: zbus::Result<zbus::connection::Builder<'static>>,
) -> Option<(tokio::runtime::Runtime, Connection)> {
    let runtime = runtime().ok()?;
    let connection = runtime
        .block_on(bus.ok()?.method_timeout(METHOD_TIMEOUT).build())
        .ok()?;
    Some((runtime, connection))
}
/// Drive `run` on a worker thread until `stopped` is notified; a failed `run` publishes `reset`
/// and retries shortly. `runtime` is the one from `connect_blocking` when the service made its
/// own connection.
pub(crate) fn spawn_worker<S, F>(
    runtime: Option<tokio::runtime::Runtime>,
    shared: Arc<S>,
    stopped: fn(&S) -> &tokio::sync::Notify,
    reset: fn(&S),
    run: impl Fn(Arc<S>) -> F + Send + 'static,
) -> std::thread::JoinHandle<()>
where
    S: Send + Sync + 'static,
    F: Future<Output = zbus::Result<()>>,
{
    std::thread::Builder::new()
        .name("bead-svc-bus".into())
        .spawn(move || {
            let Some(rt) = runtime.or_else(|| self::runtime().ok()) else {
                return;
            };
            rt.block_on(async {
                loop {
                    tokio::select! {
                        _ = stopped(&shared).notified() => break,
                        result = run(shared.clone()) => if result.is_ok() { break },
                    }
                    reset(&shared);
                    tokio::select! {
                        _ = stopped(&shared).notified() => break,
                        _ = tokio::time::sleep(Duration::from_millis(200)) => {},
                    }
                }
            });
        })
        .expect("spawn bead-svc-bus")
}
type Callback<T> = Arc<dyn Fn(Arc<T>) + Send + Sync>;
/// A service snapshot whose `revision` [`Snapshots::change`] bumps.
pub(crate) trait Revision: Clone + Default + PartialEq {
    fn revision(&mut self) -> &mut u64;
}
/// The latest snapshot of one event service and its subscribers.
pub(crate) struct Snapshots<T> {
    current: std::sync::Mutex<Arc<T>>,
    callbacks: std::sync::Mutex<std::collections::BTreeMap<u64, Callback<T>>>,
    next: std::sync::atomic::AtomicU64,
}
impl<T: Revision> Snapshots<T> {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            current: Default::default(),
            callbacks: Default::default(),
            next: 1.into(),
        })
    }
    pub(crate) fn get(&self) -> Arc<T> {
        self.current
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// Apply `update`; if anything but the revision changed, bump it and notify subscribers.
    pub(crate) fn change(&self, update: impl FnOnce(&mut T)) {
        let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        let mut next = (**current).clone();
        let revision = *next.revision();
        update(&mut next);
        *next.revision() = revision;
        if next == **current {
            return;
        }
        *next.revision() = revision.saturating_add(1);
        let next = Arc::new(next);
        *current = next.clone();
        drop(current);
        let callbacks = self
            .callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect::<Vec<_>>();
        callbacks.into_iter().for_each(|cb| cb(next.clone()));
    }
    /// Register `callback` and call it once with the current snapshot.
    pub(crate) fn subscribe(
        self: &Arc<Self>,
        callback: impl Fn(Arc<T>) + Send + Sync + 'static,
    ) -> Subscription<T> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let callback: Callback<T> = Arc::new(callback);
        self.callbacks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, callback.clone());
        callback(self.get());
        Subscription {
            snapshots: Arc::downgrade(self),
            id,
        }
    }
}
/// Keeps a service callback registered until dropped.
pub struct Subscription<T> {
    snapshots: std::sync::Weak<Snapshots<T>>,
    id: u64,
}
impl<T> Drop for Subscription<T> {
    fn drop(&mut self) {
        if let Some(s) = self.snapshots.upgrade() {
            s.callbacks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.id);
        }
    }
}
async fn connect(
    shared: &Arc<Shared>,
    receiver: &mut mpsc::Receiver<Command>,
    tray_watcher: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let system = system_bus()?.build().await?;
    let session = Connection::session().await?;
    let _tray_watcher = tray_watcher.then(|| crate::tray_watcher::spawn(session.clone()));
    let rules = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .build();
    let mut signals = MessageStream::for_match_rule(rules, &system, Some(64)).await?;
    let tray = Client::new().await?;
    let tray_actions = session;
    let mut tray_events = tray.subscribe();
    refresh_sensors(shared, &system).await;
    refresh_lock(shared, &system).await;
    refresh_tray(shared, &tray);
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        tokio::select! {
            command=receiver.recv()=>match command {
                Some(Command::Stop)|None=>return Ok(()),
                Some(Command::Tasks(reply))=>{ let retained=tray.retained_watcher_tasks().await.unwrap_or(0); let _=reply.send((tokio::runtime::Handle::current().metrics().num_alive_tasks(),retained)); },
                Some(Command::Action(action,reply))=>{
                    let result=tokio::time::timeout(Duration::from_secs(2),tray_action(shared, &tray, &tray_actions, action)).await.map_err(|_|"D-Bus action timeout".to_string()).and_then(|r|r);
                    let _=reply.send(result);
                }
            },
            _=tray_actions.closed()=>return Err("session bus EOF".into()),
            event=tray_events.recv()=>{
                match event {Ok(_)|Err(tokio::sync::broadcast::error::RecvError::Lagged(_))=>refresh_tray(shared,&tray), Err(error)=>return Err(error.into())}
            },
            message=signals.next()=>{
                let message=message.ok_or("system bus EOF")??;
                let header=message.header();
                let interface=header.interface().map(|s|s.as_str()).unwrap_or("");
                let path=header.path().map(|s|s.as_str()).unwrap_or("");
                let owner_change=interface=="org.freedesktop.DBus" && header.member().is_some_and(|s|s.as_str()=="NameOwnerChanged") && message.body().deserialize::<(String,String,String)>().is_ok_and(|(name,_,_)|["org.freedesktop.UPower","org.freedesktop.NetworkManager","org.bluez"].contains(&name.as_str()));
                if path.starts_with("/org/freedesktop/login1") {
                    if header.member().is_some_and(|s| s.as_str() == "PrepareForSleep")
                        && let Ok(sleeping) = message.body().deserialize::<bool>()
                    {
                        shared.change(|s| s.session.sleeping = sleeping);
                        // Linux: resume cancels the clock worker's realtime timer. Elsewhere its
                        // wait is monotonic, which stops while the machine is suspended.
                        if !sleeping && cfg!(not(target_os = "linux")) {
                            shared.change(update_clock);
                        }
                    }
                    refresh_lock(shared, &system).await;
                }
                // Linux: the clock worker watches /etc/localtime itself.
                if cfg!(not(target_os = "linux"))
                    && (path == "/org/freedesktop/timedate1"
                        || (interface == "org.freedesktop.DBus"
                            && header.member().is_some_and(|s| s.as_str() == "NameOwnerChanged")
                            && message.body().deserialize::<(String, String, String)>().is_ok_and(
                                |(name, _, _)| name == "org.freedesktop.timedate1",
                            )))
                {
                    shared.change(update_clock);
                }
                if owner_change || path.starts_with("/org/freedesktop/UPower") || path.starts_with("/org/freedesktop/NetworkManager") || path.starts_with("/org/bluez") || interface=="org.freedesktop.DBus.ObjectManager" {refresh_sensors(shared,&system).await;}
            }
        }
    }
}
/// `LockedHint` of the caller's own session (`GetSession("auto")`); unknown reads as unlocked.
async fn refresh_lock(shared: &Shared, connection: &Connection) {
    let locked = tokio::time::timeout(Duration::from_secs(1), async {
        let manager = Proxy::new(
            connection,
            "org.freedesktop.login1",
            "/org/freedesktop/login1",
            "org.freedesktop.login1.Manager",
        )
        .await?;
        let path: OwnedObjectPath = manager.call("GetSession", &("auto",)).await?;
        let session = properties(
            connection,
            "org.freedesktop.login1",
            path.as_str(),
            "org.freedesktop.login1.Session",
        )
        .await?;
        Ok::<_, zbus::Error>(boolean(&session, "LockedHint"))
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or(false);
    shared.change(|s| s.session.locked = locked);
}
/// Publish the wall clock at every minute (or, under a seconds lease, second) boundary without
/// any bus. Every wake recomputes at once: lease changes and stop, and on Linux a wall-clock step,
/// resume (both cancel the CLOCK_REALTIME timer) or a change of /etc/localtime.
pub(crate) fn run_clock(shared: Arc<Shared>) {
    super::runtime::block_worker_signals();
    // With TZ set the zone comes from the environment, not /etc/localtime.
    #[cfg(target_os = "linux")]
    let zone = std::env::var_os("TZ")
        .is_none()
        .then(|| clock_fd::watch_zone(c"/etc"))
        .flatten();
    while !shared.stop.load(Ordering::SeqCst) {
        let wall_now = SystemTime::now();
        let seconds_enabled = shared.clock_seconds_leases.load(Ordering::Acquire) > 0;
        // Every wake recomputes; `change` drops a snapshot equal to the published one.
        shared.change(update_clock);
        let guard = shared
            .clock_wait
            .0
            .lock()
            .unwrap_or_else(crate::runtime::poisoned);
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        if (shared.clock_seconds_leases.load(Ordering::Acquire) > 0) != seconds_enabled {
            continue; // a lease changed while publishing; recompute the deadline
        }
        // From the pre-publish time, so a boundary crossed while publishing is already due.
        let deadline = wall_now + next_clock_delay(wall_now, seconds_enabled);
        #[cfg(target_os = "linux")]
        if let Some(timer) = &shared.clock_timer {
            clock_fd::arm(timer, deadline);
            drop(guard);
            // The timer reports steps after arming; a backward one since `wall_now` recomputes here.
            if SystemTime::now() >= wall_now {
                clock_fd::wait(timer, zone.as_ref());
            }
            continue;
        }
        let delay = deadline
            .duration_since(SystemTime::now())
            .unwrap_or_default();
        let _ = shared.clock_wait.1.wait_timeout(guard, delay);
    }
}
/// The clock worker's Linux wait: a CLOCK_REALTIME timerfd and an inotify watch in one poll.
#[cfg(target_os = "linux")]
pub(crate) mod clock_fd {
    use std::{
        ffi::CStr,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        time::{SystemTime, UNIX_EPOCH},
    };

    unsafe extern "C" {
        fn tzset();
    }

    /// `None` (the condvar fallback) if the kernel refuses a timer.
    pub fn timer() -> Option<OwnedFd> {
        // SAFETY: plain syscall; a non-negative result is a new descriptor owned here.
        let fd = unsafe {
            libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC | libc::TFD_NONBLOCK)
        };
        // SAFETY: as above.
        (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
    }
    /// Fire at the wall-clock `deadline`, or early when the wall clock is set or the system
    /// resumes. A past deadline (`UNIX_EPOCH` wakes the worker) fires at once.
    pub fn arm(timer: &OwnedFd, deadline: SystemTime) {
        let since = deadline.duration_since(UNIX_EPOCH).unwrap_or_default();
        let value = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: since.as_secs() as libc::time_t,
                // 0 s 0 ns would disarm the timer instead.
                tv_nsec: since.subsec_nanos().max(1) as _,
            },
        };
        // SAFETY: valid descriptor and itimerspec; the previous value is not requested.
        unsafe {
            libc::timerfd_settime(
                timer.as_raw_fd(),
                libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET,
                &value,
                std::ptr::null_mut(),
            );
        }
    }
    /// Block until the timer fires or is cancelled or `zone` has events; re-read the local
    /// timezone when those events touched `localtime`.
    pub fn wait(timer: &OwnedFd, zone: Option<&OwnedFd>) {
        let mut fds = [Some(timer), zone].map(|fd| libc::pollfd {
            fd: fd.map_or(-1, AsRawFd::as_raw_fd),
            events: libc::POLLIN,
            revents: 0,
        });
        let mut expirations = 0u64;
        // SAFETY: valid pollfd array (poll ignores a negative fd) and an 8-byte read buffer.
        // The read yields an expiry count, or ECANCELED after a wall-clock step or resume;
        // either way the caller recomputes.
        unsafe {
            libc::poll(fds.as_mut_ptr(), 2, -1);
            libc::read(timer.as_raw_fd(), (&raw mut expirations).cast(), 8);
        }
        if fds[1].revents != 0 && zone.is_some_and(zone_changed) {
            // SAFETY: tzset only reloads the process timezone; localtime_r locks against it.
            unsafe { tzset() };
        }
    }
    /// Watch `dir` for `localtime` being replaced (usually a renamed new symlink), rewritten or
    /// removed. shortcut: edits to the zone file it points at are not watched (a tzdata update
    /// shows after the next zone change or restart).
    pub fn watch_zone(dir: &CStr) -> Option<OwnedFd> {
        // SAFETY: plain syscall; a non-negative result is a new descriptor owned here.
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return None;
        }
        // SAFETY: as above.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        let mask = libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MOVED_FROM
            | libc::IN_MOVED_TO
            | libc::IN_CLOSE_WRITE;
        // SAFETY: valid descriptor and NUL-terminated path.
        (unsafe { libc::inotify_add_watch(fd.as_raw_fd(), dir.as_ptr(), mask) } >= 0).then_some(fd)
    }
    /// Drain the pending events; true when one names `localtime`.
    pub fn zone_changed(zone: &OwnedFd) -> bool {
        const HEADER: usize = std::mem::size_of::<libc::inotify_event>();
        let mut buffer = [0u8; 4096];
        let mut changed = false;
        loop {
            // SAFETY: valid descriptor and buffer bounds.
            let read =
                unsafe { libc::read(zone.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
            let Ok(read @ 1..) = usize::try_from(read) else {
                return changed;
            };
            // Records are a 16-byte header (`len` at offset 12) and a NUL-terminated, padded name.
            let mut records = &buffer[..read];
            while let Some(header) = records.get(..HEADER) {
                let len = u32::from_ne_bytes([header[12], header[13], header[14], header[15]]);
                let end = HEADER + len as usize;
                let Some(name) = records.get(HEADER..end) else {
                    break;
                };
                changed |= name.starts_with(b"localtime\0");
                records = &records[end..];
            }
        }
    }
}
fn update_clock(snapshot: &mut crate::Snapshot) {
    let (text, seconds_text, date) = clock();
    snapshot.clock = text;
    snapshot.clock_seconds = seconds_text;
    snapshot.date = date;
}
fn clock() -> (String, String, Option<crate::LocalDate>) {
    clock_at(SystemTime::now())
}
fn clock_at(now: SystemTime) -> (String, String, Option<crate::LocalDate>) {
    let seconds = now
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|value| libc::time_t::try_from(value.as_secs()).ok());
    let Some(seconds) = seconds else {
        return ("--:--".into(), "--:--:--".into(), None);
    };
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: valid distinct pointers; localtime_r initializes tm on success.
    unsafe {
        if libc::localtime_r(&seconds, tm.as_mut_ptr()).is_null() {
            return ("--:--".into(), "--:--:--".into(), None);
        }
        let tm = tm.assume_init();
        (
            format!("{:02}:{:02}", tm.tm_hour, tm.tm_min),
            format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec),
            civil_date(&tm),
        )
    }
}
fn next_clock_delay(now: SystemTime, seconds_enabled: bool) -> Duration {
    let millis = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let period = if seconds_enabled { 1_000 } else { 60_000 };
    Duration::from_millis(period - millis % period)
}
fn civil_date(tm: &libc::tm) -> Option<crate::LocalDate> {
    let year = tm.tm_year.checked_add(1900)?;
    let month = tm.tm_mon.checked_add(1)?;
    if !(1..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&tm.tm_mday)
    {
        return None;
    }
    Some(crate::LocalDate {
        year: year as u16,
        month: month as u8,
        day: tm.tm_mday as u8,
    })
}

async fn properties(
    connection: &Connection,
    name: &str,
    path: &str,
    interface: &str,
) -> zbus::Result<Properties> {
    Proxy::new(connection, name, path, "org.freedesktop.DBus.Properties")
        .await?
        .call("GetAll", &(interface,))
        .await
}
fn boolean(p: &Properties, name: &str) -> bool {
    p.get(name)
        .and_then(|v| bool::try_from(v).ok())
        .unwrap_or(false)
}
fn number(p: &Properties, name: &str) -> Option<f64> {
    p.get(name).and_then(|v| f64::try_from(v).ok())
}
fn uint(p: &Properties, name: &str) -> u32 {
    p.get(name).and_then(|v| u32::try_from(v).ok()).unwrap_or(0)
}
fn text(p: &Properties, name: &str) -> String {
    p.get(name)
        .and_then(|v| <&str>::try_from(v).ok())
        .unwrap_or("")
        .into()
}
async fn refresh_sensors(shared: &Shared, connection: &Connection) {
    let battery = tokio::time::timeout(Duration::from_secs(1), async {
        let proxy = Proxy::new(
            connection,
            "org.freedesktop.UPower",
            "/org/freedesktop/UPower",
            "org.freedesktop.UPower",
        )
        .await?;
        let path: OwnedObjectPath = proxy.call("GetDisplayDevice", &()).await?;
        let p = properties(
            connection,
            "org.freedesktop.UPower",
            path.as_str(),
            "org.freedesktop.UPower.Device",
        )
        .await?;
        let percentage =
            number(&p, "Percentage").filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
        let on_battery = properties(
            connection,
            "org.freedesktop.UPower",
            "/org/freedesktop/UPower",
            "org.freedesktop.UPower",
        )
        .await
        .is_ok_and(|root| boolean(&root, "OnBattery"));
        Ok::<_, zbus::Error>(Battery {
            available: boolean(&p, "IsPresent") && uint(&p, "Type") == 2 && percentage.is_some(),
            percentage,
            charging: matches!(uint(&p, "State"), 1 | 4),
            on_battery,
        })
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default();
    let network = tokio::time::timeout(Duration::from_secs(1), async {
        let p = properties(
            connection,
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
        )
        .await?;
        let mut network = Network {
            available: true,
            connected: uint(&p, "State") >= 50,
            wireless_enabled: boolean(&p, "WirelessEnabled"),
            ..Default::default()
        };
        let primary = p
            .get("PrimaryConnection")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| OwnedObjectPath::try_from(v).ok())
            .map_or_else(String::new, |p| p.to_string());
        if primary != "/"
            && !primary.is_empty()
            && let Ok(active) = properties(
                connection,
                "org.freedesktop.NetworkManager",
                &primary,
                "org.freedesktop.NetworkManager.Connection.Active",
            )
            .await
        {
            network.name = text(&active, "Id");
        }
        Ok::<_, zbus::Error>(network)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default();
    let bluetooth = tokio::time::timeout(Duration::from_secs(1), async {
        let proxy = Proxy::new(
            connection,
            "org.bluez",
            "/",
            "org.freedesktop.DBus.ObjectManager",
        )
        .await?;
        let objects: Objects = proxy.call("GetManagedObjects", &()).await?;
        let mut bluetooth = Bluetooth::default();
        for interfaces in objects.values() {
            if let Some(adapter) = interfaces.get("org.bluez.Adapter1") {
                bluetooth.available = true;
                bluetooth.powered |= boolean(adapter, "Powered");
            }
            if let Some(device) = interfaces.get("org.bluez.Device1")
                && boolean(device, "Connected")
            {
                bluetooth.connected_devices.push(text(device, "Alias"));
            }
        }
        bluetooth.connected_devices.sort();
        Ok::<_, zbus::Error>(bluetooth)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .unwrap_or_default();
    shared.change(|s| {
        s.battery = battery;
        s.network = network;
        s.bluetooth = bluetooth;
    });
}
const MAX_TRAY_ITEMS: usize = 64;
const MAX_MENU_DEPTH: usize = 8;
const MAX_MENU_ENTRIES: usize = 256;
const MAX_TRAY_PIXMAP_BYTES: usize = 1024 * 1024;

fn bounded_text(value: &str, limit: usize) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .take(limit)
        .collect()
}

fn valid_pixmaps(pixmaps: Option<&Vec<system_tray::item::IconPixmap>>) -> Vec<(i32, i32, Vec<u8>)> {
    let mut total = 0usize;
    pixmaps
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let expected = usize::try_from(p.width)
                .ok()?
                .checked_mul(usize::try_from(p.height).ok()?)?
                .checked_mul(4)?;
            if p.width <= 0
                || p.height <= 0
                || p.width > 256
                || p.height > 256
                || expected != p.pixels.len()
                || total.saturating_add(expected) > MAX_TRAY_PIXMAP_BYTES
            {
                return None;
            }
            total += expected;
            Some((p.width, p.height, p.pixels.clone()))
        })
        .collect()
}

fn menu_has_clickable_leaf(entries: &[MenuItem], id: i32, ancestors_enabled: bool) -> bool {
    entries.iter().any(|entry| {
        let available = ancestors_enabled
            && entry.enabled
            && entry.visible
            && !matches!(entry.menu_type, MenuType::Separator);
        if entry.id == id {
            available && entry.submenu.is_empty()
        } else {
            menu_has_clickable_leaf(&entry.submenu, id, available)
        }
    })
}

fn menu_has_visible_enabled_submenu(
    entries: &[MenuItem],
    id: i32,
    ancestors_enabled: bool,
) -> bool {
    entries.iter().any(|entry| {
        let available = ancestors_enabled
            && entry.enabled
            && entry.visible
            && !matches!(entry.menu_type, MenuType::Separator);
        if entry.id == id {
            available && !entry.submenu.is_empty()
        } else {
            menu_has_visible_enabled_submenu(&entry.submenu, id, available)
        }
    })
}

fn menu(
    entry: &MenuItem,
    depth: usize,
    budget: &mut usize,
    parent_enabled: bool,
) -> Option<MenuEntry> {
    if depth > MAX_MENU_DEPTH || *budget == 0 {
        return None;
    }
    *budget -= 1;
    let enabled = entry.enabled && parent_enabled;
    MenuEntry {
        id: entry.id,
        label: bounded_text(entry.label.as_deref().unwrap_or_default(), 512)
            .replace("__", "\0")
            .replace('_', "")
            .replace('\0', "_"),
        enabled,
        visible: entry.visible,
        separator: matches!(entry.menu_type, MenuType::Separator),
        checked: match entry.toggle_state {
            ToggleState::On => Some(true),
            ToggleState::Off => Some(false),
            _ => None,
        },
        children: entry
            .submenu
            .iter()
            .filter_map(|child| menu(child, depth + 1, budget, enabled))
            .collect(),
    }
    .into()
}
fn refresh_tray(shared: &Shared, client: &Client) {
    let items = client.items();
    let items = items.lock().unwrap_or_else(crate::runtime::poisoned);
    let mut tray: Vec<_> = items
        .iter()
        .filter(|(_, (item, _))| item.status != system_tray::item::Status::Passive)
        .take(MAX_TRAY_ITEMS)
        .map(|(id, (item, layout))| TrayItem {
            id: bounded_text(id, 512),
            title: bounded_text(item.title.as_deref().unwrap_or_default(), 512),
            tooltip_title: bounded_text(
                item.tool_tip.as_ref().map_or("", |tip| tip.title.as_str()),
                512,
            ),
            tooltip_description: bounded_text(
                item.tool_tip
                    .as_ref()
                    .map_or("", |tip| tip.description.as_str()),
                2048,
            ),
            visible: true,
            item_is_menu: item.item_is_menu,
            has_menu: item.menu.is_some(),
            icon_name: bounded_text(
                &if matches!(item.status, system_tray::item::Status::NeedsAttention) {
                    item.attention_icon_name
                        .clone()
                        .filter(|s| !s.is_empty())
                        .or_else(|| item.icon_name.clone())
                } else {
                    item.icon_name.clone()
                }
                .unwrap_or_default(),
                512,
            ),
            icon_theme_path: bounded_text(
                item.icon_theme_path.as_deref().unwrap_or_default(),
                1024,
            ),
            icon_pixmap: if matches!(item.status, system_tray::item::Status::NeedsAttention) {
                let attention = valid_pixmaps(item.attention_icon_pixmap.as_ref());
                if attention.is_empty() {
                    valid_pixmaps(item.icon_pixmap.as_ref())
                } else {
                    attention
                }
            } else {
                valid_pixmaps(item.icon_pixmap.as_ref())
            },
            attention: matches!(item.status, system_tray::item::Status::NeedsAttention),
            menu: layout.as_ref().map_or_else(Vec::new, |m| {
                let mut budget = MAX_MENU_ENTRIES;
                m.submenus
                    .iter()
                    .filter_map(|entry| menu(entry, 0, &mut budget, true))
                    .collect()
            }),
        })
        .collect();
    tray.sort_by(|a, b| a.id.cmp(&b.id));
    drop(items);
    shared.change(|s| s.tray = tray);
}
async fn tray_action(
    shared: &Shared,
    client: &Client,
    connection: &Connection,
    action: Action,
) -> Result<(), String> {
    let (id, operation, x, y) = match action {
        Action::TrayActivate { item, x, y } => (item, "activate", x, y),
        Action::TraySecondaryActivate { item, x, y } => (item, "secondary", x, y),
        Action::TrayContextMenu { item, x, y } => (item, "context", x, y),
        Action::TrayScroll {
            item,
            delta,
            horizontal,
        } => (
            item,
            if horizontal {
                "scroll-horizontal"
            } else {
                "scroll-vertical"
            },
            delta,
            0,
        ),
        Action::TrayMenu { item, entry } => {
            let items = client.items();
            let current = items.lock().map_err(|_| "tray lock poisoned")?;
            let menu = current
                .get(&item)
                .and_then(|(_, layout)| layout.as_ref())
                .ok_or("tray item has no current menu")?;
            if !menu_has_clickable_leaf(&menu.submenus, entry, true) {
                return Err("unknown, stale, or disabled tray menu entry".into());
            }
            drop(current);
            (item, "menu", entry, 0)
        }
        Action::TrayPrepareEntry { item, entry } => {
            let items = client.items();
            let current = items.lock().map_err(|_| "tray lock poisoned")?;
            let menu = current
                .get(&item)
                .and_then(|(_, layout)| layout.as_ref())
                .ok_or("tray item has no current menu")?;
            if !menu_has_visible_enabled_submenu(&menu.submenus, entry, true) {
                return Err("unknown, stale, or disabled tray submenu".into());
            }
            drop(current);
            (item, "prepare-entry", entry, 0)
        }
        Action::TrayPrepare { item } => (item, "prepare", 0, 0),
        _ => return Err("wrong service action".into()),
    };
    if id.len() > 512 {
        return Err("tray item identity exceeds 512 bytes".into());
    }
    if operation.starts_with("scroll") && !(-120..=120).contains(&x) {
        return Err("tray scroll delta exceeds the supported range".into());
    }
    let items = client.items();
    let item_is_menu = items
        .lock()
        .map_err(|_| "tray lock poisoned")?
        .get(&id)
        .ok_or("unknown/stale tray item")?
        .0
        .item_is_menu;
    let menu_path = client
        .items()
        .lock()
        .map_err(|_| "tray lock poisoned")?
        .get(&id)
        .ok_or("unknown/stale tray item")?
        .0
        .menu
        .clone();
    if operation == "prepare" || operation == "prepare-entry" {
        let changed = client
            .about_to_show_menuitem(
                id,
                menu_path.ok_or("tray item has no menu")?,
                if operation == "prepare-entry" { x } else { 0 },
            )
            .await
            .map_err(|e| e.to_string());
        if changed.as_ref().is_ok_and(|updated| *updated) {
            refresh_tray(shared, client);
        }
        return changed.map(|_| ());
    }
    // Client::activate suppresses some method/timeout errors; use direct zbus calls so failure is observable.
    let (destination, path) = id.split_once('/').map_or(
        (id.as_str(), "/StatusNotifierItem".to_string()),
        |(name, path)| (name, format!("/{path}")),
    );
    if operation == "menu" {
        let proxy = Proxy::new(
            connection,
            destination,
            menu_path.ok_or("tray item has no menu")?,
            "com.canonical.dbusmenu",
        )
        .await
        .map_err(|e| e.to_string())?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u32;
        proxy
            .call::<_, _, ()>(
                "Event",
                &(x, "clicked", zbus::zvariant::Value::from(0i32), timestamp),
            )
            .await
            .map_err(|e| e.to_string())
    } else {
        let proxy = Proxy::new(connection, destination, path, "org.kde.StatusNotifierItem")
            .await
            .map_err(|e| e.to_string())?;
        match operation {
            "secondary" => proxy
                .call::<_, _, ()>("SecondaryActivate", &(x, y))
                .await
                .map_err(|e| e.to_string()),
            "context" => proxy
                .call::<_, _, ()>("ContextMenu", &(x, y))
                .await
                .map_err(|e| e.to_string()),
            "scroll-horizontal" => proxy
                .call::<_, _, ()>("Scroll", &(x, "horizontal"))
                .await
                .map_err(|e| e.to_string()),
            "scroll-vertical" => proxy
                .call::<_, _, ()>("Scroll", &(x, "vertical"))
                .await
                .map_err(|e| e.to_string()),
            _ if item_is_menu => proxy
                .call::<_, _, ()>("ContextMenu", &(x, y))
                .await
                .map_err(|e| e.to_string()),
            _ => proxy
                .call::<_, _, ()>("Activate", &(x, y))
                .await
                .map_err(|e| e.to_string()),
        }
    }
}

#[cfg(test)]
mod clock_tests {
    use super::*;
    use std::sync::Mutex;

    unsafe extern "C" {
        fn tzset();
    }

    static TIMEZONE_LOCK: Mutex<()> = Mutex::new(());

    fn epoch(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }
    #[test]
    fn civil_date_preserves_calendar_fields_without_changing_process_timezone() {
        // SAFETY: libc::tm has integer fields and a nullable timezone pointer.
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        tm.tm_year = 124;
        tm.tm_mon = 1;
        tm.tm_mday = 29;
        assert_eq!(
            civil_date(&tm),
            Some(crate::LocalDate {
                year: 2024,
                month: 2,
                day: 29
            })
        );
        tm.tm_mon = 12;
        assert!(civil_date(&tm).is_none());
        tm.tm_mon = 0;
        tm.tm_mday = 0;
        assert!(civil_date(&tm).is_none());
        tm.tm_mday = 1;
        tm.tm_year = i32::MAX;
        assert!(civil_date(&tm).is_none());
    }
    #[test]
    fn existing_snapshot_json_without_date_still_decodes() {
        let mut old = serde_json::to_value(crate::Snapshot::default()).unwrap();
        old.as_object_mut().unwrap().remove("date");
        old.as_object_mut().unwrap().remove("clock_seconds");
        let decoded: crate::Snapshot = serde_json::from_value(old).unwrap();
        assert!(decoded.date.is_none());
        assert!(decoded.clock_seconds.is_empty());
    }

    #[test]
    fn clock_snapshot_publishes_valid_second_resolution_and_calendar_date() {
        let (minute, seconds, date) = clock();
        assert_eq!(minute.len(), 5);
        assert_eq!(minute.as_bytes()[2], b':');
        assert_eq!(seconds.len(), 8);
        assert_eq!(seconds.as_bytes()[2], b':');
        assert_eq!(seconds.as_bytes()[5], b':');
        assert!(seconds[..2].parse::<u8>().is_ok_and(|hour| hour < 24));
        assert!(seconds[3..5].parse::<u8>().is_ok_and(|minute| minute < 60));
        assert!(seconds[6..].parse::<u8>().is_ok_and(|second| second < 60));
        assert!(date.is_some_and(|date| date.is_valid()));
    }

    #[test]
    fn wall_aligned_ticks_rearm_from_realtime() {
        let now = epoch(1_700_000_000) + Duration::from_millis(250);
        assert_eq!(next_clock_delay(now, true), Duration::from_millis(750));
        assert_eq!(next_clock_delay(now, false), Duration::from_millis(39_750));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn zone_watch_reports_only_localtime_entries() {
        use std::os::unix::ffi::OsStrExt;
        let dir = std::env::temp_dir().join(format!("bead-zone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).unwrap();
        let zone = clock_fd::watch_zone(&path).unwrap();
        assert!(!clock_fd::zone_changed(&zone), "no events yet");
        std::fs::write(dir.join("resolv.conf"), "x").unwrap();
        // A dangling relative link: nothing is ever written through it.
        std::os::unix::fs::symlink("zone", dir.join(".#localtime")).unwrap();
        assert!(
            !clock_fd::zone_changed(&zone),
            "other names and temporaries are ignored"
        );
        // A zone switch renames a new symlink over `localtime`.
        std::fs::rename(dir.join(".#localtime"), dir.join("localtime")).unwrap();
        assert!(clock_fd::zone_changed(&zone));
        assert!(!clock_fd::zone_changed(&zone), "events were drained");
        std::fs::remove_file(dir.join("localtime")).unwrap();
        assert!(clock_fd::zone_changed(&zone));
        std::fs::write(dir.join("localtime"), "a copied zone file").unwrap();
        assert!(clock_fd::zone_changed(&zone));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn local_clock_refresh_tracks_dst_and_timezone_changes() {
        let _guard = TIMEZONE_LOCK.lock().unwrap();
        // SAFETY: this test serializes its own TZ changes and restores the previous
        // process setting before returning.
        let previous = std::env::var_os("TZ");
        unsafe {
            std::env::set_var("TZ", "EST5EDT,M3.2.0/2,M11.1.0/2");
            tzset();
        }
        // 2024-03-10 06:59:59 UTC jumps from 01:59:59 to 03:00:00 local.
        let before = clock_at(epoch(1_710_053_999));
        let after = clock_at(epoch(1_710_054_000));
        assert_eq!(before.1, "01:59:59");
        assert_eq!(after.1, "03:00:00");
        assert_eq!(before.2.unwrap().day, after.2.unwrap().day);

        unsafe {
            std::env::set_var("TZ", "PST8PDT,M3.2.0/2,M11.1.0/2");
            tzset();
        }
        assert_ne!(clock_at(epoch(1_710_054_400)).1, after.1);
        unsafe {
            if let Some(previous) = previous {
                std::env::set_var("TZ", previous);
            } else {
                std::env::remove_var("TZ");
            }
            tzset();
        }
    }

    #[test]
    fn tray_projection_bounds_text_pixmaps_and_menu_depth() {
        assert_eq!(bounded_text("a\n\u{7f}b", 1), "a");
        let invalid = system_tray::item::IconPixmap {
            width: i32::MAX,
            height: i32::MAX,
            pixels: vec![],
        };
        assert!(valid_pixmaps(Some(&vec![invalid])).is_empty());
        let child = MenuItem {
            id: 11,
            ..MenuItem::default()
        };
        let parent = MenuItem {
            id: 10,
            enabled: false,
            submenu: vec![child.clone()],
            ..MenuItem::default()
        };
        assert!(!menu_has_clickable_leaf(&[parent], 11, true));
        let hidden_child = MenuItem {
            id: 11,
            visible: false,
            ..MenuItem::default()
        };
        assert!(!menu_has_clickable_leaf(&[hidden_child], 11, true));
        let mut budget = 0;
        assert!(menu(&MenuItem::default(), 0, &mut budget, true).is_none());
    }
}
