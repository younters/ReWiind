//! Linux usbfs. Only the two input workers wait for incoming traffic.
mod trace;
use crate::hw::Radio;
use std::{
    collections::VecDeque,
    fs::{self, File},
    io,
    os::{fd::AsRawFd, unix::fs::FileExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

fn select(root: &Path, id: &str) -> Result<PathBuf, String> {
    let (vendor, product) = id
        .split_once(':')
        .filter(|(a, b)| {
            [a, b]
                .iter()
                .all(|s| s.len() == 4 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        })
        .ok_or("ALCHEMII_WII_USB requires hexadecimal VID:PID, e.g. 0a12:0001")?;
    let mut found = None;
    for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if !path
            .join("idVendor")
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            continue;
        }
        let read = |key| fs::read_to_string(path.join(key)).map_err(|e| format!("USB {key}: {e}"));
        if !read("idVendor")?.trim().eq_ignore_ascii_case(vendor)
            || !read("idProduct")?.trim().eq_ignore_ascii_case(product)
        {
            continue;
        }
        if found.is_some() {
            return Err(format!(
                "multiple USB devices match {id}, unplug duplicates"
            ));
        }
        let number = |key| read(key)?.trim().parse::<u16>().map_err(|e| e.to_string());
        found = Some(PathBuf::from(format!(
            "/dev/bus/usb/{:03}/{:03}",
            number("busnum")?,
            number("devnum")?
        )));
    }
    found.ok_or_else(|| format!("USB Bluetooth adapter {id} not found"))
}

// usbdevfs_ctrltransfer, usbdevfs_bulktransfer, usbdevfs_disconnect_claim and usbdevfs_ioctl.
#[repr(C)]
struct Control {
    kind: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    timeout: u32,
    data: *mut u8,
}
#[repr(C)]
struct Bulk {
    endpoint: u32,
    length: u32,
    timeout: u32,
    data: *mut u8,
}
#[repr(C)]
struct Claim {
    interface: u32,
    flags: u32,
    driver: [u8; 256],
}
#[repr(C)]
struct Connect {
    interface: i32,
    request: i32,
    data: *mut u8,
}

// SAFETY: callers must pair the ioctl with its ABI type and valid embedded pointers.
unsafe fn usb<T>(file: &File, op: libc::Ioctl, arg: &mut T) -> io::Result<i32> {
    // SAFETY: the ioctl is synchronous and the caller guarantees its arguments.
    let count = unsafe { libc::ioctl(file.as_raw_fd(), op, arg as *mut T) };
    if count < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(count)
    }
}

// A full-size USB packet need not be followed by a short one. Request one
// packet at a time so timeout cancellation cannot discard a complete HCI frame.
fn packet_sizes(mut config: &[u8]) -> io::Result<[usize; 2]> {
    let mut sizes = [0; 2];
    let mut output = false;
    let mut hci = false;
    while config.len() >= 2 {
        let size = usize::from(config[0]);
        if size < 2 || size > config.len() {
            break;
        }
        let (descriptor, rest) = config.split_at(size);
        config = rest;
        match descriptor {
            [_, 4, interface, alt, ..] => hci = *interface == 0 && *alt == 0,
            [_, 5, address, kind, lo, hi, ..] if hci => {
                let max = usize::from(u16::from_le_bytes([*lo, *hi]));
                if !(1..=1024).contains(&max) {
                    continue;
                }
                match (*address, kind & 3) {
                    (0x81, 3) => sizes[1] = max,
                    (0x82, 2) => sizes[0] = max,
                    (2, 2) => output = true,
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if output && !sizes.contains(&0) {
        Ok(sizes)
    } else {
        Err(io::Error::other(
            "missing standard Bluetooth USB endpoints on interface 0",
        ))
    }
}

struct Device {
    sizes: [usize; 2],
    file: File,
    detached: bool,
}
impl Device {
    fn claim(path: &Path, id: &str) -> io::Result<Self> {
        let file = File::options().read(true).write(true).open(path)?;
        // Check the opened descriptor too, in case the device number was reused.
        let mut descriptor = [0u8; 18];
        file.read_exact_at(&mut descriptor, 0)?;
        let word = |i| u16::from_le_bytes([descriptor[i], descriptor[i + 1]]);
        if !id.eq_ignore_ascii_case(&format!("{:04x}:{:04x}", word(8), word(10)))
            || descriptor[4..7] != [0xe0, 1, 1]
        {
            return Err(io::Error::other(
                "expected a USB Bluetooth class controller",
            ));
        }
        let mut header = [0u8; 4];
        file.read_exact_at(&mut header, 18)?;
        let mut config = vec![0; usize::from(u16::from_le_bytes([header[2], header[3]]))];
        file.read_exact_at(&mut config, 18)?;
        let sizes = packet_sizes(&config)?;
        // SAFETY: USBDEVFS_CLAIMINTERFACE takes an unsigned interface number.
        let detached = match unsafe { usb(&file, libc::_IOR::<u32>(b'U' as _, 15), &mut 0u32) } {
            Ok(_) => false,
            Err(e) if e.raw_os_error() == Some(libc::EBUSY) => {
                // Only disconnect btusb, never a different driver or userspace owner.
                let mut claim = Claim {
                    interface: 0,
                    flags: 1,
                    driver: [0; 256],
                };
                claim.driver[..5].copy_from_slice(b"btusb");
                // SAFETY: USBDEVFS_DISCONNECT_CLAIM, NUL-terminated driver.
                unsafe { usb(&file, libc::_IOR::<Claim>(b'U' as _, 27), &mut claim) }?;
                true
            }
            Err(e) => return Err(e),
        };
        Ok(Self {
            file,
            detached,
            sizes,
        })
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        self.release();
    }
}
impl Device {
    fn release(&self) {
        // SAFETY: release the interface claimed by this file.
        if let Err(e) = unsafe { usb(&self.file, libc::_IOR::<u32>(b'U' as _, 16), &mut 0u32) } {
            eprintln!("USB Bluetooth release: {e}");
        }
        if self.detached {
            let mut connect = Connect {
                interface: 0,
                request: libc::_IO(b'U' as _, 23) as _,
                data: std::ptr::null_mut(),
            };
            // SAFETY: USBDEVFS_IOCTL with USBDEVFS_CONNECT needs no data.
            if let Err(e) = unsafe {
                usb(
                    &self.file,
                    libc::_IOWR::<Connect>(b'U' as _, 18),
                    &mut connect,
                )
            } {
                eprintln!("USB Bluetooth driver restore: {e}. Replug the adapter.");
            }
        }
    }
}

fn bulk(file: &File, endpoint: u32, bytes: &mut [u8], timeout: u32) -> io::Result<i32> {
    let mut arg = Bulk {
        endpoint,
        length: bytes.len() as _,
        timeout,
        data: bytes.as_mut_ptr(),
    };
    // SAFETY: USBDEVFS_BULK, the exclusive buffer lives through the call.
    unsafe { usb(file, libc::_IOWR::<Bulk>(b'U' as _, 2), &mut arg) }
}

#[derive(Default)]
struct Inbox {
    packets: [VecDeque<Vec<u8>>; 2],
    generation: u64,
}
impl Inbox {
    fn sync(&mut self) {
        self.packets[1].push_back(vec![0xff, 1, 8]);
    }
}

const LIMIT: usize = 4096;
fn packet_length(event: bool, data: &[u8]) -> Option<usize> {
    if event {
        Some(2 + usize::from(*data.get(1)?))
    } else {
        Some(4 + usize::from(u16::from_le_bytes([*data.get(2)?, *data.get(3)?])))
    }
}

// One local FIFO per USB game. A private directory also prevents a stale
// shell redirection from creating a regular file once the session has ended.
struct Button {
    path: PathBuf,
    pipe: File,
}
impl Button {
    fn create(root: &Path) -> io::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_nanos();
        let dir = root.join(format!("alchemii-{}-{stamp}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let path = dir.join("sync");
        let open = || -> io::Result<File> {
            let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
            // SAFETY: name is NUL-terminated and valid until mkfifo returns.
            if unsafe { libc::mkfifo(name.as_ptr(), 0o600) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // Hold a writer too so the last external close never signals EOF.
            File::options()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
                .open(&path)
        };
        match open() {
            Ok(pipe) => Ok(Self { path, pipe }),
            Err(e) => {
                let _ = fs::remove_file(&path);
                let _ = fs::remove_dir(dir);
                Err(e)
            }
        }
    }
    fn presses(&self) -> io::Result<usize> {
        use std::io::Read;
        let mut bytes = [0; 32];
        match (&self.pipe).read(&mut bytes) {
            Ok(n) => Ok(bytes[..n].iter().filter(|&&byte| byte == b's').count()),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(0)
            }
            Err(e) => Err(e),
        }
    }
}
impl Drop for Button {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_dir(self.path.parent().expect("private FIFO directory"));
    }
}

const INPUT_POLL_MS: u32 = 40;
const OUTPUT_TIMEOUT_MS: u32 = 3000;

// A timeout can occur after the radio acted. One guest transfer gets exactly
// one submission, with no retries even on an interrupted or short write.
fn output(
    command: bool,
    bytes: &[u8],
    submit: impl FnOnce(u32) -> io::Result<i32>,
) -> Result<i32, String> {
    let failure = |status: String| {
        let kind = if command {
            match bytes {
                [lo, hi, ..] => format!("control HCI opcode {hi:02x}{lo:02x}"),
                _ => "control HCI (missing opcode)".into(),
            }
        } else {
            "bulk ACL".into()
        };
        format!("USB Bluetooth OUT {kind} failed: {status}")
    };
    if bytes.len() > LIMIT || (command && bytes.len() > 258) {
        return Err(failure("oversized transfer".into()));
    }
    let n = submit(OUTPUT_TIMEOUT_MS).map_err(|e| failure(e.to_string()))?;
    if n as usize != bytes.len() {
        return Err(failure(format!(
            "partial transfer ({n}/{} bytes)",
            bytes.len()
        )));
    }
    Ok(n)
}

// Some native display failures call exit(3), bypassing Rust destructors.
// Never keep a session alive during ordinary play or wait for another thread
// in an exit callback. Uncatchable exits still require replugging the device.
static ACTIVE: Mutex<std::sync::Weak<Session>> = Mutex::new(std::sync::Weak::new());

extern "C" fn release_on_exit() {
    let Some(session) = ACTIVE.try_lock().ok().and_then(|weak| weak.upgrade()) else {
        return;
    };
    // Keep the file live until process termination. This also avoids joining
    // the current thread if a worker itself terminated the process.
    let session = std::mem::ManuallyDrop::new(session);
    session.stop.store(true, Ordering::Release);
    session.device.release();
    let _ = fs::remove_file(&session.button.path);
    if let Some(dir) = session.button.path.parent() {
        let _ = fs::remove_dir(dir);
    }
}

struct Session {
    button: Button,
    inbox: Arc<Mutex<Inbox>>,
    stop: Arc<AtomicBool>,
    readers: Vec<JoinHandle<()>>,
    device: Device,
    trace: Option<Mutex<trace::Trace>>,
}
impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}
impl Session {
    fn start(&mut self, event: bool) -> io::Result<()> {
        let file = self.device.file.try_clone()?;
        let size = self.device.sizes[event as usize];
        let verbose = self.trace.is_some();
        let kind = if event { "interrupt HCI" } else { "bulk ACL" };
        let inbox = self.inbox.clone();
        let stop = self.stop.clone();
        self.readers.push(thread::Builder::new().spawn(move || {
            let mut buf = vec![0; size];
            let mut data = Vec::new();
            let mut generation = 0;
            while !stop.load(Ordering::Acquire) {
                let mut queue = inbox.lock().expect("USB inbox");
                if generation != queue.generation {
                    generation = queue.generation;
                    data.clear();
                }
                let packets = &mut queue.packets[event as usize];
                if packets.len() >= 256 {
                    drop(queue);
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
                if let Some(n) = packet_length(event, &data) {
                    if n > LIMIT {
                        eprintln!("USB Bluetooth IN {kind} failed: oversized packet");
                        break;
                    }
                    if data.len() >= n {
                        let packet: Vec<_> = data.drain(..n).collect();
                        if event && !verbose {
                            match packet.as_slice() {
                                [3, _, 0, ..] => eprintln!("USB Bluetooth link connected"),
                                [5, _, 0, ..] => eprintln!("USB Bluetooth link disconnected"),
                                _ => {}
                            }
                        }
                        packets.push_back(packet);
                        continue;
                    }
                }
                drop(queue);
                match bulk(
                    &file,
                    if event { 0x81 } else { 0x82 },
                    &mut buf,
                    INPUT_POLL_MS,
                ) {
                    Ok(n) => data.extend_from_slice(&buf[..n as usize]),
                    Err(e) if matches!(e.raw_os_error(), Some(libc::ETIMEDOUT | libc::EINTR)) => {}
                    Err(e) => {
                        eprintln!("USB Bluetooth IN {kind} failed: {e}");
                        break;
                    }
                }
            }
        })?);
        Ok(())
    }
}
impl Radio for Session {
    fn send(&self, command: bool, bytes: &[u8]) -> i32 {
        let result = output(command, bytes, |timeout| {
            if self.stop.load(Ordering::Acquire) || self.failed() {
                return Err(io::Error::from_raw_os_error(libc::ENODEV));
            }
            let mut data = bytes.to_vec();
            if !command {
                return bulk(&self.device.file, 2, &mut data, timeout);
            }
            if self.trace.is_some()
                && let [lo, hi, ..] = bytes
            {
                eprintln!("USB HCI opcode {hi:02x}{lo:02x}");
            }
            let mut arg = Control {
                kind: 0x20,
                request: 0,
                value: 0,
                index: 0,
                length: data.len() as _,
                timeout,
                data: data.as_mut_ptr(),
            };
            // SAFETY: USBDEVFS_CONTROL with a live, length-checked output buffer.
            unsafe {
                usb(
                    &self.device.file,
                    libc::_IOWR::<Control>(b'U' as _, 0),
                    &mut arg,
                )
            }
        });
        match result {
            Err(reason) => {
                eprintln!("{reason}");
                -4
            }
            Ok(n) => {
                if command && bytes.starts_with(&[1, 4]) {
                    eprintln!("USB Bluetooth game requested inquiry (0401)");
                } else if !command && let Some(trace) = &self.trace {
                    trace.lock().expect("USB trace").acl(false, bytes);
                }
                n
            }
        }
    }
    fn delivered(&self, event: bool, bytes: &[u8]) {
        let Some(trace) = &self.trace else { return };
        let mut trace = trace.lock().expect("USB trace");
        let line = if event {
            trace.event(bytes)
        } else {
            trace.acl(true, bytes)
        };
        if let Some(line) = line {
            eprintln!("USB Bluetooth {line}")
        }
    }
    fn receive(&self, event: bool) -> Option<Vec<u8>> {
        self.inbox.lock().expect("USB inbox").packets[event as usize].pop_front()
    }
    fn sync(&self) {
        self.inbox.lock().expect("USB inbox").sync();
        eprintln!("USB Bluetooth console SYNC queued");
    }
    fn poll_sync(&self) {
        match self.button.presses() {
            Ok(n) => {
                for _ in 0..n {
                    self.sync();
                }
            }
            Err(e) => eprintln!("USB Bluetooth SYNC input: {e}"),
        }
    }
    fn failed(&self) -> bool {
        self.readers.iter().any(JoinHandle::is_finished)
    }
    fn clear(&self) {
        if let Some(trace) = &self.trace {
            trace.lock().expect("USB trace").clear();
        }
        let mut queue = self.inbox.lock().expect("USB inbox");
        queue.packets = Default::default();
        queue.generation += 1;
    }
}
pub(super) fn open(id: &str) -> Result<Arc<dyn Radio>, String> {
    let path = select(Path::new("/sys/bus/usb/devices"), id)?;
    let device = Device::claim(&path, id).map_err(|e| {
        format!("Cannot claim USB Bluetooth {id} at {}: {e}. Check permissions and other users of this adapter.", path.display())
    })?;
    let mut session = Session {
        button: Button::create(Path::new("/tmp"))
            .map_err(|e| format!("USB Bluetooth SYNC pipe: {e}"))?,
        inbox: Default::default(),
        stop: Default::default(),
        readers: vec![],
        device,
        trace: std::env::var_os("ALCHEMII_WII_USB_TRACE").map(|_| Mutex::default()),
    };
    for event in [true, false] {
        session.start(event).map_err(|e| e.to_string())?;
    }
    eprintln!("USB Bluetooth {id} claimed. Press F8 for console SYNC.");
    eprintln!(
        "USB Bluetooth console SYNC command: printf s > {}",
        session.button.path.display()
    );
    let session = Arc::new(session);
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !REGISTERED.get_or_init(|| {
        // SAFETY: the process-lifetime callback uses only static state and
        // a live, owned reference to the active USB session.
        unsafe { libc::atexit(release_on_exit) == 0 }
    }) {
        return Err("Could not register USB adapter cleanup".into());
    }
    *ACTIVE.lock().expect("USB active session") = Arc::downgrade(&session);
    Ok(session)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slow_output_has_its_own_deadline_and_short_or_failed_writes_are_never_replayed() {
        let bytes = [0x11, 0x0c, 1, 99];
        let mut attempts = 0;
        let sent = output(true, &bytes, |timeout| {
            attempts += 1;
            let simulated_latency = 750;
            if simulated_latency > timeout {
                Err(io::ErrorKind::TimedOut.into())
            } else {
                Ok(4)
            }
        });
        assert_eq!(sent.unwrap(), 4);
        assert_eq!(attempts, 1);
        let partial = output(false, &bytes, |_| {
            attempts += 1;
            Ok(2)
        })
        .unwrap_err();
        assert_eq!(
            partial,
            "USB Bluetooth OUT bulk ACL failed: partial transfer (2/4 bytes)"
        );
        let timeout = output(true, &bytes, |_| {
            attempts += 1;
            Err(io::Error::from_raw_os_error(libc::ETIMEDOUT))
        })
        .unwrap_err();
        assert!(timeout.starts_with("USB Bluetooth OUT control HCI opcode 0c11 failed:"));
        assert!(!timeout.contains("99"));
        assert!(
            output(false, &bytes, |_| {
                attempts += 1;
                Err(io::Error::from_raw_os_error(libc::ENODEV))
            })
            .is_err()
        );
        assert!(output(false, &[0; LIMIT + 1], |_| panic!("oversized output")).is_err());
        assert_eq!(attempts, 4);
    }
    #[test]
    fn external_button_is_private_repeatable_and_session_scoped() {
        use std::os::unix::fs::PermissionsExt;
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target");
        fs::create_dir_all(&root).unwrap();
        let one = Button::create(&root).unwrap();
        let two = Button::create(&root).unwrap();
        let path = one.path.clone();
        assert_eq!(
            fs::metadata(path.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o077,
            0
        );
        assert_eq!(one.presses().unwrap(), 0);
        fs::write(&path, b"s").unwrap();
        assert_eq!(one.presses().unwrap(), 1);
        assert_eq!(one.presses().unwrap(), 0);
        fs::write(&path, b"s").unwrap();
        fs::write(&path, b"s").unwrap();
        assert_eq!(one.presses().unwrap(), 2);
        assert_eq!(two.presses().unwrap(), 0);
        drop(one);
        assert!(fs::write(&path, b"s").is_err());
    }
    #[test]
    fn short_sync_is_fifo_and_does_not_affect_acl() {
        let mut inbox = Inbox::default();
        inbox.packets[1].push_back(vec![1, 1, 0]);
        inbox.sync();
        inbox.sync();
        assert_eq!(
            inbox.packets[1],
            [vec![1, 1, 0], vec![255, 1, 8], vec![255, 1, 8]]
        );
        assert!(inbox.packets[0].is_empty());
    }
    #[test]
    fn interface_zero_needs_all_three_endpoints() {
        let mut config = vec![
            9, 4, 0, 0, 3, 224, 1, 1, 0, 7, 5, 0x81, 3, 16, 0, 1, 7, 5, 0x82, 2, 64, 0, 0,
        ];
        assert!(packet_sizes(&config).is_err());
        config.extend([7, 5, 2, 2, 64, 0, 0]);
        assert_eq!(packet_sizes(&config).unwrap(), [64, 16]);
        config[2] = 1;
        assert!(packet_sizes(&config).is_err());
    }
    #[test]
    fn input_headers_use_distinct_lengths() {
        assert_eq!(packet_length(true, &[1]), None);
        assert_eq!(packet_length(true, &[1, 255]), Some(257));
        assert_eq!(packet_length(false, &[2, 0, 1]), None);
        assert_eq!(packet_length(false, &[2, 0, 1, 2]), Some(517));
        assert!(packet_length(false, &[2, 0, 255, 255]).unwrap() > LIMIT);
    }
    #[test]
    fn explicit_selection_requires_one_match() {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("target/test-usb-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        assert!(select(&root, "").is_err());
        assert!(select(&root, "0a12:0001").is_err());
        for name in ["one", "two"] {
            let dev = root.join(name);
            fs::create_dir(&dev).unwrap();
            for (key, value) in [
                ("idVendor", "0a12\n"),
                ("idProduct", "0001"),
                ("busnum", "2"),
                ("devnum", "17"),
            ] {
                fs::write(dev.join(key), value).unwrap();
            }
            let result = select(&root, "0A12:0001");
            if name == "one" {
                assert_eq!(result.unwrap(), Path::new("/dev/bus/usb/002/017"))
            } else {
                assert!(result.is_err())
            }
        }
        fs::remove_dir_all(root).unwrap();
    }
}
