//! Passive 1.15.9 adapter. This module has no access to runtime actions.
use serde_json::Value;
use std::{io::Read, net::Ipv4Addr, path::Path, sync::mpsc, time::SystemTime};
const BOARD: &str = "HP-8C40-9D0R1LA-F18";
fn json(path: impl AsRef<Path>) -> Option<Value> {
    let mut b = vec![];
    std::fs::File::open(path)
        .ok()?
        .take(65537)
        .read_to_end(&mut b)
        .ok()?;
    if b.len() > 65536 {
        return None;
    }
    serde_json::from_slice(&b).ok()
}
fn identity(pid: u32, start: u64, name: &str) -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, FILETIME},
        System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
    };
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut t = FILETIME::default();
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let valid = GetProcessTimes(
            h,
            &mut t,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        )
        .is_ok()
            && QueryFullProcessImageNameW(
                h,
                PROCESS_NAME_FORMAT(0),
                windows::core::PWSTR(buf.as_mut_ptr()),
                &mut n,
            )
            .is_ok();
        let _ = CloseHandle(h);
        valid
            && (((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64) + 504911232000000000
                == start
            && String::from_utf16_lossy(&buf[..n as usize])
                .rsplit('\\')
                .next()
                .is_some_and(|exe| exe.eq_ignore_ascii_case(name))
    }
}
fn connected(pid: u32, addr: Ipv4Addr, port: u16) -> Option<bool> {
    #[link(name = "iphlpapi")]
    unsafe extern "system" {
        fn GetExtendedTcpTable(
            p: *mut u32,
            n: *mut u32,
            sort: i32,
            af: u32,
            class: u32,
            res: u32,
        ) -> u32;
    }
    let mut size = 0;
    unsafe {
        if GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 0, 2, 5, 0) != 122
            || !(4..=4194304).contains(&size)
        {
            return None;
        }
        let mut buf = vec![0u32; size.div_ceil(4) as usize];
        if GetExtendedTcpTable(buf.as_mut_ptr(), &mut size, 0, 2, 5, 0) != 0 {
            return None;
        }
        let rows = buf.get(1..1 + 6 * buf[0] as usize)?;
        Some(rows.chunks_exact(6).any(|v| {
            v[5] == pid
                && v[0] == 5
                && v[3].to_ne_bytes() == addr.octets()
                && u16::from_be(v[4] as u16) == port
        }))
    }
}
fn stamp(v: &Value) -> Option<i64> {
    Some(
        chrono::DateTime::parse_from_rfc3339(v["Utc"].as_str()?)
            .ok()?
            .timestamp_millis(),
    )
}
fn active(v: &Value) -> bool {
    v["State"] == "Active"
        && v["Active"] == true
        && v["Managed"] == true
        && ["Failure", "WaitingReason", "FailureKind"]
            .iter()
            .all(|k| v.get(*k).is_some_and(Value::is_null))
}
fn policy(cmd: &Value, reply: &Value, status: &Value, t: i64) -> bool {
    cmd["Enabled"] == true
        && cmd["Id"].as_str().is_some_and(|s| s.len() == 36)
        && cmd["Id"] == reply["Id"]
        && active(&reply["Status"])
        && active(status)
        && stamp(status).is_some_and(|at| {
            (0..5000).contains(&(t - at)) && stamp(&reply["Status"]).is_some_and(|a| a <= at)
        })
}
fn owner(root: &Path, rows: &mut [String; 4]) -> Option<u64> {
    let path =
        Path::new(&std::env::var_os("PROGRAMDATA")?).join("VictusFanControl/WmiFanGui/lease.json");
    let l = json(&path)?;
    let pid = l["OwnerPid"].as_u64()?.try_into().ok()?;
    if !identity(
        pid,
        l["OwnerStartUtcTicks"].as_u64()?,
        "VictusFanControl.App.exe",
    ) {
        return None;
    }
    if let Some(cfg) = json(root.join("external-cooling.json")) {
        let s = &cfg["settings"];
        if s["useSimulator"] == false {
            let peer = s["host"]
                .as_str()
                .and_then(|v| v.parse().ok())
                .zip(s["port"].as_u64().and_then(|v| v.try_into().ok()));
            rows[3] = match peer.and_then(|(a, p)| connected(pid, a, p)) {
                Some(true) => "TCP conectado · falta confirmar la salida",
                Some(false) => "Sin conexión TCP al destino configurado",
                None => "Destino sin verificar",
            }
            .into();
        }
    }
    let d = Path::new(l["SessionDirectory"].as_str()?);
    if d.parent()? != root.join("FanWmi/gui")
        || d.file_name()?.to_str()?.len() != 32
        || !d
            .file_name()?
            .to_str()?
            .bytes()
            .all(|b| b.is_ascii_hexdigit())
        || d.join("stop.signal").exists()
    {
        return None;
    }
    let ready = json(d.join("ready.json"))?;
    let cmd = json(d.join("ctgp-command.json"))?;
    if ["OwnerPid", "OwnerStartUtcTicks"]
        .iter()
        .any(|k| ready[*k] != l[*k] || cmd[*k] != l[*k])
        || ready["GuardianPid"] != l["GuardianPid"]
        || !identity(
            l["GuardianPid"].as_u64()?.try_into().ok()?,
            ready["GuardianStartUtcTicks"].as_u64()?,
            "VictusFanControl.PerformanceGuardian.exe",
        )
    {
        return None;
    }
    let reply = json(d.join("ctgp-reply.json"))?;
    let status = json(d.join("ctgp-status.json"))?;
    let t = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?
        .as_millis() as i64;
    if policy(&cmd, &reply, &status, t)
        && json(path)? == l
        && json(d.join("ctgp-command.json"))? == cmd
        && !d.join("stop.signal").exists()
    {
        rows[2] = "Activo según el supervisor de la 1.15.9".into();
        return Some((5000 - (t - stamp(&status)?)) as u64);
    }
    None
}
fn journal(v: &Value, gpu: bool) -> Option<String> {
    if v["SchemaVersion"] != 1
        || v["TargetProfileId"] != BOARD
        || v["Phase"] != 1
        || v["SessionId"].as_str()?.len() != 36
    {
        return None;
    }
    if gpu {
        if !v.get("PendingRequest")?.is_null() || !v.get("RecoveryReason")?.is_null() {
            return None;
        }
        return Some(format!(
            "{} MHz solicitados · sin verificar",
            v["CommittedRequest"]["MaxGraphicsClockMHz"]
                .as_u64()
                .filter(|mhz| *mhz > 0)?
        ));
    }
    if !v.get("PendingRaw")?.is_null()
        || !v.get("ExternalHandoff")?.is_null()
        || v["Conflict"]["State"] != 0
        || v["Conflict"]["AttemptInFlight"] != false
    {
        return None;
    }
    let a = v["Request"]["Pl1Watts"].as_u64()?;
    let b = v["Request"]["Pl2Watts"].as_u64()?;
    let raw = v["AppliedRaw"].as_u64()?;
    if a == 0
        || a > b
        || b > 300
        || raw & 32768 == 0
        || raw & (1 << 47) == 0
        || !(0..16).any(|e| raw & 32767 == a << e && (raw >> 32) & 32767 == b << e)
    {
        return None;
    }
    Some(format!("{a} / {b} W registrados · sin lectura actual"))
}
pub fn collect() -> ([String; 4], Option<u64>) {
    let mut ttl = None;
    let mut out = [
        "Sin registro confirmado",
        "Sin registro confirmado",
        "Sin confirmación reciente",
        "Conexión sin verificar",
    ]
    .map(String::from);
    if let Some(dir) = std::env::var_os("LOCALAPPDATA") {
        let root = Path::new(&dir).join("VictusFanControl");
        let profile = json(root.join("product-profiles.json")).unwrap_or_default();
        for (i, key) in ["cpu", "gpu"].iter().enumerate() {
            let path = root
                .join("Performance")
                .join(BOARD)
                .join(["cpu-power-session.json", "gpu-clock-session.json"][i]);
            if let Some(v) = json(&path).and_then(|v| journal(&v, i == 1)) {
                out[i] = v
            } else if matches!(path.try_exists(), Ok(false))
                && profile[format!("{key}Enabled")] == false
            {
                out[i] = "Desactivado en el perfil".into()
            }
        }
        ttl = owner(&root, &mut out);
    }
    (out, ttl)
}
pub fn channel() -> Option<(
    mpsc::SyncSender<()>,
    mpsc::Receiver<(u64, [String; 4], Option<u64>)>,
)> {
    let (tx, rx) = mpsc::sync_channel(1);
    let (send, recv) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("read-only-evidence".into())
        .spawn(move || {
            while rx.recv().is_ok() {
                let t = victus_lab::monitor::now();
                let (items, ttl) = collect();
                let _ = send.try_send((t, items, ttl));
            }
        })
        .ok()?;
    Some((tx, recv))
}

#[test]
fn policy_requires_current_receipt() {
    use serde_json::json;
    let cmd = json!({"Enabled":true,"Id":"11111111-1111-1111-1111-111111111111"});
    let mut status = json!({"Active":true,"Managed":true,"State":"Active","Failure":null,"WaitingReason":null,"FailureKind":null,"Utc":"2026-12-26T01:00:00Z"});
    let mut reply = json!({"Id":cmd["Id"],"Status":status});
    let t = stamp(&status).unwrap();
    assert!(policy(&cmd, &reply, &status, t + 4999));
    assert!(!policy(&cmd, &reply, &status, t + 5000));
    assert!(!policy(&cmd, &reply, &status, t - 1));
    status["WaitingReason"] = json!("busy");
    assert!(!policy(&cmd, &reply, &status, t));
    status["WaitingReason"] = Value::Null;
    reply["Id"] = json!("stale");
    assert!(!policy(&cmd, &reply, &status, t));
}
#[test]
fn journals_do_not_prove_current_hardware() {
    use serde_json::json;
    let mut v = json!({"SchemaVersion":1,"TargetProfileId":BOARD,"Phase":1,"SessionId":"11111111-1111-1111-1111-111111111111","Request":{"Pl1Watts":60,"Pl2Watts":85},"AppliedRaw":18721006543667680u64,"PendingRaw":null,"ExternalHandoff":null,"Conflict":{"AttemptInFlight":false,"State":0}});
    assert!(journal(&v, false).unwrap().contains("sin lectura"));
    v["Conflict"]["AttemptInFlight"] = json!(true);
    assert!(journal(&v, false).is_none());
    v["CommittedRequest"] = json!({"MaxGraphicsClockMHz":1800});
    v["PendingRequest"] = Value::Null;
    v["RecoveryReason"] = Value::Null;
    assert!(journal(&v, true).unwrap().contains("sin verificar"));
    v["Phase"] = json!(2);
    assert!(journal(&v, true).is_none());
}
