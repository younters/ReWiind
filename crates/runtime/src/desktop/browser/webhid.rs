//! Real Wii Remotes over WebHID (spec 09 section 4). The page opens the devices and relays
//! their reports through a shared ring; here they reach the shared 03f driver with
//! [`WebHid`] framing, and its output reports go back to the page for `sendReport`.

use alchemii_real_remote::{
    Framed, Link, LinkEvent, RealRemoteManager,
    framing::{HidReport, WebHid},
};
use alchemii_wii::remote;
use std::{cell::RefCell, collections::BTreeMap, collections::VecDeque, rc::Rc};

#[link(wasm_import_module = "alchemii")]
unsafe extern "C" {
    /// Copies the next relayed packet into `output` and returns its length, or −1 if none.
    /// A packet is `kind, device (4 bytes, little-endian), payload`: kind 0 an input report
    /// (payload: report ID, data), 1 a connection (payload: product name), 2 a disconnection.
    fn hid_read(output: *mut u8, length: usize) -> i32;
    /// Queues an output report for `sendReport(id, data)`; returns 0 when queued.
    fn hid_write(device: u32, id: u32, data: *const u8, length: usize) -> i32;
    /// The page's monotonic clock in milliseconds, for the driver's setup waits.
    fn clock_ms() -> f64;
}

/// Kinds of relayed packets.
const REPORT: u8 = 0;
const CONNECTED: u8 = 1;
const DISCONNECTED: u8 = 2;

type Queue = Rc<RefCell<VecDeque<LinkEvent<HidReport>>>>;

/// One WebHID device, identified by the page's number for it.
pub(super) struct WebHidLink {
    device: u32,
    incoming: Queue,
}

impl Link for WebHidLink {
    type Packet = HidReport;

    fn write(&mut self, packet: HidReport) -> Result<(), String> {
        // SAFETY: the pointer and length come from the live `packet.data` slice, which the
        // host copies during the call and does not retain.
        let queued = unsafe {
            hid_write(
                self.device,
                u32::from(packet.id),
                packet.data.as_ptr(),
                packet.data.len(),
            )
        };
        if queued == 0 {
            Ok(())
        } else {
            Err("WebHID output queue is full".into())
        }
    }

    fn read(&mut self) -> Option<LinkEvent<HidReport>> {
        self.incoming.borrow_mut().pop_front()
    }
}

/// The remotes the page relays, each in the slot the shared driver gave it.
#[derive(Default)]
pub(super) struct WebRemotes {
    manager: RealRemoteManager<Framed<WebHid, WebHidLink>>,
    devices: BTreeMap<u32, Queue>,
    /// The page's device number in each slot.
    slots: [Option<u32>; 4],
    applied: [Option<(remote::ExtensionKind, bool)>; 4],
}

impl WebRemotes {
    /// Takes relayed packets and advances each remote's setup.
    pub fn poll(&mut self, logs: &mut impl FnMut(String)) {
        let mut buffer = [0u8; 64];
        loop {
            // SAFETY: `buffer` is a live, exclusive buffer of the given length; the host
            // writes at most that many bytes and keeps no pointer.
            let length = unsafe { hid_read(buffer.as_mut_ptr(), buffer.len()) };
            let Ok(length) = usize::try_from(length) else {
                break;
            };
            let packet = &buffer[..length.min(buffer.len())];
            self.relay(packet, logs);
        }
        // SAFETY: the import takes no arguments and only reads the page's clock.
        let now = unsafe { clock_ms() };
        self.manager.poll(now.max(0.0) as u64);
        let dropped = self.manager.take_disconnected();
        for &slot in &dropped {
            self.slots[slot] = None;
        }
        if !dropped.is_empty() {
            // A dropped remote drops its link, the only other holder of its queue.
            self.devices.retain(|_, queue| Rc::strong_count(queue) > 1);
        }
        for line in self.manager.drain_logs() {
            logs(line);
        }
    }

    fn relay(&mut self, packet: &[u8], logs: &mut impl FnMut(String)) {
        let [kind, a, b, c, d, payload @ ..] = packet else {
            return;
        };
        let device = u32::from_le_bytes([*a, *b, *c, *d]);
        match *kind {
            CONNECTED => {
                let name = String::from_utf8_lossy(payload).into_owned();
                let queue = Queue::default();
                let link = WebHidLink {
                    device,
                    incoming: Rc::clone(&queue),
                };
                let address = format!("WebHID device {device}");
                if let Some(slot) = self.manager.attach(name, address, Framed::new(link)) {
                    self.slots[slot] = Some(device);
                    self.devices.insert(device, queue);
                } else {
                    logs(format!(
                        "WebHID device {device} ignored: four remotes are connected"
                    ));
                }
            }
            DISCONNECTED => {
                if let Some(queue) = self.devices.remove(&device) {
                    queue.borrow_mut().push_back(LinkEvent::Disconnected);
                }
            }
            REPORT => {
                if let (Some(queue), Some((&id, data))) =
                    (self.devices.get(&device), payload.split_first())
                {
                    queue.borrow_mut().push_back(LinkEvent::Packet(HidReport {
                        id,
                        data: data.to_vec(),
                    }));
                }
            }
            _ => {}
        }
    }

    /// The page's device number for the real remote in `slot`.
    pub fn device(&self, slot: usize) -> Option<u32> {
        self.slots.get(slot).copied().flatten()
    }

    /// Host state of the emulated remotes that real ones drive.
    pub fn inputs(&self) -> [Option<remote::Input>; 4] {
        self.manager.inputs()
    }

    /// Extension changes to apply to the emulated remotes: `(slot, kind, MotionPlus)`, with
    /// the default (a Nunchuk) again once a real remote leaves.
    pub fn topology_changes(&mut self) -> Vec<(usize, remote::ExtensionKind, bool)> {
        let mut changes = Vec::new();
        for slot in 0..4 {
            let now = self.manager.remote(slot).map(|remote| remote.topology());
            if now != self.applied[slot] {
                self.applied[slot] = now;
                let (kind, motion_plus) = now.unwrap_or((remote::ExtensionKind::Nunchuk, false));
                changes.push((slot, kind, motion_plus));
            }
        }
        changes
    }

    /// Reflects guest output on the real remote in `slot`; false if there is none.
    pub fn set_guest_output(&mut self, slot: usize, leds: u8, rumble: bool) -> bool {
        if self.manager.remote(slot).is_none() {
            return false;
        }
        self.manager.set_guest_output(slot, leds, rumble);
        true
    }
}
