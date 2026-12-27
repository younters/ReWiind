//! "Connect a phone" (spec 06c §5): one page, shared by the home menu and HOME in a game, that
//! looks for phones running a DSU controller app on this network, connects one with one press
//! and then shows that its buttons, sticks and motion arrive.
//!
//! The page's buttons only say what to do ([`Ask`]); [`Settings::refresh`] does it, with the
//! platform's [`Store`] at hand.

use crate::cue::{self, Cue};
use crate::host::dsu::scan::{Found, Interface, Plan, Scan, Snapshot, subnet_hosts};
use crate::host::dsu::{
    DEFAULT_PORT, DsuExtension, DsuPhone, DsuPointerMode, DsuPose, DsuServerConfig,
    DsuServerStatus, DsuSlotConfig, DsuTarget, DsuTargetKind, MAX_SERVERS, calibrate_motion_sign,
    parse_host_port,
};
use crate::settings::{Page, Settings, Store};
use alchemii_gui::ports::{Ports, Source};

mod page;
pub(crate) use page::page;

/// What a button of the page asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ask {
    Scan,
    /// Connect to the typed address.
    Address,
    /// Connect the phone found at this place in the list.
    Connect(usize),
    Pose(DsuPose),
    /// Its A and B are the wrong way round.
    SwapButtons,
    /// The phone lies flat: learn which way up that is.
    Level,
}

/// The page's state while it is open.
pub(crate) struct Phone {
    /// Where Back goes: the page that opened this one.
    pub up: Page,
    pub address: String,
    pub ask: Option<Ask>,
    started: bool,
    /// The running scan, and whether it is for the typed address.
    scan: Option<(Scan, bool)>,
    seen: Snapshot,
    /// The saved server of the phone being shown.
    connected: Option<usize>,
    /// The player asked for another phone, so one already connected isn't shown instead.
    another: bool,
    pose: DsuPose,
    note: Option<String>,
}

impl Default for Phone {
    fn default() -> Self {
        Phone {
            up: Page::List,
            address: String::new(),
            ask: None,
            started: false,
            scan: None,
            seen: Snapshot::default(),
            connected: None,
            another: false,
            pose: DsuPose::default(),
            note: None,
        }
    }
}

/// Every host of this computer's private networks, on the usual port and the saved ones,
/// and the saved addresses themselves.
pub fn plan(servers: &[DsuServerConfig]) -> Plan {
    let mut ports = vec![DEFAULT_PORT];
    ports.extend(servers.iter().map(|server| server.port));
    ports.sort_unstable();
    ports.dedup();
    Plan {
        hosts: subnet_hosts(&interfaces()),
        ports,
        addresses: servers
            .iter()
            .map(|server| (server.host.clone(), server.port))
            .collect(),
    }
}

/// This computer's IPv4 interfaces that are up, without point-to-point ones (tunnels).
#[cfg(all(unix, not(target_arch = "wasm32")))]
fn interfaces() -> Vec<Interface> {
    let mut list = Vec::new();
    let mut first: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills `first` with a list that freeifaddrs releases below; each
    // entry's `ifa_addr` and `ifa_netmask` is null or points at a sockaddr of the family the
    // address names.
    unsafe {
        if libc::getifaddrs(&mut first) != 0 {
            return list;
        }
        let ip = |address: *const libc::sockaddr| {
            let address = &*(address as *const libc::sockaddr_in);
            u32::from_be(address.sin_addr.s_addr)
        };
        let mut entry = first;
        while !entry.is_null() {
            let ifa = &*entry;
            let flag = |flag: libc::c_int| ifa.ifa_flags & flag as libc::c_uint != 0;
            if flag(libc::IFF_UP)
                && !flag(libc::IFF_POINTOPOINT)
                && !ifa.ifa_addr.is_null()
                && !ifa.ifa_netmask.is_null()
                && i32::from((*ifa.ifa_addr).sa_family) == libc::AF_INET
            {
                list.push(Interface {
                    ip: ip(ifa.ifa_addr).into(),
                    prefix: ip(ifa.ifa_netmask).leading_ones() as u8,
                });
            }
            entry = ifa.ifa_next;
        }
        libc::freeifaddrs(first);
    }
    list
}

/// This computer's IPv4 address on its default route, taken as a /24 (the platform has no
/// interface list here): a UDP socket aimed at a documentation address, never sent to.
#[cfg(not(all(unix, not(target_arch = "wasm32"))))]
fn interfaces() -> Vec<Interface> {
    #[cfg(not(target_arch = "wasm32"))]
    if let Ok(socket) = std::net::UdpSocket::bind((std::net::Ipv4Addr::UNSPECIFIED, 0))
        && socket.connect(("192.0.2.1", 9)).is_ok()
        && let Ok(std::net::SocketAddr::V4(local)) = socket.local_addr()
    {
        return vec![Interface {
            ip: *local.ip(),
            prefix: 24,
        }];
    }
    Vec::new()
}

/// The saved server's row that plays: a phone has one.
fn row(server: &DsuServerConfig) -> Option<(usize, &DsuSlotConfig)> {
    let mut rows = server.slots.iter().enumerate();
    rows.find(|(_, row)| row.enabled)
}

/// Saves `found` as a phone in `servers`: its live slot, for the player it already had or the
/// next free one, with motion, and the gyro pointer when it has a gyro. Returns the server.
fn connect(
    found: &Found,
    servers: &mut Vec<DsuServerConfig>,
    ports: &mut Ports,
    status: &[DsuServerStatus],
) -> Result<usize, String> {
    let Some((slot, report)) = found
        .live_slot()
        .and_then(|slot| Some((slot, found.slots[slot]?)))
    else {
        return Err("The phone stopped answering. Try again.".into());
    };
    let mac = found.mac();
    // The same address, or the same phone back at a new one.
    let known = servers
        .iter()
        .position(|server| server.host.trim() == found.host && server.port == found.port)
        .or_else(|| {
            servers.iter().enumerate().position(|(n, server)| {
                mac != [0; 6]
                    && server.phone == Some(DsuPhone { mac })
                    && !status.get(n).is_some_and(|status| status.receiving)
            })
        });
    let at = match known {
        Some(at) => at,
        None if servers.len() < MAX_SERVERS => {
            servers.push(DsuServerConfig::default());
            servers.len() - 1
        }
        None => {
            return Err(format!(
                "{MAX_SERVERS} phones are saved already. Remove one under Controllers, Advanced."
            ));
        }
    };
    let server = &mut servers[at];
    server.host = found.host.clone();
    server.port = found.port;
    server.phone = Some(DsuPhone { mac });
    // Its row so far: the live slot's, or one waiting on a slot the phone doesn't use.
    let old = [slot]
        .into_iter()
        .chain(0..server.slots.len())
        .find(|&n| server.slots[n].enabled && (n == slot || found.slots[n].is_none()));
    let before = old.map(|n| server.slots[n].clone());
    for (n, row) in server.slots.iter_mut().enumerate() {
        if n == slot || found.slots[n].is_none() {
            row.enabled = false;
            // A port set to it goes back to Automatic, which the phone then plays.
            let source = Source::Dsu {
                server: at as u8,
                slot: n as u8,
            };
            for port in ports.remote.iter_mut().chain(&mut ports.gamecube) {
                if *port == source {
                    *port = Source::Auto;
                }
            }
        }
    }
    let free = |player: u8| {
        let index = usize::from(player) - 1;
        ports.remote[index] == Source::Auto
            && ports.gamecube[index] == Source::Auto
            && !servers
                .iter()
                .flat_map(|server| &server.slots)
                .any(|row| row.enabled && row.target.player == player)
    };
    let player = before
        .as_ref()
        .map(|row| row.target.player)
        .into_iter()
        .chain(1..=4)
        .find(|&player| (1..=4).contains(&player) && free(player))
        .ok_or("All four players are taken. Set one to Automatic under Controllers.")?;
    let mut row = before.unwrap_or_default();
    // Lying flat it says which way up it is; otherwise its screen is taken to face up.
    row.motion.calibration_sign = calibrate_motion_sign(&report)
        .ok()
        .or(row.auto.then_some(row.motion.calibration_sign))
        .unwrap_or(if report.accel[1] < 0. { -1 } else { 1 });
    row.motion.enabled = true;
    row.motion.pose.get_or_insert_default();
    if found.gyro[slot] || report.meta.model == 2 {
        row.pointer.mode = DsuPointerMode::Gyro;
    }
    row.enabled = true;
    row.auto = true;
    // For games built before phones were automatic: a Remote with a Nunchuk.
    row.target = DsuTarget {
        kind: DsuTargetKind::WiiRemote,
        player,
    };
    row.extension = DsuExtension::Nunchuk;
    servers[at].slots[slot] = row;
    Ok(at)
}

/// Where the system lets a program onto the local network, for when every send fails.
const BLOCKED: &str = if cfg!(target_os = "macos") {
    "Allow Alchemii in System Settings, Privacy & Security, Local Network. Then scan again."
} else {
    "This computer keeps Alchemii off the local network. Check its firewall, then scan again."
};

impl Settings {
    /// Does what the phone page asked for and follows its scan; true when the page changed.
    pub(crate) fn refresh_phone<M: Store + ?Sized>(&mut self, store: &mut M) -> bool {
        if self.page != Page::Phone {
            if self.phone.started {
                // Leaving the page stops its scan.
                self.phone = Phone::default();
            }
            return false;
        }
        let shown = |phone: &Phone| {
            (
                phone.seen.clone(),
                phone.connected,
                phone.note.clone(),
                phone.pose,
            )
        };
        let before = shown(&self.phone);
        let first = !std::mem::replace(&mut self.phone.started, true);
        let ask = self.phone.ask.take().or(first.then_some(Ask::Scan));
        if ask.is_some() {
            self.phone.note = None;
        }
        match ask {
            None => {}
            Some(Ask::Scan) => {
                self.phone.another = !first;
                self.phone.connected = None;
                self.phone.seen = Snapshot::default();
                self.phone.scan = Some((Scan::start(store.phone_plan(&self.dsu)), false));
            }
            Some(Ask::Address) => match parse_host_port(&self.phone.address) {
                Ok(address) => {
                    self.phone.seen = Snapshot::default();
                    let plan = Plan {
                        addresses: vec![address],
                        ..Plan::default()
                    };
                    self.phone.scan = Some((Scan::start(plan), true));
                }
                Err(_) => {
                    self.phone.note =
                        Some("Type the address the app shows, like 192.168.1.20.".into());
                }
            },
            Some(Ask::Connect(n)) => {
                if let Some(found) = self.phone.seen.found.get(n).cloned() {
                    self.connect_phone(&found, store);
                }
            }
            Some(Ask::Pose(pose)) => {
                if let Some((server, slot)) = self.phone_row() {
                    let motion = &mut self.dsu[server].slots[slot];
                    if !store.set_pose(motion.target.player, pose) {
                        motion.motion.pose = Some(pose);
                        self.save_phone(store);
                    }
                }
            }
            Some(Ask::SwapButtons) => {
                if let Some((server, slot)) = self.phone_row() {
                    let row = &mut self.dsu[server].slots[slot];
                    row.swap_ab = !row.swap_ab;
                    self.save_phone(store);
                }
            }
            Some(Ask::Level) => {
                if let Some((server, slot)) = self.phone_row() {
                    self.phone.note = Some(
                        store
                            .level_phone(server, slot)
                            .unwrap_or_else(|error| error),
                    )
                    .filter(|note| !note.is_empty());
                }
            }
        }
        if let Some((scan, typed)) = &self.phone.scan {
            let typed = *typed;
            self.phone.seen = scan.snapshot();
            if self.phone.seen.finished {
                self.phone.scan = None;
            }
            if typed && let Some(found) = self.phone.seen.found.first().cloned() {
                self.connect_phone(&found, store);
            }
        }
        if self.phone.connected.is_none() && !self.phone.another {
            // One that is playing already is what the player came to see.
            self.phone.connected = (0..self.dsu.len()).find(|&n| {
                self.dsu[n].phone.is_some() && self.status.get(n).is_some_and(|s| s.receiving)
            });
        }
        if let Some((server, slot)) = self.phone_row() {
            self.phone.scan = None;
            let row = &self.dsu[server].slots[slot];
            self.phone.pose = store
                .pose(row.target.player)
                .or(row.motion.pose)
                .unwrap_or_default();
        }
        before != shown(&self.phone)
    }

    /// The connected phone's server and wire slot.
    fn phone_row(&self) -> Option<(usize, usize)> {
        let server = self.phone.connected?;
        Some((server, row(self.dsu.get(server)?)?.0))
    }

    fn connect_phone<M: Store + ?Sized>(&mut self, found: &Found, store: &mut M) {
        let undo = (self.dsu.clone(), self.controls.clone());
        let connected = connect(found, &mut self.dsu, &mut self.controls.ports, &self.status);
        match connected {
            Ok(server) => {
                if self.save_phone(store) {
                    self.phone.connected = Some(server);
                    self.phone.address.clear();
                    cue::play(Cue::Toggle { on: true });
                    return;
                }
            }
            Err(error) => {
                cue::play(Cue::Error);
                self.phone.note = Some(error);
            }
        }
        (self.dsu, self.controls) = undo;
    }

    /// Saves the page's changes; a failure becomes its note.
    fn save_phone<M: Store + ?Sized>(&mut self, store: &mut M) -> bool {
        self.save(store);
        self.phone.note = self.error.take();
        self.phone.note.is_none()
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) mod tests {
    use super::*;
    use crate::host::Navigate;
    use crate::host::dsu::{Activity, SlotConnectionState, SlotStatus};
    use crate::menu::State;
    use crate::settings::tests::{Files, click, focused, metal_like, open, shown};
    use alchemii_dsu::{Battery, ServerMessage, protocol as wire};
    use rune::Runtime;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    const HOST: &str = "127.0.0.1";

    /// A report from wire slot `slot` of a pad with a gyro, `y` g on wire Y.
    fn pad_data(slot: u8, mac: [u8; 6], y: f32) -> Vec<u8> {
        let mut body = [0u8; wire::PAD_BODY_BYTES];
        body[..4].copy_from_slice(&[slot, 2, 2, 0]);
        body[4..10].copy_from_slice(&mac);
        body[10..12].copy_from_slice(&[5, 1]);
        body[20..24].fill(128);
        body[60..64].copy_from_slice(&y.to_le_bytes());
        wire::encode_server_packet(9, wire::MSG_PAD_DATA, &body)
    }

    /// A phone on this computer that sends its pad on wire slot `slot`, lying flat with its
    /// screen up as the owner's app reports it (-1 g on wire Y).
    pub(crate) fn phone(slot: u8) -> u16 {
        let socket = std::net::UdpSocket::bind((HOST, 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        socket
            .set_read_timeout(Some(Duration::from_secs(20)))
            .unwrap();
        std::thread::spawn(move || {
            let mut buffer = [0u8; 256];
            while let Ok((_, from)) = socket.recv_from(&mut buffer) {
                let kind = u32::from_le_bytes(buffer[16..20].try_into().unwrap());
                if kind == wire::MSG_PAD_DATA && buffer[20] == 0 {
                    let packet = pad_data(slot, [1, 2, 3, 4, 5, 6], -1.);
                    let _ = socket.send_to(&packet, from);
                }
            }
        });
        port
    }

    /// Runs `step` until it is true, for at most five seconds.
    pub(crate) fn until(mut step: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !step() {
            assert!(Instant::now() < end, "nothing happened");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The home menu with these ports as the only phones in reach.
    fn menu(ports: &[u16]) -> (Arc<Mutex<Files>>, Runtime<State>) {
        let (files, rt) = open(metal_like());
        files.lock().unwrap().phones = ports.iter().map(|&port| (HOST.into(), port)).collect();
        files.lock().unwrap().controls = Some(Default::default());
        (files, rt)
    }

    fn receiving(files: &Mutex<Files>, activity: Activity) {
        let mut files = files.lock().unwrap();
        let status = DsuServerStatus {
            host: HOST.into(),
            port: DEFAULT_PORT,
            resolved: None,
            receiving: true,
            error: None,
            slots: std::array::from_fn(|n| SlotStatus {
                slot: n as u8,
                enabled: n == 1,
                state: SlotConnectionState::Receiving,
                battery: Battery::Full,
                present: n == 1,
                activity,
            }),
        };
        files.dsu_status = vec![status; files.dsu.len()];
    }

    fn text(rt: &Runtime<State>, key: &str) -> String {
        let elements = rt.elements();
        let Some(path) = elements
            .iter()
            .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
            .map(|e| e.path.clone())
        else {
            return String::new();
        };
        elements
            .iter()
            .filter(|e| e.path.starts_with(&path) && !e.exiting)
            .filter_map(|e| e.text.clone())
            .collect()
    }

    #[test]
    fn the_only_phone_connects_with_one_press_and_shows_what_arrives() {
        let port = phone(1);
        let (files, mut rt) = menu(&[port]);
        click(&mut rt, "settings-phone");
        until(|| {
            rt.frame(1. / 60.);
            shown(&rt, "phone-found-0")
        });
        assert!(text(&rt, "phone-status").starts_with("Found your phone"));
        click(&mut rt, "phone-found-0");
        rt.frame(1. / 60.);
        let saved = files.lock().unwrap().dsu.clone();
        assert_eq!((saved[0].host.as_str(), saved[0].port), (HOST, port));
        assert_eq!(
            saved[0].phone,
            Some(DsuPhone {
                mac: [1, 2, 3, 4, 5, 6]
            })
        );
        let on: Vec<bool> = saved[0].slots.iter().map(|row| row.enabled).collect();
        assert_eq!(on, [false, true, false, false], "the slot the phone uses");
        let row = &saved[0].slots[1];
        assert!(row.auto && row.motion.enabled);
        assert_eq!(row.motion.calibration_sign, -1);
        assert_eq!(row.pointer.mode, DsuPointerMode::Gyro);
        assert_eq!(row.target.player, 1);
        assert!(text(&rt, "phone-status").starts_with("Waiting"));

        receiving(
            &files,
            Activity {
                buttons: true,
                ..Activity::default()
            },
        );
        until(|| {
            rt.frame(1. / 60.);
            text(&rt, "phone-status").starts_with("Connected")
        });
        assert!(text(&rt, "phone-buttons").starts_with('●'));
        assert!(text(&rt, "phone-motion").starts_with('○'));
        assert!(text(&rt, "phone-player").contains("player 1"));

        // The other pose is kept on the phone's row here; levelling answers on the page.
        click(&mut rt, "phone-pose");
        rt.frame(1. / 60.);
        let pose = files.lock().unwrap().dsu[0].slots[1].motion.pose;
        assert_eq!(pose, Some(DsuPose::Sideways));
        click(&mut rt, "phone-buttons-swap");
        rt.frame(1. / 60.);
        let row = files.lock().unwrap().dsu[0].slots[1].clone();
        assert!(row.swap_ab && !row.a_at_bottom());
        click(&mut rt, "phone-level");
        rt.frame(1. / 60.);
        assert_eq!(text(&rt, "phone-note"), "Level 0 1");
        // Coming back shows the phone, without asking for it again.
        click(&mut rt, "settings-back");
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::List);
        click(&mut rt, "settings-phone");
        until(|| {
            rt.frame(1. / 60.);
            shown(&rt, "phone-pose")
        });
    }

    #[test]
    fn a_gamepad_connects_a_phone_from_the_controllers_page() {
        let (files, mut rt) = menu(&[phone(0)]);
        click(&mut rt, "settings-controls");
        let pad = |rt: &mut Runtime<State>, step: Navigate| {
            files.lock().unwrap().pad_steps.push(step);
            rt.frame(1. / 60.);
        };
        walk(&mut rt, "controls-phone", &pad);
        pad(&mut rt, Navigate::Select);
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::Phone);
        until(|| {
            rt.frame(1. / 60.);
            shown(&rt, "phone-found-0")
        });
        walk(&mut rt, "phone-found-0", &pad);
        pad(&mut rt, Navigate::Select);
        rt.frame(1. / 60.);
        assert!(files.lock().unwrap().dsu[0].slots[0].auto);
        walk(&mut rt, "phone-level", &pad);
        pad(&mut rt, Navigate::Back);
        assert_eq!(rt.state.settings.as_ref().unwrap().page, Page::Controls);
    }

    /// Moves the focus to `key` with the pad: along each row, then down.
    fn walk(rt: &mut Runtime<State>, key: &str, pad: &impl Fn(&mut Runtime<State>, Navigate)) {
        for step in [
            Navigate::Up,
            Navigate::Up,
            Navigate::Up,
            Navigate::Up,
            Navigate::Down,
            Navigate::Down,
            Navigate::Down,
            Navigate::Down,
            Navigate::Down,
            Navigate::Down,
        ] {
            for side in [Navigate::Left, Navigate::Right] {
                for _ in 0..4 {
                    if focused(rt).as_deref() == Some(key) {
                        return;
                    }
                    pad(rt, side);
                }
            }
            pad(rt, step);
        }
        panic!("the pad can't reach {key}, it is at {:?}", focused(rt));
    }

    #[test]
    fn a_typed_address_connects_and_a_wrong_one_says_what_to_type() {
        let port = phone(2);
        let (files, mut rt) = menu(&[]);
        click(&mut rt, "settings-phone");
        let type_in = |rt: &mut Runtime<State>, text: &str| {
            click(rt, "phone-address");
            for key in [rune::Key::Text(text.into()), rune::Key::Enter] {
                rt.key(rune::KeyEvent {
                    key,
                    mods: Default::default(),
                });
                rt.frame(1. / 60.);
            }
        };
        type_in(&mut rt, "127.0.0.1:99999");
        if shown(&rt, "phone-connect") {
            click(&mut rt, "phone-connect");
        }
        rt.frame(1. / 60.);
        assert!(text(&rt, "phone-note").contains("like 192.168.1.20"));
        rt.state.settings.as_mut().unwrap().phone.address.clear();
        type_in(&mut rt, &format!("{HOST}:{port}"));
        if shown(&rt, "phone-connect") {
            click(&mut rt, "phone-connect");
        }
        until(|| {
            rt.frame(1. / 60.);
            !files.lock().unwrap().dsu.is_empty()
        });
        assert!(files.lock().unwrap().dsu[0].slots[2].enabled);
    }

    fn found(host: &str, slot: usize, mac: [u8; 6], y: f32) -> Found {
        let packet = wire::parse_server_message(&pad_data(slot as u8, mac, y)).unwrap();
        let ServerMessage::PadData(report) = packet.message else {
            panic!("not pad data");
        };
        let mut slots = [None; 4];
        slots[slot] = Some(*report);
        Found {
            host: host.into(),
            port: DEFAULT_PORT,
            slots,
            gyro: [false; 4],
        }
    }

    /// The owner's case: the right address, saved with only the first slot on.
    #[test]
    fn a_saved_server_on_a_silent_slot_moves_to_the_phones_slot_and_keeps_its_player() {
        let mut server = DsuServerConfig {
            host: "192.168.1.20".into(),
            ..DsuServerConfig::default()
        };
        server.slots[0].enabled = true;
        server.slots[0].target.player = 2;
        let mut servers = vec![server];
        let mut ports = Ports::default();
        ports.remote[1] = Source::Dsu { server: 0, slot: 0 };
        let phone = found("192.168.1.20", 1, [9; 6], -1.);
        assert_eq!(connect(&phone, &mut servers, &mut ports, &[]), Ok(0));
        assert_eq!(servers.len(), 1);
        assert!(!servers[0].slots[0].enabled && servers[0].slots[1].enabled);
        assert_eq!(servers[0].slots[1].target.player, 2);
        assert_eq!(servers[0].slots[1].motion.pose, Some(DsuPose::Pointing));
        assert_eq!(
            ports.remote[1],
            Source::Auto,
            "the phone plays it by itself"
        );
        crate::host::dsu::validate_for_apply(&servers).unwrap();
    }

    #[test]
    fn phones_take_the_next_free_player_and_a_known_one_returns_to_its_own() {
        let (mut servers, mut ports) = (Vec::new(), Ports::default());
        ports.gamecube[1] = Source::Keyboard;
        for (n, player) in [(1u8, 1), (2, 3), (3, 4)] {
            let phone = found(&format!("10.0.0.{n}"), 0, [n; 6], 1.);
            let at = connect(&phone, &mut servers, &mut ports, &[]).unwrap();
            assert_eq!(servers[at].slots[0].target.player, player);
            assert_eq!(servers[at].slots[0].motion.calibration_sign, 1);
        }
        crate::host::dsu::validate_for_apply(&servers).unwrap();
        let full = connect(
            &found("10.0.0.9", 0, [8; 6], 1.),
            &mut servers,
            &mut ports,
            &[],
        );
        assert!(full.unwrap_err().contains("All four players"));
        servers.truncate(3);
        // The second phone at a new address is the same phone.
        let back = found("10.0.0.77", 0, [2; 6], 1.);
        assert_eq!(connect(&back, &mut servers, &mut ports, &[]), Ok(1));
        assert_eq!(servers[1].host, "10.0.0.77");
        assert_eq!(servers[1].slots[0].target.player, 3);
    }

    /// The page while it looks, finds and connects (see `screens.rs`).
    pub(crate) fn tour(
        files: &Mutex<Files>,
        rt: &mut Runtime<State>,
        visit: &mut impl crate::screens::Visit,
    ) {
        click(rt, "controls-phone");
        visit.see(rt, "phone-looking");
        files.lock().unwrap().phones = vec![(HOST.into(), phone(1))];
        click(rt, "phone-scan");
        until(|| {
            rt.frame(1. / 60.);
            shown(rt, "phone-found-0")
        });
        visit.see(rt, "phone-found");
        click(rt, "phone-found-0");
        receiving(
            files,
            Activity {
                buttons: true,
                motion: true,
                ..Activity::default()
            },
        );
        until(|| {
            rt.frame(1. / 60.);
            text(rt, "phone-status").starts_with("Connected")
        });
        visit.see(rt, "phone-connected");
        files.lock().unwrap().dsu.clear();
        files.lock().unwrap().dsu_status.clear();
        click(rt, "settings-back");
    }
}
