use std::{
    io::Write,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};
use std::{
    io::{BufRead, BufReader},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
    sync::{Arc, Mutex},
};
use victus_lab::{
    bridge::{ReaderState, Snapshot},
    monitor::now,
};
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_NO_MORE_FILES, GetLastError},
    System::Diagnostics::ToolHelp::*,
};
pub fn legacy_present() -> bool {
    unsafe {
        let Ok(handle) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return true;
        };
        let mut row = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut blocked = true;
        if Process32FirstW(handle, &mut row).is_ok() {
            loop {
                let name = String::from_utf16_lossy(&row.szExeFile).to_ascii_lowercase();
                if name.starts_with("victusfancontrol.app.")
                    || name.starts_with("victusfancontrol.performanceguardian.")
                    || name.starts_with("victusfancontrol.watchdog.")
                    || name.starts_with("omencommandcenter.exe")
                    || name.starts_with("omenmon.exe")
                {
                    break;
                }
                if Process32NextW(handle, &mut row).is_err() {
                    blocked = GetLastError() != ERROR_NO_MORE_FILES;
                    break;
                }
            }
        }
        let _ = CloseHandle(handle);
        blocked
    }
}
#[derive(Default)]
struct Samples {
    cpu: Option<(u64, Option<u32>, Option<u32>)>,
    fan: Option<(u64, [u32; 2])>,
    energy: Option<(u64, u32, i32)>,
    limits: Option<(u64, [u32; 2])>,
}
impl Samples {
    fn accept(&mut self, kind: &str, line: &str, t: u64) {
        let Ok(v) = line
            .split_whitespace()
            .map(str::parse::<u64>)
            .collect::<Result<Vec<_>, _>>()
        else {
            return;
        };
        let Some(&at) = v.first() else { return };
        if !t.checked_sub(at).is_some_and(|a| a < 2500) {
            return;
        }
        match (kind, v.as_slice()) {
            ("rpm", &[_, a, b])
                if a <= 100 && b <= 100 && self.fan.is_none_or(|(last, _)| last < at) =>
            {
                self.fan = Some((at, [a as u32 * 100, b as u32 * 100]));
            }
            ("cpu", &[_, target, status, unit, count, ..])
                if v.len() <= 6 && self.cpu.is_none_or(|(last, ..)| last < at) =>
            {
                self.limits = v
                    .get(5)
                    .and_then(|raw| decode_limits(unit, *raw))
                    .map(|pair| (at, pair));
                let tj = (target >> 16) & 255;
                let distance = (status >> 16) & 127;
                let temp = (status & (1 << 31) != 0 && (70..=125).contains(&tj) && distance <= tj)
                    .then(|| (tj - distance) as u32);
                let exp = ((unit >> 8) & 31) as i32;
                // An invalid energy counter must not erase a valid thermal reading.
                let power = if let Ok(count) = u32::try_from(count) {
                    let power = self.energy.and_then(|(last, previous, e)| {
                        let dt = at.checked_sub(last)?;
                        if !(250..=2500).contains(&dt) || e != exp {
                            return None;
                        }
                        let mw =
                            count.wrapping_sub(previous) as f64 * 2f64.powi(-exp) * 1e6 / dt as f64;
                        (mw <= 300000.).then(|| mw.round() as u32)
                    });
                    self.energy = Some((at, count, exp));

                    power
                } else {
                    self.energy = None;
                    None
                };
                self.cpu = Some((at, temp, power));
            }
            _ => {}
        }
    }
    fn attach(&self, s: &mut Snapshot, t: u64) {
        if let Some((at, c, p)) = self
            .cpu
            .filter(|(a, ..)| t.checked_sub(*a).is_some_and(|d| d < 2500))
        {
            s.package = c;
            s.watts_mw = p;
            s.cpu_at = at;
        }
        if let Some((at, rpm)) = self
            .fan
            .filter(|(a, _)| t.checked_sub(*a).is_some_and(|d| d < 2500))
        {
            s.rpm = Some(rpm);
            s.fan_at = at;
        }
    }
}
mod recovery;
pub use recovery::{Diagnosis, Probes, fixture};
#[test]
fn independent_expiry_and_rapl_wrap() {
    let mut a = Samples::default();
    a.accept("rpm", "1000 0 44", 1000);
    a.accept("rpm", "1010 255 1", 1010);
    a.accept("cpu", "1100 6553600 2149449728 2560 4294966272", 1100);
    a.accept("cpu", "2100 6553600 2149449728 2560 1024", 2100);
    let get = |a: &Samples, t| {
        let mut s = Snapshot {
            at: t,
            ..Default::default()
        };
        a.attach(&mut s, t);
        s
    };
    let s = get(&a, 2100);
    assert_eq!(s.rpm, Some([0, 4400]));
    assert_eq!(s.package, Some(70));
    assert_eq!(s.watts_mw, Some(2000));
    assert_eq!(get(&a, 3500).rpm, None);
    assert_eq!(get(&a, 3500).package, Some(70));
    a.accept("cpu", "3100 6553600 0 2560 2048", 3100);
    let s = get(&a, 3600);
    assert_eq!(s.package, None);
    assert_eq!(s.watts_mw, Some(1000));
    assert_eq!(get(&a, 5600).watts_mw, None);
}

#[test]
fn invalid_energy_does_not_discard_temperature_or_bridge_a_gap() {
    let mut samples = Samples::default();
    for (t, count, power) in [
        (1000, 0u64, None),
        (2000, 4294967297, None),
        (3000, 2048, None),
        (4000, 3072, Some(1000)),
    ] {
        samples.accept("cpu", &format!("{t} 6553600 2149449728 2560 {count}"), t);
        assert_eq!(samples.cpu, Some((t, Some(70), power)));
    }
}
#[test]
fn replay_or_future_sample_cannot_refresh_a_reader() {
    let mut samples = Samples::default();
    samples.accept("rpm", "1500 32 35", 1500);
    for line in ["1499 0 0", "1500 1 1", "2500 2 2", "2000 255 32"] {
        samples.accept("rpm", line, 2000);
    }
    assert_eq!(samples.fan, Some((1500, [3200, 3500])));
    let mut s = Snapshot::default();
    samples.attach(&mut s, 4000);
    assert!(s.rpm.is_none());
}

fn decode_limits(units: u64, raw: u64) -> Option<[u32; 2]> {
    let scale = 1u64 << (units & 15);
    let mut values = [0; 2];
    for (i, field) in [raw, raw >> 32].into_iter().enumerate() {
        let units = field & 0x7fff;
        if field & 0x8000 == 0 || units == 0 || units % scale != 0 || units / scale > 300 {
            return None;
        }
        values[i] = (units / scale) as u32;
    }
    (values[0] <= values[1]).then_some(values)
}
#[test]
fn actual_msr_fields_require_both_enable_bits_and_units() {
    let applied = 18721006543667680u64;
    assert_eq!(decode_limits(3, applied), Some([60, 85]));
    assert_eq!(decode_limits(3, applied & !(1 << 47)), None);
    assert_eq!(decode_limits(3, applied ^ 1), None);
}

#[test]
fn limits_drop_without_stalling_temperature_and_resume_on_fresh_sample() {
    let mut samples = Samples::default();
    for (at, raw) in [
        (1000, 18721006543667680u64),
        (2000, 0),
        (3000, 18721006543667680u64),
    ] {
        samples.accept(
            "cpu",
            &format!(
                "{at} {} {} 3 100 {raw}",
                100u64 << 16,
                (1u64 << 31) | (40 << 16)
            ),
            at,
        );
        assert_eq!(samples.cpu.unwrap().1, Some(60));
        assert_eq!(samples.limits, (raw != 0).then_some((at, [60, 85])));
        if raw == 0 {
            samples.accept("cpu", "1000 0 0 3 100 18721006543667680", at);
            assert!(samples.limits.is_none());
        }
    }
}
