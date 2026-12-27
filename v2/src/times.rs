use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Times {
    pub seconds: [u32; 4],
}
impl Default for Times {
    fn default() -> Self {
        Self {
            seconds: [60, 120, 180, 300],
        }
    }
}
pub fn home() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("VictusFanControl-Lab/alpha16-0"))
}
// Services use the profile of the running account, even without a user environment.
#[cfg(windows)]
pub fn service_home() -> Option<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt, ptr::null_mut};
    use windows::core::GUID;

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHGetKnownFolderPath(
            id: *const GUID,
            flags: u32,
            token: *mut std::ffi::c_void,
            path: *mut *mut u16,
        ) -> i32;
    }

    let mut path = null_mut();
    let local_app_data = GUID::from_u128(0xf1b32785_6fba_4fcf_9d55_7b8e7f157091);
    unsafe {
        let status = SHGetKnownFolderPath(&local_app_data, 0x4000, null_mut(), &mut path);
        let folder = if status >= 0 && !path.is_null() {
            let len = (0..32768).find(|&i| *path.add(i) == 0);
            len.map(|len| PathBuf::from(OsString::from_wide(std::slice::from_raw_parts(path, len))))
        } else {
            None
        };
        windows::Win32::System::Com::CoTaskMemFree(Some(path.cast()));
        folder
            .filter(|p| p.is_absolute())
            .map(|p| p.join("VictusFanControl-Lab/alpha16-0"))
    }
}
#[cfg(not(windows))]
pub fn service_home() -> Option<PathBuf> {
    None
}

#[cfg(all(windows, test))]
#[test]
fn resolve_running_account_storage() {
    let path = service_home().expect("Known folder of the current Windows account");
    assert!(path.is_absolute() && path.ends_with("VictusFanControl-Lab/alpha16-0"));
}

pub fn read_small<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    let mut data = Vec::with_capacity(1025);
    fs::File::open(path)?.take(1025).read_to_end(&mut data)?;
    if data.len() > 1024 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(serde_json::from_slice(&data)?)
}
pub fn atomic(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let data = serde_json::to_vec(value)?;
    if data.len() > 1024 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if let Some(p) = path.parent() {
        fs::create_dir_all(p)?;
    }
    let tmp = path.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        crate::monitor::now()
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)?;
    let result = (|| {
        file.write_all(&data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}
impl Times {
    pub fn valid(self) -> bool {
        self.seconds.is_sorted() && self.seconds[0] >= 30 && self.seconds[3] <= 300
    }
    pub fn load(path: &Path) -> io::Result<Self> {
        let v: Self = read_small(path)?;
        if !v.valid() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(v)
    }
    pub fn save(self, path: &Path) -> io::Result<()> {
        if !self.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        atomic(path, &self)
    }
}
#[test]
fn reject_bad_intervals() {
    for seconds in [[0, 60, 90, 120], [60, 120, 100, 300], [60, 120, 180, 301]] {
        assert!(!Times { seconds }.valid());
    }
    assert!(Times::default().valid());
}
