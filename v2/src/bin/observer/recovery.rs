use super::*;

#[derive(Default)]
struct Slot {
    samples: Samples,
    state: ReaderState,
    since: u64,
    starts: u32,
    failures: u32,
}
impl Slot {
    fn reset(&mut self, state: ReaderState) {
        self.samples = Samples::default();
        self.since = now();
        self.state = state;
    }
    fn status(&self, t: u64) -> ReaderState {
        let limit = if self.state == ReaderState::Starting {
            10000
        } else {
            2500
        };
        if matches!(self.state, ReaderState::Live | ReaderState::Starting)
            && t.saturating_sub(self.since) >= limit
        {
            ReaderState::Waiting
        } else {
            self.state
        }
    }
    fn retry(&mut self) -> u64 {
        self.reset(ReaderState::Retry);
        self.failures = (self.failures + 1).min(6);
        (1000u64 << (self.failures - 1)).min(30000)
    }
}
type Shared = Arc<Mutex<Slot>>;
pub struct Probes {
    slots: [Shared; 2],
    stop: Arc<AtomicBool>,
    simulated: bool,
    readers: Vec<thread::JoinHandle<bool>>,
}
impl Drop for Probes {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release)
    }
}
impl Probes {
    pub fn start(
        seconds: u64,
        simulate: Option<&'static str>,
        enabled: [bool; 2],
    ) -> Result<Self, String> {
        Self::start_inner(seconds, simulate, enabled, false)
    }

    #[cfg(feature = "reader-service-test")]
    pub fn start_for_fault_test(seconds: u64, enabled: [bool; 2]) -> Result<Self, String> {
        Self::start_inner(seconds, None, enabled, true)
    }

    fn start_inner(
        seconds: u64,
        simulate: Option<&'static str>,
        enabled: [bool; 2],
        wait_for_fault_marker: bool,
    ) -> Result<Self, String> {
        #[cfg(not(feature = "reader-service-test"))]
        let _ = wait_for_fault_marker;
        if simulate.is_none() && legacy_present() {
            return Err("1.x active or process inventory unavailable. No direct reads.".into());
        }
        #[cfg(feature = "reader-service-test")]
        let fault_directory = wait_for_fault_marker
            .then(|| {
                std::env::current_exe()
                    .map_err(|error| error.to_string())?
                    .parent()
                    .map(std::path::Path::to_path_buf)
                    .ok_or_else(|| "Missing service executable directory".to_owned())
            })
            .transpose()?;
        let mut p = Self {
            slots: Default::default(),
            stop: Default::default(),
            simulated: simulate.is_some(),
            readers: Vec::new(),
        };
        for (i, (kind, slot)) in ["cpu", "rpm"]
            .into_iter()
            .zip(p.slots.iter().cloned())
            .enumerate()
        {
            if !enabled[i] {
                continue;
            }
            #[cfg(feature = "reader-service-test")]
            let fault_marker = fault_directory.as_ref().map(|path| {
                path.join(format!("lab-fault-{kind}.request"))
                    .to_string_lossy()
                    .replace('\'', "''")
            });
            let stop = p.stop.clone();
            let reader = thread::Builder::new()
                .name(format!("watch-{kind}"))
                .spawn(move || {
                    let mut delay = 0;
                    while pause(&stop, delay) {
                        if simulate.is_none() && legacy_present() {
                            slot.lock().unwrap().reset(ReaderState::Off);
                            break;
                        }
                        let attempt = {
                            let mut s = slot.lock().unwrap();
                            s.reset(ReaderState::Starting);
                            s.starts += 1;
                            s.starts
                        };
                        let mut cmd = if let Some(failed) = simulate {
                            let Ok(exe) = std::env::current_exe() else {
                                break;
                            };
                            let mut cmd = Command::new(exe);
                            cmd.args([
                                "--fixture-reader",
                                kind,
                                if failed == "long" && kind == "rpm" && attempt == 1 {
                                    "long"
                                } else if kind == failed && attempt == 1 {
                                    "stall"
                                } else {
                                    "normal"
                                },
                            ]);
                            cmd
                        } else {
                            let script = include_str!("probe.ps1")
                                .replace("PROBE_KIND", kind)
                                .replace("PROBE_PARENT", &std::process::id().to_string())
                                .replace("PROBE_SECONDS", &seconds.to_string());
                            #[cfg(feature = "reader-service-test")]
                            let script = if let Some(marker) =
                                fault_marker.as_deref()
                            {
                                script.replace(
                                    "# TEST_FAILURE_AT_READ_BOUNDARY",
                                    &format!(
                                        "if ([IO.File]::Exists('{marker}')) {{ [IO.File]::Delete('{marker}'); [Console]::WriteLine('lab-test-fault'); break }}"
                                    ),
                                )
                            } else {
                                script
                            };
                            let mut cmd = Command::new(
                                r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
                            );
                            cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
                            cmd
                        };
                        let retired = run_child(&mut cmd, kind, &slot, &stop);
                        let mut s = slot.lock().unwrap();
                        if !retired {
                            s.reset(ReaderState::Uncertain);
                            return false;
                        }
                        delay = s.retry();
                    }
                    true
                })
                .map_err(|e| e.to_string())?;
            p.readers.push(reader);
        }
        Ok(p)
    }

    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Release);
    }
    pub fn closed(&mut self) -> Option<bool> {
        if self.readers.iter().any(|r| !r.is_finished()) {
            return None;
        }
        let mut clean = true;
        for reader in self.readers.drain(..) {
            clean &= reader.join().is_ok_and(|retired| retired);
        }
        Some(clean)
    }
    pub fn finish(mut self) -> Result<(), String> {
        self.request_stop();
        drain_readers(std::mem::take(&mut self.readers), Duration::from_secs(3))
    }
    pub fn limits(&self, t: u64) -> Option<[u32; 2]> {
        let slot = self.slots[0].lock().ok()?;
        if slot.status(t) != ReaderState::Live || self.simulated {
            return None;
        }
        slot.samples
            .limits
            .filter(|(at, _)| t.checked_sub(*at).is_some_and(|age| age < 2500))
            .map(|(_, pair)| pair)
    }
    pub fn sample(&self, s: &mut Snapshot, t: u64) -> [u32; 2] {
        s.simulated = self.simulated;
        std::array::from_fn(|i| self.sample_one(i, s, t))
    }
    pub fn sample_one(&self, i: usize, s: &mut Snapshot, t: u64) -> u32 {
        let slot = self.slots[i].lock().unwrap();
        s.readers[i] = slot.status(t);
        if s.readers[i] == ReaderState::Live {
            slot.samples.attach(s, t)
        }
        slot.starts
    }
}
fn drain_readers(readers: Vec<thread::JoinHandle<bool>>, timeout: Duration) -> Result<(), String> {
    let until = std::time::Instant::now() + timeout;
    while readers.iter().any(|r| !r.is_finished()) {
        if std::time::Instant::now() >= until {
            return Err(
                "Native reader did not confirm closure. Do not start another probe.".into(),
            );
        }
        thread::sleep(Duration::from_millis(20));
    }
    if readers
        .into_iter()
        .all(|thread| thread.join().is_ok_and(|closed| closed))
    {
        Ok(())
    } else {
        Err("Native reader ended without a confirmed clean closure.".into())
    }
}

#[test]
fn native_drain_requires_positive_confirmation() {
    assert!(drain_readers(vec![thread::spawn(|| true)], Duration::from_secs(1)).is_ok());
    assert!(drain_readers(vec![thread::spawn(|| false)], Duration::from_secs(1)).is_err());
    let (tx, rx) = std::sync::mpsc::channel();
    let blocked = thread::spawn(move || rx.recv().is_ok());
    assert!(drain_readers(vec![blocked], Duration::from_millis(20)).is_err());
    tx.send(()).unwrap();
}

fn pause(stop: &AtomicBool, ms: u64) -> bool {
    let until = now() + ms;
    while !stop.load(Ordering::Acquire) {
        let left = until.saturating_sub(now());
        if left == 0 {
            return true;
        }
        thread::sleep(Duration::from_millis(left.min(100)));
    }
    false
}
// Only the owning thread can block on its child. The host never waits for it.
// A pending native read is never duplicated, even when its deadline expires.
fn run_child(cmd: &mut Command, kind: &str, slot: &Shared, stop: &AtomicBool) -> bool {
    let Ok(mut child) = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .creation_flags(0x08000000)
        .spawn()
    else {
        return true;
    };
    let mut input = child.stdin.take().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut completed = false;
    let mut good = 0u64;
    if let Some(Ok(first)) = lines.next() {
        completed = first == "fault" || first == "ready";
        if first == "ready" {
            while pause(stop, if good == 0 { 0 } else { 1000 }) {
                let sent = now();
                completed = false;
                if input.write_all(b"read\n").is_err() {
                    break;
                }
                let Some(Ok(line)) = lines.next() else { break };
                completed = true;
                let t = now();
                #[cfg(feature = "reader-service-test")]
                if line == "lab-test-fault" {
                    crate::guardian::log_injected_sensor_fault(kind, t);
                    break;
                }
                if matches!(line.as_str(), "fault" | "done") || t.saturating_sub(sent) >= 2500 {
                    break;
                }
                let mut s = slot.lock().unwrap();
                s.samples.accept(kind, &line, t);
                let stamp = if kind == "cpu" {
                    s.samples
                        .cpu
                        .and_then(|(at, c, p)| (c.is_some() || p.is_some()).then_some(at))
                } else {
                    s.samples.fan.map(|f| f.0)
                };
                let Some(at) = stamp.filter(|&v| v >= sent) else {
                    break;
                };
                s.state = ReaderState::Live;
                s.since = at;
                good += 1;
                if good >= 3 {
                    s.failures = 0
                }
            }
        }
    }
    slot.lock().unwrap().reset(ReaderState::Waiting);
    drop(input);
    // A clean shutdown must precede replacement, including disposal of PawnIO.
    let clean = child.wait().is_ok_and(|v| v.success());
    clean && completed
}
pub fn fixture(kind: &str, stall: &str) {
    println!("ready");
    for (i, line) in std::io::stdin().lines().enumerate() {
        if line.as_deref().ok() != Some("read") {
            return;
        }
        let t = now();
        if stall == "long" && i == 3 {
            thread::sleep(Duration::from_secs(14));
        } else if stall == "stall" && i == 3 {
            thread::sleep(Duration::from_millis(4300))
        }
        if kind == "cpu" {
            println!("{t} 6553600 2149449728 2560 {}", i * 20480)
        } else {
            println!("{t} 32 35")
        }
    }
}
#[test]
fn timeout_is_not_permission_to_retry() {
    let mut s = Slot {
        state: ReaderState::Live,
        since: 10,
        ..Default::default()
    };
    assert_eq!(s.status(2510), ReaderState::Waiting);
    assert_eq!(s.failures, 0);
    assert_eq!(
        (0..7).map(|_| s.retry()).collect::<Vec<_>>(),
        [1000, 2000, 4000, 8000, 16000, 30000, 30000]
    );
    s.reset(ReaderState::Uncertain);
    assert_eq!(s.status(u64::MAX), ReaderState::Uncertain);
}
#[test]
fn confirmed_fault_can_retry_but_broken_pipe_cannot() {
    for (response, expected) in [("fault", true), ("done", true), ("", false)] {
        let mut cmd = Command::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
        let reply = if response.is_empty() {
            String::new()
        } else {
            format!("[Console]::WriteLine('{response}')")
        };
        let script = format!("[Console]::WriteLine('ready'); $null=[Console]::ReadLine(); {reply}");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
        let slot = Shared::default();
        assert_eq!(
            run_child(&mut cmd, "rpm", &slot, &AtomicBool::new(false)),
            expected
        );
    }
}

#[derive(Default)]
pub struct Diagnosis {
    previous: [ReaderState; 2],
    waiting: [Option<u64>; 2],
    reported: [u64; 2],
}
impl Diagnosis {
    pub fn review(&mut self, s: &Snapshot, starts: [u32; 2], t: u64) {
        for (i, state) in s.readers.iter().copied().enumerate() {
            let last = self.previous[i];
            let changed = state != last;
            if matches!(state, ReaderState::Waiting | ReaderState::Uncertain) {
                self.waiting[i].get_or_insert(t);
            }
            let duration = self.waiting[i].map_or(0, |a| t.saturating_sub(a));
            let threshold = if duration >= 60000 {
                60000
            } else if duration >= 30000 {
                30000
            } else if duration >= 10000 {
                10000
            } else {
                0
            };
            if changed || threshold > self.reported[i] {
                self.reported[i] = threshold;
                let event = if state == ReaderState::Live && self.waiting[i].is_some() {
                    "reader_recovered"
                } else if changed {
                    "reader_state"
                } else {
                    "prolonged_wait"
                };
                eprintln!(
                    "{}",
                    serde_json::json!({"at":t,"event":event,"source":(["PawnIO","WMI"][i]),"state":state,"previous":last,"duration_ms":duration,"starts":starts[i],"simulated":s.simulated})
                );
            }
            self.previous[i] = state;
            if matches!(state, ReaderState::Off | ReaderState::Live) {
                self.waiting[i] = None;
                self.reported[i] = 0;
            }
        }
    }
}
#[test]
fn long_wait_is_reported_once_and_clears_independently() {
    let mut d = Diagnosis::default();
    let mut s = Snapshot {
        readers: [ReaderState::Waiting; 2],
        ..Default::default()
    };
    for t in [100, 10100, 10200] {
        d.review(&s, [1, 1], t)
    }
    assert_eq!(d.reported, [10000; 2]);
    s.readers[0] = ReaderState::Live;
    d.review(&s, [2, 1], 30100);
    assert_eq!(d.reported, [0, 30000]);
    d.review(&s, [2, 1], 60100);
    assert_eq!(d.reported, [0, 60000]);
}
