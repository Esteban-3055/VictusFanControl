//! Durable qualified load only. This module never restores a sensor, command or output.
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::mpsc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use victus_lab::{
    monitor::now,
    thermal::Report,
    times::{self, Times},
};

#[derive(Serialize, Deserialize, Copy, Clone)]
#[serde(deny_unknown_fields)]
struct Record {
    schema: u8,
    global: bool,
    simulated: bool,
    uptime: u64,
    utc: u64,
    seconds: u32,
}
fn wall() -> Option<u64> {
    Some(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis() as u64,
    )
}
impl Record {
    fn admit(self, global: bool, t: u64, utc: u64) -> Option<(u32, bool)> {
        let age = t.checked_sub(self.uptime)?;
        let real = utc.checked_sub(self.utc)?;
        (self.schema == 1
            && self.global == global
            && !(global && self.simulated)
            && (300..=86400).contains(&self.seconds)
            && age < 120000
            && real < 120000
            && age.abs_diff(real) < 2000)
            .then_some((self.seconds, self.simulated))
    }
}
fn base(global: bool) -> Option<PathBuf> {
    if !global && let Some(dir) = std::env::var_os("VICTUS_LAB_JOURNAL_DIR") {
        return Some(dir.into());
    }
    if global {
        times::service_home()
    } else {
        times::home()
    }
}
pub struct Retention {
    send: mpsc::SyncSender<Record>,
    settings: mpsc::Receiver<Times>,
    profiles: mpsc::Receiver<victus_lab::Profiles>,
    done: mpsc::Receiver<()>,
    next: u64,
    previous: Option<(u32, bool)>,
    seed: Option<Record>,
}
impl Retention {
    pub fn open(global: bool) -> Option<Self> {
        let dir = base(global)?;
        let file = dir.join(if global {
            "service-load.json"
        } else {
            "local-load.json"
        });
        let config = dir.join(if global {
            "thermal-global.json"
        } else {
            "thermal.json"
        });
        let profile_file = dir.join("profiles.json");
        let enable_curve_inbox = global || std::env::var_os("VICTUS_LAB_JOURNAL_DIR").is_some();
        let seed = times::read_small::<Record>(&file).ok();
        let previous = seed.and_then(|v| v.admit(global, now(), wall()?));
        let (tx, rx) = mpsc::sync_channel::<Record>(2);
        let (settings, values) = mpsc::sync_channel(1);
        let (curves, profiles) = mpsc::sync_channel(1);
        let (finish, done) = mpsc::channel();
        thread::Builder::new()
            .name("thermal-storage".into())
            .spawn(move || {
                let mut previous_profile = None;
                let mut curve_inbox = None;
                let mut inbox = None;
                let mut last = None;
                let mut pending = None;
                loop {
                    if global {
                        if inbox.is_none() {
                            inbox = victus_lab::bridge::CoolingInbox::create().ok();
                        }
                        if let Some(v) = inbox.as_ref().and_then(|x| x.take())
                            && persist_global(&config, v).is_err()
                        {
                            eprintln!("global cooling preferences unavailable");
                        }
                    }
                    if let Ok(v) = Times::load(&config)
                        && last != Some(v)
                        && settings.try_send(v).is_ok()
                    {
                        last = Some(v);
                    }
                    if enable_curve_inbox {
                        if curve_inbox.is_none() {
                            curve_inbox = victus_lab::bridge::curves::CurveInbox::create(global).ok();
                        }
                        if let Some(edited) = curve_inbox.as_ref().and_then(|inbox| inbox.take())
                            && let Err(error) = persist_curves(&profile_file, edited)
                        {
                            super::event(global, serde_json::json!({"event":"curve_save_failed","error":error.kind().to_string()}));
                        }
                    }
                    if let Ok(profile) = victus_lab::Profiles::load(&profile_file)
                        && previous_profile.as_ref() != Some(&profile)
                        && curves.try_send(profile.clone()).is_ok()
                    {
                        previous_profile = Some(profile);
                    }
                    let mut stop = false;
                    match rx.recv_timeout(Duration::from_secs(3)) {
                        Ok(r) => {
                            pending = Some(r);
                            for newer in rx.try_iter() {
                                pending = Some(newer);
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => stop = true,
                        _ => {}
                    }
                    if let Some(v) = pending {
                        if times::atomic(&file, &v).is_ok() {
                            pending = None;
                        } else if stop {
                            eprintln!("thermal checkpoint unavailable");
                        }
                    }
                    if stop {
                        break;
                    }
                }
                let _ = finish.send(());
            })
            .ok()?;
        Some(Self {
            send: tx,
            settings: values,
            profiles,
            done,
            next: 0,
            previous,
            seed,
        })
    }
    pub fn recover(&mut self, global: bool) -> Option<(u32, bool)> {
        self.seed.take()?.admit(global, now(), wall()?)
    }
    pub fn config(&self) -> Option<Times> {
        self.settings.try_recv().ok()
    }
    pub fn profiles(&self) -> Option<victus_lab::Profiles> {
        self.profiles.try_recv().ok()
    }
    pub fn observe(&mut self, r: Report, simulated: bool, global: bool) {
        let t = now();
        if t >= r.until || (global && simulated) {
            return;
        }
        let value = (300..=86400)
            .contains(&r.loaded_s)
            .then_some((r.loaded_s, simulated));
        if value.is_none() && self.previous.is_none() {
            return;
        }
        if t < self.next
            && value.map(|(s, b)| (tier(s), b)) == self.previous.map(|(s, b)| (tier(s), b))
        {
            return;
        }
        let Some(utc) = wall() else { return };
        let record = Record {
            schema: 1,
            global,
            simulated,
            uptime: t,
            utc,
            seconds: value.map_or(0, |v| v.0),
        };
        if self.send.try_send(record).is_ok() {
            self.previous = value;
            self.next = t + 15000;
        }
    }
    pub fn finish(self) {
        drop(self.send);
        let _ = self.done.recv_timeout(Duration::from_millis(300));
    }
}
fn tier(s: u32) -> u8 {
    match s {
        0..=899 => 1,
        900..=1799 => 2,
        1800..=3599 => 3,
        _ => 4,
    }
}
#[test]
fn reject_wrong_session_scope_age_and_clock() {
    let v = Record {
        schema: 1,
        seconds: 900,
        simulated: false,
        global: true,
        uptime: 30000,
        utc: 1000000,
    };
    assert_eq!(v.admit(true, 31000, 1001000), Some((900, false)));
    for (g, t, w) in [
        (true, 150000, 1120000),
        (true, 29999, 1000001),
        (true, 40000, 1000000),
        (false, 31000, 1001000),
        (true, 31000, 999999),
    ] {
        assert!(v.admit(g, t, w).is_none());
    }
    for bad in [
        Record { schema: 2, ..v },
        Record {
            simulated: true,
            ..v
        },
        Record { seconds: 0, ..v },
    ] {
        assert!(bad.admit(true, 31000, 1001000).is_none());
    }
}

fn persist_global(path: &std::path::Path, v: Times) -> std::io::Result<()> {
    if Times::load(path).ok() != Some(v) {
        v.save(path)?;
    }
    Ok(())
}
#[test]
fn global_settings_survive_restart_without_overwriting_local() {
    let dir = std::env::temp_dir().join(format!("vfc152-{}-{}", std::process::id(), now()));
    std::fs::create_dir(&dir).unwrap();
    let local = dir.join("thermal.json");
    let service = dir.join("thermal-global.json");
    Times::default().save(&local).unwrap();
    let selected = Times {
        seconds: [35, 90, 185, 250],
    };
    persist_global(&service, selected).unwrap();
    assert!(
        persist_global(
            &service,
            Times {
                seconds: [45, 30, 60, 70]
            }
        )
        .is_err()
    );
    assert_eq!(Times::load(&service).unwrap(), selected);
    assert_eq!(Times::load(&local).unwrap(), Times::default());
    for p in [local, service] {
        std::fs::remove_file(p).unwrap();
    }
    std::fs::remove_dir(dir).unwrap();
}

fn persist_curves(
    path: &std::path::Path,
    edited: victus_lab::bridge::curves::CurveSet,
) -> std::io::Result<()> {
    let mut current = match victus_lab::Profiles::load(path) {
        Ok(current) => current,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            victus_lab::Profiles::default()
        }
        Err(error) => return Err(error),
    };
    edited.apply(&mut current);
    current.save(path)
}
