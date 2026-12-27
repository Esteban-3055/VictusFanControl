use victus_lab::*;
#[test]
fn random_edits() {
    let mut p = Profiles::default();
    let mut n = 329817u32;
    for t in 0..20000 {
        n = n.wrapping_mul(1664525).wrapping_add(1013904223);
        let c = &mut p.curves[t % 3];
        let i = n as usize % c.points.len();
        match (n >> 16) % 5 {
            0 => {
                c.add(i);
            }
            1 => {
                c.remove(i);
            }
            _ => c.set(i, (n % 150) as i32 - 25, ((n >> 8) % 301) as i32 - 30),
        }
        assert!(p.valid());
    }
}
#[test]
fn input_modes() {
    let mut p = Profiles::default();
    assert_eq!(p.base_output(40., 35., 0., 0.), 30.);
    assert_eq!(p.base_output(65., 35., 0., 0.), 130.);
    assert_eq!(p.base_output(0., 81., 0., 0.), 255.);
    p.source = 1;
    assert_eq!(p.base_output(0., 0., 25., 54.), 70.);
    p.source = 2;
    assert_eq!(p.base_output(0., 0., 0., 27.), 130.);
    p.source = 3;
    p.fixed = 0;
    assert_eq!(p.base_output(90., 81., 100., 54.), 0.);
}
#[test]
fn roundtrip() {
    let path = std::env::temp_dir().join(format!(
        "test-victus2-{}-{}.json",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut p = Profiles::default();
    p.save(&path).unwrap();
    p.fixed = 90;
    p.save(&path).unwrap();
    assert_eq!(Profiles::load(&path).unwrap(), p);
    p.curves[2].points.clear();
    assert!(p.save(&path).is_err());
    assert_eq!(Profiles::load(&path).unwrap().fixed, 90);
    std::fs::write(&path, b"{}").unwrap();
    assert!(Profiles::load(&path).is_err());
    std::fs::remove_file(path).unwrap()
}
#[test]
fn recovery() {
    let mut e = Engine::default();
    for _ in 0..10000 {
        e.interrupt();
        let id = e.generation;
        assert!(e.active(0) && e.active(3) && !e.active(2));
        e.simulate_receipt(id - 1, true);
        e.simulate_receipt(id, false);
        assert_eq!(e.phase, Phase::AwaitingRelease);
        e.simulate_receipt(id, true);
        for seq in [1, 1, 0] {
            e.sample(id, seq, true, 58., 51.);
        }
        e.sample(id - 1, 2, true, 58., 51.);
        assert_eq!(e.phase, Phase::Qualifying(1));
        e.sample(id, 2, false, 58., 51.);
        assert_eq!(e.phase, Phase::Qualifying(0));
        e.sample(id, 3, true, 58., 51.);
        e.sample(id, 4, true, f64::NAN, 51.);
        assert_eq!(e.phase, Phase::Qualifying(0));
        for seq in 5..8 {
            e.sample(id, seq, true, 58., 51.);
        }
        assert_eq!(e.phase, Phase::Ready);
        assert!(e.active(2));
    }
}
#[test]
fn cancel() {
    let mut e = Engine::default();
    e.interrupt();
    e.request(Mode::Firmware);
    e.request(Mode::Automatic);
    e.simulate_receipt(e.generation, true);
    assert_eq!(e.wanted, Mode::Firmware);
    assert_eq!(e.phase, Phase::Ready);
    e.on_ac = false;
    assert!(!e.active(2) && e.active(3));
    e.enabled[3] = false;
    e.on_ac = true;
    assert!(!e.active(3));
}

#[test]
fn standalone_worker_keeps_advancing_without_gui_or_legacy() {
    use victus_lab::{energy::Config, runtime::Worker};
    let worker = Worker::with_sources(false).unwrap();
    worker.configure(Config::default());
    let start = std::time::Instant::now();
    let mut first = None;
    while start.elapsed().as_secs() < 5 {
        if let Some(f) = worker.poll() {
            assert_eq!(f.energy.live.stamp, 0);
            assert!(f.energy.gpu.is_none());
            assert_eq!(f.energy.gpu_starts, 0);
            assert_eq!(f.energy.live.visible(f.at)[..4], [-1; 4]);
            if f.at.saturating_sub(*first.get_or_insert(f.at)) >= 900 {
                return;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("no independent heartbeat");
}
