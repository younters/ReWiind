//! Loopback HTTP server for web builds (spec 06).
mod dsu;
mod images;
#[cfg(feature = "phone")]
mod phone;
mod site;

use crate::web::{FILES, SITE_FILES};
use images::Image;
use site::Site;
use std::{
    collections::HashMap,
    io::{self, Read, Write},
    net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const MAX_CONNECTIONS: usize = 32;
const MAX_LINE: usize = 8192;
const MAX_HEADERS: usize = 64;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const HEADER_TIMEOUT: Duration = Duration::from_secs(5);
const DISC_PREFIX: &str = "/__alchemii/disc/";
const RESPONSE_HEADERS: &str = concat!(
    "Connection: close\r\n",
    "Cross-Origin-Opener-Policy: same-origin\r\n",
    "Cross-Origin-Embedder-Policy: require-corp\r\n",
    "Cross-Origin-Resource-Policy: same-origin\r\n",
    "X-Content-Type-Options: nosniff\r\n",
    "Content-Security-Policy: default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; ",
    "style-src 'self' 'unsafe-inline'; img-src 'self' blob: data:; object-src 'none'; ",
    "base-uri 'none'; form-action 'none'; frame-ancestors 'self'\r\n",
);

/// Phone remotes for `alchemii serve --phone` (spec 06b).
#[derive(Default)]
pub struct PhoneOptions {
    pub address: Option<std::net::IpAddr>,
    pub port: Option<u16>,
}

pub fn serve(
    root: &Path,
    port: u16,
    storage: Option<&Path>,
    overrides: &[PathBuf],
    phone: Option<PhoneOptions>,
) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
    let port = listener.local_addr()?.port();
    let ipv6 = TcpListener::bind((Ipv6Addr::LOCALHOST, port)).ok();
    let site = Site::open(root)?;
    let images = images::resolve(&site, storage, overrides);
    #[cfg(feature = "phone")]
    let phone = match phone {
        Some(options) => {
            let storage = match storage {
                Some(path) => path.to_owned(),
                None => alchemii_runtime::desktop::default_storage_path()?,
            };
            Some(phone::start(
                options.address,
                options.port.unwrap_or(port.saturating_add(1)),
                &storage,
            )?)
        }
        None => None,
    };
    #[cfg(not(feature = "phone"))]
    if phone.is_some() {
        return Err("this alchemii was built without the phone feature".into());
    }
    let server = Arc::new(Server {
        site,
        images: RwLock::new(images.into_iter().map(|(k, v)| (k, Arc::new(v))).collect()),
        storage: storage.map(Path::to_owned),
        overrides: overrides.to_vec(),
        rescanned: Mutex::new(None),
        dsu: dsu::Relay::new(),
        #[cfg(feature = "phone")]
        phone,
        port,
        active: AtomicUsize::new(0),
        refusals: Mutex::new(Refusals {
            since: Instant::now(),
            count: 0,
        }),
    });
    println!("http://localhost:{port}/");
    #[cfg(feature = "phone")]
    if let Some(phone) = &server.phone {
        println!(
            "Phone remotes: on, at https://{} for phones on this network. Open a title page and scan its QR code.",
            phone.address
        );
    }
    io::stdout().flush()?;
    if let Some(ipv6) = ipv6 {
        let server = server.clone();
        std::thread::spawn(move || server.listen(ipv6));
    }
    server.listen(listener);
    Ok(())
}

fn valid_key(key: &str) -> bool {
    key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit())
}

struct Server {
    site: Site,
    /// The verified disc images by title key; titles built into the site while it serves are
    /// found by [`Server::image`]'s rescan.
    images: RwLock<HashMap<String, Arc<Image>>>,
    storage: Option<PathBuf>,
    overrides: Vec<PathBuf>,
    rescanned: Mutex<Option<Instant>>,
    dsu: dsu::Relay,
    #[cfg(feature = "phone")]
    phone: Option<Arc<phone::Phone>>,
    port: u16,
    active: AtomicUsize,
    refusals: Mutex<Refusals>,
}

struct Connection(Arc<Server>);
impl Drop for Connection {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Refusals {
    since: Instant,
    count: u64,
}

impl Server {
    /// The image for `key`; a key it doesn't know yet (a title built into the site after the
    /// server started) rescans the catalog and library, at most every few seconds.
    fn image(&self, key: &str) -> Option<Arc<Image>> {
        let known = |images: &RwLock<HashMap<String, Arc<Image>>>| {
            images
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(key)
                .cloned()
        };
        if let Some(image) = known(&self.images) {
            return Some(image);
        }
        {
            let mut rescanned = self
                .rescanned
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if rescanned.is_some_and(|at| at.elapsed() < Duration::from_secs(3)) {
                return None;
            }
            *rescanned = Some(Instant::now());
        }
        let found = images::resolve(&self.site, self.storage.as_deref(), &self.overrides);
        let mut images = self
            .images
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (title, image) in found {
            images.entry(title).or_insert_with(|| Arc::new(image));
        }
        images.get(key).cloned()
    }

    fn listen(self: &Arc<Self>, listener: TcpListener) {
        let mut last_accept_log = None;
        loop {
            let (mut stream, peer) = accept_connection(|| listener.accept(), &mut last_accept_log);
            if !peer.ip().is_loopback() {
                self.log("non-loopback peer", "", "");
                continue;
            }
            let active = self.active.fetch_add(1, Ordering::Relaxed);
            let connection = Connection(self.clone());
            if active >= MAX_CONNECTIONS {
                self.log("connection limit", "", "");
                continue;
            }
            if std::thread::Builder::new()
                .spawn(move || {
                    let _ = connection.0.respond(&mut stream);
                    drop(connection);
                })
                .is_err()
            {
                self.log("could not start connection worker", "", "");
            }
        }
    }

    fn log(&self, reason: &str, target: &str, host: &str) {
        let escaped = |value: &str| -> String {
            value
                .chars()
                .take(80)
                .flat_map(char::escape_default)
                .collect()
        };
        let mut log = self.refusals.lock().expect("refusal log lock");
        const BURST: u64 = 32;
        if log.since.elapsed() >= Duration::from_secs(2) {
            if log.count > BURST {
                eprintln!("HTTP refusals suppressed: {}", log.count - BURST);
            }
            log.since = Instant::now();
            log.count = 0;
        }
        log.count = log.count.saturating_add(1);
        if log.count <= BURST {
            eprintln!(
                "HTTP refusal: {reason}; target=\"{}\" host=\"{}\"",
                escaped(target),
                escaped(host)
            );
        }
    }

    fn respond(&self, stream: &mut TcpStream) -> io::Result<()> {
        stream.set_write_timeout(Some(Duration::from_secs(10)))?;
        let mut bytes = Vec::new();
        let mut rest = Vec::new();
        let header_result = read_headers(stream, &mut bytes, &mut rest);
        if bytes.is_empty() && matches!(header_result, Ok(false)) {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&bytes);
        let request = Request::parse(&text);
        let target = request.target;
        let host = request.values("Host").next().unwrap_or("");
        let refuse = |stream: &mut TcpStream, status, reason, extra: &str| {
            self.log(reason, target, host);
            empty(stream, status, extra)
        };
        if !matches!(header_result, Ok(true))
            || !request.valid
            || !target.starts_with('/')
            || !target.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return refuse(
                stream,
                "400 Bad Request",
                "invalid request target or headers",
                "",
            );
        }
        let Some(authority) = request
            .single("Host")
            .ok()
            .flatten()
            .and_then(|value| Authority::parse(value, self.port))
        else {
            return refuse(stream, "400 Bad Request", "invalid Host", "");
        };
        let path = target.split('?').next().unwrap_or(target);
        if let Some(route) = path.strip_prefix(dsu::HOST_PREFIX) {
            let (method, allow) = match route {
                "connect" => ("POST", "Allow: POST\r\n"),
                "status" | "stream" => ("GET", "Allow: GET\r\n"),
                _ => return empty(stream, "404 Not Found", ""),
            };
            if !request.same_origin("Alchemii-Phone", authority, self.port) {
                return refuse(stream, "403 Forbidden", "DSU access headers", "");
            }
            if request.method != method {
                return empty(stream, "405 Method Not Allowed", allow);
            }
            if route == "stream" {
                return self.dsu.stream(stream);
            }
            let reply = if route == "connect" {
                let Some(body) = read_body(stream, &request, rest) else {
                    return refuse(stream, "400 Bad Request", "DSU request body", "");
                };
                self.dsu.connect(&body)
            } else {
                Ok(self.dsu.status())
            };
            let (status, body) = match reply {
                Ok(status) => ("200 OK", status),
                Err(error) => ("400 Bad Request", serde_json::json!({ "error": error })),
            };
            return json_response(stream, status, &body.to_string());
        }
        #[cfg(feature = "phone")]
        if let Some(phone) = &self.phone
            && path.starts_with(phone::HOST_PREFIX)
        {
            if !request.same_origin("Alchemii-Phone", authority, self.port) {
                return refuse(stream, "403 Forbidden", "phone access headers", "");
            }
            let Some(body) = read_body(stream, &request, rest) else {
                return refuse(stream, "400 Bad Request", "phone request body", "");
            };
            let reply = phone.host_request(request.method, path, &request, &body);
            return json_response(stream, reply.status, &reply.body);
        }
        if path == "/__alchemii" || path.starts_with("/__alchemii/") {
            if !request.same_origin("Alchemii-Disc", authority, self.port) {
                return refuse(stream, "403 Forbidden", "disc access headers", "");
            }
            let image = target
                .strip_prefix(DISC_PREFIX)
                .filter(|key| valid_key(key))
                .and_then(|key| Some((key, self.image(key)?)))
                .filter(|(key, image)| {
                    if !self.site.trusted() {
                        return false;
                    }
                    let registered = self.site.catalog().is_ok_and(|titles| {
                        titles
                            .iter()
                            .any(|title| title.key == *key && title.disc_title())
                    });
                    if !registered
                        || !self
                            .site
                            .identity(key)
                            .is_ok_and(|identity| identity == image.identity)
                    {
                        image.invalidate();
                        return false;
                    }
                    self.site.enabled() && image.available()
                })
                .map(|(_, image)| image);
            let Some(image) = image.as_deref() else {
                return refuse(
                    stream,
                    "404 Not Found",
                    "disc unavailable or invalid path",
                    "",
                );
            };
            if request.method != "GET" {
                return refuse(
                    stream,
                    "405 Method Not Allowed",
                    "disc method",
                    "Allow: GET\r\n",
                );
            }
            match request.range(image.length) {
                Ok((start, end)) => {
                    return send_image(stream, image, start, end, |stream| {
                        refuse(stream, "500 Internal Server Error", "image read failed", "")
                    });
                }
                Err(RangeError::Malformed) => {
                    return refuse(
                        stream,
                        "400 Bad Request",
                        "missing or invalid disc range",
                        "",
                    );
                }
                Err(RangeError::Unsatisfiable) => {
                    return refuse(
                        stream,
                        "416 Range Not Satisfiable",
                        "disc range outside image",
                        &format!("Content-Range: bytes */{}\r\n", image.length),
                    );
                }
            }
        }
        if !matches!(request.method, "GET" | "HEAD") {
            return refuse(
                stream,
                "405 Method Not Allowed",
                "static asset method",
                "Allow: GET, HEAD\r\n",
            );
        }
        if !static_asset(&self.site, stream, &request, path)? {
            return refuse(stream, "404 Not Found", "static asset unavailable", "");
        }
        Ok(())
    }
}

fn accept_connection(
    mut accept: impl FnMut() -> io::Result<(TcpStream, SocketAddr)>,
    last_log: &mut Option<Instant>,
) -> (TcpStream, SocketAddr) {
    loop {
        match accept() {
            Ok(connection) => return connection,
            Err(error) => {
                if last_log.is_none_or(|last| last.elapsed() >= Duration::from_secs(1)) {
                    eprintln!("HTTP accept failed: {error}");
                    *last_log = Some(Instant::now());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_retries_after_an_error() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut attempts = 0;
        let mut last_log = None;
        let (_, peer) = accept_connection(
            || {
                attempts += 1;
                if attempts == 1 {
                    return Err(io::Error::from(io::ErrorKind::Interrupted));
                }
                listener.accept()
            },
            &mut last_log,
        );
        assert_eq!(attempts, 2);
        assert!(last_log.is_some());
        assert_eq!(peer, client.local_addr().unwrap());
    }
}

fn json_response(stream: &mut TcpStream, status: &str, body: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\n{RESPONSE_HEADERS}Cache-Control: no-store\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

/// Reads a request body of at most 64 KiB after the headers, starting with the bytes that
/// arrived with them.
fn read_body(stream: &mut TcpStream, request: &Request<'_>, mut body: Vec<u8>) -> Option<Vec<u8>> {
    let length: usize = match request.single("Content-Length").ok()? {
        Some(value) if value.bytes().all(|byte| byte.is_ascii_digit()) => value.parse().ok()?,
        Some(_) => return None,
        None => 0,
    };
    if length > 64 * 1024 || body.len() > length {
        return None;
    }
    let start = body.len();
    body.resize(length, 0);
    stream.set_read_timeout(Some(HEADER_TIMEOUT)).ok()?;
    stream.read_exact(&mut body[start..]).ok()?;
    Some(body)
}

/// Reads the request head into `data`; bytes after it that arrived in the same read go to
/// `rest`.
fn read_headers(
    stream: &mut TcpStream,
    data: &mut Vec<u8>,
    rest: &mut Vec<u8>,
) -> io::Result<bool> {
    let deadline = Instant::now() + HEADER_TIMEOUT;
    let mut buffer = [0; 4096];
    let mut line_start = 0;
    let mut lines = 0;
    loop {
        let Some(remaining) = deadline
            .checked_duration_since(Instant::now())
            .filter(|time| !time.is_zero())
        else {
            return Ok(false);
        };
        stream.set_read_timeout(Some(remaining))?;
        let size = stream.read(&mut buffer)?;
        if size == 0 {
            return Ok(false);
        }
        for (index, &byte) in buffer[..size].iter().enumerate() {
            data.push(byte);
            let length = data.len() - line_start;
            if data.len() > MAX_HEADER_BYTES || length > MAX_LINE {
                return Ok(false);
            }
            if byte == b'\n' {
                if length == 2 && data[line_start] == b'\r' {
                    rest.extend_from_slice(&buffer[index + 1..size]);
                    return Ok(true);
                }
                lines += 1;
                if lines > MAX_HEADERS + 1 {
                    return Ok(false);
                }
                line_start = data.len();
            }
        }
    }
}

struct Request<'a> {
    method: &'a str,
    target: &'a str,
    headers: Vec<(&'a str, &'a str)>,
    valid: bool,
}

impl<'a> Request<'a> {
    fn parse(text: &'a str) -> Self {
        let mut lines = text.split("\r\n");
        let mut parts = lines.next().unwrap_or("").split(' ');
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        let mut valid = token(method)
            && matches!(parts.next(), Some("HTTP/1.0" | "HTTP/1.1"))
            && parts.next().is_none();
        let mut headers = Vec::new();
        for line in lines.take_while(|line| !line.is_empty()) {
            if let Some((name, value)) = line.split_once(':').filter(|(name, _)| token(name)) {
                headers.push((name, value.trim_matches([' ', '\t'])));
            } else {
                valid = false;
            }
        }
        Self {
            method,
            target,
            headers,
            valid,
        }
    }

    fn values<'b>(&'b self, name: &'b str) -> impl Iterator<Item = &'a str> + 'b {
        self.headers
            .iter()
            .filter(move |(key, _)| key.eq_ignore_ascii_case(name))
            .map(|&(_, value)| value)
    }

    fn single(&self, name: &str) -> std::result::Result<Option<&'a str>, ()> {
        let mut values = self.values(name);
        let first = values.next();
        if values.next().is_some() {
            Err(())
        } else {
            Ok(first)
        }
    }

    /// Same-origin requests from the site's own scripts (spec 06 section 6.3): the custom
    /// `header` set to `1`, which needs a preflight the server never grants across origins.
    fn same_origin(&self, header: &str, authority: Authority, port: u16) -> bool {
        self.single(header) == Ok(Some("1"))
            && matches!(
                self.single("Sec-Fetch-Site"),
                Ok(None | Some("same-origin"))
            )
            && match self.single("Origin") {
                Ok(None) => true,
                Ok(Some(origin)) => {
                    origin
                        .strip_prefix("http://")
                        .and_then(|value| Authority::parse(value, port))
                        == Some(authority)
                }
                Err(()) => false,
            }
    }

    fn range(&self, length: u64) -> std::result::Result<(u64, u64), RangeError> {
        use RangeError::{Malformed, Unsatisfiable};
        if self.values("If-Range").next().is_some() {
            return Err(Malformed);
        }
        let (first, last) = self
            .single("Range")
            .ok()
            .flatten()
            .and_then(|value| value.split_once('='))
            .filter(|(unit, _)| unit.eq_ignore_ascii_case("bytes"))
            .and_then(|(_, value)| value.split_once('-'))
            .ok_or(Malformed)?;
        let number = |value: &str| {
            value
                .bytes()
                .all(|byte| byte.is_ascii_digit())
                .then(|| value.parse::<u64>().ok())
                .flatten()
                .ok_or(Malformed)
        };
        if first.is_empty() {
            let suffix = number(last)?;
            if suffix == 0 || length == 0 {
                return Err(Unsatisfiable);
            }
            return Ok((length.saturating_sub(suffix), length - 1));
        }
        let first = number(first)?;
        let last = if last.is_empty() {
            u64::MAX
        } else {
            number(last)?
        };
        if last < first {
            return Err(Malformed);
        }
        if first >= length {
            return Err(Unsatisfiable);
        }
        Ok((first, last.min(length - 1)))
    }
}

enum RangeError {
    Malformed,
    Unsatisfiable,
}

fn token(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^`_|~".contains(&b))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Authority {
    Localhost,
    V4,
    V6,
}

impl Authority {
    fn parse(value: &str, port: u16) -> Option<Self> {
        let port_text = format!(":{port}");
        let name = match value.strip_suffix(&port_text) {
            Some(name) => name,
            None if port == 80 => value,
            None => return None,
        };
        if name.eq_ignore_ascii_case("localhost") {
            Some(Self::Localhost)
        } else {
            match name {
                "127.0.0.1" => Some(Self::V4),
                "[::1]" => Some(Self::V6),
                _ => None,
            }
        }
    }
}

fn empty(stream: &mut TcpStream, status: &str, extra: &str) -> io::Result<()> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\n{RESPONSE_HEADERS}Cache-Control: no-store\r\n{extra}Content-Length: 0\r\n\r\n"
    )
}

fn send_image(
    stream: &mut TcpStream,
    image: &Image,
    start: u64,
    end: u64,
    read_error: impl FnOnce(&mut TcpStream) -> io::Result<()>,
) -> io::Result<()> {
    let length = end - start + 1;
    let mut offset = start;
    let mut buffer = [0; 64 * 1024];
    let mut read_error = Some(read_error);
    while offset <= end {
        if disconnected(stream) {
            return Ok(());
        }
        let chunk = (end - offset + 1).min(buffer.len() as u64) as usize;
        if let Err(error) = image.read(offset, &mut buffer[..chunk]) {
            return match read_error.take() {
                Some(refuse) => refuse(stream),
                None => Err(error),
            };
        }
        if read_error.take().is_some() {
            write!(
                stream,
                "HTTP/1.1 206 Partial Content\r\n{RESPONSE_HEADERS}Cache-Control: no-store\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Type: application/octet-stream\r\nContent-Length: {length}\r\n\r\n",
                image.length
            )?;
        }
        stream.write_all(&buffer[..chunk])?;
        offset += chunk as u64;
    }
    Ok(())
}

#[cfg(unix)]
fn disconnected(stream: &TcpStream) -> bool {
    use rustix::net::{RecvFlags, recv};
    let mut byte = [0];
    match recv(stream, &mut byte[..], RecvFlags::PEEK | RecvFlags::DONTWAIT) {
        // A client that closed its write half can still read the response.
        Err(error) => !matches!(error, rustix::io::Errno::AGAIN | rustix::io::Errno::INTR),
        _ => false,
    }
}

#[cfg(not(unix))]
fn disconnected(_: &TcpStream) -> bool {
    false // The write fails on disconnect; disc serving is disabled on this platform.
}

fn static_asset(
    site: &Site,
    stream: &mut TcpStream,
    request: &Request<'_>,
    path: &str,
) -> io::Result<bool> {
    let asset = if path == "/" {
        "index.html"
    } else {
        &path[1..]
    };
    let name = asset.rsplit('/').next().unwrap_or("");
    let root_file = asset == name && (FILES.contains(&name) || SITE_FILES.contains(&name));
    let title_file = asset
        .strip_prefix("titles/")
        .and_then(|path| path.split_once('/'))
        .is_some_and(|(key, leaf)| valid_key(key) && leaf == name && FILES.contains(&name));
    // The Rune shell bundle (docs/rune-gui-rust.md, slice 6): whatever Rune's web build wrote,
    // plain names (wasm-bindgen snippets sit six deep), never a hidden file.
    let shell_file = asset
        .strip_prefix(crate::web::SHELL_DIRECTORY)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|rest| {
            let parts: Vec<&str> = rest.split('/').collect();
            parts.len() <= 8
                && parts.iter().all(|part| {
                    !part.is_empty()
                        && !part.starts_with('.')
                        && part
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
                })
        });
    if !(root_file || title_file || shell_file) || name.ends_with(".br") || name.ends_with(".gz") {
        return Ok(false);
    }
    let mime = match name.rsplit_once('.').map(|(_, suffix)| suffix) {
        Some("html") => "text/html; charset=utf-8",
        Some("json") => "application/json",
        Some("mjs" | "js") => "text/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("ttf") => "font/ttf",
        Some("woff2") => "font/woff2",
        _ => "text/plain; charset=utf-8",
    };
    let compressed = name
        .ends_with(".wasm")
        .then(|| compressed_asset(site, request, asset))
        .flatten();
    let (encoding, mut data) = match compressed {
        Some((name, file)) => (format!("Content-Encoding: {name}\r\n"), file),
        None => match site.asset(asset) {
            Ok(file) => (String::new(), file),
            Err(_) => return Ok(false),
        },
    };
    let length = data.metadata()?.len();
    let cache_control = if name.ends_with(".wasm")
        && request
            .target
            .split_once("?v=")
            .is_some_and(|(_, key)| valid_key(key))
    {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\n{RESPONSE_HEADERS}{encoding}Vary: Accept-Encoding\r\nCache-Control: {cache_control}\r\nContent-Type: {mime}\r\nContent-Length: {length}\r\n\r\n"
    )?;
    if request.method == "GET" {
        io::copy(&mut data, stream)?;
    }
    Ok(true)
}

fn compressed_asset(
    site: &Site,
    request: &Request<'_>,
    asset: &str,
) -> Option<(&'static str, std::fs::File)> {
    let mut encodings = [(0.0f32, "br", "br"), (0.0f32, "gzip", "gz")];
    for item in request
        .values("Accept-Encoding")
        .flat_map(|value| value.split(','))
    {
        let (name, weight) = item.trim().split_once(';').unwrap_or((item.trim(), ""));
        if let Some((quality, _, _)) = encodings
            .iter_mut()
            .find(|(_, encoding, _)| name.trim() == *encoding)
        {
            *quality = if weight.is_empty() {
                1.0
            } else {
                weight
                    .trim()
                    .strip_prefix("q=")
                    .and_then(|q| q.parse().ok())
                    .unwrap_or(0.0)
            };
        }
    }
    encodings.sort_by(|a, b| b.0.total_cmp(&a.0));
    encodings
        .into_iter()
        .filter(|(quality, _, _)| *quality > 0.0)
        .find_map(|(_, name, suffix)| {
            site.asset(&format!("{asset}.{suffix}"))
                .ok()
                .map(|file| (name, file))
        })
}
