//! Read-only global Windows counters. No device handles or vendor drivers.
#[derive(Default, Debug, Clone, Copy, PartialEq)]
pub struct Reading {
    pub cpu: Option<u32>,
    pub mains: Option<bool>,
    pub battery: Option<u8>,
}
impl Reading {
    pub fn label(self) -> String {
        let cpu = self.cpu.map_or("—".into(), |v| format!("{v} %"));
        let ac = match self.mains {
            Some(true) => "Cargador",
            Some(false) => "Batería",
            None => "Fuente desconocida",
        };
        let pct = self.battery.map_or("—".into(), |v| format!("{v} %"));
        format!("Windows  ·  Solo lectura     CPU {cpu}     {ac}     Batería {pct}")
    }
}
#[derive(Default)]
pub struct Monitor(Option<[u64; 3]>);
fn usage(old: [u64; 3], new: [u64; 3]) -> Option<u32> {
    let idle = new[0].checked_sub(old[0])?;
    let total = new[1]
        .checked_sub(old[1])?
        .checked_add(new[2].checked_sub(old[2])?)?;
    let busy = total.checked_sub(idle)?;
    (total > 0).then(|| (busy as f64 * 100. / total as f64).round() as u32)
}
#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct Power {
    line: u8,
    flag: u8,
    percent: u8,
    status: u8,
    life: u32,
    full: u32,
}
#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetSystemTimes(idle: *mut u64, kernel: *mut u64, user: *mut u64) -> i32;
    fn GetSystemPowerStatus(power: *mut Power) -> i32;
    fn GetTickCount64() -> u64;
}
#[cfg(windows)]
pub fn now() -> u64 {
    // Windows uptime in ms includes sleep and is independent of wall-clock adjustments.
    unsafe { GetTickCount64() }
}
#[cfg(not(windows))]
pub fn now() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
}
impl Monitor {
    #[cfg(windows)]
    pub fn read(&mut self) -> Reading {
        let mut r = Reading::default();
        let mut p = Power::default();
        let mut times = [0u64; 3];
        // FILETIME has two DWORDs. Each aligned 8-byte slot outlives this synchronous call.
        if unsafe { GetSystemTimes(&mut times[0], &mut times[1], &mut times[2]) } != 0 {
            r.cpu = self.0.replace(times).and_then(|old| usage(old, times));
        } else {
            self.0 = None
        }
        // Layout matches SYSTEM_POWER_STATUS. Unknown sentinels stay unavailable.
        if unsafe { GetSystemPowerStatus(&mut p) } != 0 {
            r.mains = match p.line {
                0 => Some(false),
                1 => Some(true),
                _ => None,
            };
            r.battery = (p.percent <= 100 && p.flag & 128 == 0).then_some(p.percent);
        }
        r
    }
    #[cfg(not(windows))]
    pub fn read(&mut self) -> Reading {
        Reading::default()
    }
}
#[test]
fn counters() {
    assert_eq!(usage([0; 3], [30, 60, 40]), Some(70));
    assert_eq!(usage([1; 3], [1; 3]), None);
    assert_eq!(usage([0; 3], [10, 2, 3]), None);
    assert_eq!(usage([2; 3], [1, 5, 9]), None);
}
