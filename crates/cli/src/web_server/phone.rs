//! Phone remotes (spec 06b): a second listener on the local network serves only the phone
//! controller page and a signalling mailbox over HTTPS. Game pages on the loopback site open a
//! room through the same mailbox, show its link as a QR code, and connect each phone directly
//! with a WebRTC data channel. Input never passes through this server once that channel is
//! open; the mailbox only carries the connection setup (and input as a slower fallback).
//!
//! The listener never serves the site, its titles or discs.

use super::Request;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::{self, BufRead, BufReader, Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::Path,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Rooms<'a> = std::sync::MutexGuard<'a, HashMap<String, Room>>;

pub const HOST_PREFIX: &str = "/__alchemii/phone/";
const PHONE_PREFIX: &str = "/__phone/";
const MAX_BODY: usize = 64 * 1024;
const MAX_ROOMS: usize = 16;
const MAX_PEERS: usize = 4;
const MAX_QUEUE: usize = 512;
const MAX_PHONE_CONNECTIONS: usize = 24;
const POLL: Duration = Duration::from_secs(20);
const PEER_IDLE: Duration = Duration::from_secs(45);
const ROOM_IDLE: Duration = Duration::from_secs(4 * 60 * 60);
const KEEP_ALIVE: Duration = Duration::from_secs(60);

const REMOTE_HTML: &str = include_str!("../../web/remote.html");
const REMOTE_JS: &str = include_str!("../../web/remote.mjs");
const LINK_JS: &str = include_str!("../../web/phone-link.mjs");
const BOOT_JS: &str = include_str!("../../web/remote-boot.js");

const PHONE_HEADERS: &str = concat!(
    "Cache-Control: no-store\r\n",
    "X-Content-Type-Options: nosniff\r\n",
    "Referrer-Policy: no-referrer\r\n",
    "Cross-Origin-Resource-Policy: same-origin\r\n",
    "Content-Security-Policy: default-src 'self'; script-src 'self'; ",
    "style-src 'self' 'unsafe-inline'; img-src 'self' data:; object-src 'none'; ",
    "base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n",
);

/// Shared state of the phone listener and the loopback routes that manage rooms.
pub struct Phone {
    /// The address phones reach: this machine's local network address and the phone port.
    pub address: SocketAddr,
    rooms: Mutex<HashMap<String, Room>>,
    changed: Condvar,
    active: AtomicUsize,
}

struct Room {
    host: String,
    join: String,
    inbox: VecDeque<String>,
    peers: BTreeMap<String, Peer>,
    touched: Instant,
    next_peer: u32,
}

struct Peer {
    token: String,
    inbox: VecDeque<String>,
    seen: Instant,
}

/// Starts the phone listener on `address` (or this machine's address on the local network)
/// and returns the shared state for the loopback routes.
pub fn start(address: Option<IpAddr>, port: u16, storage: &Path) -> Result<Arc<Phone>> {
    let ip = match address {
        Some(ip) => ip,
        None => local_address().ok_or(
            "could not find this machine's local network address for phone remotes; \
             pass --phone-address",
        )?,
    };
    if ip.is_unspecified() || ip.is_loopback() || ip.is_multicast() {
        return Err(format!("{ip} cannot serve phone remotes").into());
    }
    let listener = TcpListener::bind((ip, port))?;
    let address = listener.local_addr()?;
    let tls = Arc::new(tls_config(ip, storage)?);
    let phone = Arc::new(Phone {
        address,
        rooms: Mutex::new(HashMap::new()),
        changed: Condvar::new(),
        active: AtomicUsize::new(0),
    });
    let shared = phone.clone();
    std::thread::spawn(move || shared.listen(listener, tls));
    Ok(phone)
}

/// This machine's address on the local network: a private IPv4 address on a broadcast
/// interface that is up (Wi-Fi or Ethernet before virtual bridges), skipping loopback and
/// point-to-point tunnels such as VPNs, which often carry the default route.
fn local_address() -> Option<IpAddr> {
    let route = default_route_address();
    let mut candidates: Vec<(u8, bool, Ipv4Addr)> = interfaces::addresses()
        .into_iter()
        .filter(|(_, ip, broadcast)| *broadcast && ip.is_private())
        .map(|(name, ip, _)| {
            let physical = ["en", "eth", "wl"]
                .iter()
                .any(|prefix| name.starts_with(prefix));
            (u8::from(!physical), Some(IpAddr::V4(ip)) != route, ip)
        })
        .collect();
    candidates.sort();
    match candidates.first() {
        Some(&(_, _, ip)) => Some(IpAddr::V4(ip)),
        None => route,
    }
}

/// The address the default route leaves from. Connecting a UDP socket sends nothing.
fn default_route_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

/// Peers on the local network: private, link-local, carrier-grade NAT (also used by overlay
/// networks) and unique-local IPv6 ranges. Others are refused (spec 06b section 5.3).
fn nearby(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_private() || ip.is_link_local() || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return nearby(IpAddr::V4(v4));
            }
            let first = ip.segments()[0];
            first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80
        }
    }
}

/// A self-signed certificate for the phone address, kept beside the library storage so a
/// phone's one-time exception survives restarts. Regenerated when the address changes.
fn tls_config(ip: IpAddr, storage: &Path) -> Result<rustls::ServerConfig> {
    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    let directory = storage.join("phone");
    let cert_path = directory.join("certificate.der");
    let key_path = directory.join("key.pk8");
    let address_path = directory.join("address.txt");
    let stored = std::fs::read_to_string(&address_path).ok();
    let (cert, key) = match (
        stored.as_deref() == Some(&ip.to_string()),
        std::fs::read(&cert_path),
        std::fs::read(&key_path),
    ) {
        (true, Ok(cert), Ok(key)) => (cert, key),
        _ => {
            let (cert, key) = certificate::self_signed(ip, std::time::SystemTime::now())?;
            std::fs::create_dir_all(&directory)?;
            write_private(&key_path, &key)?;
            std::fs::write(&cert_path, &cert)?;
            std::fs::write(&address_path, ip.to_string())?;
            (cert, key)
        }
    };
    let key = PrivateKeyDer::from(PrivatePkcs8KeyDer::from(key));
    // Post-quantum key exchange needs the aws-lc-rs provider, which a phone link on the local
    // network does not justify.
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert)], key)?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// A minimal X.509 v3 certificate: ECDSA P-256, signed by its own key, with the phone address
/// as its only subject alternative name.
mod certificate {
    use ring::{
        rand::SystemRandom,
        signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair},
    };
    use std::{net::IpAddr, time::SystemTime};

    const ECDSA_WITH_SHA256: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
    const EC_PUBLIC_KEY: &[u8] = &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    const PRIME256V1: &[u8] = &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    const COMMON_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x04, 0x03];
    const SUBJECT_ALT_NAME: &[u8] = &[0x06, 0x03, 0x55, 0x1d, 0x11];
    const DAY: u64 = 24 * 60 * 60;

    /// Returns the certificate and its PKCS#8 key, both DER.
    pub fn self_signed(
        ip: IpAddr,
        now: SystemTime,
    ) -> Result<(Vec<u8>, Vec<u8>), Box<dyn std::error::Error>> {
        let random = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random)
            .map_err(|_| "could not make the phone certificate key")?;
        let key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref(), &random)
                .map_err(|_| "could not load the phone certificate key")?;
        let mut serial = [0u8; 16];
        ring::rand::SecureRandom::fill(&random, &mut serial)
            .map_err(|_| "no system random source")?;
        // Positive and minimally encoded.
        serial[0] = (serial[0] & 0x7f) | 0x40;
        let seconds = now
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_err(|_| "system clock before 1970")?
            .as_secs();
        let name = sequence(&[&der(
            0x31,
            &sequence(&[COMMON_NAME, &der(0x0c, b"Alchemii phone remote")]),
        )]);
        let address = match ip {
            IpAddr::V4(ip) => ip.octets().to_vec(),
            IpAddr::V6(ip) => ip.octets().to_vec(),
        };
        let alt_names = sequence(&[&der(0x87, &address)]);
        let extensions = der(
            0xa3,
            &sequence(&[&sequence(&[SUBJECT_ALT_NAME, &der(0x04, &alt_names)])]),
        );
        let mut public_key = vec![0];
        public_key.extend_from_slice(key.public_key().as_ref());
        let algorithm = sequence(&[ECDSA_WITH_SHA256]);
        let tbs = sequence(&[
            &[0xa0, 0x03, 0x02, 0x01, 0x02],
            &der(0x02, &serial),
            &algorithm,
            &name,
            &sequence(&[
                &der(0x17, utc_time(seconds - DAY).as_bytes()),
                &der(0x17, utc_time(seconds + 397 * DAY).as_bytes()),
            ]),
            &name,
            &sequence(&[
                &sequence(&[EC_PUBLIC_KEY, PRIME256V1]),
                &der(0x03, &public_key),
            ]),
            &extensions,
        ]);
        let signature = key
            .sign(&random, &tbs)
            .map_err(|_| "could not sign the phone certificate")?;
        let mut bits = vec![0];
        bits.extend_from_slice(signature.as_ref());
        let cert = sequence(&[&tbs, &algorithm, &der(0x03, &bits)]);
        Ok((cert, pkcs8.as_ref().to_vec()))
    }

    fn der(tag: u8, content: &[u8]) -> Vec<u8> {
        let length = content.len();
        let mut out = vec![tag];
        match length {
            0..0x80 => out.push(length as u8),
            0x80..0x100 => out.extend([0x81, length as u8]),
            _ => out.extend([0x82, (length >> 8) as u8, length as u8]),
        }
        out.extend_from_slice(content);
        out
    }

    fn sequence(parts: &[&[u8]]) -> Vec<u8> {
        der(0x30, &parts.concat())
    }

    /// `YYMMDDHHMMSSZ` for a time in 1950-2049.
    fn utc_time(seconds: u64) -> String {
        let days = (seconds / DAY) as i64 + 719_468;
        let era = days.div_euclid(146_097);
        let day_of_era = days - era * 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let shifted = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * shifted + 2) / 5 + 1;
        let month = if shifted < 10 {
            shifted + 3
        } else {
            shifted - 9
        };
        let year = year_of_era + era * 400 + i64::from(month <= 2);
        let time = seconds % DAY;
        format!(
            "{:02}{month:02}{day:02}{:02}{:02}{:02}Z",
            year % 100,
            time / 3600,
            time / 60 % 60,
            time % 60
        )
    }

    #[cfg(test)]
    #[test]
    fn dates_are_utc_times() {
        assert_eq!(utc_time(0), "700101000000Z");
        assert_eq!(utc_time(1_798_761_599), "261231235959Z");
        assert_eq!(utc_time(951_782_400), "000229000000Z");
    }
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(bytes)
}

fn random_token() -> String {
    let mut bytes = [0u8; 16];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut bytes)
        .expect("the system random source works once the listener has its certificate");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn json_string(value: &str) -> String {
    serde_json::Value::from(value).to_string()
}

/// A JSON reply body and status.
pub struct Reply {
    pub status: &'static str,
    pub body: String,
}

impl Reply {
    fn ok(body: String) -> Self {
        Self {
            status: "200 OK",
            body,
        }
    }

    fn error(status: &'static str, message: &str) -> Self {
        Self {
            status,
            body: format!("{{\"error\":{}}}", json_string(message)),
        }
    }
}

impl Phone {
    fn url(&self, room: &str, join: &str) -> String {
        let host = match self.address.ip() {
            IpAddr::V6(ip) => format!("[{ip}]"),
            ip => ip.to_string(),
        };
        format!("https://{host}:{}/#{room}.{join}", self.address.port())
    }

    fn authority(&self) -> String {
        match self.address {
            SocketAddr::V6(address) => format!("[{}]:{}", address.ip(), address.port()),
            address => address.to_string(),
        }
    }

    /// Drops idle phones (telling their room's host) and idle rooms.
    fn prune(&self, rooms: &mut HashMap<String, Room>) {
        let now = Instant::now();
        rooms.retain(|_, room| now.duration_since(room.touched) < ROOM_IDLE);
        for room in rooms.values_mut() {
            let gone: Vec<String> = room
                .peers
                .iter()
                .filter(|(_, peer)| now.duration_since(peer.seen) >= PEER_IDLE)
                .map(|(id, _)| id.clone())
                .collect();
            for id in gone {
                room.peers.remove(&id);
                push(&mut room.inbox, message(&id, "{\"t\":\"leave\"}"));
            }
        }
    }

    // Loopback routes for game pages (the caller has checked origin and headers).

    pub fn host_request(
        &self,
        method: &str,
        path: &str,
        request: &Request<'_>,
        body: &[u8],
    ) -> Reply {
        let route = &path[HOST_PREFIX.len()..];
        let body = std::str::from_utf8(body).unwrap_or("");
        match (method, route) {
            ("POST", "room") => self.open_room(body),
            ("POST", "send") => {
                let Some(mut rooms) = self.host_room(request) else {
                    return Reply::error("403 Forbidden", "unknown room");
                };
                let Ok(serde_json::Value::Object(mut fields)) = serde_json::from_str(body) else {
                    return Reply::error("400 Bad Request", "message must be a JSON object");
                };
                let to = fields
                    .remove("to")
                    .and_then(|to| to.as_str().map(str::to_owned));
                let data = fields.remove("data").unwrap_or(serde_json::Value::Null);
                let room = rooms
                    .1
                    .get_mut(&rooms.0)
                    .expect("host_room found this room under the lock");
                let Some(peer) = to.and_then(|to| room.peers.get_mut(&to)) else {
                    return Reply::error("404 Not Found", "unknown phone");
                };
                push(&mut peer.inbox, message("host", &data.to_string()));
                drop(rooms);
                self.changed.notify_all();
                Reply::ok("{}".into())
            }
            ("GET", "recv") => {
                let Some((id, mut rooms)) = self.host_room(request) else {
                    return Reply::error("403 Forbidden", "unknown room");
                };
                self.prune(&mut rooms);
                self.wait(rooms, |rooms| {
                    rooms.get_mut(&id).map(|room| &mut room.inbox)
                })
            }
            _ => Reply::error("404 Not Found", "unknown phone route"),
        }
    }

    fn host_room<'a>(&'a self, request: &Request<'_>) -> Option<(String, Rooms<'a>)> {
        let id = request.single("Alchemii-Room").ok().flatten()?;
        let secret = request.single("Alchemii-Token").ok().flatten()?;
        let mut rooms = self.rooms.lock().expect("phone rooms lock");
        let room = rooms.get_mut(id).filter(|room| same(&room.host, secret))?;
        room.touched = Instant::now();
        Some((id.to_owned(), rooms))
    }

    /// Opens a room, or resumes one whose host credentials the page kept across a reload or
    /// a move between the library and a title.
    fn open_room(&self, body: &str) -> Reply {
        let wanted: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        let field = |name| wanted.get(name).and_then(|value| value.as_str());
        let mut rooms = self.rooms.lock().expect("phone rooms lock");
        self.prune(&mut rooms);
        let resumed = match (field("room"), field("host")) {
            (Some(id), Some(host)) => rooms
                .get(id)
                .filter(|room| same(&room.host, host))
                .map(|_| id.to_owned()),
            _ => None,
        };
        let id = match resumed {
            Some(id) => id,
            None => {
                if rooms.len() >= MAX_ROOMS {
                    let oldest = rooms
                        .iter()
                        .min_by_key(|(_, room)| room.touched)
                        .map(|(id, _)| id.clone());
                    if let Some(oldest) = oldest {
                        rooms.remove(&oldest);
                    }
                }
                let id = random_token();
                rooms.insert(
                    id.clone(),
                    Room {
                        host: random_token(),
                        join: random_token(),
                        inbox: VecDeque::new(),
                        peers: BTreeMap::new(),
                        touched: Instant::now(),
                        next_peer: 1,
                    },
                );
                id
            }
        };
        let room = rooms
            .get_mut(&id)
            .expect("the room was found or made above under the lock");
        room.touched = Instant::now();
        // Messages for an earlier page are stale; the new page offers to every phone again.
        room.inbox.clear();
        let url = self.url(&id, &room.join);
        let qr = qrcode::QrCode::with_error_correction_level(url.as_bytes(), qrcode::EcLevel::M)
            .map(|code| {
                code.render::<qrcode::render::svg::Color>()
                    .min_dimensions(240, 240)
                    .quiet_zone(true)
                    .build()
            })
            .unwrap_or_default();
        let peers: Vec<String> = room.peers.keys().map(|id| json_string(id)).collect();
        Reply::ok(format!(
            "{{\"room\":{},\"host\":{},\"url\":{},\"address\":{},\"qr\":{},\"peers\":[{}]}}",
            json_string(&id),
            json_string(&room.host),
            json_string(&url),
            json_string(&self.address.ip().to_string()),
            json_string(&qr),
            peers.join(",")
        ))
    }

    /// Waits up to the poll time for messages in the queue `select` picks, then takes them all.
    fn wait(
        &self,
        mut rooms: Rooms<'_>,
        mut select: impl FnMut(&mut HashMap<String, Room>) -> Option<&mut VecDeque<String>>,
    ) -> Reply {
        let deadline = Instant::now() + POLL;
        loop {
            let Some(queue) = select(&mut rooms) else {
                return Reply::error("410 Gone", "room or phone closed");
            };
            if !queue.is_empty() {
                let messages: Vec<String> = queue.drain(..).collect();
                return Reply::ok(format!("[{}]", messages.join(",")));
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Reply::ok("[]".into());
            };
            rooms = self
                .changed
                .wait_timeout(rooms, remaining)
                .expect("phone rooms lock")
                .0;
        }
    }

    // Phone listener.

    fn listen(self: Arc<Self>, listener: TcpListener, tls: Arc<rustls::ServerConfig>) {
        loop {
            let Ok((stream, peer)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            };
            if !nearby(peer.ip()) {
                eprintln!("Phone remote: refused a connection from outside the local network");
                continue;
            }
            if self.active.fetch_add(1, Ordering::Relaxed) >= MAX_PHONE_CONNECTIONS {
                self.active.fetch_sub(1, Ordering::Relaxed);
                continue;
            }
            let phone = self.clone();
            let tls = tls.clone();
            let spawned = std::thread::Builder::new().spawn(move || {
                let _ = phone.connection(stream, tls);
                phone.active.fetch_sub(1, Ordering::Relaxed);
            });
            if spawned.is_err() {
                self.active.fetch_sub(1, Ordering::Relaxed);
            }
        }
    }

    fn connection(&self, stream: TcpStream, tls: Arc<rustls::ServerConfig>) -> Result<()> {
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(KEEP_ALIVE))?;
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let connection = rustls::ServerConnection::new(tls)?;
        let mut stream = BufReader::new(rustls::StreamOwned::new(connection, stream));
        loop {
            let Some(head) = read_head(&mut stream)? else {
                return Ok(());
            };
            let request = Request::parse(&head);
            let length = request
                .single("Content-Length")
                .ok()
                .flatten()
                .map_or(Some(0), |value| value.parse::<usize>().ok());
            let (valid, length) = match length {
                Some(length) if length <= MAX_BODY && request.valid => (true, length),
                _ => (false, 0),
            };
            let mut body = vec![0; length];
            stream.read_exact(&mut body)?;
            let reply = if valid {
                self.phone_request(&request, &body)
            } else {
                Some(Static::Reply(Reply::error(
                    "400 Bad Request",
                    "invalid request",
                )))
            };
            let stream = stream.get_mut();
            match reply {
                Some(Static::Asset(mime, text)) => write_response(
                    stream,
                    "200 OK",
                    mime,
                    text.as_bytes(),
                    request.method == "HEAD",
                )?,
                Some(Static::Reply(reply)) => write_response(
                    stream,
                    reply.status,
                    "application/json",
                    reply.body.as_bytes(),
                    false,
                )?,
                None => write_response(
                    stream,
                    "404 Not Found",
                    "text/plain; charset=utf-8",
                    b"",
                    false,
                )?,
            }
            stream.flush()?;
            if !valid {
                return Ok(());
            }
        }
    }

    fn phone_request(&self, request: &Request<'_>, body: &[u8]) -> Option<Static> {
        let authority = self.authority();
        if !request.target.starts_with('/')
            || !request.target.bytes().all(|byte| byte.is_ascii_graphic())
            || request.single("Host") != Ok(Some(authority.as_str()))
        {
            return Some(Static::Reply(Reply::error(
                "400 Bad Request",
                "invalid Host",
            )));
        }
        let path = request.target.split('?').next().unwrap_or("");
        if let Some(route) = path.strip_prefix(PHONE_PREFIX) {
            let origin = format!("https://{authority}");
            let same_origin = request.single("Alchemii-Phone") == Ok(Some("1"))
                && matches!(
                    request.single("Sec-Fetch-Site"),
                    Ok(None | Some("same-origin"))
                )
                && match request.single("Origin") {
                    Ok(None) => true,
                    Ok(Some(value)) => value == origin,
                    Err(()) => false,
                };
            if !same_origin {
                return Some(Static::Reply(Reply::error(
                    "403 Forbidden",
                    "cross-origin request",
                )));
            }
            let body = std::str::from_utf8(body).unwrap_or("");
            return Some(Static::Reply(match (request.method, route) {
                ("POST", "join") => self.join(body),
                ("POST", "send") => self.phone_send(request, body),
                ("GET", "recv") => self.phone_recv(request),
                _ => Reply::error("404 Not Found", "unknown phone route"),
            }));
        }
        if !matches!(request.method, "GET" | "HEAD") {
            return None;
        }
        match path {
            "/" | "/index.html" => Some(Static::Asset("text/html; charset=utf-8", REMOTE_HTML)),
            "/remote.mjs" => Some(Static::Asset("text/javascript; charset=utf-8", REMOTE_JS)),
            "/phone-link.mjs" => Some(Static::Asset("text/javascript; charset=utf-8", LINK_JS)),
            "/remote-boot.js" => Some(Static::Asset("text/javascript; charset=utf-8", BOOT_JS)),
            _ => None,
        }
    }

    fn join(&self, body: &str) -> Reply {
        let wanted: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
        let field = |name| wanted.get(name).and_then(|value| value.as_str());
        let (Some(id), Some(join)) = (field("room"), field("join")) else {
            return Reply::error("400 Bad Request", "missing room");
        };
        let mut rooms = self.rooms.lock().expect("phone rooms lock");
        self.prune(&mut rooms);
        let Some(room) = rooms.get_mut(id).filter(|room| same(&room.join, join)) else {
            return Reply::error(
                "404 Not Found",
                "This link has expired. Scan the code on the game screen again.",
            );
        };
        let resumed = match (field("peer"), field("token")) {
            (Some(peer), Some(secret)) => room
                .peers
                .get(peer)
                .is_some_and(|known| same(&known.token, secret))
                .then(|| peer.to_owned()),
            _ => None,
        };
        let peer = match resumed {
            Some(peer) => peer,
            None => {
                if room.peers.len() >= MAX_PEERS {
                    return Reply::error("409 Conflict", "Four phones are already connected.");
                }
                let peer = format!("p{}", room.next_peer);
                room.next_peer += 1;
                room.peers.insert(
                    peer.clone(),
                    Peer {
                        token: random_token(),
                        inbox: VecDeque::new(),
                        seen: Instant::now(),
                    },
                );
                peer
            }
        };
        let name = field("name")
            .unwrap_or("Phone")
            .chars()
            .take(40)
            .collect::<String>();
        let known = room
            .peers
            .get_mut(&peer)
            .expect("the phone was found or added above");
        known.seen = Instant::now();
        known.inbox.clear();
        let secret = known.token.clone();
        push(
            &mut room.inbox,
            message(
                &peer,
                &format!("{{\"t\":\"join\",\"name\":{}}}", json_string(&name)),
            ),
        );
        drop(rooms);
        self.changed.notify_all();
        Reply::ok(format!(
            "{{\"peer\":{},\"token\":{}}}",
            json_string(&peer),
            json_string(&secret)
        ))
    }

    fn phone_peer<'a>(&'a self, request: &Request<'_>) -> Option<(String, String, Rooms<'a>)> {
        let id = request.single("Alchemii-Room").ok().flatten()?;
        let peer = request.single("Alchemii-Peer").ok().flatten()?;
        let secret = request.single("Alchemii-Token").ok().flatten()?;
        let mut rooms = self.rooms.lock().expect("phone rooms lock");
        let known = rooms
            .get_mut(id)?
            .peers
            .get_mut(peer)
            .filter(|known| same(&known.token, secret))?;
        known.seen = Instant::now();
        Some((id.to_owned(), peer.to_owned(), rooms))
    }

    fn phone_send(&self, request: &Request<'_>, body: &str) -> Reply {
        let Some((id, peer, mut rooms)) = self.phone_peer(request) else {
            return Reply::error("410 Gone", "room or phone closed");
        };
        let Ok(data @ serde_json::Value::Object(_)) = serde_json::from_str(body) else {
            return Reply::error("400 Bad Request", "message must be a JSON object");
        };
        let room = rooms
            .get_mut(&id)
            .expect("phone_peer found this room under the lock");
        push(&mut room.inbox, message(&peer, &data.to_string()));
        drop(rooms);
        self.changed.notify_all();
        Reply::ok("{}".into())
    }

    fn phone_recv(&self, request: &Request<'_>) -> Reply {
        let Some((id, peer, rooms)) = self.phone_peer(request) else {
            return Reply::error("410 Gone", "room or phone closed");
        };
        self.wait(rooms, |rooms| {
            let known = rooms.get_mut(&id)?.peers.get_mut(&peer)?;
            known.seen = Instant::now();
            Some(&mut known.inbox)
        })
    }
}

enum Static {
    Asset(&'static str, &'static str),
    Reply(Reply),
}

fn message(from: &str, data: &str) -> String {
    format!("{{\"from\":{},\"data\":{data}}}", json_string(from))
}

fn push(queue: &mut VecDeque<String>, message: String) {
    if queue.len() >= MAX_QUEUE {
        queue.pop_front();
    }
    queue.push_back(message);
}

/// Reads one request head, or `None` when the client closed the connection between requests.
fn read_head(stream: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut head = Vec::new();
    loop {
        let start = head.len();
        let read = Read::take(&mut *stream, super::MAX_LINE as u64).read_until(b'\n', &mut head)?;
        if read == 0 {
            return if head.is_empty() {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        if head.len() > super::MAX_HEADER_BYTES || !head.ends_with(b"\n") {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if &head[start..] == b"\r\n" {
            if start == 0 {
                head.clear();
                continue;
            }
            return Ok(Some(String::from_utf8_lossy(&head).into_owned()));
        }
    }
}

fn write_response(
    stream: &mut impl Write,
    status: &str,
    mime: &str,
    body: &[u8],
    head_only: bool,
) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\n{PHONE_HEADERS}Connection: keep-alive\r\nContent-Type: {mime}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    if !head_only {
        stream.write_all(body)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_nearby_peers_are_accepted() {
        for ip in [
            "192.168.1.20",
            "10.0.0.3",
            "172.20.1.1",
            "169.254.3.4",
            "100.101.2.3",
            "fe80::1",
            "fd00::5",
        ] {
            assert!(nearby(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "8.8.8.8",
            "100.128.0.1",
            "127.0.0.1",
            "2001:db8::1",
            "::ffff:8.8.8.8",
        ] {
            assert!(!nearby(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn rooms_pair_phones_and_relay_messages() {
        let phone = Phone {
            address: "192.168.1.20:8001".parse().unwrap(),
            rooms: Mutex::new(HashMap::new()),
            changed: Condvar::new(),
            active: AtomicUsize::new(0),
        };
        let room: serde_json::Value = serde_json::from_str(&phone.open_room("{}").body).unwrap();
        let url = room["url"].as_str().unwrap();
        let (id, join) = url.split_once('#').unwrap().1.split_once('.').unwrap();
        assert_eq!(id, room["room"].as_str().unwrap());
        assert!(room["qr"].as_str().unwrap().starts_with("<?xml"));

        assert_eq!(
            phone
                .join(&format!("{{\"room\":\"{id}\",\"join\":\"wrong\"}}"))
                .status,
            "404 Not Found"
        );
        let joined: serde_json::Value = serde_json::from_str(
            &phone
                .join(&format!(
                    "{{\"room\":\"{id}\",\"join\":\"{join}\",\"name\":\"Pixel\"}}"
                ))
                .body,
        )
        .unwrap();
        let peer = joined["peer"].as_str().unwrap();
        let inbox: Vec<String> = phone.rooms.lock().unwrap()[id]
            .inbox
            .iter()
            .cloned()
            .collect();
        assert_eq!(
            inbox,
            [format!(
                "{{\"from\":\"{peer}\",\"data\":{{\"t\":\"join\",\"name\":\"Pixel\"}}}}"
            )]
        );

        // Resuming with the host credentials keeps the phone and lists it.
        let resumed: serde_json::Value = serde_json::from_str(
            &phone
                .open_room(&format!(
                    "{{\"room\":\"{id}\",\"host\":\"{}\"}}",
                    room["host"].as_str().unwrap()
                ))
                .body,
        )
        .unwrap();
        assert_eq!(resumed["room"], room["room"]);
        assert_eq!(resumed["peers"], serde_json::json!([peer]));
        // Wrong credentials open a different room.
        let other: serde_json::Value = serde_json::from_str(
            &phone
                .open_room(&format!("{{\"room\":\"{id}\",\"host\":\"x\"}}"))
                .body,
        )
        .unwrap();
        assert_ne!(other["room"], room["room"]);
    }
}

/// Interface addresses from the operating system (the only `unsafe` in the CLI, spec 08 §2).
#[allow(unsafe_code)]
mod interfaces {
    use std::net::Ipv4Addr;

    /// IPv4 interface addresses with their interface name and whether the interface is up, running
    /// and broadcast-capable (not loopback or point-to-point).
    #[cfg(unix)]
    pub fn addresses() -> Vec<(String, Ipv4Addr, bool)> {
        let mut list = std::ptr::null_mut();
        // SAFETY: getifaddrs fills `list` with a linked list that freeifaddrs releases below.
        if unsafe { libc::getifaddrs(&mut list) } != 0 {
            return Vec::new();
        }
        let mut found = Vec::new();
        let mut cursor = list;
        while !cursor.is_null() {
            // SAFETY: `cursor` is a live node of the list from getifaddrs.
            let entry = unsafe { &*cursor };
            let family = if entry.ifa_addr.is_null() {
                None
            } else {
                // SAFETY: a non-null ifa_addr points to a socket address that lives as long as
                // the list; every socket address starts with its family.
                Some(i32::from(unsafe { (*entry.ifa_addr).sa_family }))
            };
            if family == Some(libc::AF_INET) {
                // SAFETY: an AF_INET address is a sockaddr_in, alive until freeifaddrs.
                let address = unsafe { &*entry.ifa_addr.cast::<libc::sockaddr_in>() };
                // SAFETY: ifa_name is a NUL-terminated C string, alive until freeifaddrs.
                let name = unsafe { std::ffi::CStr::from_ptr(entry.ifa_name) };
                let flags = entry.ifa_flags as i32;
                let wanted = libc::IFF_UP | libc::IFF_RUNNING | libc::IFF_BROADCAST;
                let broadcast = flags & wanted == wanted
                    && flags & (libc::IFF_LOOPBACK | libc::IFF_POINTOPOINT) == 0;
                found.push((
                    name.to_string_lossy().into_owned(),
                    Ipv4Addr::from(u32::from_be(address.sin_addr.s_addr)),
                    broadcast,
                ));
            }
            cursor = entry.ifa_next;
        }
        // SAFETY: `list` came from getifaddrs and is released once.
        unsafe { libc::freeifaddrs(list) };
        found
    }

    #[cfg(not(unix))]
    pub fn addresses() -> Vec<(String, Ipv4Addr, bool)> {
        Vec::new()
    }
}
