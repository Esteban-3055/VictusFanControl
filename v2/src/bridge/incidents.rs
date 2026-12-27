//! Bounded incident ring. A reader copies complete records only.
use super::*;
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Incident {
    pub time: u64,
    pub id: u64,
    pub code: u64,
    pub simulated: bool,
    pub delay: u32,
}
fn local_time() -> u64 {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLocalTime(time: *mut u16);
    }
    let mut fields = [0u16; 8];
    unsafe { GetLocalTime(fields.as_mut_ptr()) }
    let [y, m, _, d, h, n, s, ms] = fields;
    [y, m, d, h, n, s]
        .iter()
        .fold(0u64, |a, &v| a * 100 + v as u64)
        * 1000
        + ms as u64
}
impl Incident {
    pub fn clock(&self) -> String {
        let t = self.time / 1000;
        format!(
            "{:02}/{:02}   {:02}:{:02}:{:02}",
            t / 1000000 % 100,
            t / 100000000 % 100,
            t / 10000 % 100,
            t / 100 % 100,
            t % 100
        )
    }
    pub fn part(&self) -> &'static str {
        match self.code {
            0..=7 => "Motor",
            14..=17 => "Vigilante",
            20..=25 => "CPU · PawnIO",
            30..=35 => "RPM · WMI",
            40..=42 => "Publicador",
            _ => "Servicio",
        }
    }
    pub fn severity(&self) -> i32 {
        match self.code {
            2..=6 | 8 | 9 | 11 | 14 | 15 | 17 | 23..=25 | 33..=35 | 40 | 41 => 2,
            7 | 10 | 13 | 16 | 22 | 32 | 42 => 1,
            _ => 0,
        }
    }
    pub fn detail(&self) -> String {
        let text = match self.code {
            40 => "Reinicio por bloqueo del publicador",
            41 => "Cierre inesperado del publicador",
            42 => "Publicador recuperado",
            21 | 31 => "Iniciando lector",
            22 | 32 => "Lecturas recuperadas",
            23 | 33 => "Lectura caducada · esperando respuesta",
            24 | 34 => "Reintentando la lectura",
            25 | 35 => "Cierre sin confirmar · lector aislado",
            n => Health::parse(n).map_or("Estado desconocido", |s| s.label()),
        };
        let retry = if self.delay > 0 {
            format!(" · reintento en {} s", self.delay)
        } else {
            String::new()
        };
        format!(
            "{}{text}{retry}",
            if self.simulated { "Prueba · " } else { "" }
        )
    }
}
impl Publisher {
    pub fn record(&self, code: u64, simulated: bool, delay: u32) {
        let id = (std::process::id() as u64) << 32
            | (unsafe { &*self.0.1 }.head.load(SeqCst).wrapping_add(1) as u32 as u64);
        self.insert(Incident {
            time: local_time(),
            id,
            code,
            simulated,
            delay,
        })
    }
    fn insert(&self, row: Incident) {
        let Incident {
            time,
            id,
            code,
            simulated,
            delay,
        } = row;
        let block = unsafe { &*self.0.1 };
        let seq = block.head.load(SeqCst).wrapping_add(1);
        let slot = &block.records[seq as usize % 100];
        slot[0].store(0, SeqCst);

        for (cell, n) in slot[1..]
            .iter()
            .zip([time, id, code, simulated as u64, delay as u64])
        {
            cell.store(n, SeqCst)
        }
        slot[0].store(seq, SeqCst);
        block.head.store(seq, SeqCst);
    }
    fn awaiting_reader(&self, i: usize) -> bool {
        let block = unsafe { &*self.0.1 };
        let base = 20 + 10 * i as u64;
        recent(block)
            .iter()
            .rev()
            .find(|r| r.code > base + 1 && r.code <= base + 5)
            .is_some_and(|r| r.code == base + 4)
    }
    pub(super) fn track(&self, s: Snapshot) {
        let previous = self.1.replace(Some(s));
        if s.health == Health::Normal && previous.is_some_and(|v| v.health == Health::Delayed) {
            self.record(Health::Recovered as u64, s.simulated, 0)
        }
        if previous.map(|v| v.health) != Some(s.health) && s.health != Health::Normal {
            self.record(s.health as u64, s.simulated, s.retry_seconds);
        }
        for i in 0..2 {
            let before = previous.map_or(ReaderState::Off, |p| p.readers[i]);
            let current = s.readers[i];
            if before != current
                && current != ReaderState::Off
                && !(current == ReaderState::Live
                    && matches!(before, ReaderState::Starting | ReaderState::Off)
                    && !self.awaiting_reader(i))
            {
                self.record(20 + 10 * i as u64 + current as u64, s.simulated, 0)
            }
        }
    }
}
fn recent(block: &Block) -> Vec<Incident> {
    let top = block.head.load(SeqCst);
    let mut out = Vec::new();
    for seq in top.saturating_sub(99).max(1)..=top {
        let slot = &block.records[seq as usize % 100];
        let [first, time, id, code, sim, delay] = std::array::from_fn(|i| slot[i].load(SeqCst));
        if seq == first
            && first == slot[0].load(SeqCst)
            && sim <= 1
            && delay <= 3600
            && matches!(code,0..=17|21..=25|31..=35|40..=42)
        {
            out.push(Incident {
                time,
                id,
                code,
                simulated: sim == 1,
                delay: delay as u32,
            });
        }
    }
    out
}
fn load(path: &Path) -> io::Result<Vec<Incident>> {
    match fs::File::open(path) {
        Ok(file) => {
            let mut bytes = Vec::new();
            file.take(65537).read_to_end(&mut bytes)?;
            if bytes.len() > 65536 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            let data: Vec<Incident> = serde_json::from_slice(&bytes)?;
            if data.len() > 100 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(data)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
        Err(e) => Err(e),
    }
}
fn save(path: &Path, data: &[Incident]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(&serde_json::to_vec(data)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
fn merge(data: &mut Vec<Incident>, new: Vec<Incident>) -> bool {
    let mut changed = false;
    for row in new {
        if !data.iter().any(|r| r.id == row.id && r.time == row.time) {
            data.push(row);
            changed = true
        }
    }
    if data.len() > 100 {
        data.drain(..data.len() - 100);
    }
    changed
}
type Update = Option<(Vec<Incident>, bool)>;
pub struct Feed {
    slot: Arc<Mutex<Update>>,
    _stop: mpsc::Sender<()>,
}
impl Feed {
    pub fn start(path: PathBuf, global: bool) -> io::Result<Self> {
        let slot = Arc::new(Mutex::new(None));
        let writer = slot.clone();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("incident-history".into())
            .spawn(move || {
                let initial = load(&path);
                let writable = initial.is_ok();
                let mut list = initial.unwrap_or_default();
                let mut first = true;
                loop {
                    let added = View::open(global, false)
                        .ok()
                        .is_some_and(|v| merge(&mut list, recent(unsafe { &*v.1 })));
                    if first || added {
                        let ok = writable && (!added || save(&path, &list).is_ok());
                        *writer.lock().unwrap() = Some((list.iter().rev().copied().collect(), ok));
                        first = false;
                    }
                    if !matches!(
                        rx.recv_timeout(Duration::from_millis(600)),
                        Err(mpsc::RecvTimeoutError::Timeout)
                    ) {
                        break;
                    }
                }
            })?;
        Ok(Self { slot, _stop: tx })
    }
    pub fn poll(&self) -> Update {
        self.slot.try_lock().ok()?.take()
    }
}
#[test]
fn history_is_bounded_and_deduplicated() {
    let mut v = vec![];
    let list: Vec<_> = (0..106)
        .map(|n| Incident {
            time: 20261222230002000,
            id: n,
            code: 9,
            simulated: true,
            delay: 1,
        })
        .collect();
    assert!(merge(&mut v, list));
    assert_eq!(v.len(), 100);
    let tail = v[68..].to_vec();
    assert!(!merge(&mut v, tail));
    assert_eq!(v[0].clock(), "22/12   23:00:02");
}
#[test]
fn broken_history_is_not_loaded_as_empty() {
    let path = std::env::temp_dir().join(format!(
        "victus-history-{}-{}.json",
        std::process::id(),
        now()
    ));
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&path)
        .unwrap();
    f.write_all(b"[").unwrap();
    drop(f);
    assert!(load(&path).is_err());
    fs::remove_file(path).unwrap();
}

// The host owns this file. UI history is an independent, read-side cache.
pub struct Journal {
    sent: u64,
    tx: Option<mpsc::SyncSender<Vec<Incident>>>,
    done: mpsc::Receiver<()>,
}
impl Journal {
    pub fn open(host: &Publisher, global: bool) -> io::Result<Self> {
        let root = if global {
            crate::times::service_home()
        } else {
            std::env::var_os("VICTUS_LAB_JOURNAL_DIR")
                .map(PathBuf::from)
                .or_else(crate::times::home)
        }
        .ok_or(io::ErrorKind::NotFound)?;
        let path = root.join(if global {
            "service.json"
        } else {
            "publisher.json"
        });
        let rows = load(&path)?;
        for row in rows {
            host.insert(row)
        }
        let (tx, rx) = mpsc::sync_channel::<Vec<Incident>>(4);
        let (done_tx, done) = mpsc::channel();
        thread::Builder::new()
            .name("publisher-history".into())
            .spawn(move || {
                for mut data in rx.iter() {
                    while let Ok(newer) = rx.try_recv() {
                        data = newer;
                    }
                    if let Err(e) = save(&path, &data) {
                        eprintln!(
                            "{}",
                            serde_json::json!({"event":"journal_error","error":e.to_string()})
                        );
                        thread::sleep(Duration::from_millis(250));
                        let _ = save(&path, &data);
                    }
                }
                let _ = done_tx.send(());
            })?;
        Ok(Self {
            sent: unsafe { &*host.0.1 }.head.load(SeqCst),
            tx: Some(tx),
            done,
        })
    }
    pub fn capture(&mut self, host: &Publisher) {
        let block = unsafe { &*host.0.1 };
        let head = block.head.load(SeqCst);
        if head != self.sent && self.tx.as_ref().unwrap().try_send(recent(block)).is_ok() {
            self.sent = head
        }
    }
}
impl Drop for Journal {
    fn drop(&mut self) {
        drop(self.tx.take());
        let _ = self.done.recv_timeout(Duration::from_millis(750));
    }
}
