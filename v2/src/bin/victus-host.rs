//! Read-only companion. No installer, hardware commands, or writable IPC.
mod guardian;
mod observer;
use serde_json::{Value, json};
use std::{
    io::Read,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use victus_lab::bridge::{self, Publisher, Snapshot};
use victus_lab::{
    demand::{KEYS, Profile},
    energy::Config,
    monitor::now,
    runtime::Worker,
};
// Odd epoch = suspended. Even changes force a new baseline, including a
// suspend/resume pair delivered before the host gets CPU time.
static POWER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
// An automatic wake can be followed by a second user-resume notification.
static LAST_AUTO_WAKE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
fn power_notice(kind: u32, t: u64) {
    match kind {
        4 => {
            LAST_AUTO_WAKE.store(0, Ordering::Release);
            POWER.fetch_or(1, Ordering::AcqRel);
        }
        6 | 7 | 18 => {
            let last = LAST_AUTO_WAKE.load(Ordering::Acquire);
            if kind == 7
                && last != 0
                && t.checked_sub(last).is_some_and(|d| d < 5000)
                && POWER.load(Ordering::Acquire) % 2 == 0
            {
                return;
            }
            LAST_AUTO_WAKE.store(if kind == 18 { t } else { 0 }, Ordering::Release);
            POWER
                .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    Some(n.wrapping_add(2) & !1)
                })
                .ok();
        }
        _ => {}
    }
}
static STOP: AtomicBool = AtomicBool::new(false);
fn read(file: &Path, limit: u64) -> Option<Vec<u8>> {
    let mut bytes = vec![];
    std::fs::File::open(file)
        .ok()?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= limit as usize).then_some(bytes)
}
fn root() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("VictusFanControl"))
}
fn session() -> Option<PathBuf> {
    std::fs::read_dir(root()?.join("logs/sessions"))
        .ok()?
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|f| f.is_dir())
                && e.file_name().to_string_lossy().starts_with("20")
        })
        .max_by_key(|e| e.file_name())
        .map(|e| e.path())
}
fn profile(ac: bool) -> Option<Profile> {
    let p: Value =
        serde_json::from_slice(&read(&root()?.join("product-profiles.json"), 1024 * 1024)?).ok()?;
    Profile::from_json(&p[if ac { "ac" } else { "battery" }]["fan"]["unifiedDemand"])
}
fn history() -> Option<Value> {
    let dir = session()?;
    let meta: Value = serde_json::from_slice(&read(&dir.join("session.json"), 4096)?).ok()?;
    if meta["applicationVersion"] != "1.15.9.0" {
        return None;
    }
    let profile = profile(true)?;
    let (
        mut total,
        mut percent,
        mut dominant,
        mut level,
        mut filtered,
        mut protection,
        mut skipped,
    ) = (0, 0, 0, 0, 0, 0, 0);
    let (mut held, mut confirmed, mut raw) = (0, 0, 0);
    let mut newest = String::new();
    for file in ["events.log.1", "events.log"] {
        let Some(bytes) = read(&dir.join(file), 6 * 1024 * 1024) else {
            continue;
        };
        for row in String::from_utf8_lossy(&bytes).lines() {
            let Some((_, v)) = row.split_once("PRODUCT AUTOMATIC DECISION: ") else {
                continue;
            };
            let Ok(obj) = serde_json::from_str::<Value>(v) else {
                skipped += 1;
                continue;
            };
            let u = &obj["decision"]["UnifiedDemand"];
            let axes = std::array::from_fn(|i| u[KEYS[i]].as_f64().unwrap_or(-1.));
            let (Some(p), Some(l), Some(axis), Some(thermal)) = (
                u["Percent"].as_f64(),
                u["Level"].as_f64(),
                u["DominantVariable"].as_u64(),
                u["ThermalProtection"].as_bool(),
            ) else {
                skipped += 1;
                continue;
            };
            // Use the post-influence contributions, never the expected percent or level as inputs.
            let Some(d) = profile.combine(axes, if thermal { 44. } else { 10. }) else {
                skipped += 1;
                continue;
            };
            total += 1;
            if thermal {
                protection += 1
            }
            if (d.percent - p).abs() < 1e-6 {
                percent += 1
            }
            if d.dominant == axis as usize {
                dominant += 1
            }
            if (d.level - l).abs() < 1e-6 {
                level += 1
            }
            if obj["decision"]["RawDemandLevel"]
                .as_f64()
                .is_some_and(|f| (f - d.level).abs() < 1e-6)
            {
                raw += 1;
            }
            if obj["decision"]["EqualFanLevel"]
                .as_f64()
                .is_some_and(|f| (f - d.level).abs() > 1e-6)
            {
                let reason = obj["decision"]["Detail"].as_str().unwrap_or("");
                held += i32::from(reason.starts_with("Holding "));
                confirmed += i32::from(reason.starts_with("Confirmed "));
                filtered += 1
            }
            newest = obj["snapshotTimestamp"].as_str().unwrap_or("").into();
        }
    }
    Some(
        json!({"stage":"after_influence_before_filter","curve":"AC","total":total,"skipped":skipped,"percent_matches":percent,"dominant_matches":dominant,"level_matches":level,"thermal":protection,"raw_matches":raw,"final_level_differs":filtered,"held":held,"confirmed":confirmed,"unclassified":filtered-held-confirmed,"last":newest}),
    )
}
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Feed(bool),
    ThermalSensors(bool),
    FixtureFeed,
    Sensors,
    CpuOnly,
    RpmOnly,
    Simulate(&'static str),
    Parallel,
    Standalone,
    Console,
}
struct Heartbeat {
    last_poll: u64,
    last_good: u64,
    resume_at: u64,
}
impl Heartbeat {
    fn new(t: u64) -> Self {
        Self {
            last_poll: t,
            last_good: t,
            resume_at: 0,
        }
    }
    fn check(&mut self, t: u64, frame: Option<u64>) -> Result<bool, String> {
        // If the supervisor itself was not scheduled, wait for a post-gap
        // worker frame. No freshness extension for pre-sleep telemetry.
        if t.saturating_sub(self.last_poll) >= 2500 {
            self.resume_at = t;
            self.last_good = t;
        }
        self.last_poll = t;
        if let Some(at) =
            frame.filter(|&a| a >= self.resume_at && a > self.last_good && a <= t && t - a < 2500)
        {
            self.last_good = at;
            return Ok(true);
        }
        if t.saturating_sub(self.last_good) > 4000 {
            return Err("Engine heartbeat expired".into());
        }
        Ok(false)
    }
}
#[test]
fn resume_discards_old_state_but_waits_for_new_heartbeat() {
    let mut h = Heartbeat::new(100);
    assert_eq!(h.check(600, Some(500)), Ok(true));
    assert_eq!(h.check(60600, Some(600)), Ok(false));
    assert_eq!(h.check(60900, Some(60590)), Ok(false));
    assert_eq!(h.check(61100, Some(61000)), Ok(true));
    assert_eq!(h.check(62100, Some(61000)), Ok(false));
    assert_eq!(h.check(64100, None), Ok(false));
    assert!(h.check(65100, None).is_err());
}
fn run(seconds: u64, mode: Mode, ready: impl FnOnce()) -> Result<(), String> {
    let physical = matches!(mode, Mode::ThermalSensors(_));
    let feed = physical || matches!(mode, Mode::Feed(_) | Mode::FixtureFeed);
    let feed_global = mode == Mode::Feed(true) || mode == Mode::ThermalSensors(true);
    let publish = feed
        || matches!(
            mode,
            Mode::Sensors | Mode::CpuOnly | Mode::RpmOnly | Mode::Simulate(_)
        );
    let simulation = if mode == Mode::FixtureFeed {
        Some("rpm")
    } else if let Mode::Simulate(kind) = mode {
        Some(kind)
    } else {
        None
    };
    let probe = publish;
    let parallel = mode == Mode::Parallel;
    let native = physical || matches!(mode, Mode::Parallel | Mode::Standalone);
    let publisher = if feed {
        Some(Publisher::sensors(feed_global).map_err(|e| e.to_string())?)
    } else if publish {
        Some(Publisher::new(false).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let mut journal = publisher.as_ref().filter(|_| !feed).and_then(|p| {
        bridge::incidents::Journal::open(p, false)
            .map_err(|e| eprintln!("History unavailable {e}"))
            .ok()
    });
    let mut diagnosis = observer::Diagnosis::default();
    let sensors = if probe {
        Some(observer::Probes::start(
            seconds,
            simulation,
            match (mode, simulation) {
                (Mode::CpuOnly, _) | (_, Some("cpu-only")) => [true, false],
                (Mode::RpmOnly, _) | (_, Some("rpm-only")) => [false, true],
                _ => [true, true],
            },
        )?)
    } else {
        None
    };
    let mut epoch = 0;
    let mut w = Worker::with_sources(parallel).map_err(|e| e.to_string())?;
    w.configure(Config {
        native_gpu: native,
        ..Config::default()
    });
    let mut ready = Some(ready);
    let start = Instant::now();
    let mut last = 0;
    let mut heartbeat = Heartbeat::new(now().saturating_sub(1));
    let profiles = if parallel {
        [profile(true), profile(false)]
    } else {
        [None, None]
    };
    while !STOP.load(Ordering::Acquire) && start.elapsed().as_secs() < seconds {
        let power = POWER.load(Ordering::Acquire);
        if power != epoch {
            if let Some(p) = &publisher {
                p.clear();
            }
            epoch = power;
            if epoch % 2 == 0 {
                // Only the SCM entry receives power notifications. It has no
                // hardware providers or interactive session to reinitialize.
                heartbeat = Heartbeat::new(now().saturating_sub(1));
                w = Worker::with_sources(false).map_err(|e| e.to_string())?;
            }
        }
        if epoch % 2 != 0 {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let frame = w.poll();
        let valid = heartbeat.check(now(), frame.as_ref().map(|f| f.at))?;
        if let Some(f) = frame.filter(|_| valid) {
            let mut status = Snapshot {
                at: f.at,
                cpu_load: f.reading.cpu,
                ac: f.reading.mains,
                isolated: !feed_global,
                ..Default::default()
            };
            let starts = sensors.as_ref().map(|p| p.sample(&mut status, now()));
            if physical {
                if observer::legacy_present() {
                    return Err("Legacy controller became active".into());
                }
                status.gpu = f.energy.gpu;
                status.input = status
                    .gpu
                    .and_then(|g| victus_lab::thermal::Input::physical(&status, g, now()));
            } else if mode == Mode::FixtureFeed {
                let t = now();
                // Simulate a GPU outage independently of the other two readers.
                status.gpu = (status.ac == Some(true)
                    && !(5..9).contains(&start.elapsed().as_secs()))
                .then_some(victus_lab::gpu::Gpu {
                    at: t,
                    temp: 57,
                    load: 25,
                    watts: 18.,
                    graphics_mhz: Some(1200),
                });
            }
            if let Some(n) = starts {
                diagnosis.review(&status, n, now());
            }
            if STOP.load(Ordering::Acquire) || POWER.load(Ordering::Acquire) != epoch {
                continue;
            }
            if let Some(p) = &publisher {
                p.send(status);
                if let Some(j) = &mut journal {
                    j.capture(p)
                }
            }
            if let Some(started) = ready.take() {
                started();
            }
            let t = now();
            if t.saturating_sub(last) >= 950 {
                last = t;
                let r = f.energy;
                let vals = r.live.visible(t);
                let legacy = r.live.original;
                let projected = f
                    .reading
                    .mains
                    .and_then(|ac| profiles[usize::from(!ac)].as_ref())
                    .and_then(|p| {
                        if vals.contains(&-1) || t.saturating_sub(r.live.arrival) > 2500 {
                            return None;
                        }
                        if t >= r.live.power_until[0]
                            || (r.gpu.is_none() && t >= r.live.power_until[1])
                        {
                            return None;
                        }
                        let [cpu_w, gpu_w] = r.live.power;
                        let watts = r.gpu.map_or(gpu_w, |g| g.watts);
                        p.evaluate(
                            [
                                vals[0] as f64,
                                vals[1] as f64,
                                cpu_w,
                                watts,
                                vals[4] as f64,
                                vals[5] as f64,
                            ],
                            vals[0] as f64,
                        )
                    });
                let delta = r
                    .gpu
                    .filter(|g| {
                        legacy[1] >= 0
                            && r.live.gpu_sample.is_some_and(|at| g.at.abs_diff(at) < 1500)
                            && t < r.live.original_until
                    })
                    .map(|g| g.temp - legacy[1]);
                println!(
                    "{}",
                    json!({"cpu_limits_w":sensors.as_ref().and_then(|p|p.limits(now())),"starts":starts,"observer":status,"elapsed_ms":start.elapsed().as_millis(),"cpu_windows":f.reading.cpu,"ac":f.reading.mains,"gpu_native":r.gpu,"gpu_starts":r.gpu_starts,"legacy_gpu_c":if delta.is_some(){Some(legacy[1])}else{None},"gpu_delta_c":delta,"legacy_cpu_c":vals[0],"rpm":[vals[2],vals[3]],"estimated_raw_level":projected.map(|v|v.level),"stage":r.stage})
                );
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if simulation.is_none()
        && let Some(probes) = sensors
    {
        probes.finish()?;
        eprintln!("Native readers closed.");
    }
    Ok(())
}
#[cfg(windows)]
mod scm {
    use super::*;
    use std::ffi::c_void;
    use std::sync::{Mutex, atomic::AtomicPtr};
    type Ptr = *mut c_void;
    #[repr(C)]
    struct Entry {
        name: *mut u16,
        main: Option<unsafe extern "system" fn(u32, *mut *mut u16)>,
    }
    #[repr(C)]
    struct Status {
        kind: u32,
        state: u32,
        accept: u32,
        error: u32,
        specific: u32,
        checkpoint: u32,
        hint: u32,
    }
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn StartServiceCtrlDispatcherW(table: *const Entry) -> i32;
        fn RegisterServiceCtrlHandlerExW(
            name: *const u16,
            handler: unsafe extern "system" fn(u32, u32, Ptr, Ptr) -> u32,
            context: Ptr,
        ) -> Ptr;
        fn SetServiceStatus(handle: Ptr, status: *const Status) -> i32;
    }
    const STOPPED: u32 = 1;
    const START_PENDING: u32 = 2;
    const STOP_PENDING: u32 = 3;
    const RUNNING: u32 = 4;
    static HANDLE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
    static STATE: Mutex<u32> = Mutex::new(0);
    static OWN_READERS: AtomicBool = AtomicBool::new(false);
    #[cfg(feature = "reader-service-test")]
    static TEST_READERS: AtomicBool = AtomicBool::new(false);

    fn transition(from: u32, next: u32, error: u32) -> Option<Status> {
        if !matches!(
            (from, next),
            (0, START_PENDING)
                | (START_PENDING, RUNNING | STOPPED)
                | (RUNNING, STOP_PENDING | STOPPED)
                | (STOP_PENDING, STOPPED)
        ) {
            return None;
        }
        let hint = match next {
            START_PENDING => 25000,
            STOP_PENDING => 8000,
            _ => 0,
        };
        Some(Status {
            kind: 16,
            state: next,
            accept: if next == RUNNING { 5 | 64 } else { 0 },
            error,
            specific: 0,
            checkpoint: u32::from(hint != 0),
            hint,
        })
    }

    fn publish(next: u32, error: u32) -> bool {
        let mut state = STATE.lock().unwrap_or_else(|error| error.into_inner());
        let Some(status) = transition(*state, next, error) else {
            return false;
        };
        let handle = HANDLE.load(Ordering::Acquire);
        if handle.is_null() || unsafe { SetServiceStatus(handle, &status) } == 0 {
            return false;
        }
        *state = next;
        true
    }

    #[test]
    fn scm_lifecycle_reports_pending_before_cleanup() {
        assert_eq!(transition(0, START_PENDING, 0).unwrap().hint, 25000);
        assert_eq!(transition(START_PENDING, RUNNING, 0).unwrap().accept, 69);
        assert_eq!(transition(RUNNING, STOP_PENDING, 0).unwrap().accept, 0);
        assert!(transition(STOP_PENDING, RUNNING, 0).is_none());
        assert_eq!(transition(STOP_PENDING, STOPPED, 0).unwrap().error, 0);
        assert_eq!(
            transition(START_PENDING, STOPPED, 1064).unwrap().error,
            1064
        );
        assert!(transition(STOPPED, STOPPED, 0).is_none());
    }

    unsafe extern "system" fn command(code: u32, _kind: u32, _data: Ptr, _ctx: Ptr) -> u32 {
        match code {
            1 | 5 => {
                // Tell SCM that shutdown is underway before the worker cleans up.
                publish(STOP_PENDING, 0);
                STOP.store(true, Ordering::Release);
                0
            }
            13 => {
                // SERVICE_CONTROL_POWEREVENT
                power_notice(_kind, now());
                0
            }
            4 => 0,
            _ => 120,
        }
    }
    #[test]
    fn service_controls_suspend_resume_shutdown() {
        let send = |code, event| unsafe {
            command(code, event, std::ptr::null_mut(), std::ptr::null_mut())
        };
        assert_eq!(send(13, 4), 0);

        assert_eq!(POWER.load(Ordering::Acquire), 1);
        assert_eq!(send(13, 18), 0);
        assert_eq!(POWER.load(Ordering::Acquire), 2);

        assert_eq!(send(13, 7), 0);
        assert_eq!(POWER.load(Ordering::Acquire), 2);
        // Recorded Kernel-Power 506/507 durations, synthetic notice sequence.
        let mut clock = 10000u64;
        for seconds in [216, 298, 1328, 5046] {
            let before = POWER.load(Ordering::Acquire);
            power_notice(4, clock);
            clock += seconds * 1000;
            power_notice(18, clock);
            power_notice(7, clock + 400);
            assert_eq!(POWER.load(Ordering::Acquire), before + 2);
            power_notice(4, clock + 500);
            power_notice(7, clock + 1000);
            assert_eq!(POWER.load(Ordering::Acquire), before + 4);
            clock += 30000;
        }
        power_notice(18, clock);
        power_notice(7, clock + 5001);
        assert_eq!(POWER.load(Ordering::Acquire), 22);
        assert_eq!(send(4, 0), 0);
        assert_eq!(send(99, 0), 120);
        assert!(!STOP.load(Ordering::Acquire));
        assert_eq!(send(5, 0), 0);

        assert!(STOP.swap(false, Ordering::AcqRel));
        POWER.store(0, Ordering::Release);
    }
    fn name() -> Vec<u16> {
        "VictusLabObserver\0".encode_utf16().collect()
    }
    unsafe extern "system" fn entry(_: u32, _: *mut *mut u16) {
        let h = unsafe {
            RegisterServiceCtrlHandlerExW(name().as_ptr(), command, std::ptr::null_mut())
        };
        if h.is_null() {
            return;
        }
        HANDLE.store(h, Ordering::Release);
        if !publish(START_PENDING, 0) {
            return;
        }
        let mode = if OWN_READERS.load(Ordering::Acquire) {
            guardian::ReaderMode::Native
        } else {
            guardian::ReaderMode::Off
        };
        #[cfg(feature = "reader-service-test")]
        let mode = if TEST_READERS.load(Ordering::Acquire) {
            guardian::ReaderMode::NativeFaultTest
        } else {
            mode
        };
        let result = std::panic::catch_unwind(|| {
            guardian::guard_with_readers(0, true, "normal", mode, || {
                if !publish(RUNNING, 0) {
                    STOP.store(true, Ordering::Release);
                    panic!("SCM refused running state");
                }
            })
        });
        publish(
            STOPPED,
            if matches!(result, Ok(Ok(()))) {
                0
            } else {
                1064
            },
        );
    }
    pub fn dispatch(readers: bool, test: bool) -> Result<(), String> {
        if test && (!readers || !cfg!(feature = "reader-service-test")) {
            return Err("Native reader fault injection is unavailable".into());
        }
        OWN_READERS.store(readers, Ordering::Release);
        #[cfg(feature = "reader-service-test")]
        TEST_READERS.store(test, Ordering::Release);
        let mut n = name();
        let table = [
            Entry {
                name: n.as_mut_ptr(),
                main: Some(entry),
            },
            Entry {
                name: std::ptr::null_mut(),
                main: None,
            },
        ];
        if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(())
    }
}
// Separate non-elevated laboratory process. The service never opens 1.x files.
fn thermal_feed(seconds: u64, fixture: bool) -> Result<(), String> {
    let publisher = Publisher::sensors(false).map_err(|e| e.to_string())?;
    let observer = if fixture {
        None
    } else {
        Some(victus_lab::live::Observer::start().map_err(|e| e.to_string())?)
    };
    let started = Instant::now();
    let mut monitor = victus_lab::monitor::Monitor::default();
    let mut last = 0;
    while started.elapsed().as_secs() < seconds {
        let t = now();
        let input = if let Some(reader) = &observer {
            reader
                .sample()
                .and_then(|v| victus_lab::thermal::Input::legacy(v, t))
        } else {
            let axes = if started.elapsed().as_secs() < 5 {
                [84., 77., 45., 20., 70., 10.]
            } else {
                [50., 40., 8., 5., 8., 2.]
            };
            Some(victus_lab::thermal::Input {
                at: t,
                until: t + 2500,
                axes,
            })
        };
        if let Some(v) = input.filter(|v| v.at > last) {
            last = v.at;
            publisher.send(Snapshot {
                at: t,
                isolated: true,
                ac: monitor.read().mains,
                simulated: fixture,
                input: Some(v),
                ..Default::default()
            });
        }
        std::thread::sleep(Duration::from_millis(750));
    }
    Ok(())
}
fn main() -> Result<(), String> {
    let args: Vec<_> = std::env::args().collect();
    let seconds = args
        .get(2)
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(12)
        .clamp(2, 300);
    match args.get(1).map(String::as_str) {
        Some("--thermal-feed")=>thermal_feed(seconds,false),
        Some("--thermal-fixture")=>thermal_feed(seconds,true),
        Some("--simulate-service-freeze")=>guardian::watch(seconds,false,"freeze",||{}),
        Some("--simulate-service-exit")=>guardian::watch(seconds,false,"whole-exit",||{}),
        Some("--simulate-service-sleep")=>guardian::watch(seconds,false,"sleep",||{}),
        Some("--simulate-watch-freeze")=>guardian::watch(seconds,false,"watch-freeze",||{}),
        Some("--simulate-watch-exit")=>guardian::watch(seconds,false,"watch-exit",||{}),
        Some("--guarded")=>guardian::guard(seconds,false,"normal",||{}),
        Some("--guarded-native")=>guardian::guard_with_readers(seconds,false,"normal",guardian::ReaderMode::Native,||{}),
        Some("--simulate-guarded-cpu")=>guardian::guard_with_readers(seconds,false,"normal",guardian::ReaderMode::Fixture("cpu"),||{}),
        Some("--simulate-guarded-wmi")=>guardian::guard_with_readers(seconds,false,"normal",guardian::ReaderMode::Fixture("rpm"),||{}),
        Some("--simulate-guarded-long-wmi")=>guardian::guard_with_readers(seconds,false,"normal",guardian::ReaderMode::Fixture("long"),||{}),
        Some("--simulate-guarded-publisher-exit")=>guardian::guard_with_readers(seconds,false,"pub-exit",guardian::ReaderMode::Fixture("normal"),||{}),
        Some("--simulate-publisher-freeze")=>guardian::guard(seconds,false,"pub-freeze",||{}),
        Some("--simulate-publisher-exit")=>guardian::guard(seconds,false,"pub-exit",||{}),
        Some("--watch-loop"|"--managed"|"--protected-service"|"--protected-local")=>{
            let mut gate=String::new();
            std::io::stdin().read_line(&mut gate).map_err(|e|e.to_string())?;
            if gate.trim()!="go"{return Err("Missing job admission".into())}
            if args[1].starts_with("--protected-"){return guardian::protected(args[1]=="--protected-service",args.get(2).map_or("normal",String::as_str))}
            if args[1]=="--watch-loop"{return guardian::inner(args.get(2).map_or("normal",String::as_str))}
            let scenario=match args.get(2).map(String::as_str){Some("freeze")=>"freeze",Some("whole-exit")=>"whole-exit",_=>"managed"};
            guardian::supervise(u64::MAX,false,scenario,||{})
        },
        Some("--nvml-reader") => victus_lab::gpu::helper(),
        Some("--fixture-reader")=>{observer::fixture(args.get(2).ok_or("missing reader")?,args.get(3).map_or("normal",String::as_str));Ok(())},
        Some("--simulate-long-wmi")=>run(seconds,Mode::Simulate("long"),||{}),
        Some("--simulate-wmi")=>run(seconds,Mode::Simulate("rpm"),||{}),
        Some("--simulate-pawn")=>run(seconds,Mode::Simulate("cpu"),||{}),
        Some("--history") => {
            println!("{}", history().ok_or("No compatible history")?);
            Ok(())
        }
        Some("--parallel") => run(seconds,Mode::Parallel,||{}),
        Some("--standalone") => run(seconds,Mode::Standalone,||{}),
        Some("--console") => run(seconds,Mode::Console,||{}),
        Some("--publish") => guardian::watch(seconds,false,"normal",||{}),
        Some("--counter-only")=>guardian::engine(args.get(2).map(String::as_str).unwrap_or("normal")),
        Some("--simulate-exit")=>guardian::supervise(seconds,false,"exit",||{}),
        Some("--simulate-scheduler")=>guardian::supervise(seconds,false,"scheduler",||{}),
        Some("--simulate-stall")=>guardian::supervise(seconds,false,"stall",||{}),
        Some("--simulate-loop")=>guardian::supervise(seconds,false,"loop",||{}),
        Some("--simulate-sleep")=>guardian::supervise(seconds,false,"sleep",||{}),
        Some("--thermal-sensors-local")=>run(seconds,Mode::ThermalSensors(false),||{}),
        Some("--thermal-sensors-service")=>run(seconds,Mode::ThermalSensors(true),||{}),
        Some("--feed-local")=>run(seconds,Mode::Feed(false),||{}),
        Some("--feed-service")=>run(seconds,Mode::Feed(true),||{}),
        Some("--fixture-feed")=>run(seconds,Mode::FixtureFeed,||{}),
        Some("--sensor-cpu")=>run(seconds,Mode::CpuOnly,||{}),
        Some("--sensor-rpm")=>run(seconds,Mode::RpmOnly,||{}),
        Some("--simulate-cpu-only")=>run(seconds,Mode::Simulate("cpu-only"),||{}),
        Some("--simulate-rpm-only")=>run(seconds,Mode::Simulate("rpm-only"),||{}),
        Some("--sensors") => run(seconds,Mode::Sensors,||{}),
        Some("--submit-lab-curves") if std::env::var_os("VICTUS_LAB_JOURNAL_DIR").is_some() =>{
            let path=args.get(2).ok_or("Missing lab profiles")?;
            let profiles=victus_lab::Profiles::load(Path::new(path)).map_err(|e|e.to_string())?;
            let tag=bridge::curves::submit(false,&profiles).map_err(|e|e.to_string())?;
            println!("{tag}");
            Ok(())
        },
        Some("--read-local"|"--read-service")=>{
            let status=bridge::read(args[1]=="--read-service").ok_or("No fresh host")?;
            println!("{}",json!(status));Ok(())
        },
        #[cfg(windows)]
        Some("--service") => scm::dispatch(args.get(2).is_some_and(|arg|arg=="--readers"),args.get(3).is_some_and(|arg|arg=="--reader-test")),
        _ => Err("Use --console, --publish, --read-local, --read-service, --sensors, --history, --parallel or --standalone".into()),
    }
}
