//! Console client for an isolated, real SCM test. Uses the same path as the UI.
use std::{
    path::Path,
    thread,
    time::{Duration, Instant},
};
use victus_lab::{Profiles, bridge};

fn main() -> Result<(), String> {
    let path = std::env::args_os().nth(1).ok_or("Profile path required")?;
    let profiles = Profiles::load(Path::new(&path)).map_err(|error| error.to_string())?;
    let start = Instant::now();
    let tag = loop {
        match bridge::curves::submit(true, &profiles) {
            Ok(tag) => break tag,
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::NotFound
                ) && start.elapsed() < Duration::from_secs(5) =>
            {
                thread::sleep(Duration::from_millis(200))
            }
            Err(error) => return Err(format!("Curve submission failed: {error}")),
        }
    };
    let until = Instant::now() + Duration::from_secs(14);
    while Instant::now() < until {
        if let Some(status) = bridge::read(true)
            && status.effective_curve_tag == Some(tag)
        {
            println!("{}", tag);
            return Ok(());
        }
        thread::sleep(Duration::from_millis(200));
    }
    Err("Service did not confirm the saved curves".into())
}
