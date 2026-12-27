//! Passive display only. No hardware API, no path to the actuator model.
use crate::monitor::now;
use chrono::DateTime;
use serde_json::Value;
use std::{
    fs::{File, read_dir},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const WINDOW: u64 = 16384;
fn wall() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn time(v: &Value) -> Option<i64> {
    Some(
        DateTime::parse_from_rfc3339(v.as_str()?)
            .ok()?
            .timestamp_millis(),
    )
}
fn age(v: &Value, t: i64) -> Option<i64> {
    let age = t.checked_sub(time(v)?)?;
    (age >= 0).then_some(age)
}
fn number(v: &Value, max: f64) -> i32 {
    v.as_f64()
        .filter(|n| (0.0..=max).contains(n))
        .map_or(-1, |n| n.round() as i32)
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Live {
    pub values: [i32; 6],
    pub expires: [u64; 6],
    pub stamp: i64,
    pub arrival: u64,
    pub original: [i32; 6],
    pub original_until: u64,
    pub power: [f64; 2],
    pub power_until: [u64; 2],
    pub gpu_sample: Option<u64>,
}
impl Default for Live {
    fn default() -> Self {
        Self {
            values: [-1; 6],
            expires: [0; 6],
            stamp: 0,
            arrival: 0,
            original: [-1; 6],
            original_until: 0,
            power: [-1.; 2],
            power_until: [0; 2],
            gpu_sample: None,
        }
    }
}
impl Live {
    pub fn visible(&self, at: u64) -> [i32; 6] {
        std::array::from_fn(|i| {
            if at < self.expires[i] {
                self.values[i]
            } else {
                -1
            }
        })
    }
}
fn parse(bytes: &[u8], session: &str, t: i64, at: u64) -> Option<Live> {
    let end = bytes.iter().rposition(|&x| x == b'\n')?;
    let line = bytes[..end]
        .rsplit(|&x| x == b'\n')
        .find(|r| !r.iter().all(u8::is_ascii_whitespace))?;
    let row: Value = serde_json::from_slice(line).ok()?;
    if row["sessionId"].as_str() != Some(session) {
        return None;
    }
    let s = &row["snapshot"];
    let stamp = time(&s["Timestamp"])?;
    let elapsed = age(&s["Timestamp"], t)?;
    if elapsed >= 5000 {
        return None;
    }
    let retained = s["RetainedTelemetry"].as_str().unwrap_or("");
    let mut live = Live {
        stamp,
        ..Live::default()
    };
    let fan = age(&s["FanSampledAtUtc"], t)
        .map(|a| a.max(s["FanSampleAgeMilliseconds"].as_i64().unwrap_or(0)));
    for (i, (key, max, limit, old)) in [
        (
            "CpuTemperatureC",
            125.,
            5000,
            age(&s["CpuThermalSampledAtUtc"], t),
        ),
        (
            "GpuTemperatureC",
            125.,
            5000,
            age(&s["GpuThermalSampledAtUtc"], t),
        ),
        ("CpuFanRpm", 15000., 10000, fan),
        ("GpuFanRpm", 15000., 10000, fan),
        ("CpuLoadPercent", 100., 5000, Some(elapsed)),
        ("GpuLoadPercent", 100., 5000, Some(elapsed)),
    ]
    .into_iter()
    .enumerate()
    {
        if (i == 0
            && (retained.contains("temperatura CPU") || s["CpuCoreTelemetryComplete"] == false))
            || (i == 1 && retained.contains("temperatura GPU"))
        {
            continue;
        }
        if let Some(a) = old.filter(|&a| a < limit) {
            live.values[i] = number(&s[key], max);
            live.expires[i] = at + (limit - a).min(5000 - elapsed) as u64;
        }
    }
    live.arrival = at.saturating_sub(elapsed as u64);
    live.original = live.values;
    live.original_until = live.expires[1];
    live.gpu_sample = age(&s["GpuThermalSampledAtUtc"], t).and_then(|ms| at.checked_sub(ms as u64));
    for (i, name, key) in [
        (0, "CpuPackagePowerW", "CpuPowerSampledAtUtc"),
        (1, "GpuPowerW", "GpuPowerSampledAtUtc"),
    ] {
        if let Some(a) = age(&s[key], t).filter(|v| *v < 2500) {
            live.power_until[i] = at + (2500 - a) as u64;
            live.power[i] = s[name].as_f64().unwrap_or(-1.);
        }
    }
    Some(live)
}
fn newest(root: &Path) -> Option<PathBuf> {
    read_dir(root)
        .ok()?
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|f| f.is_dir())
                && e.file_name().to_string_lossy().starts_with("20")
        })
        .max_by_key(|e| e.file_name())
        .map(|e| e.path())
}
fn read(dir: &Path) -> Option<Live> {
    let session = dir.file_name()?.to_str()?;
    // Parse in memory instead of issuing one system read per JSON byte.
    let mut metadata = Vec::with_capacity(4097);
    File::open(dir.join("session.json"))
        .ok()?
        .take(4097)
        .read_to_end(&mut metadata)
        .ok()?;
    if metadata.len() > 4096 {
        return None;
    }
    let meta: Value = serde_json::from_slice(&metadata).ok()?;
    if meta["sessionId"] != session || meta["applicationVersion"] != "1.15.9.0" {
        return None;
    }
    let mut f = File::open(dir.join("telemetry.jsonl")).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(WINDOW))).ok()?;
    let mut bytes = Vec::with_capacity(WINDOW as usize);
    f.take(WINDOW).read_to_end(&mut bytes).ok()?;
    parse(&bytes, session, wall(), now())
}
pub struct Observer {
    slot: Arc<Mutex<Live>>,
    _stop: mpsc::Sender<()>,
}
impl Observer {
    pub fn start() -> std::io::Result<Self> {
        let root =
            PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(std::io::ErrorKind::NotFound)?)
                .join("VictusFanControl/logs/sessions");
        let (stop, rx) = mpsc::channel();
        let slot = Arc::new(Mutex::new(Live::default()));
        let shared = slot.clone();
        thread::Builder::new()
            .name("victus-log-reader".into())
            .spawn(move || {
                let mut dir = None;
                let mut next_scan = 0;
                let mut last = 0;
                loop {
                    let t = now();
                    if t >= next_scan {
                        let current = newest(&root);
                        if dir != current {
                            last = 0;
                            dir = current;
                            *shared.lock().unwrap() = Live::default()
                        }
                        next_scan = t + 10000
                    }
                    if let Some(frame) = dir.as_deref().and_then(read) {
                        if frame.stamp > last {
                            last = frame.stamp;
                            *shared.lock().unwrap() = frame;
                        }
                    }
                    if !matches!(
                        rx.recv_timeout(Duration::from_secs(1)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            })?;
        Ok(Self { slot, _stop: stop })
    }
    pub fn sample(&self) -> Option<Live> {
        self.slot.try_lock().ok().map(|v| *v)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    const ROW: &str = r#"{"sessionId":"test","snapshot":{"Timestamp":"2026-12-22T06:59:22.5775522+00:00","CpuTemperatureC":85,"GpuTemperatureC":58,"CpuThermalSampledAtUtc":"2026-12-22T06:59:22.5775522+00:00","GpuThermalSampledAtUtc":"2026-12-22T06:59:17.5775522+00:00","FanSampledAtUtc":"2026-12-22T06:59:14.5775522+00:00","CpuFanRpm":0,"GpuFanRpm":3500,"CpuLoadPercent":22.1,"GpuLoadPercent":110}}"#;
    fn at() -> i64 {
        DateTime::parse_from_rfc3339("2026-12-22T06:59:22.577Z")
            .unwrap()
            .timestamp_millis()
    }
    #[test]
    fn held_temperature_is_not_a_new_measurement() {
        let data = format!(
            "{}\n",
            ROW.replace(
                "\"snapshot\":{",
                "\"snapshot\":{\"RetainedTelemetry\":\"temperatura CPU\","
            )
        );
        let v = parse(data.as_bytes(), "test", at(), 0).unwrap().visible(0);
        assert_eq!(v[0], -1);
        assert_eq!(v[3], 3500);
    }
    #[test]
    fn independent_expiry() {
        let frame = parse(format!("broken\n{ROW}\r\n{{").as_bytes(), "test", at(), 10).unwrap();
        assert_eq!(frame.visible(10), [85, -1, 0, 3500, 22, -1]);
        assert_eq!(frame.visible(2010), [85, -1, -1, -1, 22, -1]);
        assert_eq!(frame.visible(5010), [-1; 6]);
    }
    #[test]
    fn reject_wrong_session_time_and_partial_write() {
        let bytes = format!("{ROW}\n");
        assert!(parse(ROW.as_bytes(), "test", at(), 0).is_none());
        assert!(parse(bytes.as_bytes(), "other", at(), 0).is_none());
        for t in [at() - 1, at() + 5000] {
            assert!(parse(bytes.as_bytes(), "test", t, 0).is_none());
        }
    }
}

// Manually selected integration check. No disk or hardware writes.
// Replay assumes no human input and no auxiliary blockers. It is an upper
// bound for quiet time, not a reconstruction of the user's activity.
#[cfg(test)]
#[test]
#[ignore = "Requires live local 1.15.9 log segments"]
fn replay_local_energy() {
    use crate::{
        activity::Signals,
        idle::{Policy, Settings},
        monitor::Reading,
    };
    let root = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
        .join("VictusFanControl/logs/sessions");
    let dir = newest(&root).unwrap();
    let id = dir.file_name().unwrap().to_str().unwrap();
    let meta: Value =
        serde_json::from_slice(&std::fs::read(dir.join("session.json")).unwrap()).unwrap();
    assert_eq!(meta["applicationVersion"], "1.15.9.0");
    let mut config = Settings {
        minutes: 5,
        ..Default::default()
    };
    let mut policies = [Policy::default(), Policy::default()];
    let mut counts = [[0usize; 3]; 2];
    let mut last = None;
    let mut invalid = 0;
    let mut high = 0;
    let mut gaps = 0;
    let mut samples = 0;
    let mut first = 0;
    for file in ["telemetry.jsonl.1", "telemetry.jsonl"] {
        let Ok(f) = File::open(dir.join(file)) else {
            continue;
        };
        let mut bytes = Vec::new();
        f.take(6 * 1024 * 1024).read_to_end(&mut bytes).unwrap();
        for line in bytes.split_inclusive(|b| *b == 10) {
            let Some(stamp) = serde_json::from_slice::<Value>(line)
                .ok()
                .and_then(|r| time(&r["snapshot"]["Timestamp"]))
            else {
                continue;
            };
            let t = stamp as u64;
            if let Some(old) = last {
                if t <= old {
                    continue;
                }
                if t - old > 2500 {
                    gaps += 1;
                }
            } else {
                first = t;
            }
            last = Some(t);
            samples += 1;
            let values = parse(line, id, stamp + 100, t)
                .unwrap_or_default()
                .visible(t);
            let incomplete = values.iter().any(|x| *x < 0);
            let busy = values[4] > 20 || values[5] > 18;
            if busy {
                high += 1
            }
            if incomplete {
                invalid += 1
            }
            for (i, p) in policies.iter_mut().enumerate() {
                config.levels.deep_after = if i == 0 { 10 } else { 5 };
                p.review(
                    t,
                    &config,
                    Some(3600000),
                    Reading {
                        cpu: Some(values[4].max(0) as u32),
                        mains: Some(true),
                        battery: None,
                    },
                    values,
                    &Signals {
                        game: Some(false),
                        media: Some(false),
                        disk: Some(0),
                        exception: Some(false),
                    },
                );
                if incomplete || busy {
                    assert_eq!(p.stage, 0);
                }
                counts[i][p.stage] += 1;
            }
        }
    }
    assert!(samples > 0);
    println!(
        "samples={samples} span_s={} gaps={gaps} incomplete={invalid} high={high} stages={counts:?}",
        (last.unwrap() - first) / 1000
    );
}

#[cfg(test)]
#[test]
#[ignore = "Read-only local comparison. AC and battery are evaluated separately."]
fn replay_thermal() {
    let root = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
        .join("VictusFanControl/logs/sessions");
    let mut dirs: Vec<_> = read_dir(root)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name().to_string_lossy().starts_with("20")
                && e.file_type().is_ok_and(|k| k.is_dir())
        })
        .map(|e| e.path())
        .collect();
    dirs.sort_unstable();
    let mut count = 0;
    for (index, dir) in dirs.iter().rev().take(24).enumerate() {
        let Some(meta) = std::fs::read(dir.join("session.json"))
            .ok()
            .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
        else {
            continue;
        };
        if meta["applicationVersion"] != "1.15.9.0" {
            continue;
        }
        count += compare_thermal(dir, index);
    }
    assert!(count > 0);
}

#[cfg(test)]
fn compare_thermal(dir: &Path, index: usize) -> usize {
    use crate::thermal::{Advisor, Input};
    let id = dir.file_name().unwrap().to_str().unwrap();
    let mut decisions = std::collections::HashMap::new();
    let mut reference_context = std::collections::HashMap::new();
    let mut selected = None;
    let curves: Value = serde_json::from_str(include_str!("thermal_profiles.json")).unwrap();
    let mut group = 0u32;
    let data = |name: &str| {
        let mut b = vec![];
        if let Ok(f) = File::open(dir.join(name)) {
            f.take(8 * 1024 * 1024).read_to_end(&mut b).unwrap();
        }
        b
    };
    for file in ["events.log.1", "events.log"] {
        for line in String::from_utf8_lossy(&data(file)).lines() {
            if line.contains("PRODUCT AUTOMATIC SOURCE TRANSITION STARTED: ") {
                selected = None;
            }
            if line.contains("PRODUCT AUTOMATIC ACTIVATED WITH PERFORMANCE: ")
                || line.contains("PRODUCT AUTOMATIC SOURCE TRANSITION CONFIRMED: ")
            {
                selected = None;
                let Some((_, payload)) = line.split_once(": {") else {
                    continue;
                };
                let Ok(v) = serde_json::from_str::<Value>(&format!("{{{payload}")) else {
                    continue;
                };
                let Some(id) = v["automaticSessionId"].as_str() else {
                    continue;
                };
                if v["to"].is_null() {
                    group += 1;
                }
                let actual = v["fan"]["UnifiedDemand"].to_string().to_lowercase();
                for (ac, key, name) in [(true, "ac", "Ac"), (false, "battery", "Battery")] {
                    if actual == curves[key].to_string().to_lowercase()
                        && (v["to"].is_null() || v["to"] == name)
                    {
                        selected = Some((id.to_owned(), ac, group));
                    }
                }
            }
            let Some((_, tail)) = line.split_once("PRODUCT AUTOMATIC DECISION: ") else {
                continue;
            };
            let Ok(v) = serde_json::from_str::<Value>(tail) else {
                continue;
            };
            if let (Some(t), Some(level)) = (
                time(&v["snapshotTimestamp"]),
                v["decision"]["EqualFanLevel"].as_f64(),
            ) {
                let profile = selected
                    .as_ref()
                    .filter(|(id, _, _)| v["automaticSessionId"].as_str() == Some(id.as_str()))
                    .map(|(_, ac, g)| (*ac, *g));
                decisions.insert(t, (level, profile));
                let detail = &v["decision"];
                // Keep the old scoring intact and label deviations using the reference controller.
                let category = if detail["ThermalOverride"].as_bool() == Some(true) {
                    0
                } else if detail["SustainedLoadCooling"].as_bool() == Some(true) {
                    1
                } else if detail["CpuThermalDemand"]["SpikeSuppressed"].as_bool() == Some(true) {
                    2
                } else {
                    3
                };
                reference_context.insert(
                    t,
                    (
                        category,
                        detail["RawDemandLevel"].as_f64(),
                        detail["SmoothedDemandLevel"].as_f64(),
                        detail["ActuationDemandLevel"].as_f64(),
                    ),
                );
            }
        }
    }
    let mut advisors = [Advisor::new().unwrap(), Advisor::new().unwrap()];
    let mut actual = Advisor::new().unwrap();
    let mut previous = None;
    let mut continuous = Advisor::new().unwrap();
    let mut continuous_group = None;
    // Keep unclassified decisions as barriers. Only use intervening samples
    // bracketed by two nearby decisions in the same confirmed profile.
    let ordered: std::collections::BTreeMap<_, _> = decisions
        .iter()
        .map(|(&t, &(_, profile))| (t, profile))
        .collect();
    let mut continuity = [[0usize; 5]; 2];
    let mut stages = [[0usize; 6]; 2];
    let mut totals = [(0usize, 0f64, 0f64, 0usize, 0usize); 2];
    // Samples, deviations below/above four levels, and raw deviations above four levels.
    let mut contexts = [[[0usize; 4]; 4]; 2];
    let (mut last, mut n, mut missing, mut compared, mut cooling) = (0, 0, 0, 0, 0);
    let mut diff = [0.; 2];
    let mut max_diff = [0.0f64; 2];
    let mut over_four = [0usize; 2];
    let mut cooling_long = 0usize;
    let mut longest = 0u32;
    for file in ["telemetry.jsonl.1", "telemetry.jsonl"] {
        for line in data(file).split_inclusive(|b| *b == 10) {
            let Some(ts) = serde_json::from_slice::<Value>(line)
                .ok()
                .and_then(|r| time(&r["snapshot"]["Timestamp"]))
            else {
                continue;
            };
            if ts <= last {
                continue;
            }
            last = ts;
            let t = ts as u64 + 100;
            let input = parse(line, id, ts + 100, t).and_then(|s| Input::legacy(s, t));
            if input.is_none() {
                missing += 1;
            } else {
                n += 1;
            }
            let same_profile = ordered.get(&ts).copied().flatten().or_else(|| {
                if ordered.contains_key(&ts) {
                    return None;
                }
                let (&before, &left) = ordered.range(..ts).next_back()?;
                let (&after, &right) = ordered.range(ts..).next()?;
                (left == right && ts - before < 2500 && after - ts < 2500)
                    .then_some(left)
                    .flatten()
            });
            let mut continuous_report = None;
            if let Some((ac, group)) = same_profile {
                if continuous_group != Some(group) {
                    continuous = Advisor::new().unwrap();
                    continuous_group = Some(group);
                }
                continuous_report = continuous.poll(input, Some(ac), false, t);
                if continuous_report.is_some() && !ordered.contains_key(&ts) {
                    continuity[usize::from(!ac)][4] += 1;
                }
            } else {
                continuous.pause();
            }
            if let Some((level, Some((ac, g)))) = decisions.get(&ts) {
                if previous != Some(*g) {
                    actual = Advisor::new().unwrap();
                    previous = Some(*g);
                }
                if let Some(r) = actual.poll(input, Some(*ac), false, t) {
                    let x = &mut totals[usize::from(!ac)];
                    let d = r.level as f64 - *level;
                    x.0 += 1;
                    x.1 += d.abs();
                    x.2 += d;
                    x.3 += usize::from(d < -4.);
                    x.4 += usize::from(d > 4.);
                    let supply = usize::from(!ac);
                    if let Some(test) = continuous_report {
                        let counts = &mut continuity[supply];
                        let new = (test.level as f64 - level).abs();
                        counts[0] += 1;
                        counts[1] += usize::from(d.abs() > 4.);
                        counts[2] += usize::from(new > 4.);
                        counts[3] += usize::from(test.level != r.level);
                    }
                    if let Some((category, raw, smooth, act)) = reference_context.get(&ts) {
                        let counts = &mut contexts[usize::from(!ac)][*category];
                        counts[0] += 1;
                        counts[1] += usize::from(d < -4.);
                        counts[2] += usize::from(d > 4.);
                        let raw_large = raw.is_some_and(|v| (r.raw as f64 - v).abs() > 4.);
                        counts[3] += usize::from(raw_large);
                        if d.abs() > 4. {
                            let stage = &mut stages[supply];
                            stage[0] += usize::from(raw.is_some() && !raw_large);
                            stage[1] += usize::from(raw_large);
                            stage[2] += usize::from(
                                raw.zip(*smooth).is_some_and(|(a, b)| (a - b).abs() > 4.),
                            );
                            stage[3] +=
                                usize::from(act.is_some_and(|a| (a.ceil() - level).abs() > 4.));
                            stage[4] += usize::from((r.raw as f64 - r.level as f64).abs() > 4.);
                            stage[5] += usize::from(r.remaining_s > 0);
                        }
                    }
                }
            } else {
                actual.pause();
            }
            for (i, a) in advisors.iter_mut().enumerate() {
                if let Some(r) = a.poll(input, Some(i == 0), false, t) {
                    if i == 0 && r.remaining_s > 0 {
                        cooling += 1;
                        longest = longest.max(r.remaining_s);
                        if r.loaded_s >= 900 {
                            cooling_long += 1;
                        }
                    }
                    assert!((10..=54).contains(&r.level));
                    if let Some(s) = input
                        && (s.axes[0] >= 85. || s.axes[1] >= 78.)
                    {
                        assert!(r.level >= r.raw);
                    }
                    if let Some((level, _)) = decisions.get(&ts) {
                        if i == 0 {
                            compared += 1;
                        }
                        let delta = (r.level as f64 - level).abs();
                        diff[i] += delta;
                        max_diff[i] = max_diff[i].max(delta);
                        if delta > 4. {
                            over_four[i] += 1;
                        }
                    }
                }
            }
        }
    }
    println!(
        "session={index} usable={n} incomplete={missing} cooling={cooling} sustained_cooling={cooling_long} max_remaining={longest} matched={compared} max_delta={max_diff:?} over_four={over_four:?} mean_abs_level_difference_ac_battery={:?}",
        diff.map(|d| d / compared.max(1) as f64)
    );
    println!("classified={index} ac_battery={totals:?}");
    println!("reference_context={index} override_cooling_spike_other={contexts:?}");
    println!(
        "stage_diagnostic={index} raw_small_raw_large_ref_ema_ref_steps_rust_inertia_rust_cooling={stages:?}"
    );
    println!("continuity_probe={index} matched_old_large_new_large_changed_extra={continuity:?}");
    compared
}
