//! Advisory only. Service owns both curves. Producers supply observations only.
use crate::{demand::Profile, live::Live};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Input {
    pub at: u64,
    pub until: u64,
    pub axes: [f64; 6],
}
impl Input {
    pub fn valid(&self, t: u64) -> bool {
        self.at > 0
            && self.at <= t
            && t < self.until
            && self.until - self.at <= 2500
            && self
                .axes
                .iter()
                .zip([125., 125., 300., 300., 100., 100.])
                .all(|(x, max)| (0.0..=max).contains(x))
    }
    // Use the oldest contributing sensor as the sample clock. Repeated frames
    // from a faster reader cannot turn a stalled GPU into fresh telemetry.
    pub fn physical(s: &crate::bridge::Snapshot, g: crate::gpu::Gpu, t: u64) -> Option<Self> {
        if !g.valid(t)
            || s.simulated
            || s.readers[0] != crate::bridge::ReaderState::Live
            || s.at > t
            || s.cpu_at > t
            || s.ac != Some(true)
        {
            return None;
        }
        let at = s.cpu_at.min(g.at).min(s.at);
        let v = Self {
            at,
            until: at.checked_add(2500)?,
            axes: [
                s.package? as f64,
                g.temp as f64,
                s.watts_mw? as f64 / 1000.,
                g.watts,
                s.cpu_load? as f64,
                g.load as f64,
            ],
        };
        v.valid(t).then_some(v)
    }
    pub fn legacy(s: Live, t: u64) -> Option<Self> {
        let [cpu, gpu, _, _, cl, gl] = s.visible(t);
        let until = [
            s.arrival + 2500,
            s.expires[0].saturating_sub(2500),
            s.expires[1].saturating_sub(2500),
            s.power_until[0],
            s.power_until[1],
        ]
        .into_iter()
        .min()?;
        let v = Self {
            at: s.arrival,
            until,
            axes: [
                cpu as f64, gpu as f64, s.power[0], s.power[1], cl as f64, gl as f64,
            ],
        };
        v.valid(t).then_some(v)
    }
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub struct Report {
    pub until: u64,
    pub loaded_s: u32,
    pub remaining_s: u32,
    pub level: u32,
    pub raw: u32,
    pub loaded: bool,
}
impl Report {
    pub fn label(self) -> String {
        let phase = if self.loaded {
            format!("Carga · {} min", self.loaded_s / 60)
        } else if self.remaining_s > 0 {
            format!("Enfriamiento · {} s restantes", self.remaining_s)
        } else {
            "Descenso normal".into()
        };
        format!("Estimación · {phase} · Nivel {} de 54", self.level)
    }
}
#[derive(Default)]
pub struct Memory {
    last: Option<Input>,
    busy: bool,
    load: u64,
    times: crate::times::Times,
    idle: u64,
    cool: u64,
    level: f64,
    cpu_window: std::collections::VecDeque<(u64, f64)>,
    filtered_cpu: Option<f64>,
    down: u64,
    output: u32,
    up: Option<(u64, u32)>,
    protected_until: u64,
    ac: Option<bool>,
}
impl Memory {
    fn duration(&self) -> u64 {
        let index = match self.load / 60000 {
            0..=4 => return 0,
            5..=14 => 0,
            15..=29 => 1,
            30..=59 => 2,
            _ => 3,
        };
        self.times.seconds[index] as u64 * 1000
    }
    pub fn interrupt(&mut self) {
        self.last = None;
        self.up = None;
        self.cpu_window.clear();
        self.filtered_cpu = None;
        self.cool = 0;
        self.idle = 0;
        self.down = 0;
        if self.duration() == 0 {
            self.load = 0;
        }
    }
    pub fn update(&mut self, p: &Profile, ac: bool, s: Input, t: u64) -> Option<Report> {
        if !s.valid(t) {
            return None;
        }
        if let Some(old) = self.last {
            if old.at >= s.at {
                return None;
            }
            if s.at - old.at >= 2500 || s.at > old.until {
                self.interrupt();
            }
        }
        let [cpu, gpu, cw, gw, cl, gl] = s.axes;
        // Only smooth ordinary demand. Raw protection always bypasses both filters.
        self.cpu_window.push_back((s.at, cpu));
        let cutoff = s.at.saturating_sub(2000);
        while self.cpu_window.get(1).is_some_and(|(at, _)| *at <= cutoff) {
            self.cpu_window.pop_front();
        }
        let confirmed = self.cpu_window.iter().fold(cpu, |m, (_, v)| m.min(*v));
        let mut axes = s.axes;
        axes[0] = confirmed;
        let emergency = cpu >= 85. || gpu >= 78.;
        let target = p
            .evaluate(if emergency { s.axes } else { axes }, cpu)?
            .level;
        let busy = cl >= 50. || gl >= 50. || cw >= 25. || gw >= 35.;
        let dt = self.last.map_or(0, |v| s.at - v.at);
        let warming = self.last.is_some_and(|v| {
            self.filtered_cpu.is_some_and(|old| confirmed >= old + 3.) || gpu >= v.axes[1] + 3.
        });
        self.filtered_cpu = Some(confirmed);
        // A stable return below both cold thresholds permits earlier release.
        // This never lowers the instantaneous thermal floor.
        if !busy
            && !self.busy
            && !warming
            && cpu < 45.
            && gpu < 40.
            && self
                .last
                .is_some_and(|v| v.axes[0] < 45. && v.axes[1] < 40.)
        {
            self.cool += dt;
        } else {
            self.cool = 0;
        }
        if busy {
            if self.busy {
                self.load = self.load.saturating_add(dt).min(86400000);
            }
            self.idle = 0;
        } else if warming || cpu >= 85. || gpu >= 78. {
            self.idle = 0;
        } else if !self.busy {
            self.idle += dt;
            let hold = self.duration();
            if (hold == 0 && self.idle > 30000)
                || (hold > 0 && (self.idle >= hold || self.cool >= 60000.max(hold / 2)))
            {
                self.load = 0;
            }
        }
        let hold = self.duration();
        if ac {
            // The battery staircase can lag behind the filtered target.
            // Reconnecting must not discard a protective step in one sample.
            if self.ac == Some(false) {
                self.level = self.level.max(self.output as f64);
                self.down = 0;
            }
            // Preserve the AC response: isolated CPU spikes must not create
            // a new 30s hold on every sample.
            self.up = None;
            if emergency {
                self.down = 0;
            } else if self.level == 0. || (self.last.is_none() && target > self.level) {
                self.level = target;
                self.down = 0;
            } else if target >= self.level {
                self.level = target + (self.level - target) * (-(dt as f64) / 8000.).exp();
                self.down = 0;
            } else if self.ac != Some(ac) || self.last.is_none() {
                self.down = 0;
            } else {
                let (wait, tau) = if hold > 0 {
                    (10000, 20000.)
                } else {
                    (4000, 10000.)
                };
                if self.down == 0 {
                    self.down = s.at;
                }
                if s.at - self.down >= wait {
                    self.level = target + (self.level - target) * (-(dt as f64) / tau).exp();
                    if self.level - target < 0.5 {
                        self.level = target;
                    }
                }
            }
            self.output = if emergency {
                target.max(self.level).ceil() as u32
            } else {
                self.level.ceil() as u32
            };
        } else {
            // The EMA updates even while a downward step awaits confirmation.
            // An AC transition cancels only the confirmation, not the current level.
            if self.ac != Some(ac) {
                self.down = 0;
                self.up = None;
            }
            if emergency {
                self.protected_until = s.at.saturating_add(30000);
                self.output = self.output.max(target.ceil() as u32);
                self.down = 0;
                self.up = None;
            } else {
                if self.level == 0. || (self.last.is_none() && target > self.level) {
                    self.level = target;
                }
                let tau = if target >= self.level {
                    8000.
                } else if hold > 0 {
                    20000.
                } else {
                    10000.
                };
                self.level = target + (self.level - target) * (-(dt as f64) / tau).exp();
                let demand = (self.level * 10.).round() / 10.;
                let request = demand.ceil() as u32;
                if self.output == 0 {
                    self.output = request;
                }
                if request > self.output {
                    self.down = 0;
                    let (since, floor) = self.up.get_or_insert((s.at, request));
                    *floor = (*floor).min(request);
                    if s.at - *since >= 3000 {
                        self.output = (*floor).min(self.output + 1);
                        self.up = None;
                    }
                } else {
                    self.up = None;
                    let floor = 10;
                    if request == self.output
                        || s.at < self.protected_until
                        || (request > floor && demand > self.output as f64 - 2.)
                    {
                        self.down = 0;
                    } else {
                        if self.down == 0 {
                            self.down = s.at;
                        }
                        if s.at - self.down >= if hold > 0 { 10000 } else { 4000 } {
                            self.output -= 1;
                            self.down = 0;
                        }
                    }
                }
            }
        }
        self.busy = busy;
        self.last = Some(s);
        self.ac = Some(ac);
        Some(Report {
            until: s.until,
            loaded_s: (self.load / 1000) as u32,
            remaining_s: if busy {
                0
            } else {
                hold.saturating_sub(self.idle).div_ceil(1000) as u32
            },
            level: self.output,
            raw: target.ceil() as u32,
            loaded: busy,
        })
    }
}

pub struct Advisor {
    profiles: [Profile; 2],
    memory: Memory,
    last: Option<Report>,
    source: Option<bool>,
}
impl Advisor {
    pub fn new() -> Option<Self> {
        Some(Self {
            profiles: Profile::thermal_defaults()?,
            memory: Memory::default(),
            last: None,
            source: None,
        })
    }
    pub fn set_curves(&mut self, profiles: &crate::Profiles) {
        if !profiles.valid() {
            return;
        }
        let mut next = self.profiles.clone();
        next[0].use_curve(&profiles.curves[1]);
        next[1].use_curve(&profiles.curves[0]);
        if next != self.profiles {
            self.profiles = next;
            self.pause();
        }
    }

    // A restarted publisher may retain a qualified workload from its parent.
    // Never restore readings, elapsed idle time or a previously issued request.
    pub fn restore(&mut self, loaded_s: u32, simulated: bool) {
        if (300..=86400).contains(&loaded_s) && self.source.is_none() {
            self.source = Some(simulated);
            self.memory.load = loaded_s as u64 * 1000;
        }
    }
    pub fn set_times(&mut self, times: crate::times::Times) {
        if times.valid() && times != self.memory.times {
            self.memory.times = times;
            self.memory.down = 0;
        }
    }
    pub fn pause(&mut self) {
        self.memory.interrupt();
        self.last = None;
    }
    pub fn poll(
        &mut self,
        input: Option<Input>,
        ac: Option<bool>,
        simulated: bool,
        t: u64,
    ) -> Option<Report> {
        let (Some(s), Some(ac)) = (input.filter(|s| s.valid(t)), ac) else {
            self.pause();
            return None;
        };
        if self.source != Some(simulated) {
            self.memory = Memory {
                times: self.memory.times,
                ..Default::default()
            };
            self.last = None;
        }
        self.source = Some(simulated);
        if let Some(old) = self.memory.last {
            if old.at >= s.at {
                return self.last.filter(|v| {
                    old.at == s.at
                        && old.axes == s.axes
                        && self.memory.ac == Some(ac)
                        && t < v.until
                });
            }
        }
        self.last = self.memory.update(&self.profiles[ac as usize], ac, s, t);
        self.last
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const HOT: [f64; 6] = [80., 72., 25., 21., 12., 30.];
    const COLD: [f64; 6] = [45., 40., 4., 5., 4., 2.];
    fn sample(sec: u64, axes: [f64; 6]) -> Input {
        let at = 1000 + sec * 1000;
        Input {
            at,
            until: at + 2500,
            axes,
        }
    }
    fn feed(a: &mut Advisor, sec: u64, x: [f64; 6], ac: bool) -> Report {
        let s = sample(sec, x);
        let r = a.poll(Some(s), Some(ac), false, s.at).unwrap();
        assert!((10..=54).contains(&r.level));
        r
    }
    fn qualified(end: u64) -> Advisor {
        let mut a = Advisor::new().unwrap();
        for i in 0..=end {
            feed(&mut a, i, HOT, true);
        }
        a
    }
    #[test]
    fn day_of_power_changes_with_missing_samples() {
        let mut a = Advisor::new().unwrap();
        for sec in 0..86400 {
            let ac = (sec / 600) % 2 == 0;
            let s = sample(sec, if sec % 1200 < 800 { HOT } else { COLD });
            if sec % 3600 < 30 {
                assert!(a.poll(Some(s), Some(ac), false, s.until).is_none());
            } else if sec % 3600 < 35 {
                assert!(a.poll(Some(s), None, false, s.at).is_none());
            } else {
                let r = feed(&mut a, sec, s.axes, ac);
                assert!(r.remaining_s <= 300 && r.loaded_s <= 86400);
                assert_eq!(a.memory.ac, Some(ac));
                assert_eq!(
                    a.poll(Some(s), Some(ac), false, s.at).unwrap().loaded_s,
                    r.loaded_s
                );
            }
        }
    }
    #[test]
    fn reconnect_preserves_battery_protection_until_descent_is_confirmed() {
        let mut a = Advisor::new().unwrap();
        feed(&mut a, 0, COLD, false);
        let mut spike = COLD;
        spike[1] = 81.;
        let peak = feed(&mut a, 1, spike, false).level;
        assert!(peak >= 50);
        assert_eq!(feed(&mut a, 2, COLD, true).level, peak);
        for t in 3..=30 {
            feed(&mut a, t, COLD, true);
        }
        assert!(feed(&mut a, 31, COLD, true).level < peak);
    }
    #[test]
    fn edited_curves_change_their_respective_profiles_but_keep_protection() {
        fn predetermined(ac_level: i32, battery_level: i32) -> crate::Profiles {
            let mut p = crate::Profiles::default();
            for (curve, level) in p.curves.iter_mut().zip([ac_level, battery_level]) {
                for point in &mut curve.points {
                    point.y = level;
                }
            }
            p
        }
        let mut a = Advisor::new().unwrap();
        a.set_curves(&predetermined(31, 21));
        assert_eq!(feed(&mut a, 0, COLD, true).raw, 31);
        assert_eq!(feed(&mut a, 1, COLD, false).raw, 21);
        let mut hot = COLD;
        hot[0] = 95.;
        assert!(feed(&mut a, 2, hot, false).raw >= 50);
        assert!(feed(&mut a, 3, hot, true).raw >= 50);
    }
    #[test]
    fn boundaries_and_ac_to_battery() {
        for (n, hold) in [
            (299, 0),
            (300, 60),
            (899, 60),
            (900, 120),
            (1800, 180),
            (3600, 300),
        ] {
            let mut a = qualified(n);
            for j in 0..=hold {
                let r = feed(&mut a, n + 1 + j, COLD, j < 10);
                assert_eq!(r.remaining_s as u64, hold - j);
            }
        }
    }
    #[test]
    fn missing_time_is_neither_load_nor_cooling() {
        let mut a = qualified(899);
        assert_eq!(feed(&mut a, 960, HOT, true).loaded_s, 899);
        feed(&mut a, 961, HOT, true);
        feed(&mut a, 962, COLD, true);
        assert_eq!(feed(&mut a, 963, COLD, true).remaining_s, 119);
        assert!(a.poll(None, Some(true), false, 965000).is_none());
        assert_eq!(feed(&mut a, 1230, COLD, true).remaining_s, 120);
        let mut b = qualified(250);
        b.pause();
        assert_eq!(feed(&mut b, 500, HOT, true).loaded_s, 0);
    }
    #[test]
    fn warming_and_protection_override_descent() {
        let mut a = qualified(900);
        let high = feed(&mut a, 901, COLD, true);
        for i in 902..911 {
            assert_eq!(feed(&mut a, i, COLD, true).level, high.level);
        }
        for i in 911..940 {
            feed(&mut a, i, COLD, true);
        }
        let cool = feed(&mut a, 940, COLD, true);
        assert!(cool.level < high.level);
        let mut x = COLD;
        x[1] = 81.;
        let r = feed(&mut a, 941, x, true);
        assert!(r.level >= 50 && r.remaining_s == 120);
    }
    #[test]
    fn reject_stale_future_reordered_and_source_changes() {
        let mut a = qualified(900);
        let s = sample(900, HOT);
        assert!(
            a.poll(Some(sample(899, HOT)), Some(true), false, s.at)
                .is_none()
        );
        assert_eq!(
            a.poll(Some(s), Some(true), false, s.at + 20)
                .unwrap()
                .loaded_s,
            900
        );
        assert!(a.poll(Some(s), Some(true), false, s.until).is_none());
        assert!(a.poll(Some(s), Some(true), false, s.at - 1).is_none());
        let mut bad = s;
        bad.axes[0] = f64::NAN;
        assert!(a.poll(Some(bad), Some(true), false, s.at).is_none());
        assert_eq!(a.poll(Some(s), Some(true), true, s.at).unwrap().loaded_s, 0);
    }
    #[test]
    fn isolated_spikes_do_not_latch_and_raw_protection_bypasses_filter() {
        let mut a = Advisor::new().unwrap();
        let baseline = feed(&mut a, 0, COLD, true).level;
        let mut x = COLD;
        for sec in 1..=100 {
            x[0] = if sec % 2 == 1 { 79. } else { 45. };
            assert_eq!(feed(&mut a, sec, x, true).level, baseline);
        }
        x[0] = 90.;
        assert!(feed(&mut a, 101, x, true).level >= 50);
        assert_eq!(feed(&mut a, 102, COLD, true).level, baseline);
        x[0] = 79.;
        for sec in 103..=110 {
            feed(&mut a, sec, x, true);
        }
        assert!(feed(&mut a, 111, x, true).level > baseline);
    }
    #[test]
    fn custom_times_survive_a_reset_and_ac_change() {
        let mut a = Advisor::new().unwrap();
        a.set_times(crate::times::Times {
            seconds: [45, 150, 210, 285],
        });
        for t in 0..=900 {
            feed(&mut a, t, HOT, true);
        }
        assert_eq!(feed(&mut a, 901, COLD, false).remaining_s, 150);
        a.pause();
        assert_eq!(feed(&mut a, 920, COLD, true).remaining_s, 150);
    }
    #[test]
    fn battery_reconfirms_every_step_and_bypasses_for_heat() {
        let mut a = qualified(50);
        let initial = feed(&mut a, 51, COLD, false).level;
        let mut last = initial;
        let mut changed = 51;
        for t in 52..=90 {
            let r = feed(&mut a, t, COLD, false);
            if r.level != last {
                assert_eq!(r.level + 1, last);
                assert!(t - changed >= 4);
                changed = t;
                last = r.level;
            }
        }
        assert!(last < initial);
        let mut x = COLD;
        x[0] = 90.;
        assert!(feed(&mut a, 91, x, false).level >= 50);
    }
    #[test]
    fn checkpoint_needs_new_data_and_matching_source() {
        let mut a = Advisor::new().unwrap();
        a.restore(1800, false);
        assert!(a.poll(None, Some(true), false, 5000).is_none());
        assert_eq!(feed(&mut a, 10, COLD, true).remaining_s, 180);
        let s = sample(11, COLD);
        assert_eq!(
            a.poll(Some(s), Some(true), true, s.at).unwrap().remaining_s,
            0
        );
        let mut b = Advisor::new().unwrap();
        b.restore(900, false);
        let mut x = COLD;
        x[0] = 42.;
        x[1] = 39.;
        for i in 0..60 {
            assert!(feed(&mut b, i, x, true).remaining_s > 0);
        }
        assert_eq!(feed(&mut b, 60, x, true).remaining_s, 0);
    }
    #[test]
    fn each_load_signal_qualifies_but_pauses_do_not() {
        for (axis, val) in [(2, 25.), (3, 35.), (4, 50.), (5, 50.)] {
            let mut a = Advisor::new().unwrap();
            let mut x = COLD;
            x[axis] = val;
            feed(&mut a, 0, x, true);
            assert_eq!(feed(&mut a, 1, x, true).loaded_s, 1);
            for t in 2..=30 {
                feed(&mut a, t, COLD, true);
            }
            assert_eq!(feed(&mut a, 31, x, true).loaded_s, 1);
            for t in 32..=65 {
                feed(&mut a, t, COLD, true);
            }
            assert_eq!(feed(&mut a, 66, x, true).loaded_s, 0);
        }
    }
}

#[test]
fn physical_feed_needs_fresh_independent_sources() {
    use crate::{
        bridge::{ReaderState, Snapshot},
        gpu::Gpu,
    };
    let mut s = Snapshot {
        cpu_at: 1200,
        at: 1500,
        package: Some(60),
        watts_mw: Some(25000),
        cpu_load: Some(41),
        ac: Some(true),
        readers: [ReaderState::Live, ReaderState::Off],
        ..Default::default()
    };
    let gpu = Gpu {
        at: 1000,
        temp: 54,
        load: 50,
        watts: 34.,
        graphics_mhz: None,
    };
    assert_eq!(
        Input::physical(&s, gpu, 1500).unwrap().axes,
        [60., 54., 25., 34., 41., 50.]
    );
    assert!(Input::physical(&s, gpu, 3500).is_none());
    s.simulated = true;
    assert!(Input::physical(&s, gpu, 1500).is_none());
    s.simulated = false;
    s.ac = Some(false);
    assert!(Input::physical(&s, gpu, 1500).is_none());
}
