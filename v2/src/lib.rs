pub mod bridge;
pub mod demand;
pub mod energy;
pub mod gpu;
pub mod thermal;
pub mod times;
// Simulated control plane with read-only OS counters. No actuator I/O.
pub mod activity;
pub mod idle;
pub mod live;
pub mod monitor;
pub mod runtime;
use serde::{Deserialize, Serialize};
use std::{fs, io, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Curve {
    pub points: Vec<Point>,
    pub max: i32,
    pub min: i32,
}
impl Curve {
    pub fn valid(&self, external: bool) -> bool {
        (self.min, self.max) == if external { (0, 255) } else { (10, 54) }
            && (2..=16).contains(&self.points.len())
            && self.points.first().unwrap().x == 0
            && self.points.last().unwrap().x == 100
            && self
                .points
                .iter()
                .all(|p| (self.min..=self.max).contains(&p.y))
            && self
                .points
                .windows(2)
                .all(|s| s[0].x < s[1].x && s[0].y <= s[1].y)
    }
    pub fn at(&self, x: f64) -> f64 {
        let x = x.clamp(0., 100.);
        for pair in self.points.windows(2) {
            let [a, b] = [pair[0], pair[1]];
            if x <= b.x as f64 {
                return a.y as f64 + (b.y - a.y) as f64 * (x - a.x as f64) / (b.x - a.x) as f64;
            }
        }
        self.points.last().unwrap().y as f64
    }
    pub fn set(&mut self, i: usize, x: i32, y: i32) {
        if i >= self.points.len() {
            return;
        }
        let prev = i.checked_sub(1).map(|j| self.points[j]);
        let next = self.points.get(i + 1).copied();
        let x = match (prev, next) {
            (Some(a), Some(b)) => x.clamp(a.x + 1, b.x - 1),
            _ => self.points[i].x,
        };
        self.points[i] = Point {
            x,
            y: y.clamp(
                prev.map_or(self.min, |p| p.y),
                next.map_or(self.max, |p| p.y),
            ),
        };
    }
    pub fn add(&mut self, i: usize) -> Option<usize> {
        if self.points.len() >= 16 {
            return None;
        }
        let pos = (0..self.points.len() - 1)
            .filter(|&j| self.points[j + 1].x - self.points[j].x >= 2)
            .min_by_key(|&j| i.abs_diff(j))?;
        let x = (self.points[pos].x + self.points[pos + 1].x) / 2;
        self.points.insert(
            pos + 1,
            Point {
                x,
                y: self.at(x as f64).round() as i32,
            },
        );
        Some(pos + 1)
    }
    pub fn remove(&mut self, i: usize) -> bool {
        if i == 0 || i >= self.points.len() - 1 {
            return false;
        }
        self.points.remove(i);
        true
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profiles {
    version: u8,
    pub curves: [Curve; 3],
    pub tuning: [i32; 8],
    pub source: usize,
    pub fixed: i32,
}
pub const BOUNDS: [(i32, i32); 8] = [
    (1, 100),
    (1, 100),
    (0, 10000),
    (0, 30),
    (0, 30000),
    (0, 3000),
    (0, 255),
    (0, 255),
];
impl Default for Profiles {
    fn default() -> Self {
        let curve = |ys: [i32; 5], min, max| Curve {
            points: ys
                .into_iter()
                .enumerate()
                .map(|(i, y)| Point {
                    x: 25 * i as i32,
                    y,
                })
                .collect(),
            min,
            max,
        };
        let [battery, ac] =
            demand::Profile::thermal_defaults().expect("embedded thermal defaults must be valid");
        Self {
            version: 1,
            curves: [
                ac.editable_curve(),
                battery.editable_curve(),
                curve([30, 70, 130, 195, 255], 0, 255),
            ],
            tuning: [12, 6, 1500, 3, 3000, 800, 255, 130],
            source: 0,
            fixed: 130,
        }
    }
}
impl Profiles {
    pub fn valid(&self) -> bool {
        self.version == 1
            && self.source < 4
            && (0..=255).contains(&self.fixed)
            && self.curves.iter().enumerate().all(|(i, c)| c.valid(i == 2))
            && self
                .tuning
                .iter()
                .zip(BOUNDS)
                .all(|(n, (a, b))| (a..=b).contains(n))
    }
    pub fn load(path: &Path) -> io::Result<Self> {
        use io::Read;
        let mut data = Vec::new();
        fs::File::open(path)?.take(32769).read_to_end(&mut data)?;
        if data.len() > 32768 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let p: Self = serde_json::from_slice(&data)?;
        if !p.valid() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(p)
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
            .create_new(true)
            .write(true)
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
            let _ = fs::remove_file(&tmp);
        }
        result
    }
    pub fn base_output(&self, cpu: f64, gpu: f64, demand: f64, level: f64) -> f64 {
        if self.source == 3 {
            return self.fixed as f64;
        }
        let input = match self.source {
            0 => ((cpu - 40.) * 2.).max((gpu - 35.) * 100. / 46.),
            1 => demand,
            _ => level * 100. / 54.,
        };
        self.curves[2].at(input)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Automatic,
    Manual,
    Firmware,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Ready,
    AwaitingRelease,
    Qualifying(u8),
}
#[derive(Debug, Clone, PartialEq)]
pub struct Engine {
    pub wanted: Mode,
    pub phase: Phase,
    pub generation: u64,
    pub last_sample: Option<u64>,
    pub enabled: [bool; 4],
    pub on_ac: bool,
}
impl Default for Engine {
    fn default() -> Self {
        Self {
            wanted: Mode::Automatic,
            phase: Phase::Ready,
            generation: 0,
            last_sample: None,
            enabled: [true, false, true, true],
            on_ac: true,
        }
    }
}
impl Engine {
    pub fn interrupt(&mut self) {
        {
            self.generation += 1;
            self.phase = Phase::AwaitingRelease;
            self.last_sample = None;
        }
    }
    pub fn request(&mut self, mode: Mode) {
        if mode == Mode::Firmware || self.phase == Phase::Ready {
            self.wanted = mode;
        }
        if mode == Mode::Firmware && matches!(self.phase, Phase::Qualifying(_)) {
            self.phase = Phase::Ready;
        }
    }
    // Test input only. The real guardian must independently verify ownership and release.
    pub fn simulate_receipt(&mut self, epoch: u64, verified: bool) {
        if self.phase == Phase::AwaitingRelease && self.generation == epoch && verified {
            self.phase = if self.wanted == Mode::Automatic {
                Phase::Qualifying(0)
            } else {
                self.wanted = Mode::Firmware;
                Phase::Ready
            };
        }
    }
    pub fn sample(&mut self, epoch: u64, seq: u64, fresh: bool, cpu: f64, gpu: f64) {
        if let Phase::Qualifying(count) = self.phase {
            if epoch != self.generation || self.last_sample.is_some_and(|i| seq <= i) {
                return;
            }
            self.last_sample = Some(seq);
            self.phase = if !fresh || !(0.0..=90.).contains(&cpu) || !(0.0..=95.).contains(&gpu) {
                Phase::Qualifying(0)
            } else if count >= 2 {
                Phase::Ready
            } else {
                Phase::Qualifying(count + 1)
            };
        }
    }
    pub fn active(&self, i: usize) -> bool {
        self.enabled[i] && (i != 2 || (self.on_ac && self.phase == Phase::Ready))
    }
}

#[cfg(test)]
mod recovery_tests;
