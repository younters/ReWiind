//! Finds phones and other DSU senders on the local network (spec 06c §5).
//!
//! A scan asks every host of the given subnets, and any extra addresses, by unicast; it never
//! broadcasts. It runs on its own thread, ends by itself after about two seconds and stops
//! early when dropped. This crate forbids unsafe code, so the caller lists the network
//! interfaces.

use crate::client::{AddressPolicy, bind_udp_for, generate_client_id, resolve_endpoint};
use crate::config::SLOTS_PER_SERVER;
use crate::protocol::{
    PadReport, ServerMessage, encode_pad_data_request, encode_port_info_request,
    encode_version_request, parse_server_message,
};
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// Requests repeat at these times: the first datagram to a host is often lost to ARP.
const PASSES: [Duration; 3] = [
    Duration::ZERO,
    Duration::from_millis(300),
    Duration::from_millis(800),
];
const DURATION: Duration = Duration::from_secs(2);
/// Hosts asked per [`TICK`], so a /22 takes about 0.2 s and no burst fills a queue.
const HOSTS_PER_TICK: usize = 16;
const TICK: Duration = Duration::from_millis(2);
/// The widest subnet asked, per interface.
const WIDEST_PREFIX: u8 = 22;

/// One of this computer's IPv4 addresses with its subnet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interface {
    pub ip: Ipv4Addr,
    pub prefix: u8,
}

/// The hosts to ask: every address of each private subnet, without the network and broadcast
/// addresses and our own. A subnet wider than /22 is cut to the /22 around our address.
pub fn subnet_hosts(interfaces: &[Interface]) -> Vec<Ipv4Addr> {
    let mut hosts = BTreeSet::new();
    for Interface { ip, prefix } in interfaces {
        if !ip.is_private() || *prefix > 30 {
            continue;
        }
        let mask = u32::MAX << (32 - (*prefix).max(WIDEST_PREFIX));
        let network = ip.to_bits() & mask;
        hosts.extend((network + 1..network | !mask).map(Ipv4Addr::from_bits));
    }
    for own in interfaces {
        hosts.remove(&own.ip);
    }
    hosts.into_iter().collect()
}

/// What to ask.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Asked at every port of `ports`.
    pub hosts: Vec<Ipv4Addr>,
    pub ports: Vec<u16>,
    /// Typed or saved addresses; names are resolved on the scan's thread.
    pub addresses: Vec<(String, u16)>,
}

/// A sender that answered.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub host: String,
    pub port: u16,
    /// The latest live report of each wire slot.
    pub slots: [Option<PadReport>; SLOTS_PER_SERVER],
    /// Slots whose reports held real gyro data.
    pub gyro: [bool; SLOTS_PER_SERVER],
}

impl Found {
    /// The first slot that sends reports.
    pub fn live_slot(&self) -> Option<usize> {
        self.slots.iter().position(Option::is_some)
    }

    pub fn mac(&self) -> [u8; 6] {
        self.live_slot()
            .and_then(|slot| self.slots[slot])
            .map_or([0; 6], |report| report.meta.mac)
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    /// Senders with a live slot, in the order they answered.
    pub found: Vec<Found>,
    pub finished: bool,
    /// Every send failed: the system keeps this program off the local network.
    pub blocked: bool,
    /// Why a typed address couldn't be asked.
    pub error: Option<String>,
}

/// A running or finished scan. Dropping it stops the thread.
pub struct Scan {
    shared: Arc<Mutex<Snapshot>>,
    stop: Arc<AtomicBool>,
}

impl Scan {
    pub fn start(plan: Plan) -> Self {
        let shared = Arc::new(Mutex::new(Snapshot::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = (Arc::clone(&shared), Arc::clone(&stop));
        let spawned = thread::Builder::new()
            .name("alchemii-dsu-scan".into())
            .spawn(move || {
                run(plan, &worker.0, &worker.1);
                lock(&worker.0).finished = true;
            });
        if let Err(error) = spawned {
            let mut state = lock(&shared);
            state.finished = true;
            state.error = Some(error.to_string());
        }
        Self { shared, stop }
    }

    pub fn snapshot(&self) -> Snapshot {
        lock(&self.shared).clone()
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn lock(shared: &Mutex<Snapshot>) -> std::sync::MutexGuard<'_, Snapshot> {
    shared.lock().unwrap_or_else(|error| error.into_inner())
}

/// One socket per address family in use, so replies come back to a single place.
struct Sockets([Option<UdpSocket>; 2]);

impl Sockets {
    fn send(&mut self, to: SocketAddr, packets: &[&[u8]]) -> bool {
        let socket = &mut self.0[usize::from(to.is_ipv6())];
        if socket.is_none() {
            *socket = bind_udp_for(to).ok();
        }
        let Some(socket) = socket else { return false };
        // Every packet is tried: a full queue on one says nothing about the next.
        packets.iter().fold(false, |sent, packet| {
            socket.send_to(packet, to).is_ok() | sent
        })
    }

    fn receive(&self, buffer: &mut [u8]) -> Option<(usize, SocketAddr)> {
        let mut sockets = self.0.iter().flatten();
        // An error other than "nothing there" reports an earlier datagram's fate, such as a
        // closed port; the next receive goes on.
        sockets.find_map(|socket| {
            (0..64).find_map(|_| match socket.recv_from(buffer) {
                Ok(received) => Some(Some(received)),
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => Some(None),
                Err(_) => None,
            })?
        })
    }
}

fn run(plan: Plan, shared: &Mutex<Snapshot>, stop: &AtomicBool) {
    let mut targets = Vec::new();
    for (host, port) in &plan.addresses {
        match resolve_endpoint(host, *port, AddressPolicy::Any) {
            Ok(address) => targets.push(address),
            Err(error) => lock(shared).error = Some(error),
        }
    }
    for &port in &plan.ports {
        for &host in &plan.hosts {
            targets.push(SocketAddr::new(IpAddr::V4(host), port));
        }
    }
    let mut seen = BTreeSet::new();
    targets.retain(|target| seen.insert(*target));
    if targets.is_empty() {
        return;
    }

    let id = generate_client_id();
    let version = encode_version_request(id);
    let ports = encode_port_info_request(id, &[0, 1, 2, 3]).unwrap_or_default();
    // Flag 0 asks for every slot: which one is live isn't known yet.
    let pads = encode_pad_data_request(id, 0, 0, [0; 6]);
    let mut sockets = Sockets([None, None]);
    let mut buffer = [0u8; 2048];
    let mut sent = false;
    let started = Instant::now();
    let mut passes = PASSES.iter();
    let mut queue = [].iter();
    let mut next_pass = passes.next();
    while started.elapsed() < DURATION && !stop.load(Ordering::Relaxed) {
        if queue.len() == 0
            && let Some(at) = next_pass
            && started.elapsed() >= *at
        {
            queue = targets.iter();
            next_pass = passes.next();
        }
        for &target in queue.by_ref().take(HOSTS_PER_TICK) {
            sent |= sockets.send(target, &[&version, &ports, &pads]);
        }
        while let Some((length, from)) = sockets.receive(&mut buffer) {
            // Only addresses we asked count, whatever else reaches the socket.
            if !seen.contains(&from) {
                continue;
            }
            let Some(packet) = parse_server_message(&buffer[..length]) else {
                continue;
            };
            match packet.message {
                ServerMessage::PadData(report) if report.is_live() => {
                    record(&mut lock(shared).found, from, *report);
                }
                // A sender that ignores flag 0 gets a request for the slot it named.
                ServerMessage::PortInfo(meta) if meta.state == 2 => {
                    let known = lock(shared).found.iter().any(|found| {
                        found.host == from.ip().to_string() && found.port == from.port()
                    });
                    if !known {
                        let one = encode_pad_data_request(id, 1, meta.slot, [0; 6]);
                        sockets.send(from, &[&one]);
                    }
                }
                _ => {}
            }
        }
        thread::sleep(TICK);
    }
    lock(shared).blocked = !sent && !stop.load(Ordering::Relaxed);
}

fn record(found: &mut Vec<Found>, from: SocketAddr, report: PadReport) {
    let host = from.ip().to_string();
    let index = found
        .iter()
        .position(|found| found.host == host && found.port == from.port())
        .unwrap_or_else(|| {
            found.push(Found {
                host,
                port: from.port(),
                slots: [None; SLOTS_PER_SERVER],
                gyro: [false; SLOTS_PER_SERVER],
            });
            found.len() - 1
        });
    let slot = usize::from(report.meta.slot);
    let found = &mut found[index];
    found.gyro[slot] |= report.gyro.iter().any(|&rate| rate != 0.0);
    found.slots[slot] = Some(report);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        MSG_PAD_DATA, MSG_PORT_INFO, MSG_VERSION, PAD_BODY_BYTES, encode_server_packet,
    };

    fn body(slot: u8) -> [u8; PAD_BODY_BYTES] {
        let mut body = [0u8; PAD_BODY_BYTES];
        body[..12].copy_from_slice(&[slot, 2, 2, 0, 1, 2, 3, 4, 5, 6, 5, 1]);
        body[20..24].fill(128);
        body[60..64].copy_from_slice(&(-1.0f32).to_le_bytes());
        body[68..72].copy_from_slice(&0.25f32.to_le_bytes());
        body
    }

    /// A phone on wire slot 1. One kind answers everything, one only pad-data requests, one
    /// port info and by-slot requests.
    fn phone(answers: [bool; 3]) -> u16 {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let port = socket.local_addr().unwrap().port();
        thread::spawn(move || {
            let mut buffer = [0u8; 256];
            while let Ok((_, from)) = socket.recv_from(&mut buffer) {
                let kind = u32::from_le_bytes(buffer[16..20].try_into().unwrap());
                let reply = match kind {
                    MSG_VERSION if answers[0] => {
                        encode_server_packet(9, kind, &1001u16.to_le_bytes())
                    }
                    MSG_PORT_INFO if answers[0] || answers[2] => {
                        let mut info = [0u8; 12];
                        info[..11].copy_from_slice(&body(1)[..11]);
                        encode_server_packet(9, kind, &info)
                    }
                    MSG_PAD_DATA if buffer[20] == 0 && answers[1] || buffer[20] == 1 => {
                        encode_server_packet(9, kind, &body(1))
                    }
                    _ => continue,
                };
                let _ = socket.send_to(&reply, from);
            }
        });
        port
    }

    fn finish(scan: &Scan) -> Snapshot {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !scan.snapshot().finished && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        scan.snapshot()
    }

    #[test]
    fn finds_each_kind_of_phone_on_its_live_slot() {
        let phones = [
            phone([true, true, true]),
            phone([false, true, false]),
            phone([false, false, true]),
        ];
        let started = Instant::now();
        let scan = Scan::start(Plan {
            hosts: vec![Ipv4Addr::LOCALHOST],
            ports: phones.to_vec(),
            addresses: vec![("127.0.0.1".into(), phones[0])],
        });
        let result = finish(&scan);
        assert!(started.elapsed() < Duration::from_secs(3));
        assert!(result.finished && !result.blocked && result.error.is_none());
        let mut ports: Vec<u16> = result.found.iter().map(|found| found.port).collect();
        ports.sort_unstable();
        let mut wanted = phones.to_vec();
        wanted.sort_unstable();
        assert_eq!(ports, wanted);
        for found in &result.found {
            assert_eq!(found.live_slot(), Some(1));
            assert_eq!(found.mac(), [1, 2, 3, 4, 5, 6]);
            assert!(found.gyro[1]);
        }
    }

    #[test]
    fn asks_private_subnets_without_our_own_addresses() {
        let at = |ip: [u8; 4], prefix| Interface {
            ip: ip.into(),
            prefix,
        };
        let hosts = subnet_hosts(&[at([192, 168, 1, 5], 24)]);
        assert_eq!(hosts.len(), 253);
        assert!(!hosts.contains(&Ipv4Addr::new(192, 168, 1, 5)));
        assert!(!hosts.contains(&Ipv4Addr::new(192, 168, 1, 255)));
        // A /16 is cut to the /22 around us; two interfaces on one subnet count once.
        let hosts = subnet_hosts(&[at([10, 1, 7, 9], 16), at([10, 1, 7, 10], 16)]);
        assert_eq!(hosts.len(), 1022 - 2);
        assert_eq!(hosts[0], Ipv4Addr::new(10, 1, 4, 1));
        // Loopback, link-local, public and point-to-point addresses are left alone.
        assert!(
            subnet_hosts(&[
                at([127, 0, 0, 1], 8),
                at([169, 254, 1, 1], 16),
                at([8, 8, 8, 8], 24),
                at([10, 0, 0, 1], 32),
            ])
            .is_empty()
        );
    }

    #[test]
    fn a_bad_address_is_reported() {
        let scan = Scan::start(Plan {
            addresses: vec![(String::new(), 1)],
            ..Plan::default()
        });
        assert!(finish(&scan).error.is_some());
    }
}
