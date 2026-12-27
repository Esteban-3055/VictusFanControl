use crate::{Mode, Phase, runtime::*};
#[test]
fn second_suspend_rejects_first_confirmation() {
    let mut s = State::default();
    s.apply(Action::Interrupt, 0, 100, 100);
    s.apply(Action::Wake, 1, 200, 200);
    assert_eq!(s.engine.generation, 2);
    s.apply(Action::Receipt, 1, 201, 201);
    assert_eq!(s.engine.phase, Phase::AwaitingRelease);
    s.apply(Action::Receipt, 2, 202, 2202);
    assert_eq!(s.engine.phase, Phase::AwaitingRelease);
    s.apply(Action::Receipt, 2, 2203, 2203);
    assert_eq!(s.engine.phase, Phase::Qualifying(0));
}
#[test]
fn expired_sequence() {
    let mut s = State::default();
    s.apply(Action::Interrupt, 0, 0, 0);
    s.apply(Action::Receipt, 1, 1, 1);
    for t in [2, 3, 3000] {
        s.apply(Action::Sample(true), 1, t, t)
    }
    assert_eq!(s.engine.phase, Phase::Qualifying(1));
    s.apply(Action::Sample(true), 1, 3001, 5001);
    assert_eq!(s.engine.phase, Phase::Qualifying(0));
    s.apply(Action::Sample(true), 1, 5002, 5002);
    s.apply(Action::Sample(true), 1, 5003, 5003);
    s.apply(Action::Sample(true), 1, 5004, 5004);
    assert_eq!(s.engine.phase, Phase::Ready);
}
#[test]
fn isolated_retries() {
    for i in 0..4 {
        let mut s = State::default();
        s.engine.enabled = [true; 4];
        s.apply(Action::Fault(i), 0, 0, 0);
        for (t, retry) in [
            (999, 1),
            (1000, 2),
            (2999, 2),
            (3000, 3),
            (6999, 3),
            (7000, 4),
        ] {
            s.tick(t);
            assert_eq!(s.retry[i], retry);
            assert_eq!(s.retry.iter().sum::<u32>(), retry);
            assert_eq!(s.engine.phase, Phase::Ready);
            assert_eq!(s.engine.enabled, [true; 4]);
        }
    }
}
#[test]
fn cancellation_wins() {
    let mut s = State::default();
    s.apply(Action::Fault(3), 0, 0, 0);
    s.apply(Action::Toggle(3), 0, 100, 100);
    s.tick(10000);
    assert_eq!(s.retry[3], 0);
    assert!(!s.engine.enabled[3]);
    s.apply(Action::Mode(Mode::Firmware), 0, 10, 10001);
    s.apply(Action::Receipt, 1, 10002, 10002);
    assert_eq!(s.engine.wanted, Mode::Firmware);
    assert_eq!(s.engine.phase, Phase::Ready);
}
#[test]
fn battery_defers_ctgp_only() {
    let mut s = State::default();
    for i in [2, 3] {
        s.apply(Action::Fault(i), 0, 0, 0);
    }
    s.apply(Action::Ac(false), 0, 10, 10);
    s.tick(1000);
    s.tick(3000);
    s.tick(7000);
    assert_eq!(s.retry, [0, 0, 1, 4]);
    s.apply(
        Action::Confirm(3, s.incident[3], Readback::simulated_ok(3).unwrap()),
        0,
        7000,
        7000,
    );
    s.apply(Action::Ac(true), 0, 7001, 7001);
    s.tick(7002);
    assert_eq!(s.retry[2], 2);
}
#[test]
fn worker_without_ui() {
    let w = Worker::start().unwrap();
    assert!(w.send(Action::Fault(0), 0));
    std::thread::sleep(std::time::Duration::from_millis(2200));
    let f = w.poll().unwrap();
    assert_eq!(f.done, 1);
    assert!(f.state.retry[0] >= 2);
    assert_eq!(f.state.engine.phase, Phase::Ready);
}

#[test]
fn delayed_commands_after_stall() {
    let mut s = State::default();
    s.tick(1);
    s.apply(Action::Toggle(0), 0, 2, 7501);
    assert!(s.engine.enabled[0]);
    assert_eq!(s.engine.phase, Phase::AwaitingRelease);
    s.apply(Action::Receipt, 0, 7490, 7502);
    assert_eq!(s.engine.phase, Phase::AwaitingRelease);
    s.apply(Action::Receipt, 1, 7503, 7503);
    s.apply(Action::Sample(true), 1, 7504, 7504);
    s.tick(9504);
    assert_eq!(s.engine.phase, Phase::Qualifying(0));
}
#[test]
fn queued_faults_do_not_cross_sessions() {
    let mut s = State::default();
    for n in 0..10000 {
        let t = 100 * n;
        let g = s.engine.generation;
        s.apply(Action::Interrupt, g, t, t);
        s.apply(Action::Fault(0), g, t, t + 1);
        s.apply(Action::Receipt, g + 1, t + 2, t + 2);
        for dt in 3..6 {
            s.apply(Action::Sample(true), g + 1, t + dt, t + dt);
        }
        assert_eq!(s.retry, [0; 4]);
        assert_eq!(s.engine.phase, Phase::Ready);
    }
}

#[test]
fn replay_dec21_1159() {
    let trace: Vec<(u64, String)> =
        serde_json::from_str(include_str!("../tests/incident-1159.json")).unwrap();
    let mut s = State::default();
    s.engine.enabled = [true; 4];
    let mut watchdog = false;
    let mut legacy_fault = false;
    let mut later_native = false;
    let mut retired = false;
    let mut read_ok = false;
    let mut last = 0;
    for (t, event) in trace {
        assert!(t >= last);
        last = t;
        s.tick(t);
        let g = s.engine.generation;
        match event.as_str() {
            "native_dispatch" => {
                later_native |= legacy_fault && !retired;
            }
            "ctgp_timeout" => {
                s.apply(Action::Loss, g, t, t);
                assert!(!s.engine.active(2));
            }
            "watchdog" | "duplicate" | "wmi_busy" => {
                assert!(t >= 5000);
                watchdog = true;
                s.apply(Action::Loss, g, t, t);
            }
            "restore_failed" => {
                assert!(watchdog);
                legacy_fault = true;
                s.apply(Action::Loss, g, t, t);
            }
            "retired_unverified" => {
                assert!(later_native);
                retired = true;
                s.apply(Action::UnverifiedRelease, g, t, t);
            }
            "wmi_ok" => read_ok = true,
            "healthy" => {
                assert!(retired && read_ok);
                // Aggregate health notification is not proof of ownership.
                for _ in 0..3 {
                    s.apply(Action::Sample(true), g, t, t);
                }
            }
            _ => panic!("unknown event"),
        }
        for i in [0, 1, 3] {
            assert!(s.engine.active(i));
        }
        if s.engine.generation != 0 {
            assert_eq!(s.engine.phase, Phase::AwaitingRelease);
        }
    }
    assert_eq!(last, 11617);
    assert_eq!(s.engine.generation, 1);
    assert_eq!(s.engine.wanted, Mode::Automatic);
    // Counterfactual continuation only. The recorded report itself is insufficient.
    let g = s.engine.generation;
    s.apply(Action::Receipt, g - 1, last, last);
    assert_eq!(s.engine.phase, Phase::AwaitingRelease);
    s.apply(Action::Receipt, g, last, last);
    for n in 1..=3 {
        let t = last + 1000 * n;
        s.apply(Action::Sample(true), g, t, t);
    }
    assert_eq!(s.engine.phase, Phase::Ready);
}

#[test]
fn simultaneous_failures_need_separate_complete_evidence() {
    let mut s = State::default();
    s.engine.enabled = [true; 4];
    let partial = [
        Readback::Cpu {
            pl1_matches: true,
            pl2_matches: false,
        },
        Readback::Gpu {
            limit_matches: true,
            driver_ready: false,
        },
        Readback::Ctgp {
            policy_matches: true,
            completed: false,
        },
        Readback::Base {
            lease_is_ours: false,
            output_acknowledged: true,
        },
    ];
    for (i, proof) in partial.into_iter().enumerate() {
        s.apply(Action::Fault(i), 0, 10, 10);
        s.apply(Action::Confirm(i, 1, proof), 0, 11, 11);
        s.apply(
            Action::Confirm(i, 1, Readback::simulated_ok((i + 1) % 4).unwrap()),
            0,
            12,
            12,
        );
    }
    for t in 1..=600 {
        s.tick(t * 1000);
    }
    assert!(s.retry.iter().all(|r| *r > 5));
    for (n, i) in [3, 0, 2, 1].into_iter().enumerate() {
        s.apply(
            Action::Confirm(i, s.incident[i], Readback::simulated_ok(i).unwrap()),
            0,
            600001,
            600001,
        );
        assert_eq!(s.retry.iter().filter(|r| **r == 0).count(), n + 1);
        assert_eq!(s.engine.phase, Phase::Ready);
        assert_eq!(s.engine.wanted, Mode::Automatic);
    }
}
#[test]
fn stale_receipts_after_toggle_wake_or_power_change_are_ignored() {
    let mut s = State::default();
    s.engine.enabled = [true; 4];
    for i in 0..4 {
        s.apply(Action::Fault(i), 0, 1, 1);
        let old = Action::Confirm(i, s.incident[i], Readback::simulated_ok(i).unwrap());
        s.apply(Action::Toggle(i), 0, 2, 2);
        s.apply(Action::Toggle(i), 0, 3, 3);
        s.apply(Action::Fault(i), 0, 4, 4);
        s.apply(old, 0, 5, 5);
    }
    let old = Action::Confirm(2, s.incident[2], Readback::simulated_ok(2).unwrap());
    s.apply(Action::Ac(false), 0, 6, 6);
    s.apply(Action::Ac(true), 0, 7, 7);
    s.apply(old, 0, 8, 8);
    assert_eq!(s.retry, [1; 4]);
    s.apply(Action::Wake, 0, 9, 9);
    for i in 0..4 {
        let proof = Action::Confirm(i, s.incident[i], Readback::simulated_ok(i).unwrap());
        s.apply(proof, 0, 10, 10);
        assert_eq!(s.retry[i], 1);
        s.apply(proof, 1, 11, 11);
    }
    assert_eq!(s.retry, [0, 0, 1, 0]);
    assert_eq!(s.engine.phase, Phase::AwaitingRelease);
}

#[test]
fn prolonged_outage_keeps_counting_and_accepts_individual_recovery() {
    let mut s = State::default();
    s.engine.enabled = [true; 4];
    for i in 0..4 {
        s.apply(Action::Fault(i), 0, 0, 0);
    }
    for sec in 1..=10800 {
        s.tick(sec * 1000);
    }
    // First attempt immediately, then 1, 3, 7, 15, 31 and every 30 s.
    assert_eq!(s.retry.map(u64::from), [364; 4]);
    for i in [3, 2, 1, 0] {
        let t = 10800005 + (3 - i) as u64;
        let proof = Action::Confirm(i, s.incident[i], Readback::simulated_ok(i).unwrap());
        s.apply(proof, 0, t - 2000, t);
        assert_ne!(s.retry[i], 0);
        s.apply(proof, 0, t, t);
        assert_eq!(s.retry[i], 0);
        assert_eq!(s.engine.phase, Phase::Ready);
        assert_eq!(s.engine.wanted, Mode::Automatic);
    }
    assert_eq!(s.retry, [0; 4]);
}
