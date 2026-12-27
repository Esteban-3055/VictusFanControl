//! Read-only sensors belong to the service root, outside the publisher's job.
use super::event;
use crate::observer::{Probes, legacy_present};
use serde_json::json;
use std::{
    io, thread,
    time::{Duration, Instant},
};
use victus_lab::bridge::{Publisher, ReaderState, Snapshot};

#[derive(Clone, Copy)]
pub enum ReaderMode {
    Off,
    Native,
    #[cfg(feature = "reader-service-test")]
    NativeFaultTest,
    Fixture(&'static str),
}

#[derive(Default)]
struct Lane {
    probe: Option<Probes>,
    stopping: bool,
    unconfirmed: bool,
    retry_at: u64,
    reported: Option<(ReaderState, u32)>,
    #[cfg(feature = "reader-service-test")]
    fault_plan_used: bool,
}
impl Lane {
    fn request_stop(&mut self) {
        if let Some(probe) = &self.probe {
            probe.request_stop();
            self.stopping = true;
        }
    }

    fn collect_closed(&mut self) {
        if self.stopping
            && let Some(clean) = self.probe.as_mut().and_then(Probes::closed)
        {
            self.probe = None;
            self.stopping = false;
            self.unconfirmed |= !clean;
        }
    }
}

pub struct Hub {
    channel: Publisher,
    lanes: [Lane; 2],
    mode: ReaderMode,
    global: bool,
    epoch: Option<u64>,
    controller: bool,
    rescan_at: u64,
}

impl Hub {
    pub fn open(global: bool, mode: ReaderMode) -> io::Result<Option<Self>> {
        if matches!(mode, ReaderMode::Off) {
            return Ok(None);
        }
        if global && matches!(mode, ReaderMode::Fixture(_)) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Some(Self {
            channel: Publisher::sensors(global)?,
            lanes: Default::default(),
            mode,
            global,
            epoch: None,
            controller: false,
            rescan_at: 0,
        }))
    }

    pub fn tick(&mut self, t: u64, epoch: u64) {
        if self.epoch != Some(epoch) {
            self.request_stop();
            self.epoch = Some(epoch);
            self.rescan_at = 0;
            event(
                self.global,
                json!({"event":"service_sensor_epoch","epoch":epoch,"at":t}),
            );
        }
        if !matches!(self.mode, ReaderMode::Fixture(_)) && t >= self.rescan_at {
            let blocked = legacy_present();
            if blocked != self.controller {
                event(
                    self.global,
                    json!({"event":"native_readers_exclusion","blocked":blocked}),
                );
                self.controller = blocked;
            }
            self.rescan_at = t.saturating_add(1000);
        }
        if self.controller || epoch % 2 != 0 {
            self.request_stop();
        }
        let allowed = !self.controller && epoch % 2 == 0;
        let fixture = match self.mode {
            ReaderMode::Fixture(kind) => Some(kind),
            _ => None,
        };
        let mut snapshot = Snapshot {
            at: t,
            isolated: !self.global,
            simulated: fixture.is_some(),
            ..Snapshot::default()
        };
        for (i, lane) in self.lanes.iter_mut().enumerate() {
            let source = ["PawnIO", "WMI"][i];
            lane.collect_closed();
            if allowed && !lane.unconfirmed && lane.probe.is_none() && t >= lane.retry_at {
                lane.retry_at = t.saturating_add(3000);
                let seconds = [3600, 3900][i];
                let enabled = [i == 0, i == 1];
                #[cfg(feature = "reader-service-test")]
                let probe =
                    if matches!(self.mode, ReaderMode::NativeFaultTest) && !lane.fault_plan_used {
                        lane.fault_plan_used = true;
                        Probes::start_for_fault_test(seconds, enabled, [22, 7][i])
                    } else {
                        Probes::start(seconds, fixture, enabled)
                    };
                #[cfg(not(feature = "reader-service-test"))]
                let probe = Probes::start(seconds, fixture, enabled);
                match probe {
                    Ok(probe) => lane.probe = Some(probe),
                    Err(error) => event(
                        self.global,
                        json!({"event":"native_reader_start_failed","source":source,"error":error}),
                    ),
                }
            }
            let mut starts = 0;
            if lane.unconfirmed {
                snapshot.readers[i] = ReaderState::Uncertain;
            } else if lane.stopping {
                snapshot.readers[i] = ReaderState::Waiting;
            } else if allowed && let Some(probe) = &lane.probe {
                starts = probe.sample_one(i, &mut snapshot, t);
            }
            let state = (snapshot.readers[i], starts);
            if lane.reported != Some(state) {
                event(
                    self.global,
                    json!({"event":"service_reader","at":t,"epoch":epoch,"source":source,"state":state.0,"starts":state.1,"simulated":fixture.is_some()}),
                );
                lane.reported = Some(state);
            }
        }
        if epoch % 2 == 0 {
            self.channel.send(snapshot);
        }
    }

    pub fn request_stop(&mut self) {
        self.channel.clear();
        for lane in &mut self.lanes {
            lane.request_stop();
        }
    }

    pub fn finish(mut self) -> bool {
        self.request_stop();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            for lane in &mut self.lanes {
                lane.collect_closed();
            }
            if self.lanes.iter().all(|lane| lane.probe.is_none()) {
                return self.lanes.iter().all(|lane| !lane.unconfirmed);
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}

#[test]
fn global_channel_rejects_fixture_before_creating_a_mapping() {
    assert!(
        matches!(Hub::open(true,ReaderMode::Fixture("cpu")),Err(e) if e.kind()==io::ErrorKind::InvalidInput)
    );
}
