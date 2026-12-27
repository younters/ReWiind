//! Attachment diagnostics (03c §2). Only the operations listed here enter the run report.

use super::Adapter;
use crate::remote::{ExtensionKind, Remote};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

const LIMIT: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Entry {
    cycle: u64,
    remote: u8,
    #[serde(flatten)]
    event: Event,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Port {
    Standard,
    Motion,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "device", rename_all = "snake_case")]
enum Device {
    Absent,
    PlainExtension,
    InactiveMotionPlus,
    ActiveMotionPlus { mode: u8 },
}

impl Device {
    fn at(remote: &Remote, port: Port) -> Self {
        if remote.motion_plus_activation_pending() {
            return Self::Absent;
        }
        let (extension, motion_plus) = remote.extension();
        match (port, remote.active_motion_plus_mode()) {
            (Port::Standard, Some(mode)) => Self::ActiveMotionPlus { mode },
            (Port::Standard, None) if extension != ExtensionKind::None => Self::PlainExtension,
            (Port::Motion, None) if motion_plus => Self::InactiveMotionPlus,
            _ => Self::Absent,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Start,
    Complete,
}

// Earlier save states have setup entries without a device or initialization phase.
// Keep those fields absent when restoring the history of a previous run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum Event {
    StatusRequest,
    ModeRequest {
        report_id: u8,
        continuous: bool,
    },
    ReadIdentity {
        port: Port,
        #[serde(flatten)]
        device: Option<Device>,
    },
    ReadCalibration {
        port: Port,
        #[serde(flatten)]
        device: Option<Device>,
    },
    Initialize {
        port: Port,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<Phase>,
    },
    MotionPlusMode {
        port: Port,
        mode: u8,
    },
    StatusReport {
        extension_present: bool,
        delivered_cycle: Option<u64>,
    },
    DataReport {
        report_id: u8,
        delivered_cycle: Option<u64>,
    },
}

fn request(remote: &Remote, report: &[u8]) -> Option<Event> {
    let (port, offset) = match report {
        [0x15, _, ..] => return Some(Event::StatusRequest),
        [0x12, flags, id, ..] => {
            return Some(Event::ModeRequest {
                report_id: *id,
                continuous: flags & 4 != 0,
            });
        }
        [0x16 | 0x17, flags, block, _, offset, ..] if matches!(flags & 0x0c, 4 | 8) => {
            let port = match block & 0xfe {
                0xa4 => Port::Standard,
                0xa6 => Port::Motion,
                _ => return None,
            };
            (port, *offset)
        }
        _ => return None,
    };
    match report[0] {
        0x17 if report.len() >= 7 => {
            let size = u16::from_be_bytes([report[5], report[6]]);
            // Both ends of the read must fall within the same documented area.
            match (offset, size) {
                (0xfa..=0xff, 1..=6) if u16::from(offset) + size <= 0x100 => {
                    Some(Event::ReadIdentity {
                        port,
                        device: Some(Device::at(remote, port)),
                    })
                }
                (0x20..=0x3f, 1..=32) if u16::from(offset) + size <= 0x40 => {
                    Some(Event::ReadCalibration {
                        port,
                        device: Some(Device::at(remote, port)),
                    })
                }
                _ => None,
            }
        }
        0x16 if report.len() >= 22 && report[5] == 1 => match (port, offset, report[6]) {
            (_, 0xf0, 0x55) => Some(Event::Initialize {
                port,
                phase: Some(Phase::Start),
            }),
            (Port::Standard, 0xfb, 0) => Some(Event::Initialize {
                port,
                phase: Some(Phase::Complete),
            }),
            (Port::Motion, 0xfe, mode @ (4 | 5 | 7)) => Some(Event::MotionPlusMode { port, mode }),
            _ => None,
        },
        _ => None,
    }
}

/// Per link. Each pending entry counts the earlier ACL packets for this Remote and
/// points into the bounded list. Dropping another Remote's packets cannot move it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Stream {
    data_seen: bool,
    pending: VecDeque<(usize, usize)>,
}

impl Stream {
    pub(super) fn empty(&self) -> bool {
        !self.data_seen && self.pending.is_empty()
    }
}

impl Adapter {
    fn record_setup(&mut self, cycle: u64, index: usize, event: Event) -> Option<usize> {
        let entries = &mut self.traffic.remote_setup;
        if entries.len() >= LIMIT {
            self.traffic.remote_setup_truncated = true;
            return None;
        }
        let slot = entries.len();
        entries.push(Entry {
            cycle,
            remote: index as u8 + 1,
            event,
        });
        Some(slot)
    }

    pub(super) fn note_remote_output(&mut self, cycle: u64, index: usize, report: &[u8]) {
        if !self.peers[index].remote.uses_accessory(None) {
            return;
        }
        if let Some(event) = request(&self.peers[index].remote, report) {
            if matches!(event, Event::ModeRequest { .. }) {
                self.peers[index].setup.data_seen = false;
            }
            self.record_setup(cycle, index, event);
        }
    }

    /// Called immediately before this report goes into the bulk input queue.
    pub(super) fn note_remote_input(&mut self, cycle: u64, index: usize, report: &[u8]) {
        let peer = &mut self.peers[index];
        if !peer.remote.uses_accessory(None) {
            return;
        }
        let event = match report {
            [0x20, _, _, flags, ..] => {
                peer.setup.data_seen = false;
                Event::StatusReport {
                    extension_present: flags & 2 != 0,
                    delivered_cycle: None,
                }
            }
            [id @ (0x30..=0x37 | 0x3d..=0x3f), ..] if !peer.setup.data_seen => {
                peer.setup.data_seen = true;
                Event::DataReport {
                    report_id: *id,
                    delivered_cycle: None,
                }
            }
            _ => return,
        };
        if let Some(slot) = self.record_setup(cycle, index, event) {
            let ahead = self.bulk.iter().filter(|p| p[0] == index as u8 + 1).count();
            self.peers[index].setup.pending.push_back((ahead, slot));
        }
    }

    pub(super) fn note_bulk_delivery(&mut self, cycle: u64, number: u8) {
        let Some(peer) = self.peers.get_mut(usize::from(number.wrapping_sub(1))) else {
            return;
        };
        let pending = &mut peer.setup.pending;
        if let Some(&(0, slot)) = pending.front() {
            pending.pop_front();
            if let Some(entry) = self.traffic.remote_setup.get_mut(slot) {
                match &mut entry.event {
                    Event::StatusReport {
                        delivered_cycle, ..
                    }
                    | Event::DataReport {
                        delivered_cycle, ..
                    } => *delivered_cycle = Some(cycle),
                    _ => {}
                }
            }
        }
        for (ahead, _) in pending {
            *ahead = ahead.saturating_sub(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{bluetooth::DEFAULT_ADDRESS, remote::Accessory};
    use serde_json::json;

    #[test]
    fn only_documented_operations_and_fields_are_retained() {
        let mut adapter = Adapter::new(DEFAULT_ADDRESS);
        for report in [
            &[0x12, 4][..],                  // Missing mode
            &[0x15],                         // Missing flags
            &[0x11, 0xf0],                   // LEDs
            &[0x17, 0, 0xa6, 0, 0x20, 0, 1], // EEPROM
            &[0x17, 4, 0xb0, 0, 0x20, 0, 1], // Camera
            &[0x17, 4, 0xa4, 0, 8, 0, 6],    // Data
            &[0x17, 4, 0xa6, 0, 0x20, 0, 33],
            &[0x17, 4, 0xa6, 0, 0xfa, 0, 7],
            &[0x17, 4, 0xa6, 0, 0xfe, 0, 0],
            &[0x16, 4, 0xa6, 0, 0xfe, 1, 5], // Missing padding
        ] {
            adapter.note_remote_output(0, 0, report);
        }
        let mut write = [0xcd; 22];
        write[..7].copy_from_slice(&[0x16, 4, 0xa6, 0, 0xfe, 1, 3]);
        adapter.note_remote_output(0, 0, &write);
        adapter.remote_mut(2).set_accessory(Some(Accessory::new()));
        adapter.note_remote_output(0, 2, &[0x15, 0]);
        adapter.note_remote_input(0, 2, &[0x20, 0, 0, 2, 0, 0, 0]);
        let empty = serde_json::to_value(adapter.traffic()).unwrap();
        assert!(empty.get("remote_setup").is_none());
        assert!(empty.get("remote_setup_truncated").is_none());

        adapter.note_remote_output(1, 1, &[0x15, 1]);
        adapter.note_remote_output(2, 3, &[0x17, 4, 0xa7, 9, 0xfe, 0, 2]);
        adapter
            .remote_mut(1)
            .plug_extension(ExtensionKind::Nunchuk, true);
        adapter.note_remote_output(3, 1, &[0x17, 8, 0xa5, 9, 0x20, 0, 32]);
        write[..7].copy_from_slice(&[0x16, 4, 0xa4, 0, 0xfb, 1, 0]);
        adapter.note_remote_output(4, 1, &write);
        assert_eq!(
            serde_json::to_value(adapter.traffic()).unwrap()["remote_setup"],
            json!([
                {"cycle":1,"remote":2,"event":"status_request"},
                {"cycle":2,"remote":4,"event":"read_identity","port":"motion","device":"absent"},
                {"cycle":3,"remote":2,"event":"read_calibration","port":"standard","device":"plain_extension"},
                {"cycle":4,"remote":2,"event":"initialize","port":"standard","phase":"complete"}
            ])
        );
    }

    #[test]
    fn restoring_older_entries_preserves_the_information_available_at_the_time() {
        let old = json!([
            {"cycle":1, "remote":1, "event":"initialize", "port":"standard"},
            {"cycle":2, "remote":1, "event":"read_identity", "port":"motion"},
            {"cycle":3, "remote":1, "event":"read_calibration", "port":"standard"}
        ]);
        let entries: Vec<Entry> = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(entries).unwrap(), old);
    }

    #[test]
    fn first_512_events_are_shared_and_truncation_requires_an_omission() {
        let mut adapter = Adapter::new(DEFAULT_ADDRESS);
        for cycle in 0..512 {
            adapter.note_remote_output(cycle, cycle as usize % 4, &[0x15, 0]);
        }
        let before = serde_json::to_value(adapter.traffic()).unwrap();
        assert_eq!(before["remote_setup"].as_array().unwrap().len(), 512);
        assert!(before.get("remote_setup_truncated").is_none());
        adapter.note_remote_output(512, 1, &[0x15, 0]);
        let after = serde_json::to_value(adapter.traffic()).unwrap();
        assert_eq!(after["remote_setup"], before["remote_setup"]);
        assert_eq!(after["remote_setup_truncated"], true);
    }

    #[test]
    fn pending_motion_plus_activation_is_recorded_as_absent() {
        let mut adapter = Adapter::new(DEFAULT_ADDRESS);
        let remote = adapter.remote_mut(0);
        remote.plug_extension(ExtensionKind::Nunchuk, true);
        let mut write = [0u8; 22];
        write[..7].copy_from_slice(&[0x16, 4, 0xa6, 0, 0xf0, 1, 0x55]);
        remote.output(&write);
        write[..7].copy_from_slice(&[0x16, 4, 0xa6, 0, 0xfe, 1, 5]);
        remote.output(&write);
        adapter.note_remote_output(1, 0, &[0x17, 4, 0xa4, 0, 0xfa, 0, 6]);
        adapter.note_remote_output(2, 0, &[0x17, 4, 0xa6, 0, 0xfa, 0, 6]);
        adapter.note_remote_output(3, 0, &[0x17, 4, 0xa4, 0, 0x20, 0, 1]);
        adapter.set_time(20_000, 1_000_000);
        adapter.note_remote_output(4, 0, &[0x17, 4, 0xa4, 0, 0xfa, 0, 6]);
        adapter.note_remote_output(5, 0, &[0x17, 4, 0xa6, 0, 0xfa, 0, 6]);
        assert_eq!(
            serde_json::to_value(adapter.traffic()).unwrap()["remote_setup"],
            json!([
                {"cycle":1,"remote":1,"event":"read_identity","port":"standard","device":"absent"},
                {"cycle":2,"remote":1,"event":"read_identity","port":"motion","device":"absent"},
                {"cycle":3,"remote":1,"event":"read_calibration","port":"standard","device":"absent"},
                {"cycle":4,"remote":1,"event":"read_identity","port":"standard","device":"active_motion_plus","mode":5},
                {"cycle":5,"remote":1,"event":"read_identity","port":"motion","device":"absent"}
            ])
        );
    }
}
