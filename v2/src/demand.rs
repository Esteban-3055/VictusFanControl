//! Pure comparison of the raw demand stage. Never produces actuator commands.
use serde_json::Value;
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    gains: [f64; 6],
    points: Vec<(f64, f64)>,
}
#[derive(Debug)]
pub struct Demand {
    pub percent: f64,
    pub level: f64,
    pub dominant: usize,
}
pub const KEYS: [&str; 6] = [
    "CpuTemperature",
    "GpuTemperature",
    "CpuPower",
    "GpuPower",
    "CpuLoad",
    "GpuLoad",
];
impl Profile {
    pub(crate) fn thermal_defaults() -> Option<[Self; 2]> {
        let defaults: Value = serde_json::from_str(include_str!("thermal_profiles.json")).ok()?;
        Some([
            Self::from_json(&defaults["battery"])?,
            Self::from_json(&defaults["ac"])?,
        ])
    }
    pub(crate) fn editable_curve(&self) -> crate::Curve {
        crate::Curve {
            min: 10,
            max: 54,
            points: self
                .points
                .iter()
                .map(|&(x, y)| crate::Point {
                    x: x as i32,
                    y: y as i32,
                })
                .collect(),
        }
    }
    pub(crate) fn use_curve(&mut self, curve: &crate::Curve) {
        self.points = curve
            .points
            .iter()
            .map(|p| (f64::from(p.x), f64::from(p.y)))
            .collect();
    }
    pub fn from_json(p: &Value) -> Option<Self> {
        let fields = [
            "cpuTemperatureInfluence",
            "gpuTemperatureInfluence",
            "cpuPowerInfluence",
            "gpuPowerInfluence",
            "cpuLoadInfluence",
            "gpuLoadInfluence",
        ];
        if p["schemaVersion"] != 1 {
            return None;
        }
        let mut gains = [0.; 6];
        for (i, name) in fields.iter().enumerate() {
            let n = p[*name].as_u64()?;
            if n > 200 || i < 2 && n < 100 {
                return None;
            }
            gains[i] = n as f64;
        }
        let mut points = Vec::new();
        let data = p["curve"].as_array()?;
        if !(2..=64).contains(&data.len()) {
            return None;
        }
        for v in data {
            let x = v["input"].as_f64()?;
            let y = v["level"].as_f64()?;
            if x.fract() != 0.
                || y.fract() != 0.
                || !(0.0..=100.).contains(&x)
                || !(10.0..=54.).contains(&y)
                || points.last().is_some_and(|&(a, b)| a >= x || b > y)
            {
                return None;
            }
            points.push((x, y));
        }
        if points.first()?.0 != 0. || points.last()?.0 != 100. || points.last()?.1 < 50. {
            return None;
        }
        Some(Self { gains, points })
    }
    pub fn combine(&self, axes: [f64; 6], floor: f64) -> Option<Demand> {
        if !axes.iter().all(|v| (0.0..=100.).contains(v)) {
            return None;
        }
        let mut dominant = 0;
        for i in 1..6 {
            if axes[i] > axes[dominant] {
                dominant = i
            }
        }
        let percent = axes[dominant];
        let p = self.points.windows(2).find(|w| percent <= w[1].0)?;
        let [(x, y), (x1, y1)] = [p[0], p[1]];
        Some(Demand {
            percent,
            dominant,
            level: floor.max(y + (y1 - y) * (percent - x) / (x1 - x)),
        })
    }
    pub fn evaluate(&self, inputs: [f64; 6], raw_cpu: f64) -> Option<Demand> {
        let cold = [40., 35., 0., 0., 0., 0.];
        let span = [50., 46., 60., 75., 100., 100.];
        if !raw_cpu.is_finite() || !inputs.iter().all(|x| x.is_finite() && *x >= 0.) {
            return None;
        }
        let mut axes = std::array::from_fn(|i| {
            (((inputs[i] - cold[i]) / span[i] * 100.).clamp(0., 100.) * self.gains[i] / 100.)
                .min(100.)
        });
        let mut floor: f64 = 10.;
        for (i, v, warm, hot) in [(0, raw_cpu, 85., 90.), (1, inputs[1], 78., 81.)] {
            if v >= hot {
                axes[i] = 100.;
                floor = 50.
            } else if v >= warm {
                axes[i] = axes[i].max(90.);
                floor = floor.max(44.)
            }
        }
        self.combine(axes, floor)
    }
}
#[test]
fn protection_and_tie() {
    let p = Profile {
        gains: [100.; 6],
        points: vec![(0., 10.), (90., 20.), (100., 50.)],
    };
    let d = p.evaluate([54., 40., 0., 0., 0., 0.], 85.).unwrap();
    assert_eq!(d.level, 44.);
    let d = p.evaluate([54., 81., 0., 0., 0., 0.], 90.).unwrap();
    assert_eq!((d.dominant, d.level), (0, 50.));
    assert!(p.evaluate([f64::NAN; 6], 90.).is_none());
}
