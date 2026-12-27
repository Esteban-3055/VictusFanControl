//! Simulation only. The UI owns drafts. This worker owns mode, recovery and timers.
use crate::{
    Engine, Mode, Phase,
    monitor::{Monitor, Reading, now},
};
use std::{
    sync::{
        Arc, Mutex,
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    thread,
    time::Duration,
};
const GAP: u64 = 5000;

/// These normalized receipts are for the simulated adapters only. An absent
/// value or an incomplete operation never authorizes a second write.
#[derive(Clone, Copy, Debug)]
pub enum Readback {
    Cpu {
        pl1_matches: bool,
        pl2_matches: bool,
    },
    Gpu {
        limit_matches: bool,
        driver_ready: bool,
    },
    Ctgp {
        policy_matches: bool,
        completed: bool,
    },
    Base {
        lease_is_ours: bool,
        output_acknowledged: bool,
    },
}
impl Readback {
    pub fn simulated_ok(i: usize) -> Option<Self> {
        Some(match i {
            0 => Self::Cpu {
                pl1_matches: true,
                pl2_matches: true,
            },
            1 => Self::Gpu {
                limit_matches: true,
                driver_ready: true,
            },
            2 => Self::Ctgp {
                policy_matches: true,
                completed: true,
            },
            3 => Self::Base {
                lease_is_ours: true,
                output_acknowledged: true,
            },
            _ => return None,
        })
    }
    fn confirms(self, i: usize) -> bool {
        matches!(
            (i, self),
            (
                0,
                Self::Cpu {
                    pl1_matches: true,
                    pl2_matches: true
                }
            ) | (
                1,
                Self::Gpu {
                    limit_matches: true,
                    driver_ready: true
                }
            ) | (
                2,
                Self::Ctgp {
                    policy_matches: true,
                    completed: true
                }
            ) | (
                3,
                Self::Base {
                    lease_is_ours: true,
                    output_acknowledged: true
                }
            )
        )
    }
}
#[derive(Debug, Clone, Copy)]
pub enum Action {
    Mode(Mode),
    Toggle(usize),
    Ac(bool),
    Interrupt,
    // Several sources can report the same ownership loss. A real new wake
    // still invalidates outstanding receipts, even during recovery.
    Loss,
    UnverifiedRelease,
    Receipt,
    Sample(bool),
    Fault(usize),
    // Simulation of an independent verified read-back, never a write.
    Confirm(usize, u64, Readback),
    Wake,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub engine: Engine,
    pub retry: [u32; 4],
    due: [u64; 4],
    pub incident: [u64; 4],
    fault_at: [u64; 4],
    last: Option<u64>,
    started: u64,
    seq: u64,
    valid_at: Option<u64>,
}
impl State {
    fn wake(&mut self, t: u64) {
        self.engine.interrupt();
        self.valid_at = None;
        self.started = t;
        for j in 0..4 {
            if self.retry[j] > 0 {
                self.due[j] = t + 1000
            }
        }
    }
    pub fn tick(&mut self, t: u64) {
        if self.last.is_some_and(|old| t.saturating_sub(old) >= GAP) {
            self.wake(t)
        }
        self.last = Some(t);
        if self.valid_at.is_some_and(|v| t.saturating_sub(v) >= 2000) {
            if matches!(self.engine.phase, Phase::Qualifying(_)) {
                self.engine.phase = Phase::Qualifying(0);
            }
            self.valid_at = None;
        }
        for j in 0..4 {
            if self.retry[j] != 0 && t >= self.due[j] && self.engine.active(j) {
                // A deadline allows another read-only check. Time cannot certify success.
                self.retry[j] = self.retry[j].saturating_add(1);
                self.due[j] = t.saturating_add(match self.retry[j] {
                    2 => 2000,
                    3 => 4000,
                    4 => 8000,
                    5 => 16000,
                    _ => 30000,
                });
            }
        }
    }
    pub fn apply(&mut self, a: Action, generation: u64, sent: u64, t: u64) {
        self.tick(t);
        let current = generation == self.engine.generation
            && sent >= self.started
            && sent <= t
            && t - sent < 2000;
        match a {
            Action::Wake => self.wake(t),
            Action::Interrupt if current => self.wake(t),
            Action::Loss if current && self.engine.phase != Phase::AwaitingRelease => self.wake(t),
            Action::UnverifiedRelease if current => self.engine.simulate_receipt(generation, false),
            Action::Mode(m) if m == Mode::Firmware || current => self.engine.request(m),
            Action::Toggle(i) if i < 4 && current => {
                self.engine.enabled[i] = !self.engine.enabled[i];
                self.retry[i] = 0;
                self.due[i] = 0;
            }
            Action::Ac(ac) if current => {
                if self.engine.on_ac != ac && self.retry[2] != 0 {
                    self.incident[2] = self.incident[2].saturating_add(1);
                    self.fault_at[2] = t;
                }
                self.engine.on_ac = ac
            }
            Action::Receipt if current && self.engine.phase == Phase::AwaitingRelease => {
                self.engine.simulate_receipt(generation, true);
                self.started = t;
            }
            Action::Sample(fresh) if generation == self.engine.generation => {
                if self.valid_at.is_some_and(|v| sent < v) {
                    return;
                }
                self.seq += 1;
                self.engine
                    .sample(generation, self.seq, current && fresh, 58., 51.);
                self.valid_at = match self.engine.phase {
                    Phase::Qualifying(n) if n > 0 => Some(sent),
                    _ => None,
                };
            }
            Action::Fault(i) if i < 4 && current && self.engine.active(i) && self.retry[i] == 0 => {
                self.fault_at[i] = t;
                self.incident[i] = self.incident[i].saturating_add(1);
                self.retry[i] = 1;
                self.due[i] = t + 1000
            }
            Action::Confirm(i, id, proof)
                if i < 4
                    && current
                    && self.engine.active(i)
                    && self.retry[i] > 0
                    && self.incident[i] == id
                    && proof.confirms(i)
                    && sent >= self.fault_at[i] =>
            {
                self.retry[i] = 0;
                self.due[i] = 0;
            }
            _ => {}
        }
    }
}
#[derive(Clone)]
pub struct Frame {
    pub energy: crate::energy::Report,
    pub state: State,
    pub reading: Reading,
    pub at: u64,
    pub done: u64,
}
pub struct Worker {
    cfg: Arc<Mutex<crate::energy::Config>>,
    tx: Option<SyncSender<(Action, u64, u64)>>,
    latest: Arc<Mutex<Option<Frame>>>,
    task: Option<thread::JoinHandle<()>>,
}
impl Worker {
    pub fn start() -> std::io::Result<Self> {
        Self::with_sources(false)
    }
    pub fn configure(&self, c: crate::energy::Config) {
        *self.cfg.lock().unwrap() = c;
    }
    pub fn with_sources(legacy: bool) -> std::io::Result<Self> {
        let cfg = Arc::new(Mutex::new(crate::energy::Config::default()));
        let settings = cfg.clone();
        let (tx, rx) = mpsc::sync_channel(32);
        let latest = Arc::new(Mutex::new(None));
        let slot = latest.clone();
        let task = thread::Builder::new()
            .name("victus-sim".into())
            .spawn(move || {
                let mut state = State::default();
                let mut energy = crate::energy::Engine::new(legacy);
                let mut monitor = Monitor::default();
                let mut reading = Reading::default();
                let mut next = 0;
                let mut done = 0;
                loop {
                    let t = now();
                    if t >= next {
                        if t.saturating_sub(next) >= GAP {
                            monitor = Monitor::default();
                        }
                        reading = monitor.read();
                        next = t + 1000;
                    }
                    let at = now();
                    state.tick(at);
                    let options = settings.lock().unwrap().clone();
                    let report = energy.step(&options, &state, reading);
                    *slot.lock().unwrap() = Some(Frame {
                        energy: report,
                        state: state.clone(),
                        reading,
                        at,
                        done,
                    });
                    match rx.recv_timeout(Duration::from_millis(next.saturating_sub(at).min(500))) {
                        Ok((a, g, sent)) => {
                            state.apply(a, g, sent, now());
                            done += 1;
                        }
                        Err(RecvTimeoutError::Timeout) => (),
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                }
            })?;
        Ok(Self {
            cfg,
            tx: Some(tx),
            latest,
            task: Some(task),
        })
    }
    pub fn send(&self, a: Action, g: u64) -> bool {
        self.tx.as_ref().unwrap().try_send((a, g, now())).is_ok()
    }
    pub fn poll(&self) -> Option<Frame> {
        self.latest.try_lock().ok()?.take()
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(t) = self.task.take() {
            let _ = t.join();
        }
    }
}
