//! A dedicated, bounded advisory inbox. It transports curve points only.
use super::*;
use crate::{Curve, Point, Profiles};

const ACCESS: u32 = 0x0010_0001;
const WORDS: usize = 51;
const PACKET: u64 = 0x5646_4332_4355_5256;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn CreateMutexExW(attr: *const Security, name: *const u16, flags: u32, access: u32) -> H;
    fn OpenMutexW(access: u32, inherit: i32, name: *const u16) -> H;
    fn ReleaseMutex(handle: H) -> i32;
    fn WaitForSingleObject(handle: H, millis: u32) -> u32;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurveSet([Curve; 3]);

impl CurveSet {
    pub fn from_profiles(profiles: &Profiles) -> io::Result<Self> {
        if !profiles.valid() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self(profiles.curves.clone()))
    }

    pub fn apply(self, profiles: &mut Profiles) {
        profiles.curves = self.0;
    }

    fn encode(&self) -> [u64; WORDS] {
        let mut words = [0; WORDS];
        for (curve, row) in self.0.iter().zip(words.chunks_exact_mut(17)) {
            row[0] = curve.points.len() as u64;
            for (point, word) in curve.points.iter().zip(&mut row[1..]) {
                *word = ((point.x as u64) << 8) | (point.y as u64);
            }
        }
        words
    }

    fn decode(words: &[u64; WORDS]) -> Option<Self> {
        let mut curves = Profiles::default().curves;
        for (i, (curve, row)) in curves.iter_mut().zip(words.chunks_exact(17)).enumerate() {
            let n = usize::try_from(row[0]).ok()?;
            if !(2..=16).contains(&n) || row[n + 1..].iter().any(|&word| word != 0) {
                return None;
            }
            curve.points.clear();
            for &word in &row[1..=n] {
                if word > (100 << 8 | 255) {
                    return None;
                }
                curve.points.push(Point {
                    x: (word >> 8) as i32,
                    y: (word & 255) as i32,
                });
            }
            if !curve.valid(i == 2) {
                return None;
            }
        }
        Some(Self(curves))
    }

    // A version of the applied content for UI feedback, never a security token.
    pub fn tag(&self) -> u64 {
        self.encode()
            .into_iter()
            .flat_map(u64::to_le_bytes)
            .fold(0xcbf29ce484222325, |tag, byte| {
                (tag ^ u64::from(byte)).wrapping_mul(0x100000001b3)
            })
            .max(1)
    }
}

struct Gate(H);
impl Drop for Gate {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
struct Held<'a>(&'a Gate, bool);
impl Drop for Held<'_> {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0.0);
        }
    }
}
impl Gate {
    fn open(name: &[u16], create: bool, global: bool) -> io::Result<Self> {
        unsafe {
            let handle = if create {
                let mut sd = std::ptr::null_mut();
                if global
                    && ConvertStringSecurityDescriptorToSecurityDescriptorW(
                        wide("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x00100001;;;S-1-2-1)").as_ptr(),
                        1,
                        &mut sd,
                        std::ptr::null_mut(),
                    ) == 0
                {
                    return Err(io::Error::last_os_error());
                }
                let attrs = Security {
                    len: std::mem::size_of::<Security>() as u32,
                    descriptor: sd,
                    inherit: 0,
                };
                let result = CreateMutexExW(
                    if global { &attrs } else { std::ptr::null() },
                    name.as_ptr(),
                    0,
                    ACCESS,
                );
                let error = GetLastError();
                if global {
                    LocalFree(sd);
                }
                if result.is_null() {
                    return Err(io::Error::from_raw_os_error(error as i32));
                }
                if error == 183 {
                    CloseHandle(result);
                    return Err(io::ErrorKind::AlreadyExists.into());
                }
                result
            } else {
                OpenMutexW(ACCESS, 0, name.as_ptr())
            };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(handle))
        }
    }
    fn try_take(&self) -> io::Result<Held<'_>> {
        match unsafe { WaitForSingleObject(self.0, 0) } {
            0 => Ok(Held(self, false)),
            128 => Ok(Held(self, true)),
            258 => Err(io::ErrorKind::WouldBlock.into()),
            _ => Err(io::Error::last_os_error()),
        }
    }
}
pub struct CurveInbox {
    view: View,
    gate: Gate,
}
impl CurveInbox {
    fn open(global: bool, create: bool, base: &str) -> io::Result<Self> {
        let view = View::mapped(wide(base), create, global, true)?;
        let gate = Gate::open(&wide(&format!("{base}.Mutex")), create, global)?;
        Ok(Self { view, gate })
    }
    fn name(global: bool) -> &'static str {
        if global {
            r"Global\VictusLabCurves.v16.3"
        } else {
            r"Local\VictusLabCurves.v16.3"
        }
    }
    pub fn create(global: bool) -> io::Result<Self> {
        Self::open(global, true, Self::name(global))
    }
    fn slot(&self) -> &AtomicU64 {
        &self.view.words()[0]
    }
    fn word(&self, index: usize) -> &AtomicU64 {
        // The curve mapping has its own name and never holds incidents.
        unsafe { &(*self.view.1).records[index / 6][index % 6] }
    }
    fn put(&self, value: &CurveSet) -> io::Result<()> {
        let lock = self.gate.try_take()?;
        if lock.1 {
            self.slot().store(0, SeqCst);
        }
        if self.slot().load(SeqCst) != 0 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        for (i, word) in value.encode().into_iter().enumerate() {
            self.word(i).store(word, SeqCst);
        }
        self.view.words()[1].store(value.tag(), SeqCst);
        self.slot().store(PACKET, SeqCst);
        Ok(())
    }
    pub fn take(&self) -> Option<CurveSet> {
        let lock = self.gate.try_take().ok()?;
        let marker = self.slot().swap(0, SeqCst);
        if lock.1 || marker != PACKET {
            return None;
        }
        let tag = self.view.words()[1].load(SeqCst);
        CurveSet::decode(&std::array::from_fn(|i| self.word(i).load(SeqCst)))
            .filter(|curves| curves.tag() == tag)
    }
}
pub fn submit(global: bool, profiles: &Profiles) -> io::Result<u64> {
    let value = CurveSet::from_profiles(profiles)?;
    if read(global).is_none() {
        return Err(io::ErrorKind::NotConnected.into());
    }
    CurveInbox::open(global, false, CurveInbox::name(global))?.put(&value)?;
    Ok(value.tag())
}

#[test]
fn rejects_invalid_points_and_accepts_complete_curves() {
    let name = format!(r"Local\VfcCurveTest.{}", std::process::id());
    let receiver = CurveInbox::open(false, true, &name).unwrap();
    assert!(CurveInbox::open(false, true, &name).is_err());
    let sender = CurveInbox::open(false, false, &name).unwrap();
    let sample = CurveSet::from_profiles(&Profiles::default()).unwrap();
    sender.put(&sample).unwrap();
    assert_eq!(
        sender.put(&sample).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    assert_eq!(receiver.take(), Some(sample.clone()));
    sender.put(&sample).unwrap();
    sender.word(1).store(156 << 8, SeqCst);
    assert!(receiver.take().is_none());
    let mut edited = Profiles::default();
    edited.curves[2].points[0].y -= 1;
    let another = CurveSet::from_profiles(&edited).unwrap();
    assert_ne!(sample.tag(), another.tag());
    sender.put(&another).unwrap();
    assert_eq!(receiver.take(), Some(another));
}

#[test]
fn discards_interrupted_writer() {
    let name = format!(r"Local\VfcCurveAbandoned.{}", std::process::id());
    let receiver = CurveInbox::open(false, true, &name).unwrap();
    let owned = name.clone();
    std::thread::spawn(move || {
        let sender = CurveInbox::open(false, false, &owned).unwrap();
        let guard = sender.gate.try_take().unwrap();
        sender.slot().store(PACKET, SeqCst);
        std::mem::forget(guard);
    })
    .join()
    .unwrap();
    assert!(receiver.take().is_none());
    let sample = CurveSet::from_profiles(&Profiles::default()).unwrap();
    CurveInbox::open(false, false, &name)
        .unwrap()
        .put(&sample)
        .unwrap();
    assert_eq!(receiver.take(), Some(sample));
}
