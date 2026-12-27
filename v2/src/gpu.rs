//! Read-only NVML helper. The parent never loads graphics drivers.
use crate::monitor::now;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::Duration,
};
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Gpu {
    pub at: u64,
    pub temp: i32,
    pub load: i32,
    pub watts: f64,
    #[serde(default)]
    pub graphics_mhz: Option<u32>,
}
impl Gpu {
    pub fn valid(self, t: u64) -> bool {
        t >= self.at
            && t - self.at < 3000
            && (1..=110).contains(&self.temp)
            && (0..=100).contains(&self.load)
            && self.watts.is_finite()
            && (0.0..=300.).contains(&self.watts)
    }
}
#[cfg(windows)]
pub fn helper() -> Result<(), String> {
    use std::ffi::{c_char, c_void};
    type Device = *mut c_void;
    #[repr(C)]
    struct Util {
        gpu: u32,
        memory: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExW(name: *const u16, file: *mut c_void, flags: u32) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    // Restrict DLL lookup to System32. All symbol signatures are NVML's Windows x64 ABI.
    unsafe {
        let name: Vec<_> = "nvml.dll\0".encode_utf16().collect();
        let lib = LoadLibraryExW(name.as_ptr(), std::ptr::null_mut(), 0x800);
        if lib.is_null() {
            return Err("NVML unavailable".into());
        }
        macro_rules! load {
            ($name:literal,$kind:ty) => {{
                let ptr = GetProcAddress(lib, concat!($name, "\0").as_ptr().cast());
                if ptr.is_null() {
                    return Err($name.into());
                }
                std::mem::transmute::<*mut c_void, $kind>(ptr)
            }};
        }
        let init = load!("nvmlInit_v2", unsafe extern "C" fn() -> i32);
        let shutdown = load!("nvmlShutdown", unsafe extern "C" fn() -> i32);
        let count = load!(
            "nvmlDeviceGetCount_v2",
            unsafe extern "C" fn(*mut u32) -> i32
        );
        let handle = load!(
            "nvmlDeviceGetHandleByIndex_v2",
            unsafe extern "C" fn(u32, *mut Device) -> i32
        );
        let temp = load!(
            "nvmlDeviceGetTemperature",
            unsafe extern "C" fn(Device, u32, *mut u32) -> i32
        );
        let usage = load!(
            "nvmlDeviceGetUtilizationRates",
            unsafe extern "C" fn(Device, *mut Util) -> i32
        );
        let power = load!(
            "nvmlDeviceGetPowerUsage",
            unsafe extern "C" fn(Device, *mut u32) -> i32
        );
        // Instantaneous observation only. It is not the requested locked range.
        let clock = GetProcAddress(lib, c"nvmlDeviceGetClockInfo".as_ptr());
        let clock = (!clock.is_null()).then(|| {
            std::mem::transmute::<*mut c_void, unsafe extern "C" fn(Device, u32, *mut u32) -> i32>(
                clock,
            )
        });
        if init() != 0 {
            return Err("NVML init".into());
        }
        let mut n = 0;
        let mut dev = std::ptr::null_mut();
        if count(&mut n) != 0 || n != 1 || handle(0, &mut dev) != 0 || dev.is_null() {
            shutdown();
            return Err("GPU selection".into());
        }
        let mut out = std::io::stdout().lock();
        loop {
            let at = now();
            let (mut c, mut mw) = (0, 0);
            let mut u = Util { gpu: 0, memory: 0 };
            if temp(dev, 0, &mut c) != 0 || usage(dev, &mut u) != 0 || power(dev, &mut mw) != 0 {
                break;
            }
            let sample = Gpu {
                at,
                temp: c as i32,
                load: u.gpu as i32,
                watts: mw as f64 / 1000.,
                graphics_mhz: clock.and_then(|get| {
                    let mut mhz = 0;
                    (get(dev, 0, &mut mhz) == 0 && (1..=10000).contains(&mhz)).then_some(mhz)
                }),
            };
            if !sample.valid(now())
                || serde_json::to_writer(&mut out, &sample).is_err()
                || out.write_all(b"\n").and_then(|_| out.flush()).is_err()
            {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        shutdown();
        Ok(())
    }
}
#[cfg(not(windows))]
pub fn helper() -> Result<(), String> {
    Err("Windows only".into())
}
struct Reader {
    child: Child,
    rx: mpsc::Receiver<Gpu>,
    beat: u64,
}
impl Drop for Reader {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Reader {
    fn start() -> std::io::Result<Self> {
        let mut cmd = Command::new(std::env::current_exe()?);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        let mut child = cmd
            .arg("--nvml-reader")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let pipe = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::sync_channel(2);
        let r = Self {
            child,
            rx,
            beat: now(),
        };
        std::thread::Builder::new()
            .name("nvml-pipe".into())
            .spawn(move || {
                for line in BufReader::new(pipe).lines().map_while(Result::ok) {
                    if let Ok(s) = serde_json::from_str::<Gpu>(&line) {
                        if tx.send(s).is_err() {
                            break;
                        }
                    }
                }
            })?;
        Ok(r)
    }
}
#[derive(Default)]
pub struct Supervisor {
    child: Option<Reader>,
    next: u64,
    last: Option<Gpu>,
    pub starts: u32,
}
impl Supervisor {
    pub fn poll(&mut self, enabled: bool) -> Option<Gpu> {
        let t = now();
        if !enabled {
            self.child = None;
            self.last = None;
            return None;
        }
        if self.child.is_none() && t >= self.next {
            self.starts += 1;
            self.child = Reader::start().ok();
            self.next = t + 30000;
        }
        if let Some(r) = self.child.as_mut() {
            for s in r.rx.try_iter() {
                if s.valid(t) && self.last.is_none_or(|v| s.at > v.at) {
                    self.last = Some(s);
                    r.beat = t;
                }
            }
            if t.saturating_sub(r.beat) > 5000 || !matches!(r.child.try_wait(), Ok(None)) {
                self.child = None;
                self.last = None;
                self.next = t + 5000;
            }
        }
        self.last.filter(|s| s.valid(t))
    }
}
#[test]
fn freshness() {
    let s = Gpu {
        at: 1000,
        temp: 66,
        load: 4,
        watts: 22.,
        graphics_mhz: None,
    };
    assert!(s.valid(3999));
    assert!(!s.valid(4000));
    assert!(!s.valid(999));
    assert!(!Gpu { load: 101, ..s }.valid(1200));
}
