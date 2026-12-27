//! Session state only. No window titles, audio content or command lines.
use crate::{idle::Settings, monitor::now};
use std::{
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Signals {
    pub game: Option<bool>,
    pub media: Option<bool>,
    pub disk: Option<u32>,
    pub exception: Option<bool>,
}
fn probable_game(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.ends_with("-win64-shipping.exe")
        || matches!(
            n.as_str(),
            "projectzomboid64.exe"
                | "projectzomboid32.exe"
                | "lethal company.exe"
                | "portal2.exe"
                | "cs2.exe"
                | "gta5.exe"
                | "gta5_enhanced.exe"
                | "eldenring.exe"
                | "minecraft.windows.exe"
                | "cyberpunk2077.exe"
                | "rdr2.exe"
                | "rocketleague.exe"
        )
}
#[test]
fn windowed_game() {
    assert!(probable_game("ProjectZomboid64.exe"));
    assert!(probable_game("Foo-Win64-Shipping.exe"));
    assert!(!probable_game("steam.exe"));
    assert!(!probable_game("cs2.exe.txt"));
}
impl Signals {
    pub fn block(&self, c: &Settings) -> Option<&'static str> {
        if self.exception == Some(true) {
            return Some("Aplicación protegida");
        }
        if c.games && self.game == Some(true) {
            return Some("Juego o pantalla completa");
        }
        if c.audio && self.media == Some(true) {
            return Some("Audio activo o llamada");
        }
        if c.disk > 0 && self.disk.is_some_and(|v| v >= c.disk) {
            return Some("Trabajo de disco");
        }
        if c.games && self.game.is_none()
            || c.audio && self.media.is_none()
            || c.disk > 0 && self.disk.is_none()
            || !c.apps.is_empty() && self.exception.is_none()
        {
            return Some("Esperando detectores");
        }
        None
    }
    pub fn label(&self, c: &Settings) -> String {
        if c.minutes == 0 {
            return "Detección en pausa".into();
        }
        let state = |on: bool, v: Option<bool>| match (on, v) {
            (false, _) => "—",
            (_, Some(true)) => "sí",
            (_, Some(false)) => "no",
            _ => "—",
        };
        let disk = if c.disk == 0 {
            "—".to_owned()
        } else {
            self.disk.map_or("—".into(), |n| format!("{n} MiB/s"))
        };
        format!(
            "Juego o pantalla completa {}     Audio {}     Disco {}     Exclusión {}",
            state(c.games, self.game),
            state(c.audio, self.media),
            disk,
            state(!c.apps.is_empty(), self.exception)
        )
    }
}
pub struct Detector {
    request: Arc<Mutex<(u64, Settings)>>,
    latest: Arc<Mutex<(u64, u64, Signals)>>,
    stop: mpsc::Sender<()>,
    version: u64,
}
impl Detector {
    pub fn start() -> std::io::Result<Self> {
        let request = Arc::new(Mutex::new((0, Settings::default())));
        let cfg = request.clone();
        let latest = Arc::new(Mutex::new((0, 0, Signals::default())));
        let out = latest.clone();
        let (stop, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("energy-observer".into())
            .spawn(move || {
                let mut probe = None;
                loop {
                    let (version, c) = cfg.lock().unwrap().clone();
                    let at = now();
                    if c.minutes != 0 {
                        let data = probe.get_or_insert_with(platform::Probe::new).read(&c);
                        *out.lock().unwrap() = (version, at, data);
                    } else {
                        probe = None;
                    }
                    match rx.recv_timeout(Duration::from_secs(if c.minutes == 0 { 60 } else { 2 }))
                    {
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        _ => while rx.try_recv().is_ok() {},
                    }
                }
            })?;
        Ok(Self {
            request,
            latest,
            stop,
            version: 0,
        })
    }
    pub fn configure(&mut self, c: &Settings) {
        self.version += 1;
        *self.request.lock().unwrap() = (self.version, c.clone());
        let _ = self.stop.send(());
    }
    pub fn sample(&self, t: u64) -> Signals {
        if let Ok(s) = self.latest.try_lock() {
            if s.0 == self.version && t.saturating_sub(s.1) < 5000 {
                return s.2.clone();
            }
        }
        Signals::default()
    }
}
#[cfg(windows)]
mod platform {
    use super::*;
    use windows::{
        Win32::{
            Foundation::*,
            Graphics::Gdi::*,
            Media::Audio::*,
            System::{Com::*, Diagnostics::ToolHelp::*, Performance::*},
            UI::WindowsAndMessaging::*,
        },
        core::{PCWSTR, w},
    };
    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHQueryUserNotificationState(state: *mut i32) -> i32;
    }
    fn fullscreen() -> Option<bool> {
        // Only window geometry and the shell's Direct3D/presentation status are read.
        unsafe {
            let mut state = 0;
            let hr = SHQueryUserNotificationState(&mut state);
            if hr >= 0 && matches!(state, 3 | 4) {
                return Some(true);
            }
            let h = GetForegroundWindow();
            if h.0.is_null()
                || h == GetDesktopWindow()
                || h == GetShellWindow()
                || IsIconic(h).as_bool()
            {
                return (hr >= 0).then_some(false);
            }
            let mut r = RECT::default();
            GetWindowRect(h, &mut r).ok()?;
            let mut m = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m).as_bool() {
                return None;
            }
            let a = m.rcMonitor;
            Some(r.left <= a.left && r.top <= a.top && r.right >= a.right && r.bottom >= a.bottom)
        }
    }
    fn processes(apps: &str, check_game: bool) -> Option<(bool, bool)> {
        if apps.is_empty() && !check_game {
            return Some((false, false));
        }
        unsafe {
            let mut foreground = 0;
            if check_game {
                GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut foreground));
            }
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
            let mut row = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut result = None;
            let (mut game, mut matched) = (false, false);
            if Process32FirstW(snap, &mut row).is_ok() {
                loop {
                    let focused = foreground != 0 && row.th32ProcessID == foreground;
                    if focused || !apps.is_empty() {
                        let n = row
                            .szExeFile
                            .iter()
                            .position(|v| *v == 0)
                            .unwrap_or(row.szExeFile.len());
                        let file = String::from_utf16_lossy(&row.szExeFile[..n]);
                        if focused {
                            game = probable_game(&file)
                        }
                        if !apps.is_empty()
                            && apps
                                .split(',')
                                .any(|a| a.trim().to_lowercase() == file.to_lowercase())
                        {
                            matched = true;
                        }
                    }
                    if Process32NextW(snap, &mut row).is_err() {
                        if GetLastError() == ERROR_NO_MORE_FILES {
                            result = Some((game, matched))
                        }
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
            result
        }
    }
    fn audio() -> windows::core::Result<bool> {
        // All COM objects are released on the MTA thread before CoUninitialize.
        unsafe {
            let dev: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER)?;
            let endpoints = dev.EnumAudioEndpoints(eAll, DEVICE_STATE_ACTIVE)?;
            let mut missing = None;
            for i in 0..endpoints.GetCount()? {
                let result = (|| -> windows::core::Result<bool> {
                    let item = endpoints.Item(i)?;
                    let mgr: IAudioSessionManager2 = item.Activate(CLSCTX_ALL, None)?;
                    let sessions = mgr.GetSessionEnumerator()?;
                    for j in 0..sessions.GetCount()? {
                        if sessions.GetSession(j)?.GetState()? == AudioSessionStateActive {
                            return Ok(true);
                        }
                    }
                    Ok(false)
                })();
                match result {
                    Ok(true) => return Ok(true),
                    Err(e) => missing = Some(e),
                    _ => (),
                }
            }
            match missing {
                Some(e) => Err(e),
                None => Ok(false),
            }
        }
    }
    struct Disk {
        query: PDH_HQUERY,
        counter: PDH_HCOUNTER,
    }
    impl Drop for Disk {
        fn drop(&mut self) {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }
    impl Disk {
        fn open() -> Option<Self> {
            unsafe {
                let mut query = PDH_HQUERY::default();
                if PdhOpenQueryW(PCWSTR::null(), 0, &mut query) != 0 {
                    return None;
                }
                let mut d = Self {
                    query,
                    counter: Default::default(),
                };
                if PdhAddEnglishCounterW(
                    query,
                    w!("\\PhysicalDisk(_Total)\\Disk Bytes/sec"),
                    0,
                    &mut d.counter,
                ) != 0
                {
                    return None;
                }
                Some(d)
            }
        }
        fn read(&self) -> Option<u32> {
            unsafe {
                let mut value = PDH_FMT_COUNTERVALUE::default();
                if PdhCollectQueryData(self.query) != 0
                    || PdhGetFormattedCounterValue(self.counter, PDH_FMT_DOUBLE, None, &mut value)
                        != 0
                    || value.CStatus > 1
                {
                    return None;
                }
                let bytes = value.Anonymous.doubleValue;
                (bytes.is_finite() && bytes >= 0.).then(|| (bytes / 1048576.) as u32)
            }
        }
    }
    pub struct Probe {
        com: bool,
        disk: Option<Disk>,
    }
    impl Probe {
        pub fn new() -> Self {
            Self {
                com: unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok(),
                disk: None,
            }
        }
        pub fn read(&mut self, c: &Settings) -> Signals {
            if c.disk == 0 {
                self.disk = None
            } else if self.disk.is_none() {
                self.disk = Disk::open()
            }
            let full = c.games.then(fullscreen).flatten();
            let names = processes(&c.apps, c.games && full != Some(true));
            Signals {
                game: if full == Some(true) || names.is_some_and(|n| n.0) {
                    Some(true)
                } else {
                    full.and(names.map(|_| false))
                },
                media: if c.audio && self.com {
                    audio().ok()
                } else {
                    None
                },
                disk: self.disk.as_ref().and_then(Disk::read),
                exception: names.map(|n| n.1),
            }
        }
    }
    impl Drop for Probe {
        fn drop(&mut self) {
            if self.com {
                unsafe { CoUninitialize() }
            }
        }
    }
}
#[cfg(not(windows))]
mod platform {
    pub struct Probe;
    impl Probe {
        pub fn new() -> Self {
            Self
        }
        pub fn read(&self, _: &super::Settings) -> super::Signals {
            Default::default()
        }
    }
}
