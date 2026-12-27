//! Advisory only. No power-plan, thermal or fan writes.
use crate::activity::Signals;
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    pub pl1: i32,
    pub pl2: i32,
    pub efficiency: i32,
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Levels {
    pub target: [Target; 3],
    pub deep_after: u64,
}
impl Default for Levels {
    fn default() -> Self {
        Self {
            target: [
                Target {
                    pl1: 35,
                    pl2: 60,
                    efficiency: 35,
                },
                Target {
                    pl1: 22,
                    pl2: 35,
                    efficiency: 65,
                },
                Target {
                    pl1: 12,
                    pl2: 22,
                    efficiency: 90,
                },
            ],
            deep_after: 10,
        }
    }
}
pub const NAMES: [&str; 3] = ["Normal", "Reposo", "Reposo profundo"];
impl Levels {
    pub fn valid(&self) -> bool {
        matches!(self.deep_after, 0 | 5 | 10 | 20 | 30)
            && self.target.iter().all(|t| {
                (5..=100).contains(&t.pl2)
                    && (5..=t.pl2).contains(&t.pl1)
                    && (0..=100).contains(&t.efficiency)
            })
            && self.target.windows(2).all(|w| {
                w[0].pl1 >= w[1].pl1 && w[0].pl2 >= w[1].pl2 && w[0].efficiency <= w[1].efficiency
            })
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    #[serde(default)]
    pub levels: Levels,
    pub minutes: u64,
    pub seconds: u64,
    pub games: bool,
    pub audio: bool,
    pub disk: u32,
    pub cpu: i32,
    pub gpu: i32,
    pub apps: String,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            levels: Levels::default(),
            minutes: 0,
            seconds: 30,
            games: true,
            audio: true,
            disk: 20,
            cpu: 12,
            gpu: 10,
            apps: String::new(),
        }
    }
}
impl Settings {
    pub fn valid(&self) -> bool {
        self.levels.valid()
            && matches!(self.minutes, 0 | 2 | 5 | 10 | 15)
            && matches!(self.seconds, 15 | 30 | 60 | 120)
            && matches!(self.disk, 0 | 5 | 20 | 50 | 100)
            && (3..=40).contains(&self.cpu)
            && (3..=40).contains(&self.gpu)
            && self.apps.len() <= 512
            && (self.apps.is_empty()
                || self.apps.split(',').all(|a| {
                    let a = a.trim();
                    a.len() > 4
                        && a.to_ascii_lowercase().ends_with(".exe")
                        && !a
                            .chars()
                            .any(|c| c.is_control() || "/\\:*?\"<>|".contains(c))
                }))
    }
    pub fn load(path: &Path) -> io::Result<Self> {
        use io::Read;
        let mut bytes = Vec::new();
        fs::File::open(path)?.take(4097).read_to_end(&mut bytes)?;
        let c: Self = serde_json::from_slice(&bytes)?;
        if bytes.len() > 4096 || !c.valid() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(c)
    }
    pub fn save(&self, path: &Path) -> io::Result<()> {
        use io::Write;
        if !self.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let bytes = serde_json::to_vec_pretty(self)?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?
        }
        let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let result = (|| {
            file.write_all(&bytes)?;
            file.sync_all()?;
            drop(file);
            if Self::load(&tmp)? != *self {
                return Err(io::ErrorKind::InvalidData.into());
            }
            fs::rename(&tmp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result
    }
}
#[derive(Default)]
pub struct Policy {
    since: Option<u64>,
    last: Option<u64>,
    pub eco: bool,
    deep_since: Option<u64>,
    pub stage: usize,
    ac: Option<bool>,
    config: Settings,
}
#[cfg(windows)]
pub fn idle_ms() -> Option<u64> {
    #[repr(C)]
    struct LastInput {
        size: u32,
        tick: u32,
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetLastInputInfo(info: *mut LastInput) -> i32;
    }
    let mut info = LastInput {
        size: std::mem::size_of::<LastInput>() as u32,
        tick: 0,
    };
    // This API returns only the session's most recent input tick.
    if unsafe { GetLastInputInfo(&mut info) } == 0 {
        return None;
    }
    let delta = (crate::monitor::now() as u32).wrapping_sub(info.tick);
    (delta < 0x80000000).then_some(delta as u64)
}
#[cfg(not(windows))]
pub fn idle_ms() -> Option<u64> {
    None
}
impl Policy {
    #[cfg(test)]
    pub fn evaluate(
        &mut self,
        now: u64,
        minutes: u64,
        idle: Option<u64>,
        system: crate::monitor::Reading,
        live: [i32; 6],
    ) -> String {
        self.review(
            now,
            &Settings {
                minutes,
                games: false,
                audio: false,
                disk: 0,
                ..Default::default()
            },
            idle,
            system,
            live,
            &Signals::default(),
        )
    }
    pub fn review(
        &mut self,
        now: u64,
        c: &Settings,
        idle: Option<u64>,
        system: crate::monitor::Reading,
        live: [i32; 6],
        signals: &Signals,
    ) -> String {
        let gap = self
            .last
            .is_some_and(|old| now.saturating_sub(old) > 2500 || now < old);
        self.last = Some(now);
        let reset = gap || self.ac != system.mains || &self.config != c;
        self.ac = system.mains;
        if reset {
            self.config = c.clone();
        }
        let minutes = c.minutes;
        if reset {
            self.since = None;
            self.eco = false;
            self.stage = 0;
            self.deep_since = None;
        }
        let [_, _, _, _, cpu, gpu] = live;
        let reason = if minutes == 0 {
            Some("Vista previa desactivada")
        } else if idle.is_none()
            || system.mains.is_none()
            || system.cpu.is_none()
            || live.iter().any(|&v| v < 0)
        {
            Some("Sin datos recientes")
        } else if idle.unwrap() < minutes * 60000 {
            Some("Actividad reciente")
        } else if let Some(why) = signals.block(c) {
            Some(why)
        } else if (cpu.max(system.cpu.unwrap() as i32) > c.cpu + if self.eco { 8 } else { 0 })
            || gpu > c.gpu + if self.eco { 8 } else { 0 }
        {
            Some("Carga en segundo plano")
        } else {
            None
        };
        if let Some(reason) = reason {
            self.since = None;
            self.eco = false;
            self.stage = 0;
            self.deep_since = None;
            return format!("Normal   /   {reason}");
        }
        let elapsed = now.saturating_sub(*self.since.get_or_insert(now));
        self.eco = elapsed >= c.seconds * 1000;
        if !self.eco {
            self.stage = 0;
            self.deep_since = None;
            return format!(
                "Normal   /   Carga baja durante {} de {} s",
                elapsed / 1000,
                c.seconds
            );
        }
        self.stage = 1;
        if c.levels.deep_after == 0 {
            self.deep_since = None;
            return "Reposo   /   Reposo profundo desactivado".into();
        }
        // Hysteresis keeps normal idle stable, but intermediate load must
        // never count as quiet time toward deeper power saving.
        if cpu.max(system.cpu.unwrap() as i32) > c.cpu || gpu > c.gpu {
            self.deep_since = None;
            return "Reposo   /   Esperando menor carga".into();
        }
        let spent = now.saturating_sub(*self.deep_since.get_or_insert(now));
        let delay = c.levels.deep_after * 60000;
        if spent >= delay {
            self.stage = 2;
            return "Reposo profundo   /   Carga baja sostenida".into();
        }
        let left = (delay - spent).div_ceil(1000);
        format!(
            "Reposo   /   Profundo en {} min {:02} s",
            left / 60,
            left % 60
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::Reading;
    fn tick(p: &mut Policy, t: u64, idle: u64, cpu: i32, gpu: i32) {
        p.evaluate(
            t,
            2,
            Some(idle),
            Reading {
                cpu: Some(5),
                mains: Some(true),
                battery: None,
            },
            [62, 55, 2000, 1800, cpu, gpu],
        );
    }
    fn ready() -> Policy {
        let mut p = Policy::default();
        for i in 0..30 {
            tick(&mut p, i * 1000, 150000, 9, 3);
            assert!(!p.eco)
        }
        tick(&mut p, 30000, 150000, 9, 3);
        assert!(p.eco);
        p
    }
    #[test]
    fn deep_sleep_then_restore() {
        let mut p = ready();
        assert_eq!(p.stage, 1);
        for n in 31..630 {
            tick(&mut p, n * 1000, 3000000, 7, 4);
            assert_eq!(p.stage, 1)
        }
        tick(&mut p, 630000, 3000000, 5, 4);
        assert_eq!(p.stage, 2);
        tick(&mut p, 631000, 3000000, 14, 4);
        assert_eq!(p.stage, 1);
        tick(&mut p, 632000, 3000000, 6, 3);
        assert_eq!(p.stage, 1);
        tick(&mut p, 633000, 0, 6, 3);
        assert_eq!(p.stage, 0);
    }
    #[test]
    fn target_validation() {
        let mut c = Settings::default();
        assert!(c.valid());
        c.levels.target[0].pl1 = 60;
        assert!(c.valid());
        c.levels.target[0].pl2 = 59;
        assert!(!c.valid());
        c.levels.target[0].pl2 = 60;
        c.levels.target[2].efficiency = 30;
        assert!(!c.valid());
        c.levels.target[2].efficiency = 90;
        c.levels.target[2].pl1 = 25;
        c.levels.target[2].pl2 = 26;
        assert!(!c.valid());
    }
    #[test]
    fn immediate_return() {
        for (idle, cpu, gpu) in [(1, 5, 6), (150000, 21, 4), (150000, 5, 19), (150000, -1, 2)] {
            let mut p = ready();
            tick(&mut p, 31000, idle, cpu, gpu);
            assert!(!p.eco)
        }
    }
    #[test]
    fn no_oscillation() {
        let mut p = ready();
        tick(&mut p, 31000, 150000, 15, 13);
        assert!(p.eco);
        tick(&mut p, 37000, 150000, 5, 2);
        assert!(!p.eco);
        for n in 38..200 {
            tick(&mut p, n * 1000, 300000, 5, 70);
            assert!(!p.eco)
        }
    }
    #[test]
    fn reset_on_power_or_disable() {
        for (mins, ac) in [(2, false), (0, true)] {
            let mut p = ready();
            p.evaluate(
                31000,
                mins,
                Some(300000),
                Reading {
                    cpu: Some(1),
                    mains: Some(ac),
                    battery: None,
                },
                [65, 50, 1500, 1300, 3, 2],
            );
            assert!(!p.eco)
        }
    }
}
#[cfg(test)]
mod energy_tests {
    use super::*;
    fn active() -> Settings {
        Settings {
            minutes: 2,
            seconds: 15,
            ..Settings::default()
        }
    }
    fn ok() -> Signals {
        Signals {
            game: Some(false),
            media: Some(false),
            disk: Some(1),
            exception: Some(false),
        }
    }
    fn evaluate(p: &mut Policy, t: u64, c: &Settings, s: &Signals) -> String {
        p.review(
            t,
            c,
            Some(900000),
            crate::monitor::Reading {
                cpu: Some(5),
                mains: Some(true),
                battery: None,
            },
            [64, 49, 3200, 2700, 6, 5],
            s,
        )
    }
    #[test]
    fn protect_each_source_and_restart_wait() {
        let c = active();
        for signal in [
            Signals {
                game: Some(true),
                ..ok()
            },
            Signals {
                media: Some(true),
                ..ok()
            },
            Signals {
                disk: Some(20),
                ..ok()
            },
            Signals { game: None, ..ok() },
            Signals {
                media: None,
                ..ok()
            },
            Signals { disk: None, ..ok() },
        ] {
            let mut p = Policy::default();
            for n in 0..=15 {
                evaluate(&mut p, n * 1000, &c, &ok());
            }
            assert!(p.eco);
            evaluate(&mut p, 16000, &c, &signal);
            assert!(!p.eco);
            for n in 17..32 {
                evaluate(&mut p, n * 1000, &c, &ok());
                assert!(!p.eco);
            }
            evaluate(&mut p, 32000, &c, &ok());
            assert!(p.eco);
        }
    }
    #[test]
    fn deep_exit_protection_and_disable() {
        for sig in [
            Signals {
                media: Some(true),
                ..ok()
            },
            Signals {
                disk: Some(35),
                ..ok()
            },
            Signals {
                game: Some(true),
                ..ok()
            },
            Signals::default(),
        ] {
            let mut c = active();
            c.levels.deep_after = 5;
            let mut p = Policy::default();
            for n in 0..=315 {
                evaluate(&mut p, n * 1000, &c, &ok());
            }
            assert_eq!(p.stage, 2);
            evaluate(&mut p, 316000, &c, &sig);
            assert_eq!(p.stage, 0);
            c.levels.deep_after = 0;
            for n in 317..=700 {
                evaluate(&mut p, n * 1000, &c, &ok());
            }
            assert_eq!(p.stage, 1);
            c.minutes = 0;
            evaluate(&mut p, 701000, &c, &ok());
            assert_eq!(p.stage, 0)
        }
    }
    #[test]
    fn explicit_opt_out() {
        let c = Settings {
            games: false,
            audio: false,
            disk: 0,
            ..active()
        };
        assert!(Signals::default().block(&c).is_none());
        let c = Settings {
            apps: "game.exe".into(),
            ..c
        };
        assert!(Signals::default().block(&c).is_some());
        assert!(
            Signals {
                exception: Some(true),
                ..ok()
            }
            .block(&c)
            .is_some()
        );
        assert!(ok().block(&c).is_none());
    }
    #[test]
    fn custom_limits_and_changes() {
        let mut c = active();
        let mut p = Policy::default();
        c.cpu = 5;
        for n in 0..=20 {
            evaluate(&mut p, n * 1000, &c, &ok());
        }
        assert!(!p.eco);
        c.cpu = 6;
        for n in 21..=36 {
            evaluate(&mut p, n * 1000, &c, &ok());
        }
        assert!(p.eco);
        c.seconds = 120;
        evaluate(&mut p, 37000, &c, &ok());
        assert!(!p.eco);
    }
    #[test]
    fn validation() {
        for a in ["", "game.exe, tarea 2.EXE", "juego.exe"] {
            assert!(
                Settings {
                    apps: a.into(),
                    ..active()
                }
                .valid()
            )
        }
        for a in ["x", ".exe", "game.exe,", "C:/app.exe", "*.exe"] {
            assert!(
                !Settings {
                    apps: a.into(),
                    ..active()
                }
                .valid()
            )
        }
        assert!(
            !Settings {
                cpu: 99,
                ..active()
            }
            .valid()
        );
        assert!(
            !Settings {
                minutes: 1,
                ..active()
            }
            .valid()
        );
        assert!(
            !Settings {
                seconds: 0,
                ..active()
            }
            .valid()
        );
    }
}
