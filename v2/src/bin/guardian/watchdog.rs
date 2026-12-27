//! Minimal service boundary. No process lookup and no external PID input.
//! The child waits for admission into our private Windows job before spawning.
use super::*;
use std::os::windows::io::AsRawHandle;
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE},
    System::JobObjects::*,
};
struct Job(HANDLE);
impl Drop for Job {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
impl Job {
    fn new() -> std::io::Result<Self> {
        unsafe {
            let job = Self(CreateJobObjectW(None, None)?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )?;
            Ok(job)
        }
    }
    fn active(&self) -> std::io::Result<u32> {
        let mut a = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
        unsafe {
            QueryInformationJobObject(
                Some(self.0),
                JobObjectBasicAccountingInformation,
                (&raw mut a).cast(),
                std::mem::size_of_val(&a) as u32,
                None,
            )?;
        }
        Ok(a.ActiveProcesses)
    }
}
type Pulse = (u64, Option<u64>, Snapshot);

fn current_pulse(
    sent: u64,
    frame: Snapshot,
    beat: u64,
    now: u64,
    epoch: Option<u64>,
    expected: Option<u64>,
) -> bool {
    epoch == expected
        && sent >= beat
        && sent <= now
        && now - sent < 2500
        && frame.at <= sent
        && sent - frame.at < 2500
}

struct Service {
    gate: std::process::ChildStdin,
    job: Job,
    child: Child,
    rx: mpsc::Receiver<Pulse>,
    beat: u64,
    frame: Option<Snapshot>,
}
impl Service {
    fn start(
        scenario: &str,
        outer: bool,
        global: bool,
        publisher: bool,
        checkpoint: Option<(u32, bool, u64)>,
    ) -> std::io::Result<Self> {
        let job = Job::new()?;
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                if publisher {
                    if global {
                        "--protected-service"
                    } else {
                        "--protected-local"
                    }
                } else if outer {
                    "--watch-loop"
                } else {
                    "--managed"
                },
                scenario,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(if outer && !global {
                Stdio::inherit()
            } else {
                Stdio::null()
            })
            .creation_flags(0x08000000)
            .spawn()?;
        let mut gate = child.stdin.take().unwrap();
        unsafe {
            AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle()))?;
        }
        let stream = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::sync_channel(8);
        std::thread::Builder::new()
            .name("service-pulse".into())
            .spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    let pulse = if publisher {
                        serde_json::from_str::<(u64, u64, Snapshot)>(&line)
                            .map(|(sent, epoch, frame)| (sent, Some(epoch), frame))
                    } else {
                        serde_json::from_str::<(u64, Snapshot)>(&line)
                            .map(|(sent, frame)| (sent, None, frame))
                    };
                    if let Ok(v) = pulse {
                        if tx.send(v).is_err() {
                            break;
                        }
                    }
                }
            })?;
        let beat = now();
        gate.write_all(b"go\n")?;
        if publisher {
            writeln!(gate, "{}", json!(checkpoint))?;
        }
        Ok(Self {
            gate,
            job,
            child,
            rx,
            beat,
            frame: None,
        })
    }
    fn poll(&mut self, t: u64, expected: Option<u64>) -> Result<Option<i32>, String> {
        if let Some(exit) = self.child.try_wait().map_err(|e| e.to_string())? {
            return Ok(Some(exit.code().unwrap_or(-1)));
        }
        for (sent, epoch, frame) in self.rx.try_iter().take(8) {
            if current_pulse(sent, frame, self.beat, t, epoch, expected) {
                self.beat = sent;
                self.frame = Some(frame)
            }
        }
        Ok(None)
    }
    fn retire(self) -> Result<(), String> {
        unsafe {
            TerminateJobObject(self.job.0, 82).map_err(|e| e.to_string())?;
        }
        let limit = Instant::now() + Duration::from_secs(2);
        loop {
            if self.job.active().map_err(|e| e.to_string())? == 0 {
                return Ok(());
            }
            if Instant::now() >= limit {
                return Err("Service job did not drain".into());
            }
            std::thread::sleep(Duration::from_millis(20))
        }
    }
}
#[derive(PartialEq, Debug)]
enum Decision {
    Running,
    Late,
    Recycle,
}
fn decision(age: u64) -> Decision {
    if age >= 8000 {
        Decision::Recycle
    } else if age >= 2500 {
        Decision::Late
    } else {
        Decision::Running
    }
}
pub fn inner(scenario: &str) -> Result<(), String> {
    let simulated = scenario != "normal";
    let start = Instant::now();
    let mut current: Option<Service> = None;
    let mut attempts = 0u64;
    let mut budget = Budget::default();
    let mut last_poll = now();

    let mut previous = None;

    let mut reason = Health::Starting;

    loop {
        let t = now();

        if start.elapsed().as_secs() >= 3 {
            match scenario {
                "watch-freeze" => std::thread::sleep(Duration::from_secs(45)),
                "watch-exit" => std::process::exit(84),
                _ => {}
            }
        }
        if t.saturating_sub(last_poll) >= 2500 {
            if let Some(child) = current.as_mut() {
                child.frame = None;
                child.beat = t;
                reason = Health::ServiceDelayed;
            }
            budget.healthy = None;
        }
        last_poll = t;
        let mut exit = None;
        let mut status = Snapshot {
            at: t,
            ..Default::default()
        };
        let mut gap = 0;
        if current.is_none() && t >= budget.next {
            attempts += 1;
            let test = if attempts == 1 { scenario } else { "normal" };
            match Service::start(test, false, false, false, None) {
                Ok(s) => {
                    current = Some(s);
                    reason = Health::Starting;
                }
                Err(e) => {
                    exit = e.raw_os_error();
                    reason = Health::FailedStart;
                    budget.fail(t)
                }
            }
        }
        if let Some(s) = current.as_mut() {
            exit = s.poll(t, None)?;
            gap = t.saturating_sub(s.beat);
            let result = decision(gap);
            if exit.is_some() || result == Decision::Recycle {
                current.take().unwrap().retire()?;
                reason = if exit.is_some() {
                    Health::ServiceExit
                } else {
                    Health::ServiceRestart
                };
                budget.fail(now());
            } else if result == Decision::Late {
                budget.healthy = None;
                reason = Health::ServiceDelayed;
            } else if let Some(snapshot) = s.frame.filter(|v| t.saturating_sub(v.at) < 2500) {
                status = snapshot;
                reason = snapshot.health;
                if matches!(reason, Health::Normal | Health::Recovered)
                    && snapshot.cpu_load.is_some()
                {
                    budget.good(t);
                    if reason == Health::Normal {
                        if budget.failures > 0 || previous == Some(Health::ServiceDelayed) {
                            reason = Health::ServiceRecovered
                        }
                    }
                } else {
                    budget.healthy = None;
                    if reason == Health::Normal {
                        reason = Health::Starting
                    }
                }
            } else if s.frame.is_some() {
                reason = Health::ServiceDelayed;
            }
        }
        status.isolated = true;
        status.simulated = simulated;
        status.failures = status.failures.saturating_add(budget.failures);
        if current.is_none() {
            status.retry_seconds = budget.next.saturating_sub(t).div_ceil(1000) as u32;
            if budget.consecutive >= 5 {
                reason = Health::CoolingDown
            }
        }
        status.health = reason;
        if previous != Some(reason) {
            event(
                false,
                json!({"event":reason,"elapsed_ms":start.elapsed().as_millis(),"attempt":attempts,"gap_ms":gap,"exit_code":exit,"retry_seconds":status.retry_seconds,"simulated":simulated}),
            );
            previous = Some(reason);
        }

        let mut out = std::io::stdout().lock();
        if writeln!(out, "{}", json!((t, status)))
            .and_then(|_| out.flush())
            .is_err()
        {
            break;
        }
        drop(out);
        std::thread::sleep(Duration::from_millis(275))
    }
    Ok(())
}

fn outer_decision(age: u64) -> Decision {
    if age >= 12000 {
        Decision::Recycle
    } else if age >= 2500 {
        Decision::Late
    } else {
        Decision::Running
    }
}
#[test]
fn outer_has_separate_grace_period() {
    assert_eq!(outer_decision(8000), Decision::Late);
    assert_eq!(outer_decision(11999), Decision::Late);
    assert_eq!(outer_decision(12000), Decision::Recycle);
}
pub fn watch(
    seconds: u64,
    global: bool,
    scenario: &str,
    ready: impl FnOnce(),
) -> Result<(), String> {
    watch_impl(seconds, global, scenario, ready, false, None)
}
fn watch_impl(
    seconds: u64,
    global: bool,
    scenario: &str,
    ready: impl FnOnce(),
    protected: bool,
    initial: Option<(u32, bool, u64)>,
) -> Result<(), String> {
    let publisher = Publisher::new(global).map_err(|e| e.to_string())?;
    let simulated = !global && !matches!(scenario, "normal" | "actual-freeze" | "actual-exit");
    let start = Instant::now();
    let mut ready = Some(ready);

    let mut journal = match victus_lab::bridge::incidents::Journal::open(&publisher, global) {
        Ok(j) => Some(j),
        Err(e) => {
            event(
                global,
                json!({"event":"journal_error","error":e.to_string()}),
            );
            None
        }
    };
    let mut report = match scenario {
        "restart-freeze" => Some(40),
        "restart-exit" => Some(41),
        "actual-freeze" => Some(40),
        "actual-exit" => Some(41),
        _ => None,
    };
    let mut published = false;
    let mut receipt = None;
    let mut receipt_sim = false;
    let mut sensor_floor = now();
    let mut advisor = victus_lab::thermal::Advisor::new();
    let mut storage = if protected {
        super::retention::Retention::open(global)
    } else {
        None
    };
    let mut awaiting_first = protected;
    let mut input_power = PowerInput::default();
    let mut effective_times = None;
    let mut effective_curve_tag = None;
    if let Some(code) = report {
        publisher.record(code, simulated, 0);
    }
    let mut pending = false;
    let mut current: Option<Service> = None;
    let mut attempts = 0u64;
    let mut budget = Budget::default();
    let mut last_poll = now();
    let mut last_sent = 0;
    let mut previous = None;
    let mut epoch = 0;
    let mut reason = Health::Starting;
    let mut resumed = false;
    let mut notices = [(3, 4), (6, 18), (7, 7)].into_iter().peekable();
    while !STOP.load(Ordering::Acquire) && (global || start.elapsed().as_secs() < seconds) {
        let t = now();
        if protected && start.elapsed().as_secs() >= 3 {
            match scenario {
                "pub-freeze" => std::thread::sleep(Duration::from_secs(60)),
                "pub-exit" => std::process::exit(85),
                _ => {}
            }
        }
        if protected {
            let mut out = std::io::stdout().lock();
            if writeln!(
                out,
                "{}",
                json!((
                    t,
                    epoch,
                    Snapshot {
                        at: t,
                        thermal: receipt,
                        simulated: receipt_sim,
                        health: if published {
                            Health::Normal
                        } else {
                            Health::Starting
                        },
                        ..Default::default()
                    }
                ))
            )
            .and_then(|_| out.flush())
            .is_err()
            {
                break;
            }
        }
        if !global && scenario == "sleep" {
            while notices
                .peek()
                .is_some_and(|(sec, _)| start.elapsed().as_secs() >= *sec)
            {
                power_notice(notices.next().unwrap().1, t);
            }
        }
        let power = POWER.load(Ordering::Acquire);
        if power == epoch && t.saturating_sub(last_poll) >= 2500 && epoch % 2 == 0 {
            // Scheduler or output delay alone cannot prove a system suspend.
            // Require a fresh pulse and allow a full timeout before recycling.
            publisher.clear();
            if let Some(child) = current.as_mut() {
                child.frame = None;
                child.beat = t;
                pending = true;
                reason = Health::WatchLate;
            }
            budget.healthy = None;
            event(
                global,
                json!({"event":"watchdog_delay","gap_ms":t-last_poll,"simulated":simulated}),
            );
        }
        if power != epoch {
            sensor_floor = t;
            if let Some(a) = advisor.as_mut() {
                a.pause();
            }
            let was_running = epoch % 2 == 0;
            epoch = power;
            published = false;
            receipt = None;
            publisher.clear();
            if let Some(child) = current.take() {
                child.retire()?
            }
            budget.healthy = None;
            resumed = true;
            if was_running {
                publisher.record(Health::ServicePause as u64, simulated, 0);
                if let Some(j) = &mut journal {
                    j.capture(&publisher)
                }
            }
            event(
                global,
                json!({"event":"baseline_reset","at":t,"suspended":epoch%2==1,"simulated":simulated}),
            );
            previous = None;
        }
        last_poll = t;
        if epoch % 2 == 1 {
            std::thread::sleep(Duration::from_millis(100));
            continue;
        }
        let mut exit = None;
        let mut status = Snapshot {
            at: t,
            ..Default::default()
        };
        let mut gap = 0;
        if current.is_none() && t >= budget.next {
            attempts += 1;
            let test = if attempts == 1 { scenario } else { "normal" };
            match Service::start(test, true, global, false, None) {
                Ok(s) => {
                    current = Some(s);
                    reason = Health::Starting;
                }
                Err(e) => {
                    exit = e.raw_os_error();
                    reason = Health::FailedStart;
                    pending = true;
                    budget.fail(t)
                }
            }
        }
        if let Some(s) = current.as_mut() {
            exit = s.poll(t, None)?;
            gap = t.saturating_sub(s.beat);
            let result = outer_decision(gap);
            if exit.is_some() || result == Decision::Recycle {
                publisher.clear();
                current.take().unwrap().retire()?;
                reason = if exit.is_some() {
                    Health::WatchExit
                } else {
                    Health::WatchRestart
                };
                budget.fail(now());
                pending = true;
            } else if result == Decision::Late {
                budget.healthy = None;
                reason = Health::WatchLate;
                pending = true;
            } else if let Some(snapshot) = s.frame.filter(|v| t.saturating_sub(v.at) < 2500) {
                status = snapshot;
                reason = snapshot.health;
                if matches!(reason, Health::Normal | Health::Recovered)
                    && snapshot.cpu_load.is_some()
                {
                    budget.good(t);
                    if reason == Health::Normal {
                        if pending || previous == Some(Health::WatchLate) {
                            reason = Health::WatchRecovered;
                            pending = false;
                            resumed = false;
                        } else if resumed {
                            reason = Health::ServiceResume;
                            resumed = false;
                        } else if matches!(
                            previous,
                            Some(Health::WatchRecovered | Health::ServiceResume)
                        ) {
                            reason = previous.unwrap();
                        }
                    }
                } else {
                    budget.healthy = None;
                    if reason == Health::Normal {
                        reason = Health::Starting
                    }
                }
            } else if s.frame.is_some() {
                // No fresh sample. Wait for a diagnostic pulse or its deadline
                // before attributing the problem to either process.
                publisher.clear();
                budget.healthy = None;
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
        }
        status.isolated = !global;
        status.simulated = simulated;
        status.failures = status.failures.saturating_add(budget.failures);
        if current.is_none() {
            resumed = false;
            status.retry_seconds = budget.next.saturating_sub(t).div_ceil(1000) as u32;
            if budget.consecutive >= 5 {
                reason = Health::CoolingDown
            }
        }
        status.health = reason;
        if previous != Some(reason) {
            event(
                global,
                json!({"layer":"outer","event":reason,"elapsed_ms":start.elapsed().as_millis(),"attempt":attempts,"gap_ms":gap,"exit_code":exit,"retry_seconds":status.retry_seconds,"simulated":simulated}),
            );
            previous = Some(reason);
        }
        if STOP.load(Ordering::Acquire) || POWER.load(Ordering::Acquire) != epoch {
            continue;
        }
        if report.is_some() && status.cpu_load.is_some() && reason == Health::Normal {
            publisher.record(42, simulated, 0);
            report = None;
        }
        bridge::overlay_sensors(&mut status, global, sensor_floor);
        let input = input_power.admit(status.ac, status.input.take(), t);
        if let Some(a) = advisor.as_mut()
            && let Some(v) = storage.as_ref().and_then(|x| x.config())
        {
            a.set_times(v);
            effective_times = Some(v);
        }
        if let Some(a) = advisor.as_mut()
            && let Some(p) = storage.as_ref().and_then(|x| x.profiles())
        {
            a.set_curves(&p);
            effective_curve_tag = bridge::curves::CurveSet::from_profiles(&p)
                .ok()
                .map(|curves| curves.tag());
        }
        if awaiting_first && status.ac.is_some() && input.is_some_and(|s| s.valid(now())) {
            awaiting_first = false;
            let seed = initial
                .and_then(|(s, b, at)| fresh_seed(s, b, at, now()))
                .or_else(|| storage.as_mut().and_then(|v| v.recover(global)));
            if let Some((seconds, sim)) = seed
                && sim == status.simulated
                && (!global || !sim)
                && let Some(a) = advisor.as_mut()
            {
                a.restore(seconds, sim);
            }
        }
        status.thermal = advisor
            .as_mut()
            .and_then(|a| a.poll(input, status.ac, status.simulated, now()));
        if let Some(store) = storage.as_mut()
            && let Some(r) = status.thermal
        {
            store.observe(r, status.simulated, global);
        }
        status.effective_times = effective_times;
        status.effective_curve_tag = effective_curve_tag;
        receipt = status.thermal;
        receipt_sim = status.simulated;
        publisher.send(status);
        published = true;
        if let Some(j) = &mut journal {
            j.capture(&publisher)
        }
        if let Some(f) = ready.take() {
            f()
        }
        if !protected && !global && t.saturating_sub(last_sent) >= 950 {
            last_sent = t;
            println!(
                "{}",
                json!({"observer":status,"elapsed_ms":start.elapsed().as_millis(),"attempt":attempts,"inner_failures":status.failures.saturating_sub(budget.failures)})
            );
        }
        std::thread::sleep(Duration::from_millis(275))
    }
    publisher.clear();
    if let Some(store) = storage.take() {
        store.finish();
    }
    if let Some(child) = current {
        child.retire()?
    }
    Ok(())
}
#[test]
fn timers_are_distinct() {
    assert_eq!(decision(2499), Decision::Running);
    assert_eq!(decision(2500), Decision::Late);
    assert_eq!(decision(7999), Decision::Late);
    assert_eq!(decision(8000), Decision::Recycle);
}

// Only the parent owns the job. No PID or external command is accepted.
pub fn protected(global: bool, scenario: &str) -> Result<(), String> {
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    let initial =
        serde_json::from_str::<Option<(u32, bool, u64)>>(&line).map_err(|e| e.to_string())?;
    let case = match (global, scenario) {
        (false, "pub-freeze" | "pub-exit" | "restart-freeze" | "restart-exit") => scenario,
        (_, "actual-freeze" | "actual-exit") => scenario,
        _ => "normal",
    };
    std::thread::Builder::new()
        .name("power-notices".into())
        .spawn(|| {
            for line in std::io::stdin().lines().map_while(Result::ok) {
                let Ok(epoch) = line.parse::<u64>() else {
                    break;
                };
                POWER.store(epoch, Ordering::Release);
            }
            STOP.store(true, Ordering::Release);
        })
        .map_err(|e| e.to_string())?;
    watch_impl(u64::MAX, global, case, || {}, true, initial)
}
pub fn guard(seconds: u64, global: bool, case: &str, ready: impl FnOnce()) -> Result<(), String> {
    guard_with_readers(seconds, global, case, ReaderMode::Off, ready)
}

pub fn guard_with_readers(
    seconds: u64,
    global: bool,
    case: &str,
    mode: ReaderMode,
    ready: impl FnOnce(),
) -> Result<(), String> {
    let mut sensors = match super::readers::Hub::open(global, mode) {
        Ok(hub) => hub,
        Err(error) if global => {
            event(
                global,
                json!({"event":"sensor_channel_unavailable","error":error.to_string()}),
            );
            None
        }
        Err(error) => return Err(error.to_string()),
    };
    let mut ready = Some(ready);
    let start = Instant::now();
    let mut next = case;
    let mut budget = Budget::default();
    let mut worker: Option<Service> = None;
    let mut epoch = 0;
    let mut last = now();
    let mut last_print = 0;
    let mut checkpoint = None;
    let mut checkpoint_at = 0;
    // Do not remain in START_PENDING forever if the IPC name is already owned.
    let startup_deadline = Instant::now() + Duration::from_secs(20);
    while !STOP.load(Ordering::Acquire) && (global || start.elapsed().as_secs() < seconds) {
        let t = now();
        if let Some(hub) = sensors.as_mut() {
            hub.tick(t, POWER.load(Ordering::Acquire));
        }
        if global && ready.is_some() && Instant::now() >= startup_deadline {
            return Err("No service publication during startup".into());
        }
        if worker.is_none() && t >= budget.next {
            if t.saturating_sub(checkpoint_at) >= 120000 {
                checkpoint = None;
            }
            match Service::start(next, true, global, true, checkpoint) {
                Ok(mut w) => {
                    epoch = POWER.load(Ordering::Acquire);
                    if epoch != 0 {
                        writeln!(w.gate, "{epoch}").map_err(|e| e.to_string())?;
                    }
                    worker = Some(w);
                }
                Err(e) => {
                    event(
                        global,
                        json!({"event":"publisher_start_failed","error":e.to_string()}),
                    );
                    budget.fail(t);
                }
            }
        }
        if let Some(w) = worker.as_mut() {
            let power = POWER.load(Ordering::Acquire);
            if t.saturating_sub(last) >= 2500 || epoch != power {
                w.beat = t;
                w.frame = None;
                budget.healthy = None;
            }
            let exit = w.poll(t, Some(power))?;
            if exit.is_none() && epoch != power {
                epoch = power;
                writeln!(w.gate, "{epoch}").map_err(|e| e.to_string())?;
            }
            let gap = t.saturating_sub(w.beat);
            if exit.is_some() || gap >= 16000 {
                worker.take().unwrap().retire()?;
                budget.fail(now());
                event(
                    global,
                    json!({"event":"publisher_recycle","gap_ms":gap,"exit":exit,"failures":budget.failures}),
                );
                next = match (case == "normal", exit.is_some()) {
                    (true, true) => "actual-exit",
                    (true, false) => "actual-freeze",
                    (false, true) => "restart-exit",
                    (false, false) => "restart-freeze",
                };
            } else if gap < 2500 && w.frame.is_some() {
                if let Some(frame) = w.frame
                    && let Some(r) = frame.thermal
                    && t < r.until
                    && (!global || !frame.simulated)
                {
                    checkpoint_at = frame.at.min(t);
                    checkpoint = (300..=86400).contains(&r.loaded_s).then_some((
                        r.loaded_s,
                        frame.simulated,
                        checkpoint_at,
                    ));
                }
                if w.frame.is_some_and(|frame| frame.health == Health::Normal)
                    && let Some(f) = ready.take()
                {
                    f()
                }
                budget.good(t);
                if !global && t.saturating_sub(last_print) >= 950 {
                    last_print = t;
                    println!(
                        "{}",
                        json!({"elapsed_ms":start.elapsed().as_millis(),"observer":bridge::read(false),"restarts":budget.failures})
                    );
                }
            } else {
                budget.healthy = None;
            }
        }
        last = t;
        std::thread::sleep(Duration::from_millis(300));
    }
    if let Some(hub) = sensors.as_mut() {
        hub.request_stop();
    }
    if let Some(mut w) = worker {
        let _ = writeln!(w.gate, "stop");
        let until = Instant::now() + Duration::from_millis(1400);
        while Instant::now() < until && w.child.try_wait().ok().flatten().is_none() {
            std::thread::sleep(Duration::from_millis(30))
        }
        w.retire()?;
    }
    if let Some(hub) = sensors
        && !hub.finish()
    {
        event(global, json!({"event":"native_sensor_close_unconfirmed"}));
        if !global {
            return Err("Read-only sensor shutdown not confirmed".into());
        }
    }
    Ok(())
}

fn fresh_seed(s: u32, b: bool, at: u64, t: u64) -> Option<(u32, bool)> {
    (t.checked_sub(at)? < 120000 && (300..=86400).contains(&s)).then_some((s, b))
}
#[test]
fn seed_expires_while_waiting_for_first_sensor() {
    assert_eq!(fresh_seed(900, true, 1, 120000), Some((900, true)));
    assert!(fresh_seed(900, true, 1, 120001).is_none());
    assert!(fresh_seed(900, true, 2, 1).is_none());
}

#[derive(Default)]
struct PowerInput {
    observed: Option<Option<bool>>,
    cutoff: Option<u64>,
}

impl PowerInput {
    fn admit(
        &mut self,
        ac: Option<bool>,
        input: Option<victus_lab::thermal::Input>,
        t: u64,
    ) -> Option<victus_lab::thermal::Input> {
        if self.observed.is_some() && self.observed != Some(ac) {
            self.cutoff = Some(t);
        }
        self.observed = Some(ac);
        ac?;
        input
            .filter(|sample| sample.valid(t) && self.cutoff.is_none_or(|cutoff| sample.at > cutoff))
    }
}

#[test]
fn discard_pulse_from_before_resume() {
    let frame = Snapshot {
        at: 1100,
        ..Snapshot::default()
    };
    assert!(!current_pulse(1100, frame, 1000, 1200, Some(0), Some(2)));
    assert!(current_pulse(1100, frame, 1000, 1200, Some(2), Some(2)));
    assert!(!current_pulse(1100, frame, 1000, 3600, Some(2), Some(2)));
}

#[test]
fn transition_rejects_telemetry_from_previous_supply() {
    use victus_lab::thermal::Input;
    let mut power = PowerInput::default();
    let sample = |at| {
        Some(Input {
            at,
            until: at + 2500,
            axes: [50., 45., 10., 5., 20., 10.],
        })
    };
    assert!(power.admit(Some(true), sample(1000), 1000).is_some());
    assert!(power.admit(Some(false), sample(1000), 1100).is_none());
    assert!(power.admit(Some(false), sample(1100), 1100).is_none());
    assert!(power.admit(Some(false), sample(1150), 1150).is_some());
    assert!(power.admit(None, sample(1200), 1200).is_none());
    assert!(power.admit(Some(true), sample(1200), 1300).is_none());
    assert!(power.admit(Some(true), sample(1400), 1400).is_some());
}
