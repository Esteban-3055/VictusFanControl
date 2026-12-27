//! The policy lives on the engine thread, not in the UI message loop.
use crate::{
    activity::{Detector, Signals},
    gpu::{Gpu, Supervisor},
    idle::{self, Policy, Settings, Target},
    live::{Live, Observer},
    monitor::{Reading, now},
    runtime::State,
};
#[derive(Clone, Default, PartialEq)]
pub struct Config {
    pub settings: Settings,
    pub inspect: bool,
    pub native_gpu: bool,
}
#[derive(Clone)]
pub struct Report {
    pub info: String,
    pub signals: String,
    pub target: Option<Target>,
    pub stage: usize,
    pub live: Live,
    pub gpu: Option<Gpu>,
    pub gpu_starts: u32,
    pub source: String,
}
pub struct Engine {
    policy: Policy,
    watch: Option<Detector>,
    boot: u64,
    retry_at: u64,
    active: Option<Settings>,
    observer: Option<Observer>,
    last: Live,
    gpu: Supervisor,
}
impl Engine {
    pub fn new(legacy: bool) -> Self {
        Self {
            policy: Policy::default(),
            watch: None,
            boot: now(),
            retry_at: 0,
            active: None,
            observer: if legacy { Observer::start().ok() } else { None },
            last: Live::default(),
            gpu: Supervisor::default(),
        }
    }
    pub fn step(&mut self, cfg: &Config, state: &State, system: Reading) -> Report {
        let at = now();
        if let Some(v) = self.observer.as_ref().and_then(Observer::sample) {
            self.last = v;
        }
        let gpu = self.gpu.poll(cfg.native_gpu && system.mains == Some(true));
        let mut live = self.last;
        if let Some(g) = gpu {
            live.values[1] = g.temp;
            live.values[5] = g.load;
            live.expires[1] = g.at + 3000;
            live.expires[5] = g.at + 3000;
        }
        if live.expires[4] <= at
            && let Some(cpu) = system.cpu
        {
            live.values[4] = cpu as i32;
            live.expires[4] = at + 1500;
        }
        let c = &cfg.settings;
        let idle = if c.minutes > 0 { idle::idle_ms() } else { None };
        let available = state.engine.enabled[0] && state.retry[0] == 0;
        // Pay detector startup only if an idle transition can actually happen.
        // Keep an existing detector warm across short bursts of load.
        let eligible = available && can_enter(c, system, live.visible(at));
        let need = c.minutes > 0
            && (cfg.inspect
                || (at.saturating_sub(self.boot) >= 4000
                    && (self.active.is_some() || eligible)
                    && idle.is_some_and(|m| m + 15000 >= c.minutes * 60000)));
        let request = need.then_some(c);
        if self.active.as_ref() != request {
            if need && self.watch.is_none() && at >= self.retry_at {
                self.watch = Detector::start().ok();
                self.retry_at = at + 30000;
            }
            if let Some(w) = self.watch.as_mut() {
                w.configure(request.unwrap_or(&Settings::default()))
            }
            self.active = request.filter(|_| self.watch.is_some()).cloned();
        }
        let signals = self
            .watch
            .as_ref()
            .filter(|_| need)
            .map_or_else(Signals::default, |w| w.sample(at));
        let mut info = self.policy.review(
            at,
            c,
            idle,
            if available {
                system
            } else {
                Reading::default()
            },
            live.visible(at),
            &signals,
        );
        if !available {
            info = "Límites de CPU inactivos o en recuperación".into()
        }
        let stage = self.policy.stage;
        let v = live.visible(at);
        let legacy = v[0] >= 0 || v[2] >= 0 || v[3] >= 0 || v[1] >= 0 && gpu.is_none();
        let source = match (legacy, gpu.is_some()) {
            (true, true) => "NVML + 1.15.9   /   Solo lectura",
            (true, false) => "Sensores 1.15.9   /   Solo lectura",
            (false, true) => "Windows + NVML   /   Solo lectura",
            (false, false) => "Windows   /   Datos parciales",
        }
        .into();
        Report {
            info,
            stage,
            target: available.then_some(c.levels.target[stage]),
            signals: signals.label(c),
            live,
            gpu,
            gpu_starts: self.gpu.starts,
            source,
        }
    }
}

fn can_enter(c: &Settings, system: Reading, live: [i32; 6]) -> bool {
    system.mains.is_some()
        && system.cpu.is_some_and(|v| v <= c.cpu as u32)
        && live.iter().all(|v| *v >= 0)
        && live[4] <= c.cpu
        && live[5] <= c.gpu
}
#[test]
fn skip_expensive_probe_without_idle_candidate() {
    let c = Settings::default();
    let r = Reading {
        mains: Some(true),
        cpu: Some(5),
        battery: None,
    };
    let live = [54, 44, 0, 0, c.cpu, c.gpu];
    assert!(can_enter(&c, r, live));
    assert!(!can_enter(&c, Reading { cpu: Some(99), ..r }, live));
    for i in 0..6 {
        let mut missing = live;
        missing[i] = -1;
        assert!(!can_enter(&c, r, missing));
    }
}
