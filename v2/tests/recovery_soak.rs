//! Virtual time, no devices, no session files and no sleeping.
use victus_lab::{
    Mode, Phase,
    runtime::{Action, Readback, State},
};

#[test]
fn day_of_independent_recovery() {
    let mut state = State::default();
    state.engine.enabled = [true; 4];
    let mut recovered = [0u32; 4];
    let mut fail = [0u32; 4];
    let mut seen = [0u64; 4];
    let mut old = [0u64; 4];
    let delays = [1, 4, 13, 40];
    for second in 0..86400u64 {
        let t = second * 1000;
        state.tick(t);
        if second % 600 == 0 {
            state.apply(Action::Ac(false), 0, t, t)
        }
        if second % 600 == 60 {
            state.apply(Action::Ac(true), 0, t, t);
            // Switching back to AC unblocks an overdue cTGP check. Account
            // for it before attributing any state change to a receipt.
            let paused = state.retry;
            state.tick(t);
            for j in [0, 1, 3] {
                assert_eq!(paused[j], state.retry[j]);
            }
            assert!(
                state.retry[2] == paused[2] || (paused[2] > 0 && state.retry[2] == paused[2] + 1)
            );
        }
        for i in 0..4 {
            if second % [103, 107, 109, 113][i] == 0
                && state.engine.active(i)
                && state.retry[i] == 0
            {
                old[i] = state.incident[i];
                state.apply(Action::Fault(i), 0, t, t);
                seen[i] = second;
                fail[i] += 1;
            }
            if state.retry[i] == 0 {
                continue;
            }
            let before = state.retry;
            let proof = Readback::simulated_ok(i).unwrap();
            state.apply(Action::Confirm(i, old[i], proof), 0, t, t);
            assert_eq!(state.retry, before);
            if second - seen[i] >= delays[i] {
                state.apply(Action::Confirm(i, state.incident[i], proof), 0, t, t);
                if state.engine.active(i) {
                    assert_eq!(state.retry[i], 0);
                    recovered[i] += 1;
                } else {
                    assert_ne!(state.retry[i], 0);
                }
            }
            for j in 0..4 {
                if j != i {
                    assert_eq!(before[j], state.retry[j]);
                }
            }
        }
        assert_eq!(state.engine.phase, Phase::Ready);
        assert_eq!(state.engine.wanted, Mode::Automatic);
        assert_eq!(state.engine.enabled, [true; 4]);
    }
    for i in 0..4 {
        assert!(recovered[i] > 650);
        assert_eq!(fail[i] - recovered[i], u32::from(state.retry[i] != 0));
    }
    println!("virtual_seconds=86400 faults={fail:?} resolved={recovered:?}");
}
