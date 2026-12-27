//! Real Wii Remotes on Linux and Windows through `hidapi` (spec 09 section 3): remotes the
//! system has already paired are opened as HID devices and driven by the shared 03f driver
//! with [`Hidapi`] framing.

use hidapi::{HidApi, HidDevice};
use alchemii_real_remote::{
    Framed, Link, LinkEvent, RealRemoteManager,
    framing::{Framing, Hidapi},
};
use alchemii_wii::remote;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ffi::{CStr, CString, OsString},
    path::Path,
    rc::Rc,
};

/// Vendor and products of the Wii Remote (wiki, spec 03f section 2).
const VENDOR: u16 = 0x057E;
const PRODUCTS: [u16; 2] = [0x0306, 0x0330];
/// How often the device list is scanned for newly paired remotes.
const SCAN_MS: u64 = 2_000;
/// Scans to wait at most for the kernel's own driver to finish with a new remote.
const KERNEL_SETUP_SCANS: u32 = 5;
/// Where Linux lists its HID nodes.
const HID_CLASS: &str = "/sys/class/hidraw";
/// Longest input report a remote sends, with its ID.
const REPORT_BYTES: usize = 32;

/// How output reports reach the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OutputPath {
    /// Not yet known: the first write tries the interrupt path.
    Unknown,
    /// `hid_write`: the interrupt OUT path.
    Write,
    /// `hid_send_output_report`: the control path, which some Windows Bluetooth stacks need.
    OutputReport,
}

/// One opened remote.
pub(super) struct HidLink {
    device: HidDevice,
    slot_name: String,
    path: OutputPath,
    logs: Rc<RefCell<Vec<String>>>,
}

impl HidLink {
    fn chosen(&mut self, path: OutputPath) {
        if self.path != path {
            self.path = path;
            self.logs.borrow_mut().push(format!(
                "real remote {}: output reports through {}",
                self.slot_name,
                match path {
                    OutputPath::OutputReport => "the HID output-report request",
                    _ => "the HID write path",
                }
            ));
        }
    }
}

impl Link for HidLink {
    type Packet = <Hidapi as Framing>::Packet;

    fn write(&mut self, packet: Vec<u8>) -> Result<(), String> {
        if self.path != OutputPath::OutputReport {
            match self.device.write(&packet) {
                Ok(_) => {
                    self.chosen(OutputPath::Write);
                    return Ok(());
                }
                Err(error) if !cfg!(windows) || self.path == OutputPath::Write => {
                    return Err(error.to_string());
                }
                Err(_) => {}
            }
        }
        // Windows: the alternative output path the library offers (spec 09 section 3).
        self.device
            .send_output_report(&packet)
            .map_err(|error| error.to_string())?;
        self.chosen(OutputPath::OutputReport);
        Ok(())
    }

    fn read(&mut self) -> Option<LinkEvent<Vec<u8>>> {
        let mut buffer = [0u8; REPORT_BYTES];
        match self.device.read_timeout(&mut buffer, 0) {
            Ok(0) => None,
            Ok(length) => Some(LinkEvent::Packet(buffer[..length].to_vec())),
            Err(_) => Some(LinkEvent::Disconnected),
        }
    }
}

type HidTransport = Framed<Hidapi, HidLink>;

/// Scans for paired remotes and feeds the shared driver.
pub(super) struct HidRemotes {
    api: HidApi,
    manager: RealRemoteManager<HidTransport>,
    open: BTreeMap<usize, CString>,
    /// Devices the last scan listed, with the number of scans in a row that did.
    seen: BTreeMap<CString, u32>,
    /// Devices whose open error is already in the log.
    refused: BTreeSet<CString>,
    next_scan: u64,
    /// The system's HID nodes at the last scan, if every remote among them is open: until they
    /// change there is nothing to scan for. A scan holds up the open remotes for about 12 ms.
    settled: Option<BTreeSet<OsString>>,
    logs: Rc<RefCell<Vec<String>>>,
}

/// What the kernel's `hid-wiimote` driver detected behind a hidraw node (its `devtype`
/// attribute, "pending" while it still sets the remote up), if that driver is bound.
fn kernel_device_type(class: &Path, node: &CStr) -> Option<String> {
    let name = Path::new(node.to_str().ok()?).file_name()?;
    std::fs::read_to_string(class.join(name).join("device/devtype")).ok()
}

/// Whether a remote listed by `scans` scans in a row may be opened. The kernel's driver sets a
/// new remote up too, and its replies look like ours, so a remote is opened once that is over:
/// never in the scan that first lists it, when the driver may not have started.
fn kernel_done(scans: u32, device_type: Option<&str>) -> bool {
    let pending = device_type.is_some_and(|kind| kind.trim() == "pending");
    scans > KERNEL_SETUP_SCANS || (scans > 1 && !pending)
}

/// The names of the system's HID nodes, where it lists them.
fn hid_nodes(class: &Path) -> Option<BTreeSet<OsString>> {
    let nodes = std::fs::read_dir(class).ok()?;
    Some(nodes.flatten().map(|node| node.file_name()).collect())
}

impl HidRemotes {
    pub fn start() -> Result<Self, String> {
        // Devices are listed only for the Wii Remote's vendor and products, in `scan`.
        HidApi::disable_device_discovery();
        let api = HidApi::new()
            .map_err(|error| format!("could not start HID access for Wii Remotes: {error}"))?;
        Ok(Self {
            api,
            manager: RealRemoteManager::new(),
            open: BTreeMap::new(),
            seen: BTreeMap::new(),
            refused: BTreeSet::new(),
            next_scan: 0,
            settled: None,
            logs: Rc::default(),
        })
    }

    fn scan(&mut self) {
        let nodes = hid_nodes(Path::new(HID_CLASS));
        if nodes.is_some() && nodes == self.settled {
            return;
        }
        self.scan_devices();
        let open = |path| self.open.values().any(|open| open == path);
        self.settled = nodes.filter(|_| self.seen.keys().all(open));
    }

    fn scan_devices(&mut self) {
        let _ = self.api.reset_devices();
        for product in PRODUCTS {
            let _ = self.api.add_devices(VENDOR, product);
        }
        let found: Vec<_> = self
            .api
            .device_list()
            .filter(|info| info.vendor_id() == VENDOR && PRODUCTS.contains(&info.product_id()))
            .map(|info| {
                (
                    info.path().to_owned(),
                    info.product_string()
                        .unwrap_or("Nintendo RVL-CNT-01")
                        .to_owned(),
                    info.serial_number().unwrap_or_default().to_owned(),
                )
            })
            .collect();
        let listed = found.iter().map(|(path, ..)| {
            let scans = self.seen.get(path).map_or(1, |scans| scans + 1);
            (path.clone(), scans)
        });
        self.seen = listed.collect();
        self.refused.retain(|path| self.seen.contains_key(path));
        for (path, name, serial) in found {
            if cfg!(target_os = "linux")
                && !kernel_done(
                    self.seen[&path],
                    kernel_device_type(Path::new(HID_CLASS), &path).as_deref(),
                )
            {
                continue;
            }
            if self.open.values().any(|open| *open == path) {
                continue;
            }
            let device = match self.api.open_path(&path) {
                Ok(device) => device,
                Err(error) => {
                    if self.refused.insert(path.clone()) {
                        self.logs.borrow_mut().push(format!(
                            "real remote {}: could not open: {error}{}",
                            path.to_string_lossy(),
                            if cfg!(target_os = "linux") {
                                " (if access is denied, install scripts/linux/70-alchemii-wii-remote.rules)"
                            } else {
                                ""
                            }
                        ));
                    }
                    continue;
                }
            };
            let _ = device.set_blocking_mode(false);
            let address = if serial.is_empty() {
                path.to_string_lossy().into_owned()
            } else {
                serial
            };
            let link = HidLink {
                device,
                slot_name: name.clone(),
                path: OutputPath::Unknown,
                logs: Rc::clone(&self.logs),
            };
            if let Some(slot) = self.manager.attach(name, address, Framed::new(link)) {
                self.open.insert(slot, path);
            }
        }
    }
}

impl super::remotes::RealRemotes for HidRemotes {
    fn poll(&mut self, now_ms: u64) {
        if now_ms >= self.next_scan {
            self.next_scan = now_ms + SCAN_MS;
            if self.open.len() < 4 {
                self.scan();
            }
        }
        self.manager.poll(now_ms);
        for slot in self.manager.take_disconnected() {
            self.open.remove(&slot);
            self.settled = None;
        }
    }

    fn drain_logs(&mut self) -> Vec<String> {
        let mut logs = std::mem::take(&mut *self.logs.borrow_mut());
        logs.extend(self.manager.drain_logs());
        logs
    }

    fn inputs(&self) -> [Option<remote::Input>; 4] {
        super::remotes::inputs(&self.manager)
    }

    fn topology(&self) -> [Option<(remote::ExtensionKind, bool)>; 4] {
        super::remotes::topology(&self.manager)
    }

    fn data_reports(&self) -> [u64; 4] {
        super::remotes::data_reports(&self.manager)
    }

    fn set_trace(&mut self, trace: bool) {
        self.manager.set_trace(trace);
    }

    fn set_guest_output(&mut self, slot: usize, leds: u8, rumble: bool) {
        self.manager.set_guest_output(slot, leds, rumble);
    }

    fn set_own_accessories(&mut self, own: [bool; 4]) {
        self.manager.set_own_accessories(own);
    }

    fn accessories(&self) -> [Option<remote::Accessory>; 4] {
        self.manager.accessories()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_remote_is_opened_after_the_kernel_driver_is_done_with_it() {
        assert!(!kernel_done(1, None));
        assert!(kernel_done(2, None));
        assert!(!kernel_done(2, Some("pending\n")));
        assert!(kernel_done(3, Some("gen20\n")));
        assert!(kernel_done(KERNEL_SETUP_SCANS + 1, Some("pending\n")));
    }

    #[test]
    fn the_kernel_device_type_is_found_by_the_node_name() {
        let class = std::env::temp_dir().join(format!("alchemii-hidraw-{}", std::process::id()));
        std::fs::create_dir_all(class.join("hidraw7/device")).unwrap();
        std::fs::write(class.join("hidraw7/device/devtype"), "gen10\n").unwrap();
        assert_eq!(
            kernel_device_type(&class, c"/dev/hidraw7").as_deref(),
            Some("gen10\n")
        );
        assert_eq!(kernel_device_type(&class, c"/dev/hidraw8"), None);
        std::fs::remove_dir_all(class).unwrap();
    }
}
