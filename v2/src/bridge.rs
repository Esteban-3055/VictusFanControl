//! One publisher. Readers only map a fixed-size, versioned, expiring status.
//! Never accept policy, commands or permissions from shared memory.
use crate::monitor::now;
use std::{
    ffi::c_void,
    io,
    sync::atomic::{AtomicU64, Ordering::SeqCst},
};
type H = *mut c_void;
#[repr(C)]
struct Security {
    len: u32,
    descriptor: H,
    inherit: i32,
}
#[link(name = "advapi32")]
unsafe extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        s: *const u16,
        rev: u32,
        out: *mut H,
        size: *mut u32,
    ) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateFileMappingW(
        f: H,
        attr: *const Security,
        protection: u32,
        high: u32,
        low: u32,
        name: *const u16,
    ) -> H;
    fn OpenFileMappingW(access: u32, inherit: i32, name: *const u16) -> H;
    fn MapViewOfFile(h: H, access: u32, high: u32, low: u32, size: usize) -> H;
    fn UnmapViewOfFile(p: H) -> i32;
    fn CloseHandle(h: H) -> i32;
    fn LocalFree(h: H) -> H;
    fn GetLastError() -> u32;
}
const N: usize = 39;
type Words = [AtomicU64; N];
const MAGIC: u64 = 0x564643321603;
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn name(global: bool) -> Vec<u16> {
    wide(if global {
        r"Global\VictusLabObserver.v16.3"
    } else {
        r"Local\VictusLabObserver.v16.3"
    })
}
#[repr(C)]
struct Block {
    frame: Words,
    head: AtomicU64,
    records: [[AtomicU64; 6]; 100],
}
struct View(H, *mut Block);
impl Drop for View {
    fn drop(&mut self) {
        unsafe {
            UnmapViewOfFile(self.1.cast());
            CloseHandle(self.0);
        }
    }
}
impl View {
    fn open(global: bool, write: bool) -> io::Result<Self> {
        Self::channel(global, write, false)
    }
    fn channel(global: bool, write: bool, sensors: bool) -> io::Result<Self> {
        let key = if sensors {
            wide(if global {
                r"Global\VictusLabSensors.v16.3"
            } else {
                r"Local\VictusLabSensors.v16.3"
            })
        } else {
            name(global)
        };
        Self::mapped(key, write, global, false)
    }
    fn mapped(key: Vec<u16>, write: bool, global: bool, slot: bool) -> io::Result<Self> {
        let size = std::mem::size_of::<Block>();
        unsafe {
            let h = if write {
                let mut sd = std::ptr::null_mut();
                // SYSTEM and administrators publish. Authenticated clients can map for reading only.
                if global
                    && ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        wide(if slot {
                            "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x0006;;;S-1-2-1)"
                        } else {
                            "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x0004;;;AU)"
                        })
                        .as_ptr(),
                        1,
                        &mut sd,
                        std::ptr::null_mut(),
                    ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let attr = Security {
                    len: std::mem::size_of::<Security>() as u32,
                    descriptor: sd,
                    inherit: 0,
                };
                let h = CreateFileMappingW(
                    (-1isize) as H,
                    if global { &attr } else { std::ptr::null() },
                    4,
                    0,
                    size as u32,
                    key.as_ptr(),
                );
                let err = GetLastError();
                if global {
                    LocalFree(sd);
                }
                if h.is_null() {
                    return Err(io::Error::from_raw_os_error(err as i32));
                }
                if err == 183 {
                    CloseHandle(h);
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                h
            } else {
                OpenFileMappingW(if slot { 2 } else { 4 }, 0, key.as_ptr())
            };
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            let p = MapViewOfFile(h, if write || slot { 2 } else { 4 }, 0, 0, size);
            if p.is_null() {
                let e = io::Error::last_os_error();
                CloseHandle(h);
                return Err(e);
            }
            Ok(Self(h, p.cast()))
        }
    }
    fn words(&self) -> &Words {
        unsafe { &(*self.1).frame }
    }
}
#[derive(Debug, Default, Copy, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[repr(u64)]
pub enum ReaderState {
    #[default]
    Off,
    Starting,
    Live,
    Waiting,
    Retry,
    Uncertain,
}
impl ReaderState {
    fn parse(n: u64) -> Option<Self> {
        Some(match n {
            0 => Self::Off,
            1 => Self::Starting,
            2 => Self::Live,
            3 => Self::Waiting,
            4 => Self::Retry,
            5 => Self::Uncertain,
            _ => return None,
        })
    }
    fn label(self) -> &'static str {
        match self {
            Self::Off => "—",
            Self::Starting => "inicio",
            Self::Live => "sin dato",
            Self::Waiting => "en espera",
            Self::Retry => "reintento",
            Self::Uncertain => "sin confirmar",
        }
    }
}
#[derive(Debug, Default, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[repr(u64)]
pub enum Health {
    #[default]
    Normal,
    Starting,
    Delayed,
    Exited,
    Stalled,
    FailedStart,
    CoolingDown,
    Recovered,
    ServiceDelayed,
    ServiceRestart,
    ServiceRecovered,
    ServiceExit,
    ServicePause,
    ServiceResume,
    WatchLate,
    WatchRestart,
    WatchRecovered,
    WatchExit,
}
impl Health {
    fn parse(n: u64) -> Option<Self> {
        Some(match n {
            0 => Self::Normal,
            1 => Self::Starting,
            2 => Self::Delayed,
            3 => Self::Exited,
            4 => Self::Stalled,
            5 => Self::FailedStart,
            6 => Self::CoolingDown,
            7 => Self::Recovered,
            8 => Self::ServiceDelayed,
            9 => Self::ServiceRestart,
            10 => Self::ServiceRecovered,
            11 => Self::ServiceExit,
            12 => Self::ServicePause,
            13 => Self::ServiceResume,
            14 => Self::WatchLate,
            15 => Self::WatchRestart,
            16 => Self::WatchRecovered,
            17 => Self::WatchExit,
            _ => return None,
        })
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Normal => "En línea",
            Self::Starting => "Iniciando motor",
            Self::Delayed => "Sin lecturas recientes",
            Self::Exited => "Motor cerrado",
            Self::Stalled => "Motor sin respuesta",
            Self::FailedStart => "No se pudo iniciar",
            Self::CoolingDown => "Pausa tras fallos repetidos",
            Self::Recovered => "Motor recuperado",
            Self::ServiceDelayed => "Servicio sin respuesta",
            Self::ServiceRestart => "Reinicio por bloqueo del servicio",
            Self::ServiceRecovered => "Servicio recuperado",
            Self::ServiceExit => "Cierre inesperado del servicio",
            Self::ServicePause => "Suspensión detectada",
            Self::ServiceResume => "Servicio reanudado",
            Self::WatchLate => "Vigilante sin respuesta",
            Self::WatchRestart => "Reinicio del vigilante por bloqueo",
            Self::WatchRecovered => "Vigilante recuperado",
            Self::WatchExit => "Cierre inesperado del vigilante",
        }
    }
}
#[derive(Debug, Default, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Snapshot {
    #[serde(default)]
    pub effective_times: Option<crate::times::Times>,
    #[serde(default)]
    pub effective_curve_tag: Option<u64>,
    #[serde(default)]
    pub gpu: Option<crate::gpu::Gpu>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<crate::thermal::Input>,
    #[serde(default)]
    pub thermal: Option<crate::thermal::Report>,
    pub at: u64,
    pub cpu_at: u64,
    pub fan_at: u64,
    pub cpu_load: Option<u32>,
    pub ac: Option<bool>,
    pub package: Option<u32>,
    pub watts_mw: Option<u32>,
    pub rpm: Option<[u32; 2]>,
    pub health: Health,
    pub failures: u32,
    pub retry_seconds: u32,
    pub isolated: bool,
    pub simulated: bool,
    pub readers: [ReaderState; 2],
}
pub mod curves;
pub mod incidents;
pub struct Publisher(View, std::cell::Cell<Option<Snapshot>>);
impl Publisher {
    pub fn new(global: bool) -> io::Result<Self> {
        View::open(global, true).map(|v| Self(v, std::cell::Cell::new(None)))
    }
    pub fn sensors(global: bool) -> io::Result<Self> {
        View::channel(global, true, true).map(|v| Self(v, std::cell::Cell::new(None)))
    }
    pub fn clear(&self) {
        self.0.words()[1].store(0, SeqCst)
    }
    pub fn send(&self, s: Snapshot) {
        self.track(s);
        let w = self.0.words();
        let enc = |v: Option<u32>| v.map_or(0, |x| x as u64 + 1);
        let data = s.input.map_or([0; 6], |v| v.axes.map(f64::to_bits));
        let r = s.thermal;
        w[0].fetch_add(1, SeqCst);
        for (cell, x) in w[1..].iter().zip([
            MAGIC,
            s.at,
            enc(s.cpu_load),
            enc(s.ac.map(u32::from)),
            enc(s.package),
            enc(s.watts_mw),
            enc(s.rpm.map(|v| v[0])),
            enc(s.rpm.map(|v| v[1])),
            u64::from(s.isolated),
            s.cpu_at,
            s.fan_at,
            s.readers[0] as u64,
            s.readers[1] as u64,
            s.simulated as u64,
            s.health as u64,
            s.failures as u64,
            s.retry_seconds as u64,
            s.input.map_or(0, |x| x.at),
            s.input.map_or(0, |x| x.until),
            data[0],
            data[1],
            data[2],
            data[3],
            data[4],
            data[5],
            r.map_or(0, |x| x.until),
            r.map_or(0, |x| x.loaded_s as u64),
            r.map_or(0, |x| x.remaining_s as u64),
            r.map_or(0, |x| x.level as u64),
            r.map_or(0, |x| x.raw as u64),
            r.map_or(0, |x| x.loaded as u64),
            s.effective_times.map_or(0, pack),
            s.gpu.map_or(0, |g| g.at),
            s.gpu.map_or(0, |g| g.temp as u64),
            s.gpu.map_or(0, |g| g.load as u64),
            s.gpu.map_or(0, |g| g.watts.to_bits()),
            s.gpu.and_then(|g| g.graphics_mhz).map_or(0, u64::from),
            s.effective_curve_tag.unwrap_or(0),
        ]) {
            cell.store(x, SeqCst)
        }
        w[0].fetch_add(1, SeqCst);
    }
}
impl Drop for Publisher {
    fn drop(&mut self) {
        self.0.words()[1].store(0, SeqCst)
    }
}
fn decode(w: &Words, t: u64) -> Option<Snapshot> {
    let [
        seq,
        magic,
        at,
        c,
        a,
        p,
        m,
        r,
        g,
        i,
        cpu_at,
        fan_at,
        cs,
        fs,
        sim,
        health,
        failures,
        retry_seconds,
        measured,
        expires,
        x0,
        x1,
        x2,
        x3,
        x4,
        x5,
        until,
        loaded_s,
        remaining_s,
        level,
        raw,
        loaded,
        timing,
        gpu_at,
        gpu_temp,
        gpu_load,
        gpu_watts,
        gpu_clock,
        curve_tag,
    ] = std::array::from_fn(|j| w[j].load(SeqCst));
    if seq == 0
        || seq % 2 != 0
        || seq != w[0].load(SeqCst)
        || magic != MAGIC
        || t.checked_sub(at)? >= 2500
        || c > 101
        || a > 2
        || p > 126
        || m > 300001
        || r > 10001
        || g > 10001
        || (r == 0) != (g == 0)
        || i > 1
        || sim > i
    {
        return None;
    }
    let d = |n: u64| n.checked_sub(1).map(|x| x as u32);
    let fresh = |v| v != 0 && t.checked_sub(v).is_some_and(|d| d < 2500);
    let input = crate::thermal::Input {
        at: measured,
        until: expires,
        axes: [x0, x1, x2, x3, x4, x5].map(f64::from_bits),
    };
    let valid_report = until > t
        && until - t <= 2500
        && loaded_s <= 86400
        && remaining_s <= 300
        && (10..=54).contains(&level)
        && (10..=54).contains(&raw)
        && loaded <= 1
        && (loaded == 0 || remaining_s == 0);
    let gpu = if a == 2 && gpu_at != 0 && gpu_temp <= 110 && gpu_load <= 100 {
        let reading = crate::gpu::Gpu {
            at: gpu_at,
            temp: gpu_temp as i32,
            load: gpu_load as i32,
            watts: f64::from_bits(gpu_watts),
            graphics_mhz: (1..=10000).contains(&gpu_clock).then_some(gpu_clock as u32),
        };
        reading.valid(t).then_some(reading)
    } else {
        None
    };
    Some(Snapshot {
        gpu,
        effective_times: unpack(timing),
        effective_curve_tag: (curve_tag != 0).then_some(curve_tag),
        input: input.valid(t).then_some(input),
        thermal: valid_report.then_some(crate::thermal::Report {
            until,
            loaded_s: loaded_s as u32,
            remaining_s: remaining_s as u32,
            level: level as u32,
            raw: raw as u32,
            loaded: loaded == 1,
        }),
        cpu_at,
        fan_at,
        at,
        cpu_load: d(c),
        ac: d(a).map(|x| x == 1),
        package: d(p).filter(|_| fresh(cpu_at)),
        watts_mw: d(m).filter(|_| fresh(cpu_at)),
        rpm: d(r)
            .filter(|_| fresh(fan_at))
            .zip(d(g))
            .map(|(x, y)| [x, y]),
        health: Health::parse(health)?,
        failures: failures.try_into().ok()?,
        retry_seconds: retry_seconds.try_into().ok()?,
        isolated: i == 1,
        simulated: sim == 1,
        readers: [ReaderState::parse(cs)?, ReaderState::parse(fs)?],
    })
}
pub fn read(global: bool) -> Option<Snapshot> {
    let view = View::open(global, false).ok()?;
    decode(view.words(), now()).filter(|s| s.isolated != global)
}
impl Snapshot {
    pub fn sensor_values(&self, t: u64) -> [Option<i32>; 4] {
        let fresh = |at| at != 0 && t.checked_sub(at).is_some_and(|age| age < 2500);
        if !fresh(self.at) {
            return [None; 4];
        }
        let rpm = self.rpm.filter(|_| fresh(self.fan_at));
        [
            self.package
                .filter(|_| fresh(self.cpu_at))
                .map(|v| v as i32),
            self.gpu
                .filter(|g| self.ac == Some(true) && g.valid(t))
                .map(|g| g.temp),
            rpm.map(|v| v[0] as i32),
            rpm.map(|v| v[1] as i32),
        ]
    }

    pub fn label(&self) -> String {
        let load = self.cpu_load.map_or("?".into(), |v| v.to_string());
        let cpu = self
            .package
            .map_or(self.readers[0].label().into(), |c| format!("{c} °C"));
        let power = self
            .watts_mw
            .map_or("—".into(), |v| format!("{:.1} W", v as f64 / 1000.));
        let rpm = self.rpm.map_or(self.readers[1].label().into(), |[a, b]| {
            format!("{a} / {b}")
        });
        let tag = if self.simulated {
            "Simulado"
        } else if self.isolated {
            "Prueba"
        } else {
            "Servicio"
        };
        if !matches!(
            self.health,
            Health::Normal
                | Health::Recovered
                | Health::ServiceRecovered
                | Health::ServiceResume
                | Health::WatchRecovered
        ) {
            let wait = if self.retry_seconds > 0 {
                format!("  ·  Reintento en {} s", self.retry_seconds)
            } else {
                String::new()
            };
            return format!("{tag}  ·  {}{wait}", self.health.label());
        }
        if self.failures > 0 {
            return format!(
                "{tag}  ·  {}  ·  CPU {load} %  ·  Fallos registrados {}",
                self.health.label(),
                self.failures
            );
        }
        format!("{tag}  ·  CPU {load} %  /  {cpu}  ·  {power}  ·  RPM {rpm}")
    }
}
#[test]
fn all_service_states_decode_in_live_and_saved_history() {
    for state in [
        Health::ServiceDelayed,
        Health::ServiceRestart,
        Health::ServiceRecovered,
        Health::ServiceExit,
        Health::ServicePause,
        Health::ServiceResume,
        Health::WatchLate,
        Health::WatchRestart,
        Health::WatchRecovered,
        Health::WatchExit,
    ] {
        assert_eq!(Health::parse(state as u64), Some(state));
        let incident = incidents::Incident {
            code: state as u64,
            time: 0,
            id: 1,
            delay: 0,
            simulated: false,
        };
        assert_eq!(incident.detail(), state.label());
    }
    assert!(Health::parse(18).is_none());
}
#[test]
fn rejects_torn_expired_or_invalid_frames() {
    let w = [
        2,
        MAGIC,
        100,
        1,
        2,
        61,
        21001,
        1,
        1001,
        0,
        100,
        100,
        2,
        2,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        pack(Times::default()),
        0,
        0,
        0,
        0,
        0,
        0,
    ]
    .map(AtomicU64::new);
    assert_eq!(
        decode(&w, 101).unwrap().effective_times,
        Some(Times::default())
    );
    assert_eq!(decode(&w, 101).unwrap().rpm, Some([0, 1000]));
    assert!(decode(&w, 99).is_none() && decode(&w, 2600).is_none());
    for (j, v) in [(0, 3), (1, 42), (3, 102), (5, 127), (7, 0), (8, 10002)] {
        let old = w[j].swap(v, SeqCst);
        assert!(decode(&w, 100).is_none());
        w[j].store(old, SeqCst);
    }
}

#[test]
fn expiring_one_channel_keeps_the_other_live() {
    let w = [
        2,
        MAGIC,
        3000,
        21,
        2,
        61,
        21001,
        1,
        1001,
        0,
        500,
        2999,
        2,
        2,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        pack(Times::default()),
        0,
        0,
        0,
        0,
        0,
        0,
    ]
    .map(AtomicU64::new);
    let s = decode(&w, 3000).unwrap();
    assert_eq!(s.package, None);
    assert_eq!(s.watts_mw, None);
    assert_eq!(s.rpm, Some([0, 1000]));
    w[10].store(3000, SeqCst);
    w[11].store(500, SeqCst);
    let s = decode(&w, 3000).unwrap();
    assert_eq!(s.package, Some(60));
    assert_eq!(s.rpm, None);
}

// A sensor source can contribute only observations. No policy, timestamps of
// the host, AC state, commands or supervisor health are imported.
pub fn read_sensors(global: bool) -> Option<Snapshot> {
    let view = View::channel(global, false, true).ok()?;
    decode(view.words(), now()).filter(|s| s.isolated != global && (!global || !s.simulated))
}
pub fn overlay_sensors(dst: &mut Snapshot, global: bool, after: u64) {
    if let Some(src) = read_sensors(global).filter(|s| s.at >= after) {
        import_readings(dst, src, after)
    }
}
fn import_readings(dst: &mut Snapshot, src: Snapshot, after: u64) {
    dst.gpu = src.gpu.filter(|g| dst.ac == Some(true) && g.at >= after);
    dst.input = src.input.filter(|v| v.at >= after && dst.ac == src.ac);
    dst.simulated |= src.simulated;
    dst.readers = src.readers;
    if src.readers[0] == ReaderState::Live {
        if src.cpu_at >= after && (src.package.is_some() || src.watts_mw.is_some()) {
            dst.cpu_at = src.cpu_at;
            dst.package = src.package;
            dst.watts_mw = src.watts_mw;
        } else {
            dst.readers[0] = ReaderState::Waiting
        }
    }
    if src.readers[1] == ReaderState::Live {
        if src.fan_at >= after && src.rpm.is_some() {
            dst.fan_at = src.fan_at;
            dst.rpm = src.rpm;
        } else {
            dst.readers[1] = ReaderState::Waiting
        }
    }
}
#[test]
fn sensor_data_is_not_supervisor_authority() {
    let mut dst = Snapshot {
        at: 12,
        health: Health::WatchLate,
        ac: Some(false),
        ..Default::default()
    };
    let src = Snapshot {
        at: 11,
        ac: Some(true),
        cpu_load: Some(77),
        readers: [ReaderState::Live; 2],
        cpu_at: 7,
        fan_at: 10,
        package: Some(77),
        rpm: Some([3000, 2900]),
        ..Default::default()
    };
    import_readings(&mut dst, src, 9);
    assert_eq!(dst.health, Health::WatchLate);
    assert_eq!(dst.ac, Some(false));
    assert_eq!(dst.cpu_load, None);
    assert_eq!(dst.package, None);
    assert_eq!(dst.rpm, src.rpm);
    assert_eq!(dst.readers, [ReaderState::Waiting, ReaderState::Live]);
}

// Separate advisory mailbox. Never allow writable access to the status channel.
// Only four bounded intervals can cross this boundary, never paths or commands.
use crate::times::Times;
const SLOT: &str = r"Global\VictusLabCoolingTimes.v16.3";
fn pack(v: Times) -> u64 {
    v.seconds
        .into_iter()
        .fold(0x564632, |a, n| (a << 10) | n as u64)
}
fn unpack(bits: u64) -> Option<Times> {
    let v = Times {
        seconds: std::array::from_fn(|i| ((bits >> (30 - i * 10)) & 1023) as u32),
    };
    (bits >> 40 == 0x564632 && v.valid()).then_some(v)
}
pub struct CoolingInbox(View);
impl CoolingInbox {
    pub fn create() -> io::Result<Self> {
        View::mapped(wide(SLOT), true, true, true).map(Self)
    }
    pub fn take(&self) -> Option<Times> {
        unpack(self.0.words()[0].swap(0, SeqCst))
    }
}
pub fn submit_times(v: Times) -> io::Result<()> {
    if !v.valid() || read(true).is_none() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let sender = View::mapped(wide(SLOT), false, true, true)?;
    sender.words()[0].store(pack(v), SeqCst);
    Ok(())
}
#[test]
fn isolated_cooling_mailbox() {
    let k = wide(&format!(r"Local\VictusTimesTest.{}", std::process::id()));
    let inbox = CoolingInbox(View::mapped(k.clone(), true, true, true).unwrap());
    assert!(View::mapped(k.clone(), true, true, true).is_err());
    let sender = View::mapped(k, false, true, true).unwrap();
    for invalid in [
        0,
        u64::MAX,
        pack(Times {
            seconds: [300, 120, 120, 120],
        }),
        pack(Times {
            seconds: [30, 60, 90, 301],
        }),
    ] {
        sender.words()[0].store(invalid, SeqCst);
        assert_eq!(inbox.take(), None);
    }
    let v = Times {
        seconds: [30, 61, 219, 300],
    };
    sender.words()[0].store(pack(v), SeqCst);
    assert_eq!(inbox.take(), Some(v));
    assert_eq!(inbox.take(), None);
}

#[test]
fn gpu_expires_independently_and_cannot_cross_to_battery() {
    let w: Words = std::array::from_fn(|_| AtomicU64::new(0));
    for (index, value) in [
        (0, 2),
        (1, MAGIC),
        (2, 3500),
        (4, 2),
        (5, 64),
        (7, 1),
        (8, 2001),
        (9, 1),
        (10, 3500),
        (11, 3500),
        (12, 2),
        (13, 2),
        (33, 1000),
        (34, 52),
        (35, 25),
        (36, 18f64.to_bits()),
        (37, 1200),
    ] {
        w[index].store(value, SeqCst);
    }
    let ac = decode(&w, 3500).unwrap();
    assert_eq!(
        ac.sensor_values(3500),
        [Some(63), Some(52), Some(0), Some(2000)]
    );
    assert_eq!(
        ac.sensor_values(4000),
        [Some(63), None, Some(0), Some(2000)]
    );
    w[4].store(1, SeqCst);
    let battery = decode(&w, 3500).unwrap();
    assert!(battery.gpu.is_none());
    assert_eq!(
        battery.sensor_values(3500),
        [Some(63), None, Some(0), Some(2000)]
    );
    let mut consumer = battery;
    import_readings(&mut consumer, ac, 2000);
    assert!(consumer.gpu.is_none());
}
