use alchemii_real_remote::{
    Framed, Link, LinkEvent, RealRemoteManager,
    framing::{Bluetooth, Framing},
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    ffi::c_void,
    ptr::NonNull,
    rc::Rc,
};

const EVENT_NONE: i32 = 0;
const EVENT_CONNECTED: i32 = 1;
const EVENT_REPORT: i32 = 2;
const EVENT_DISCONNECTED: i32 = 3;
const EVENT_LOG: i32 = 4;

unsafe extern "C" {
    fn alchemii_bt_start() -> *mut c_void;
    fn alchemii_bt_stop(handle: *mut c_void);
    fn alchemii_bt_send(handle: *mut c_void, conn_id: u32, data: *const u8, len: usize) -> bool;
    fn alchemii_bt_poll(
        handle: *mut c_void,
        conn_id: *mut u32,
        buf: *mut u8,
        buf_len: usize,
        out_len: *mut usize,
    ) -> i32;
}

struct SharedBridge {
    handle: NonNull<c_void>,
    queues: RefCell<BTreeMap<u32, VecDeque<LinkEvent<Vec<u8>>>>>,
}

impl Drop for SharedBridge {
    fn drop(&mut self) {
        // SAFETY: The last Rc drops the bridge once, transferring its retained handle
        // back to Objective-C only after every link has released it.
        unsafe { alchemii_bt_stop(self.handle.as_ptr()) };
    }
}

/// One remote's IOBluetooth L2CAP data channel (spec 03f section 2), carrying
/// [`Bluetooth`]-framed packets.
pub(super) struct MacBluetoothLink {
    conn_id: u32,
    bridge: Rc<SharedBridge>,
}

impl Link for MacBluetoothLink {
    type Packet = <Bluetooth as Framing>::Packet;

    fn write(&mut self, report: Vec<u8>) -> Result<(), String> {
        // SAFETY: The Rc keeps the handle live. The bridge copies the report's
        // bytes before returning and uses that copy for the asynchronous write.
        let ok = unsafe {
            alchemii_bt_send(
                self.bridge.handle.as_ptr(),
                self.conn_id,
                report.as_ptr(),
                report.len(),
            )
        };
        if ok {
            Ok(())
        } else {
            Err("IOBluetooth L2CAP write failed".into())
        }
    }

    fn read(&mut self) -> Option<LinkEvent<Vec<u8>>> {
        self.bridge
            .queues
            .borrow_mut()
            .get_mut(&self.conn_id)?
            .pop_front()
    }
}

impl Drop for MacBluetoothLink {
    fn drop(&mut self) {
        self.bridge.queues.borrow_mut().remove(&self.conn_id);
    }
}

/// The transport the shared remote driver uses on macOS.
pub(super) type MacBluetoothTransport = Framed<Bluetooth, MacBluetoothLink>;

/// Manages macOS IOBluetooth scanning and feeds `RealRemoteManager<MacBluetoothTransport>`.
pub(super) struct MacBluetoothHost {
    bridge: Rc<SharedBridge>,
    pub manager: RealRemoteManager<MacBluetoothTransport>,
    logs: Vec<String>,
}

impl MacBluetoothHost {
    pub fn start() -> Result<Self, String> {
        // SAFETY: Start takes no pointers and returns a retained object or null.
        // SharedBridge takes sole ownership of a successful result.
        let handle = NonNull::new(unsafe { alchemii_bt_start() })
            .ok_or_else(|| "could not start macOS Bluetooth scanner".to_string())?;
        Ok(Self {
            bridge: Rc::new(SharedBridge {
                handle,
                queues: RefCell::new(BTreeMap::new()),
            }),
            manager: RealRemoteManager::new(),
            logs: Vec::new(),
        })
    }

    pub fn poll(&mut self, now_ms: u64) {
        let mut buf = [0u8; 512];
        loop {
            let mut conn_id = 0u32;
            let mut out_len = 0usize;
            // SAFETY: The Rc keeps the handle live. The three outputs are disjoint
            // and writable for the call, and poll caps its copy at the buffer length.
            let kind = unsafe {
                alchemii_bt_poll(
                    self.bridge.handle.as_ptr(),
                    &mut conn_id,
                    buf.as_mut_ptr(),
                    buf.len(),
                    &mut out_len,
                )
            };
            if kind == EVENT_NONE {
                break;
            }
            let data = &buf[..out_len];
            match kind {
                EVENT_CONNECTED => {
                    let (name, address) = match data.iter().position(|&b| b == 0) {
                        Some(pos) => (
                            String::from_utf8_lossy(&data[..pos]).into_owned(),
                            String::from_utf8_lossy(&data[pos + 1..]).into_owned(),
                        ),
                        None => (String::from_utf8_lossy(data).into_owned(), String::new()),
                    };
                    self.bridge
                        .queues
                        .borrow_mut()
                        .insert(conn_id, VecDeque::new());
                    let transport = Framed::new(MacBluetoothLink {
                        conn_id,
                        bridge: self.bridge.clone(),
                    });
                    if self.manager.attach(name, address, transport).is_none() {
                        self.bridge.queues.borrow_mut().remove(&conn_id);
                    }
                }
                EVENT_REPORT => {
                    if let Some(queue) = self.bridge.queues.borrow_mut().get_mut(&conn_id) {
                        queue.push_back(LinkEvent::Packet(data.to_vec()));
                    }
                }
                EVENT_DISCONNECTED => {
                    if let Some(queue) = self.bridge.queues.borrow_mut().get_mut(&conn_id) {
                        queue.push_back(LinkEvent::Disconnected);
                    }
                }
                EVENT_LOG => {
                    self.logs.push(String::from_utf8_lossy(data).into_owned());
                }
                _ => {}
            }
        }
        self.manager.poll(now_ms);
        self.logs.extend(self.manager.drain_logs());
    }
}

impl super::remotes::RealRemotes for MacBluetoothHost {
    fn poll(&mut self, now_ms: u64) {
        MacBluetoothHost::poll(self, now_ms);
    }

    fn drain_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logs)
    }

    fn inputs(&self) -> [Option<alchemii_wii::remote::Input>; 4] {
        super::remotes::inputs(&self.manager)
    }

    fn topology(&self) -> [Option<(alchemii_wii::remote::ExtensionKind, bool)>; 4] {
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

    fn accessories(&self) -> [Option<alchemii_wii::remote::Accessory>; 4] {
        self.manager.accessories()
    }
}

unsafe extern "C" {
    fn alchemii_begin_game_activity() -> *mut c_void;
    fn alchemii_end_game_activity(token: *mut c_void);
}

/// Keeps App Nap and timer throttling off while a game window runs (macos.m).
pub(super) struct GameActivity(*mut c_void);

impl GameActivity {
    pub(super) fn begin() -> Self {
        // SAFETY: the bridge returns a retained activity token or null; it has no other inputs.
        GameActivity(unsafe { alchemii_begin_game_activity() })
    }
}

impl Drop for GameActivity {
    fn drop(&mut self) {
        // SAFETY: the token came from `alchemii_begin_game_activity` and is ended exactly once.
        unsafe { alchemii_end_game_activity(self.0) };
    }
}
