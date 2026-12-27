//! Supervises the Windows counters and owns the opt-in, read-only sensor lanes.
//! The disposable publisher cannot start or terminate the native readers.
use super::*;
mod readers;
pub use readers::ReaderMode;
use std::{
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc,
};
use victus_lab::bridge::Health;
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug)]
struct Pulse {
    at: u64,
    cpu: Option<u32>,
    ac: Option<bool>,
}
pub fn engine(scenario: &str) -> Result<(), String> {
    let w = Worker::with_sources(false).map_err(|e| e.to_string())?;
    let mut out = std::io::stdout().lock();
    let start = now();
    let mut last = start;
    loop {
        let t = now();
        if t.saturating_sub(start) > 2000 {
            match scenario {
                "exit" => std::process::exit(73),
                "stall" => {
                    std::thread::sleep(Duration::from_secs(20));
                    std::process::exit(74)
                }
                _ => {}
            }
        }
        if let Some(f) = w.poll() {
            let pulse = Pulse {
                at: f.at,
                cpu: f.reading.cpu,
                ac: f.reading.mains,
            };
            if writeln!(out, "{}", json!(pulse))
                .and_then(|_| out.flush())
                .is_err()
            {
                return Ok(());
            }
            last = t;
        }
        if t.saturating_sub(last) > 15000 {
            std::process::exit(75)
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}
struct Engine {
    child: Child,
    rx: mpsc::Receiver<Pulse>,
    since: u64,
    last: Option<Pulse>,
}
impl Engine {
    fn start(scenario: &str) -> std::io::Result<Self> {
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--counter-only", scenario])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(0x08000000)
            .spawn()?;
        let pipe = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::sync_channel(4);
        let engine = Self {
            child,
            rx,
            since: now(),
            last: None,
        };
        std::thread::Builder::new()
            .name("counter-pipe".into())
            .spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    if let Ok(pulse) = serde_json::from_str(&line) {
                        if tx.send(pulse).is_err() {
                            break;
                        }
                    }
                }
            })?;
        Ok(engine)
    }
    fn retire(&mut self) -> Result<(), String> {
        if self.child.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Ok(());
        }
        let _ = self.child.kill();
        let limit = Instant::now() + Duration::from_secs(1);
        while Instant::now() < limit {
            if self.child.try_wait().map_err(|e| e.to_string())?.is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        Err("Unable to confirm counter process exit".into())
    }
    fn poll(&mut self, t: u64) -> (Health, Option<i32>) {
        match self.child.try_wait() {
            Ok(Some(s)) => return (Health::Exited, s.code()),
            Err(_) => return (Health::Exited, None),
            _ => {}
        }
        for sample in self.rx.try_iter().take(8) {
            if sample.at >= self.since
                && sample.at <= t
                && t - sample.at < 2500
                && sample.cpu.is_none_or(|v| v <= 100)
                && self.last.is_none_or(|p| p.at < sample.at)
            {
                self.last = Some(sample)
            }
        }
        let age = t.saturating_sub(self.last.map_or(self.since, |p| p.at));
        (
            if age >= 6000 {
                Health::Stalled
            } else if age >= 2500 {
                Health::Delayed
            } else if self.last.is_some() {
                Health::Normal
            } else {
                Health::Starting
            },
            None,
        )
    }
}
impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.retire();
    }
}
#[derive(Default)]
struct Budget {
    failures: u32,
    consecutive: u32,
    healthy: Option<u64>,
    next: u64,
}
impl Budget {
    fn fail(&mut self, t: u64) {
        self.healthy = None;
        self.failures = self.failures.saturating_add(1);
        self.consecutive = self.consecutive.saturating_add(1);
        self.next = t + match self.consecutive {
            1 => 1000,
            2 => 2000,
            3 => 4000,
            4 => 8000,
            _ => 60000,
        };
    }
    fn good(&mut self, t: u64) {
        if t.saturating_sub(*self.healthy.get_or_insert(t)) >= 60000 {
            self.consecutive = 0;
        }
    }
}
#[test]
fn bounded_restart_rate_and_stability_reset() {
    let mut b = Budget::default();
    for delay in [1000, 2000, 4000, 8000, 60000, 60000] {
        let at = b.next + 1;
        b.good(at);
        b.fail(at + 5);
        assert_eq!(b.next - at - 5, delay);
    }
    let at = b.next;
    b.good(at);
    b.good(at + 60000);
    b.fail(at + 60001);
    assert_eq!(b.next, at + 61001);
    assert_eq!(b.failures, 7);
}
#[cfg(feature = "reader-service-test")]
pub(crate) fn log_injected_sensor_fault(kind: &str, at: u64) {
    event(
        true,
        json!({"event":"native_reader_test_fault","source":if kind=="cpu"{"PawnIO"}else{"WMI"},"at":at}),
    );
}
fn event(service: bool, v: Value) {
    if service {
        // Event Log must not stall watchdog polling or service controls.
        static LOG: std::sync::OnceLock<mpsc::SyncSender<String>> = std::sync::OnceLock::new();
        let sender = LOG.get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<String>(32);
            let _ = std::thread::Builder::new()
                .name("service-events".into())
                .spawn(move || {
                    for message in rx {
                        windows_event(&message)
                    }
                });
            tx
        });
        let _ = sender.try_send(v.to_string());
    } else {
        eprintln!("{v}")
    }
}
fn windows_event(message: &str) {
    use std::ffi::c_void;
    type Handle = *mut c_void;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegisterEventSourceW(server: *const u16, source: *const u16) -> Handle;
        fn ReportEventW(
            h: Handle,
            kind: u16,
            category: u16,
            id: u32,
            sid: Handle,
            n: u16,
            len: u32,
            strings: *const *const u16,
            data: Handle,
        ) -> i32;
        fn DeregisterEventSource(h: Handle) -> i32;
    }
    let name: Vec<u16> = "VictusLabObserver\0".encode_utf16().collect();
    let message: Vec<u16> = message.encode_utf16().chain([0]).collect();
    unsafe {
        let h = RegisterEventSourceW(std::ptr::null(), name.as_ptr());
        if !h.is_null() {
            ReportEventW(
                h,
                4,
                0,
                1000,
                std::ptr::null_mut(),
                1,
                0,
                &message.as_ptr(),
                std::ptr::null_mut(),
            );
            DeregisterEventSource(h);
        }
    }
}
mod retention;
mod watchdog;
pub use watchdog::{guard, guard_with_readers, inner, protected, watch};
pub fn supervise(
    seconds: u64,
    service: bool,
    scenario: &str,
    ready: impl FnOnce(),
) -> Result<(), String> {
    let managed = matches!(scenario, "managed" | "freeze" | "whole-exit");
    let publisher = if managed {
        None
    } else {
        Some(Publisher::new(service).map_err(|e| e.to_string())?)
    };
    let mut ready = Some(ready);
    let mut engine: Option<Engine> = None;
    let start = Instant::now();
    let mut inject_delay = scenario == "scheduler";
    let mut last_poll = now();
    let mut epoch = 0;
    let mut budget = Budget::default();
    let mut state = Health::Starting;
    let mut last_status = None;
    let mut last_sent = 0;
    let mut attempts = 0u64;
    while !STOP.load(Ordering::Acquire) && (service || start.elapsed().as_secs() < seconds) {
        if inject_delay && start.elapsed().as_secs() >= 3 {
            inject_delay = false;
            std::thread::sleep(Duration::from_millis(2900))
        }
        let t = now();
        let power = if !service && scenario == "sleep" {
            match start.elapsed().as_secs() {
                0..=1 => 0,
                2..=4 => 1,
                _ => 2,
            }
        } else {
            POWER.load(Ordering::Acquire)
        };
        if power == epoch && epoch % 2 == 0 && t.saturating_sub(last_poll) >= 2500 {
            if let Some(p) = &publisher {
                p.clear();
            }
            if let Some(e) = engine.as_mut() {
                // A scheduling gap is not a suspend signal. Discard queued
                // samples from before this poll and keep the same process.
                e.since = t;
                e.last = None;
            }
            budget.healthy = None;
            event(
                service,
                json!({"event":"scheduler_delay","gap_ms":t-last_poll}),
            );
        }
        if power != epoch {
            if let Some(p) = &publisher {
                p.clear();
            }
            epoch = power;
            if let Some(mut e) = engine.take() {
                e.retire()?;
            }
            budget.healthy = None;
            event(
                service,
                json!({"event":"baseline_reset","at":t,"suspended":epoch%2!=0,"poll_gap_ms":t-last_poll}),
            );
            last_status = None;
        }
        last_poll = t;
        if epoch % 2 == 1 {
            std::thread::sleep(Duration::from_millis(250));
            continue;
        }
        let mut code = None;
        let mut gap = 0;
        if engine.is_none() && t >= budget.next {
            attempts += 1;
            let test = match scenario {
                "loop" => "exit",
                "exit" | "stall" if attempts == 1 => scenario,
                _ => "normal",
            };
            match Engine::start(test) {
                Ok(e) => {
                    engine = Some(e);
                    state = Health::Starting;
                }
                Err(err) => {
                    code = err.raw_os_error();
                    state = Health::FailedStart;
                    budget.fail(t);
                }
            }
        }
        let mut pulse = None;
        if let Some(e) = engine.as_mut() {
            (state, code) = e.poll(t);
            gap = t.saturating_sub(e.last.map_or(e.since, |p| p.at));
            match state {
                Health::Exited | Health::Stalled => {
                    if let Some(p) = &publisher {
                        p.clear();
                    }
                    e.retire()?;
                    engine = None;
                    budget.fail(t);
                }
                Health::Normal => {
                    pulse = e.last;
                    budget.good(t);
                    if budget.failures > 0 {
                        state = if pulse.is_some_and(|p| p.cpu.is_some()) {
                            Health::Recovered
                        } else {
                            Health::Starting
                        }
                    }
                }
                _ => budget.healthy = None,
            }
        }
        let elapsed = start.elapsed().as_millis();
        let wait = budget.next.saturating_sub(t).div_ceil(1000) as u32;
        if last_status != Some(state) {
            event(
                service,
                json!({"event":state,"at":t,"elapsed_ms":elapsed,"attempt":attempts,
          "gap_ms":gap,"exit_or_os_code":code,"failures":budget.failures,"retry_seconds":wait,"simulated":scenario!="normal"}),
            );
            last_status = Some(state);
        }
        if STOP.load(Ordering::Acquire) || (service && POWER.load(Ordering::Acquire) != epoch) {
            continue;
        }
        let s = Snapshot {
            at: pulse.map_or(t, |p| p.at),
            ac: pulse.and_then(|p| p.ac),
            cpu_load: pulse.and_then(|p| p.cpu),
            health: if wait > 0 && budget.consecutive >= 5 {
                Health::CoolingDown
            } else {
                state
            },
            failures: budget.failures,
            retry_seconds: wait,
            isolated: !service,
            simulated: scenario != "normal",
            ..Default::default()
        };
        if let Some(p) = &publisher {
            p.send(s);
        }
        if managed && t.saturating_sub(last_sent) >= 250 {
            if start.elapsed().as_secs() >= 3 {
                if scenario == "freeze" {
                    std::thread::sleep(Duration::from_secs(30));
                    std::process::exit(80)
                }
                if scenario == "whole-exit" {
                    std::process::exit(81)
                }
            }
            last_sent = t;
            let mut out = std::io::stdout().lock();
            if writeln!(out, "{}", json!((t, s)))
                .and_then(|_| out.flush())
                .is_err()
            {
                break;
            }
        }
        if let Some(f) = ready.take() {
            f()
        }
        if !managed && !service && t.saturating_sub(last_sent) >= 950 {
            last_sent = t;
            println!(
                "{}",
                json!({"elapsed_ms":elapsed,"observer":s,"attempt":attempts})
            );
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    if let Some(p) = &publisher {
        p.clear();
    }
    if let Some(mut e) = engine {
        e.retire()?
    }
    Ok(())
}
