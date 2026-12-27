#![cfg_attr(test, allow(clippy::unwrap_used))]

//! Black-box HTTP checks for the loopback CLI server.
#![cfg(unix)]
#![allow(dead_code)]

mod common;

use common::{Scratch, fixture};
use alchemii_disc::Disc;
use alchemii_runtime::desktop::executable_hash;
use serde_json::json;
use std::{
    fs::{self, File, FileTimes, OpenOptions, Permissions},
    io::{BufRead, BufReader, Read, Write},
    net::{Shutdown, TcpListener, TcpStream, UdpSocket},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};

const A: &str = "a";
const B: &str = "b";
const UNKNOWN: &str = "f";
const ACCESS: &str = "Alchemii-Disc: 1\r\n";
const RANGE: &str = "Range: bytes=0-0\r\n";

fn key(title: &str) -> String {
    title.repeat(64)
}

fn route(title: &str) -> String {
    format!("/__alchemii/disc/{}", key(title))
}

struct Server {
    child: Child,
    port: u16,
    log: PathBuf,
}

impl Server {
    fn start(root: &Path, overrides: &[&Path]) -> Self {
        let log = root.join("serve.log");
        let mut command = Command::new(env!("CARGO_BIN_EXE_alchemii"));
        command
            .arg("serve")
            .arg(root.join("site"))
            .args(["--port", "0", "--storage"])
            .arg(root.join("library"))
            .stdout(Stdio::piped())
            .stderr(File::create(&log).unwrap());
        for path in overrides {
            command.arg("--disc").arg(path);
        }
        let mut child = command.spawn().unwrap();
        let mut url = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut url)
            .unwrap();
        let port = url
            .trim()
            .strip_prefix("http://localhost:")
            .and_then(|value| value.strip_suffix('/'))
            .unwrap_or_else(|| panic!("server failed: {}", fs::read_to_string(&log).unwrap()))
            .parse()
            .unwrap();
        Self { child, port, log }
    }

    fn raw(&self, packet: &str) -> Response {
        self.exchange(
            TcpStream::connect(("127.0.0.1", self.port)).unwrap(),
            packet,
        )
    }

    fn exchange(&self, mut stream: TcpStream, packet: &str) -> Response {
        stream
            .set_read_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        stream.write_all(packet.as_bytes()).unwrap();
        read_response(stream)
    }

    fn request(&self, method: &str, target: &str, headers: &str) -> Response {
        self.raw(&format!(
            "{method} {target} HTTP/1.1\r\nHost: localhost:{}\r\n{headers}\r\n",
            self.port
        ))
    }

    fn disc(&self, title: &str, range: &str) -> Response {
        self.request("GET", &route(title), &format!("{ACCESS}Range: {range}\r\n"))
    }
}

fn read_response(mut stream: TcpStream) -> Response {
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).unwrap();
    let end = bytes
        .windows(4)
        .position(|part| part == b"\r\n\r\n")
        .unwrap();
    let head = String::from_utf8(bytes[..end].to_vec()).unwrap();
    Response {
        head,
        body: bytes[end + 4..].to_vec(),
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Response {
    head: String,
    body: Vec<u8>,
}

impl Response {
    fn status(&self, expected: u16) {
        assert!(
            self.head.starts_with(&format!("HTTP/1.1 {expected} ")),
            "{self:?}"
        );
        assert!(
            self.head
                .contains("Cross-Origin-Opener-Policy: same-origin\r\n")
        );
        assert!(
            self.head
                .contains("Cross-Origin-Embedder-Policy: require-corp\r\n")
        );
        assert!(
            self.head
                .contains("Cross-Origin-Resource-Policy: same-origin\r\n")
        );
        assert!(self.head.contains("X-Content-Type-Options: nosniff\r\n"));
        assert!(
            self.head
                .contains("Content-Security-Policy: default-src 'self'")
        );
        assert!(!self.head.to_ascii_lowercase().contains("access-control-"));
        assert!(
            !self
                .head
                .to_ascii_lowercase()
                .contains("timing-allow-origin")
        );
    }

    fn empty(&self, expected: u16) {
        self.status(expected);
        assert!(self.body.is_empty());
        assert!(self.head.contains("Cache-Control: no-store\r\n"));
    }

    fn bytes(&self, iso: &[u8], start: usize, end: usize) {
        self.status(206);
        assert_eq!(self.body, iso[start..=end]);
        for header in [
            "Cache-Control: no-store".to_owned(),
            "Content-Type: application/octet-stream".to_owned(),
            "Accept-Ranges: bytes".to_owned(),
            format!("Content-Range: bytes {start}-{end}/{}", iso.len()),
            format!("Content-Length: {}", end - start + 1),
        ] {
            assert!(self.head.lines().any(|line| line == header), "{header}");
        }
        for header in ["Content-Encoding:", "ETag:", "Last-Modified:"] {
            assert!(!self.head.contains(header));
        }
    }
}

struct Setup {
    dir: Scratch,
    iso: Vec<u8>,
    a: PathBuf,
    b: PathBuf,
}

fn write_asset(path: impl AsRef<Path>, bytes: &str) {
    OpenOptions::new()
        .mode(0o644)
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap()
        .write_all(bytes.as_bytes())
        .unwrap();
}

impl Setup {
    fn new() -> Self {
        let dir = Scratch::new();
        let root = dir.path();
        let mut iso = fixture(root, &[0x4800_0000], b"fixture").iso;
        iso.resize(3 * 0x8000, 0x35);
        let a = root.join("disc.iso");
        fs::write(&a, &iso).unwrap();
        let b = root.join("other.iso");
        let mut other = iso.clone();
        other[5] = b'1';
        fs::write(&b, other).unwrap();
        let site = root.join("site");
        let library = root.join("library");
        fs::create_dir_all(&library).unwrap();
        let mut titles = Vec::new();
        for (label, source) in [(A, &a), (B, &b)] {
            let disc = Disc::open(source).unwrap();
            let identity = &disc.identity;
            let hash: String = executable_hash(&disc)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let scope = format!(
                "{}-{}-{}-{hash}",
                identity.identifier, identity.disc_number, identity.revision
            );
            let key = key(label);
            let title = site.join("titles").join(&key);
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(&title)
                .unwrap();
            write_asset(
                title.join("build.json"),
                &json!({"id": identity.identifier, "scope": scope, "console": "GameCube"})
                    .to_string(),
            );
            titles.push(json!({"key": key, "code": identity.identifier, "platform": "GameCube"}));
        }
        write_asset(site.join("site.json"), &json!(titles).to_string());
        write_asset(site.join("index.html"), "home");
        write_asset(site.join("home.mjs"), "export {};");
        let disc = Disc::open(&a).unwrap();
        // The source remains eligible even if the library's executable was removed.
        fs::write(
            library.join("library.json"),
            json!([{
                "code": disc.identity.identifier, "identity": disc.identity, "platform": "GameCube",
                "source": a.canonicalize().unwrap(), "executable": root.join("missing"),
                "target": "web", "built": {"secs_since_epoch": 0, "nanos_since_epoch": 0},
                "artifact_size": 0
            }])
            .to_string(),
        )
        .unwrap();
        Self { dir, iso, a, b }
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }
}

/// Spec 06 §6.3. Change only the builder child's umask, never that of the test runner.
#[test]
fn site_built_with_group_writable_umask_serves_discs() {
    let dir = Scratch::new();
    let root = dir.path();
    let image = fixture(root, &[0x4800_0000], b"fixture").iso;
    let site = root.join("site");
    let build = |input: &str| {
        let output = Command::new("sh")
            .args(["-c", r#"umask 0002 && exec "$@""#, "build-site"])
            .arg(env!("CARGO_BIN_EXE_alchemii"))
            .arg("build")
            .arg(root.join(input))
            .args([
                "--target",
                "web",
                "--play",
                "--play-tiers",
                "compact",
                "--site",
            ])
            .arg(&site)
            .arg("--storage")
            .arg(root.join("library"))
            .env("ALCHEMII_WEB_SHELL", "off")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    build("disc.iso");
    // Both direct Wasm shards and linked assets must be sealed before reuse.
    fn check_tree(path: &Path) {
        let meta = path.symlink_metadata().unwrap();
        assert_eq!(meta.permissions().mode() & 0o022, 0, "{}", path.display());
        if meta.is_dir() {
            for entry in fs::read_dir(path).unwrap() {
                check_tree(&entry.unwrap().path());
            }
        }
    }
    let entries = root.join(".alchemii-web-cache/.cache");
    check_tree(&entries);
    check_tree(&site);
    assert!(entries.join("play-tiers.json").is_file());
    assert!(
        fs::read_dir(&entries).unwrap().any(|entry| entry
            .unwrap()
            .path()
            .join("wasm/shard000.o")
            .is_file())
    );
    let titles: serde_json::Value =
        serde_json::from_slice(&fs::read(site.join("site.json")).unwrap()).unwrap();
    let key = titles[0]["key"].as_str().unwrap();
    let check_disc = || {
        let server = Server::start(root, &[]);
        server
            .request(
                "GET",
                &format!("/__alchemii/disc/{key}"),
                &format!("{ACCESS}{RANGE}"),
            )
            .bytes(&image, 0, 0);
    };
    check_disc();

    // Simulate the permissions of an older build, then add a second title.
    // The first title's module is retained, not rewritten by this build.
    let titles = site.join("titles");
    let first = titles.join(key);
    assert!(first.join("alchemii-game-play.wasm").is_file());
    let module = first.join("alchemii-game.wasm");
    for path in [&site, &titles, &first, &module] {
        let mode = fs::metadata(path).unwrap().permissions().mode();
        fs::set_permissions(path, Permissions::from_mode(mode | 0o022)).unwrap();
    }
    let mut other = image.clone();
    other[5] = b'1';
    fs::write(root.join("other.iso"), other).unwrap();
    build("other.iso");
    check_disc();
}

#[test]
fn single_title_repairs_the_selected_directory_and_rebuilds_writable_assets() {
    let dir = Scratch::new();
    let root = dir.path();
    fixture(root, &[0x4800_0000], b"fixture");
    let site = root.join("site");
    fs::create_dir(&site).unwrap();
    let link = root.join("selected");
    symlink(&site, &link).unwrap();
    let build = || {
        let output = Command::new(env!("CARGO_BIN_EXE_alchemii"))
            .arg("build")
            .arg(root.join("disc.iso"))
            .args(["--target", "web", "--no-translate", "--out"])
            .arg(&link)
            .arg("--storage")
            .arg(root.join("library"))
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    build();
    let page = site.join("page.mjs");
    let original = fs::read(&page).unwrap();
    let cache = root.join(".alchemii-web-cache");
    let entries = cache.join(".cache");
    for path in [&cache, &entries] {
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
    }
    let cached = fs::read_dir(entries)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("page.mjs"))
        .find(|file| file.is_file())
        .unwrap();
    fs::set_permissions(&site, Permissions::from_mode(0o775)).unwrap();
    fs::set_permissions(&cached, Permissions::from_mode(0o664)).unwrap();
    fs::write(&cached, b"modified while writable").unwrap();
    // Earlier builds shipped a second graphics worker.
    let retired = site.join("graphics-portable_bg.wasm");
    fs::write(&retired, b"old worker").unwrap();
    build();
    assert!(!retired.exists());
    assert_eq!(fs::metadata(&site).unwrap().permissions().mode() & 0o022, 0);
    assert_eq!(fs::read(&page).unwrap(), original);
    assert_eq!(fs::read(&cached).unwrap(), original);
}

fn ranges(server: &Server, iso: &[u8]) {
    let size = iso.len();
    for (range, start, end) in [
        ("bytes=0-0".to_owned(), 0, 0),
        ("bytes=32760-32780".to_owned(), 32760, 32780),
        (
            format!("bytes={}-{}", size - 21, size + 17),
            size - 21,
            size - 1,
        ),
        (format!("bytes={}-", size - 21), size - 21, size - 1),
        ("bytes=-21".to_owned(), size - 21, size - 1),
        ("bytes=-18446744073709551615".to_owned(), 0, size - 1),
    ] {
        server.disc(A, &range).bytes(iso, start, end);
    }
    for range in [
        format!("bytes={size}-"),
        "bytes=-0".to_owned(),
        "bytes=18446744073709551615-".to_owned(),
    ] {
        let response = server.disc(A, &range);
        response.empty(416);
        assert!(
            response
                .head
                .contains(&format!("Content-Range: bytes */{size}\r\n"))
        );
    }
    for range in [
        "",
        "Range: bytes=oops\r\n",
        "Range: items=0-0\r\n",
        "Range: bytes=5-3\r\n",
        "Range: bytes=18446744073709551616-\r\n",
        "Range: bytes=0-1,2-3\r\n",
        "Range: bytes=0-1\r\nRange: bytes=2-3\r\n",
        "Range: bytes=0-0\r\nIf-Range: ticket\r\n",
    ] {
        server
            .request("GET", &route(A), &format!("{ACCESS}{range}"))
            .empty(400);
    }
}

#[test]
fn range_is_served_after_the_client_closes_its_write_half() {
    let setup = Setup::new();
    let server = Server::start(setup.root(), &[]);
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(8)))
        .unwrap();
    write!(
        stream,
        "GET {} HTTP/1.1\r\nHost: localhost:{}\r\n{ACCESS}Range: bytes=0-\r\n\r\n",
        route(A),
        server.port,
    )
    .unwrap();
    stream.shutdown(Shutdown::Write).unwrap();
    read_response(stream).bytes(&setup.iso, 0, setup.iso.len() - 1);
}

#[test]
fn library_overrides_ranges_and_lifetime() {
    let setup = Setup::new();
    let root = setup.root();
    let server = Server::start(root, &[&setup.b]);
    ranges(&server, &setup.iso);
    server
        .disc(B, "bytes=5-5")
        .bytes(&fs::read(&setup.b).unwrap(), 5, 5);
    drop(server);

    let first = root.join("first.iso");
    let last = root.join("last.iso");
    let mut original = setup.iso.clone();
    let len = original.len();
    original[len - 1] = 0x61;
    fs::write(&first, &original).unwrap();
    original[len - 1] = 0x62;
    fs::write(&last, &original).unwrap();

    let mismatched: Vec<_> = [6, 7, common::DOL_OFFSET + 0x103]
        .into_iter()
        .map(|offset| {
            let path = root.join(format!("mismatch-{offset}.iso"));
            let mut bytes = original.clone();
            bytes[offset] ^= 1;
            fs::write(&path, bytes).unwrap();
            path
        })
        .collect();
    let sources: Vec<_> = [&first, &last]
        .into_iter()
        .chain(&mismatched)
        .map(PathBuf::as_path)
        .collect();
    let server = Server::start(root, &sources);
    assert_eq!(
        fs::read_to_string(&server.log)
            .unwrap()
            .matches("Rejected disc override")
            .count(),
        3
    );
    server
        .disc(A, "bytes=-1")
        .bytes(&original, len - 1, len - 1);
    server.disc(B, "bytes=0-0").empty(404);

    let replacement = root.join("replacement.iso");
    original[len - 1] = 0x63;
    fs::write(&replacement, &original).unwrap();
    fs::rename(&replacement, &last).unwrap();
    let response = server.disc(A, "bytes=-1");
    if response.head.starts_with("HTTP/1.1 206 ") {
        assert_eq!(response.body, [0x62]);
    } else {
        response.empty(404);
    }

    drop(server);
    let server = Server::start(root, &[&setup.b]);
    OpenOptions::new()
        .append(true)
        .open(&setup.a)
        .unwrap()
        .write_all(b"modified")
        .unwrap();
    server.disc(A, "bytes=0-0").empty(404);
    let original_catalog = fs::read(root.join("site/site.json")).unwrap();
    fs::write(root.join("site/site.json"), "[]").unwrap();
    server.disc(B, "bytes=0-0").empty(404);
    fs::write(root.join("site/site.json"), original_catalog).unwrap();
    server.disc(B, "bytes=0-0").empty(404);

    drop(server);
    let server = Server::start(root, &[&setup.b]);
    let manifest = root.join("site/titles").join(key(B)).join("build.json");
    let mut build: serde_json::Value =
        serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    build["scope"] = json!("different");
    fs::write(manifest, build.to_string()).unwrap();
    server.disc(B, "bytes=0-0").empty(404);

    drop(server);
    let server = Server::start(root, &[]);
    File::open(&setup.a)
        .unwrap()
        .set_times(FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH))
        .unwrap();
    server.disc(A, "bytes=0-0").empty(404);
}

#[cfg(feature = "nod-formats")]
#[test]
fn lossless_compressed_ranges() {
    use nod::{
        common::Format,
        read::{DiscOptions, DiscReader},
        write::{DiscWriter, FormatOptions, ProcessOptions},
    };
    use std::io::{Seek, SeekFrom};

    let setup = Setup::new();
    let rvz = setup.root().join("disc.rvz");
    let options = FormatOptions {
        block_size: 0x8000,
        ..FormatOptions::new(Format::Rvz)
    };
    let reader = DiscReader::new(&setup.a, &DiscOptions::default()).unwrap();
    let writer = DiscWriter::new(reader, &options).unwrap();
    let mut output = File::create(&rvz).unwrap();
    let result = writer
        .process(
            |bytes, _, _| output.write_all(&bytes),
            &ProcessOptions::default(),
        )
        .unwrap();
    output.seek(SeekFrom::Start(0)).unwrap();
    output.write_all(&result.header).unwrap();
    drop(output);
    let server = Server::start(setup.root(), &[&rvz]);
    assert!(
        !fs::read_to_string(&server.log)
            .unwrap()
            .contains("Rejected"),
        "{}",
        fs::read_to_string(&server.log).unwrap()
    );
    ranges(&server, &setup.iso);
}

#[test]
fn loopback_authority_access_order_and_site_safety() {
    let setup = Setup::new();
    let root = setup.root();
    let server = Server::start(root, &[&setup.b]);
    let port = server.port;
    let path = route(A);
    assert!(TcpListener::bind(("127.0.0.1", port)).is_err());
    if let Ok(socket) = UdpSocket::bind(("0.0.0.0", 0))
        && socket.connect(("192.0.2.1", 9)).is_ok()
    {
        let ip = socket.local_addr().unwrap().ip();
        if !ip.is_loopback() && !ip.is_unspecified() {
            assert!(
                TcpStream::connect_timeout(&(ip, port).into(), Duration::from_secs(1)).is_err()
            );
            let listener = TcpListener::bind((ip, port)).unwrap();
            assert_eq!(listener.local_addr().unwrap().ip(), ip);
        }
    }
    let packet = |target: &str, headers: &str| format!("GET {target} HTTP/1.1\r\n{headers}\r\n");
    for host in ["LOCALHOST", "127.0.0.1", "[::1]"] {
        let message = packet(&path, &format!("Host: {host}:{port}\r\n{ACCESS}{RANGE}"));
        server.raw(&message).bytes(&setup.iso, 0, 0);
        if host == "[::1]"
            && let Ok(stream) = TcpStream::connect(("::1", port))
        {
            assert!(stream.peer_addr().unwrap().ip().is_loopback());
            server.exchange(stream, &message).bytes(&setup.iso, 0, 0);
        }
    }
    for host in [
        String::new(),
        format!("Host: foreign.test:{port}\r\n"),
        "Host: localhost:1\r\n".to_owned(),
        format!("Host: localhost:{port}\r\nHost: localhost:{port}\r\n"),
        format!("Host: localhost:{port}\x1b\r\n"),
    ] {
        server.raw(&packet(&path, &host)).empty(400);
    }
    server
        .raw(&packet(
            &format!("http://localhost:{port}{path}"),
            &format!("Host: localhost:{port}\r\n"),
        ))
        .empty(400);
    server
        .raw(&packet(
            &format!("/__alchemii/\x1b/{}", "z".repeat(300)),
            &format!("Host: localhost:{port}\x1b\r\n"),
        ))
        .empty(400);
    assert!(
        fs::read_to_string(&server.log)
            .unwrap()
            .lines()
            .any(|line| {
                line.contains("target=\"/__alchemii/\\u{1b}")
                    && line.contains("\\u{1b}")
                    && line.len() < 256
                    && !line.contains('\x1b')
            })
    );

    for headers in [
        "",
        "Alchemii-Disc: 0\r\n",
        "Alchemii-Disc: 1\r\nAlchemii-Disc: 1\r\n",
        "Alchemii-Disc: 1\r\nSec-Fetch-Site: cross-site\r\n",
        "Alchemii-Disc: 1\r\nSec-Fetch-Site: same-site\r\n",
        "Alchemii-Disc: 1\r\nSec-Fetch-Site: none\r\n",
        "Alchemii-Disc: 1\r\nSec-Fetch-Site: example\r\n",
        "Alchemii-Disc: 1\r\nSec-Fetch-Site: same-origin\r\nSec-Fetch-Site: same-origin\r\n",
        "Alchemii-Disc: 1\r\nOrigin: http://other.test\r\n",
        "Alchemii-Disc: 1\r\nOrigin: null\r\n",
    ] {
        let registered = server.request("GET", &path, &format!("{headers}{RANGE}"));
        registered.empty(403);
        assert_eq!(
            registered,
            server.request("GET", &route(UNKNOWN), &format!("{headers}{RANGE}"))
        );
    }
    server.request("GET", &path, &format!("{ACCESS}{RANGE}Origin: http://localhost:{port}\r\nSec-Fetch-Site: same-origin\r\nX-Forwarded-Host: other.test\r\n")).bytes(&setup.iso, 0, 0);
    server
        .request(
            "GET",
            &path,
            &format!(
                "{ACCESS}Origin: http://localhost:{port}\r\nOrigin: http://localhost:{port}\r\n"
            ),
        )
        .empty(403);
    server
        .request(
            "OPTIONS",
            &path,
            "Origin: http://other.test\r\nAccess-Control-Request-Headers: alchemii-disc\r\n",
        )
        .empty(403);
    for method in ["HEAD", "OPTIONS"] {
        let response = server.request(method, &path, ACCESS);
        response.empty(405);
        assert!(response.head.contains("Allow: GET\r\n"));
        server.request(method, &route(UNKNOWN), ACCESS).empty(404);
    }
    for target in [
        &route(UNKNOWN),
        &format!("{path}?query"),
        "/__alchemii/disc/../index.html",
        "/__alchemii/disc/%2e%2e/index.html",
        "/__alchemii/disc/",
        &format!("/__alchemii/disc/%61{}", "a".repeat(63)),
    ] {
        server
            .request("GET", target, &format!("{ACCESS}{RANGE}"))
            .empty(404);
    }
    let long = "x".repeat(9_000);
    let many = "X-Test: value\r\n".repeat(65);
    for headers in [
        format!("X-Test: {long}\r\n"),
        many,
        format!("X-Test: {}\r\n", "x".repeat(7_000)).repeat(5),
    ] {
        server
            .raw(&packet(
                &path,
                &format!("Host: localhost:{port}\r\n{headers}"),
            ))
            .empty(400);
    }
    drop(server);

    let asset = root.join("site/home.mjs");
    fs::set_permissions(&asset, Permissions::from_mode(0o664)).unwrap();
    let server = Server::start(root, &[&setup.b]);
    server.request("GET", "/", "").status(200);
    for title in [A, B] {
        server.disc(title, "bytes=0-0").empty(404);
    }
    assert!(
        fs::read_to_string(&server.log)
            .unwrap()
            .contains("writable by other users")
    );
    drop(server);

    fs::remove_file(&asset).unwrap();
    symlink(&setup.a, &asset).unwrap();
    let server = Server::start(root, &[&setup.b]);
    server.request("GET", "/", "").status(200);
    server.request("GET", "/home.mjs", "").empty(404);
    for title in [A, B] {
        server.disc(title, "bytes=0-0").empty(404);
    }
    assert!(
        fs::read_to_string(&server.log)
            .unwrap()
            .contains("symbolic link")
    );

    #[cfg(target_os = "macos")]
    {
        drop(server);
        fs::remove_file(&asset).unwrap();
        write_asset(&asset, "");
        assert!(
            Command::new("/bin/chmod")
                .args(["+a", "everyone allow write"])
                .arg(&asset)
                .status()
                .unwrap()
                .success()
        );
        let server = Server::start(root, &[&setup.b]);
        server.request("GET", "/", "").status(200);
        server.disc(A, "bytes=0-0").empty(404);
        assert!(
            fs::read_to_string(&server.log)
                .unwrap()
                .contains("extended ACL")
        );
    }
}

const DSU_ACCESS: &str = "Alchemii-Phone: 1\r\n";
const DSU_CONNECT: &str = "/__alchemii/dsu/connect";
const DSU_STATUS: &str = "/__alchemii/dsu/status";
const DSU_STREAM: &str = "/__alchemii/dsu/stream";

fn dsu_connect(server: &Server, body: &str) -> Response {
    server.raw(&format!(
        "POST {DSU_CONNECT} HTTP/1.1\r\nHost: localhost:{}\r\nOrigin: http://localhost:{}\r\nSec-Fetch-Site: same-origin\r\n{DSU_ACCESS}Content-Length: {}\r\n\r\n{body}",
        server.port,
        server.port,
        body.len()
    ))
}

fn dsu_json(response: Response) -> serde_json::Value {
    response.status(200);
    assert!(response.head.contains("Content-Type: application/json\r\n"));
    assert!(response.head.contains("Cache-Control: no-store\r\n"));
    serde_json::from_slice(&response.body).unwrap()
}

#[test]
fn dsu_relay_checks_origin_method_and_connect_arguments_without_phone() {
    let setup = Setup::new();
    let server = Server::start(setup.root(), &[]);
    for (path, method, allow) in [
        (DSU_CONNECT, "POST", "Allow: POST\r\n"),
        (DSU_STATUS, "GET", "Allow: GET\r\n"),
        (DSU_STREAM, "GET", "Allow: GET\r\n"),
    ] {
        for headers in [
            "",
            "Alchemii-Phone: 0\r\n",
            "Alchemii-Phone: 1\r\nAlchemii-Phone: 1\r\n",
            "Alchemii-Phone: 1\r\nOrigin: http://foreign.test\r\n",
            "Alchemii-Phone: 1\r\nOrigin: null\r\n",
            "Alchemii-Phone: 1\r\nSec-Fetch-Site: same-site\r\n",
            "Alchemii-Phone: 1\r\nSec-Fetch-Site: cross-site\r\n",
        ] {
            server.request(method, path, headers).empty(403);
        }
        let other = if method == "GET" { "POST" } else { "GET" };
        let response = server.request(other, path, DSU_ACCESS);
        response.empty(405);
        assert!(response.head.contains(allow));
    }
    server
        .request("GET", "/__alchemii/dsu/unknown", DSU_ACCESS)
        .empty(404);
    for body in [
        "",
        "null",
        "{}",
        r#"{"address":"http://localhost"}"#,
        r#"{"address":"127.0.0.1:0"}"#,
        r#"{"address":"8.8.8.8"}"#,
        r#"{"address":"[2001:4860:4860::8888]:26760"}"#,
        r#"{"address":"localhost","slots":[4]}"#,
        r#"{"address":"localhost","slots":[-1]}"#,
        r#"{"address":"localhost","slots":["0"]}"#,
        r#"{"address":"localhost","slots":[1,1]}"#,
        r#"{"address":"localhost","slots":{}}"#,
    ] {
        dsu_connect(&server, body).status(400);
    }
    let status = dsu_json(server.request("GET", DSU_STATUS, DSU_ACCESS));
    assert!(status["address"].is_null());
    assert_eq!(status["receiving"], false);
    assert_eq!(
        status["slots"][0],
        json!({"slot":0, "enabled":false, "state":"disabled", "battery":null, "battery_raw":0})
    );
    let udp = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("localhost:{}", udp.local_addr().unwrap().port());
    let status = dsu_json(dsu_connect(
        &server,
        &json!({"address": address, "slots": null}).to_string(),
    ));
    assert_eq!(status["address"], address);
    assert!(
        status["slots"]
            .as_array()
            .unwrap()
            .iter()
            .all(|slot| slot["enabled"] == true)
    );
}

const DSU_FRAME_BYTES: usize = 1 + alchemii_dsu::PAD_BODY_BYTES;
type DsuFrame = [u8; DSU_FRAME_BYTES];

fn dsu_stream(server: &Server, selection: &serde_json::Value) -> BufReader<TcpStream> {
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(4)))
        .unwrap();
    write!(
        stream,
        "GET {DSU_STREAM} HTTP/1.1\r\nHost: localhost:{}\r\n{DSU_ACCESS}\r\n",
        server.port
    )
    .unwrap();
    let mut stream = BufReader::with_capacity(DSU_FRAME_BYTES, stream);
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        assert_ne!(stream.read_line(&mut head).unwrap(), 0);
    }
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(head.contains("Content-Type: application/octet-stream\r\n"));
    assert!(head.contains("Cache-Control: no-store\r\n"));
    assert_eq!(head.matches("Connection: close\r\n").count(), 1);
    assert!(head.contains(&format!("Alchemii-DSU-Selection: {selection}\r\n")));
    stream
}

fn dsu_frame(stream: &mut impl Read) -> DsuFrame {
    let mut frame = [0; DSU_FRAME_BYTES];
    stream.read_exact(&mut frame).unwrap();
    frame
}

fn dsu_clear(slot: u8) -> DsuFrame {
    let mut frame = [0; DSU_FRAME_BYTES];
    frame[..2].copy_from_slice(&[2, slot]);
    frame
}

// Synthetic DSUS Pad Data datagram, as laid out in spec 06c §2.
fn send_dsu_pad(
    udp: &UdpSocket,
    client: std::net::SocketAddr,
    slot: u8,
    counter: u32,
    live: bool,
    battery: u8,
) -> [u8; alchemii_dsu::PAD_BODY_BYTES] {
    use alchemii_dsu::{MSG_PAD_DATA, PAD_PACKET_BYTES, crc32};
    let mut packet = [0; PAD_PACKET_BYTES];
    packet[..4].copy_from_slice(b"DSUS");
    packet[4..6].copy_from_slice(&1001u16.to_le_bytes());
    packet[6..8].copy_from_slice(&84u16.to_le_bytes());
    packet[12..16].copy_from_slice(&7u32.to_le_bytes());
    packet[16..20].copy_from_slice(&MSG_PAD_DATA.to_le_bytes());
    packet[20..24].copy_from_slice(&[slot, if live { 2 } else { 0 }, 2, 1]);
    packet[30..32].copy_from_slice(&[battery, u8::from(live)]);
    packet[32..36].copy_from_slice(&counter.to_le_bytes());
    packet[37] = 0x20;
    packet[40..44].fill(128);
    packet[80..84].copy_from_slice(&1.0f32.to_le_bytes());
    let checksum = crc32(&packet);
    packet[8..12].copy_from_slice(&checksum.to_le_bytes());
    udp.send_to(&packet, client).unwrap();
    packet[20..].try_into().unwrap()
}

#[test]
fn dsu_relay_streams_snapshots_updates_clears_and_replaces_selections() {
    let setup = Setup::new();
    let server = Server::start(setup.root(), &[]);
    let udp = UdpSocket::bind(("127.0.0.1", 0)).unwrap();
    udp.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
    let address = udp.local_addr().unwrap().to_string();
    let config = json!({"address": address, "slots": [0, 2, 3]});
    let selected = dsu_json(dsu_connect(&server, &config.to_string()));
    assert_eq!(selected["address"], address);
    assert_eq!(selected["slots"][0]["state"], "waiting");
    assert_eq!(selected["slots"][1]["state"], "disabled");

    let mut packet = [0; 128];
    let (_, client) = udp.recv_from(&mut packet).unwrap();
    assert_eq!(&packet[..4], b"DSUC");
    let first = send_dsu_pad(&udp, client, 0, 1, true, 5);
    let second = send_dsu_pad(&udp, client, 2, 1, true, 0xEE);
    let deadline = std::time::Instant::now() + Duration::from_secs(4);
    let live = loop {
        let status = dsu_json(server.request("GET", DSU_STATUS, DSU_ACCESS));
        if status["slots"][2]["state"] == "receiving" {
            break status;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "DSU did not receive reports"
        );
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(live["resolved"], address);
    assert_eq!(live["selection_id"], selected["selection_id"]);
    assert_eq!(live["receiving"], true);
    assert_eq!(
        live["slots"][2],
        json!({"slot":2, "enabled":true, "state":"receiving", "battery":"charging", "battery_raw":238})
    );
    assert_eq!(live["slots"][0]["battery"], "full");
    assert_eq!(live["slots"][3]["state"], "waiting");

    let mut stream = dsu_stream(&server, &live["selection_id"]);
    for body in [first, second] {
        let snapshot = dsu_frame(&mut stream);
        assert_eq!(snapshot[0], 1);
        assert_eq!(snapshot[1..], body);
    }
    let update = send_dsu_pad(&udp, client, 0, 2, true, 5);
    assert_eq!(dsu_frame(&mut stream)[1..], update);

    // Leave the TCP reader idle through a UDP burst. The reader sees an ordered subset
    // ending with the newest report, rather than one frame per incoming UDP packet.
    for counter in 3..=34 {
        send_dsu_pad(&udp, client, 0, counter, true, 5);
    }
    let mut seen = Vec::new();
    while seen.last() != Some(&34) {
        let frame = dsu_frame(&mut stream);
        assert_eq!(&frame[..2], &[1, 0]);
        seen.push(u32::from_le_bytes(frame[13..17].try_into().unwrap()));
    }
    assert!(seen.windows(2).all(|pair| pair[0] < pair[1]), "{seen:?}");
    assert!(seen.len() < 32, "{seen:?}");

    send_dsu_pad(&udp, client, 2, 2, false, 0);
    assert_eq!(dsu_frame(&mut stream), dsu_clear(2));
    let status = dsu_json(server.request("GET", DSU_STATUS, DSU_ACCESS));
    assert_eq!(status["slots"][2]["state"], "disconnected");
    assert_eq!(dsu_frame(&mut stream), dsu_clear(0));
    assert_eq!(dsu_frame(&mut stream), [0; DSU_FRAME_BYTES]);
    let status = dsu_json(server.request("GET", DSU_STATUS, DSU_ACCESS));
    assert_eq!(status["receiving"], false);
    assert_eq!(status["slots"][0]["state"], "waiting");

    let same = dsu_json(dsu_connect(&server, &config.to_string()));
    assert_eq!(same["selection_id"], live["selection_id"]);
    let replaced = dsu_json(dsu_connect(
        &server,
        &json!({"address": address, "slots": [0]}).to_string(),
    ));
    assert_ne!(replaced["selection_id"], same["selection_id"]);
    assert_eq!(replaced["slots"][2]["state"], "disabled");
    assert!(stream.fill_buf().unwrap().is_empty());

    let mut replacement = dsu_stream(&server, &replaced["selection_id"]);
    let off = dsu_json(dsu_connect(&server, r#"{"address":""}"#));
    assert!(off["address"].is_null());
    assert_ne!(off["selection_id"], replaced["selection_id"]);
    assert!(replacement.fill_buf().unwrap().is_empty());
}
