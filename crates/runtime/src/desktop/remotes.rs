//! Real Wii Remotes on the desktop (spec 03f, spec 09 section 3): one scanner per platform,
//! each feeding the shared driver of `alchemii-real-remote`.

use alchemii_real_remote::{RealRemote, RealRemoteManager, Transport};
use alchemii_wii::remote;

/// What the window loop needs from a platform's real-remote scanner.
pub(super) trait RealRemotes {
    /// Takes new connections and reports, and advances the setup of each remote.
    fn poll(&mut self, now_ms: u64);
    /// Log lines since the last call.
    fn drain_logs(&mut self) -> Vec<String>;
    /// The host state of each emulated remote a real remote drives.
    fn inputs(&self) -> [Option<remote::Input>; 4];
    /// The extension and MotionPlus each real remote reports.
    fn topology(&self) -> [Option<(remote::ExtensionKind, bool)>; 4];
    /// Data reports received so far from the real remote in each driver slot.
    fn data_reports(&self) -> [u64; 4];
    /// Logs the setup traffic of remotes connected from now on.
    fn set_trace(&mut self, trace: bool);
    /// Reflects the guest's LED and rumble output onto the real remote in `slot`.
    fn set_guest_output(&mut self, slot: usize, leds: u8, rumble: bool);
    /// Remotes whose own accessory the guest uses, by driver slot (spec 03f section 6).
    fn set_own_accessories(&mut self, own: [bool; 4]);
    /// The guest's connection to each such remote's accessory.
    fn accessories(&self) -> [Option<remote::Accessory>; 4];
    /// Which driver slots have a remote sending input (before any port routing).
    fn driver_slots(&self) -> [bool; 4] {
        self.inputs().map(|input| input.is_some())
    }
    /// Routes driver slots to emulated Remotes (spec 06d); `ports[port]` is the driver slot.
    fn route(&mut self, _ports: [Option<usize>; 4]) {}
}

/// Real remotes seen through the port assignments of spec 06d: input, topology and guest
/// output go by emulated Remote, each to or from the driver slot routed to it.
pub(super) struct Routed {
    inner: Box<dyn RealRemotes>,
    ports: [Option<usize>; 4],
}

impl Routed {
    pub fn new(inner: Box<dyn RealRemotes>) -> Self {
        Self {
            inner,
            ports: [Some(0), Some(1), Some(2), Some(3)],
        }
    }
}

impl RealRemotes for Routed {
    fn poll(&mut self, now_ms: u64) {
        self.inner.poll(now_ms);
    }
    fn drain_logs(&mut self) -> Vec<String> {
        self.inner.drain_logs()
    }
    fn inputs(&self) -> [Option<remote::Input>; 4] {
        let inputs = self.inner.inputs();
        self.ports.map(|slot| slot.and_then(|slot| inputs[slot]))
    }
    fn topology(&self) -> [Option<(remote::ExtensionKind, bool)>; 4] {
        let topology = self.inner.topology();
        self.ports.map(|slot| slot.and_then(|slot| topology[slot]))
    }
    fn data_reports(&self) -> [u64; 4] {
        let reports = self.inner.data_reports();
        self.ports.map(|slot| slot.map_or(0, |slot| reports[slot]))
    }
    fn set_trace(&mut self, trace: bool) {
        self.inner.set_trace(trace);
    }
    fn set_guest_output(&mut self, port: usize, leds: u8, rumble: bool) {
        if let Some(slot) = self.ports.get(port).copied().flatten() {
            self.inner.set_guest_output(slot, leds, rumble);
        }
    }
    fn set_own_accessories(&mut self, own: [bool; 4]) {
        let mut slots = [false; 4];
        for (slot, own) in self.ports.iter().zip(own) {
            if let Some(slot) = slot {
                slots[*slot] = own;
            }
        }
        self.inner.set_own_accessories(slots);
    }
    fn accessories(&self) -> [Option<remote::Accessory>; 4] {
        let accessories = self.inner.accessories();
        self.ports
            .map(|slot| slot.and_then(|slot| accessories[slot].clone()))
    }
    fn driver_slots(&self) -> [bool; 4] {
        self.inner.driver_slots()
    }
    fn route(&mut self, ports: [Option<usize>; 4]) {
        self.ports = ports;
    }
}

/// Shared implementation over a platform transport's manager.
pub(super) fn inputs<T: Transport>(manager: &RealRemoteManager<T>) -> [Option<remote::Input>; 4] {
    manager.inputs()
}

pub(super) fn topology<T: Transport>(
    manager: &RealRemoteManager<T>,
) -> [Option<(remote::ExtensionKind, bool)>; 4] {
    std::array::from_fn(|slot| manager.remote(slot).map(|remote| remote.topology()))
}

pub(super) fn data_reports<T: Transport>(manager: &RealRemoteManager<T>) -> [u64; 4] {
    std::array::from_fn(|slot| manager.remote(slot).map_or(0, RealRemote::data_reports))
}

/// Starts scanning for real remotes with the platform's transport.
pub(super) fn start() -> Result<Box<dyn RealRemotes>, String> {
    #[cfg(target_os = "macos")]
    return Ok(Box::new(super::macos_bt::MacBluetoothHost::start()?));
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    return Ok(Box::new(super::remote_thread::Threaded::start(
        super::hid_remotes::HidRemotes::start,
    )?));
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    return Err("real Wii Remotes are not supported on this system".into());
}
