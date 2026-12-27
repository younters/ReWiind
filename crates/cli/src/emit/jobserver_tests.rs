//! The native build script shares Cargo's job count with clang (spec 05 section 8.4).
//!
//! Each test checks a small crate that carries the generated build script, with a stand-in for
//! clang and a wrapper around rustc that log when each process starts and ends. The crate's one
//! dependency keeps its rustc running until clang has started, so the two always overlap.

use std::{
    fs,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

use rustix::{
    fs::{Mode, OFlags},
    io::FdFlags,
};

const CLANG: &str = r#"#!/bin/sh
echo "+ clang" >> "$JOBS_LOG"
sleep 0.2
echo "- clang" >> "$JOBS_LOG"
"#;

const RUSTC: &str = r#"#!/bin/sh
case " $* " in
    *" --crate-name "*) ;;
    *) exec "$@" ;;
esac
echo "+ rustc" >> "$JOBS_LOG"
if [ -n "$JOBS_REMOVE" ]; then rm -f "$JOBS_REMOVE"; fi
"$@"
status=$?
case " $* " in
    *" --crate-name dependency "*)
        tries=0
        while [ -n "$JOBS_OVERLAP" ] && [ $tries -lt 1200 ] && ! grep -q clang "$JOBS_LOG"; do
            sleep 0.1
            tries=$((tries + 1))
        done
        sleep 1
        ;;
esac
echo "- rustc" >> "$JOBS_LOG"
exit $status
"#;

struct Game(PathBuf);

impl Game {
    fn new(name: &str) -> Game {
        let root =
            std::env::temp_dir().join(format!("alchemii-jobserver-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for directory in ["src", "llvm", "dependency/src"] {
            fs::create_dir_all(root.join(directory)).unwrap();
        }
        let write = |path: &str, text: &str| fs::write(root.join(path), text).unwrap();
        write(
            "Cargo.toml",
            "[package]\nname = \"game\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\
             [dependencies]\ndependency = { path = \"dependency\" }\n[workspace]\n",
        );
        write("src/main.rs", "fn main() {}\n");
        write("build.rs", super::BUILD_SCRIPT);
        write("jobs.rs", include_str!("../jobs.rs"));
        write("clang.rs", include_str!("../clang.rs"));
        write(
            "dependency/Cargo.toml",
            "[package]\nname = \"dependency\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        );
        write("dependency/src/lib.rs", "");
        for module in 0..16 {
            write(&format!("llvm/shard{module:03}.ll"), "");
        }
        for (path, script) in [("clang", CLANG), ("rustc", RUSTC)] {
            write(path, script);
            fs::set_permissions(root.join(path), fs::Permissions::from_mode(0o755)).unwrap();
        }
        Game(root)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// `cargo check`, which runs the build script but does not link the stand-in's objects.
    fn cargo(&self, jobs: usize) -> Command {
        let mut cargo = Command::new(std::env::var_os("CARGO").unwrap_or("cargo".into()));
        cargo
            .args(["check", "--offline", "--target-dir"])
            .arg(self.path("target"))
            .current_dir(&self.0)
            .env("CARGO_BUILD_JOBS", jobs.to_string())
            .env("ALCHEMII_CLANG", self.path("clang"))
            .env("RUSTC_WRAPPER", self.path("rustc"))
            .env("JOBS_LOG", self.path("log"))
            .env("JOBS_OVERLAP", "1");
        for variable in [
            "CARGO_MAKEFLAGS",
            "MAKEFLAGS",
            "MFLAGS",
            "ALCHEMII_LLVM_JOBS",
            "RUSTC_WORKSPACE_WRAPPER",
        ] {
            cargo.env_remove(variable);
        }
        cargo
    }

    /// The most clang and rustc processes the log shows at once, and the most clang alone.
    fn peaks(&self) -> (i32, i32) {
        let log = fs::read_to_string(self.path("log")).unwrap();
        let (mut all, mut clang, mut peaks) = (0, 0, (0, 0));
        for line in log.lines() {
            let change = if line.starts_with('+') { 1 } else { -1 };
            all += change;
            if line.ends_with("clang") {
                clang += change;
            }
            peaks = (peaks.0.max(all), peaks.1.max(clang));
        }
        assert_eq!((all, clang), (0, 0), "{log}");
        assert_eq!(log.matches("+ clang").count(), 16, "{log}");
        peaks
    }
}

impl Drop for Game {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn run(cargo: &mut Command) -> Output {
    let output = cargo.output().unwrap();
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{errors}");
    output
}

fn warnings(output: &Output) -> usize {
    String::from_utf8_lossy(&output.stderr)
        .matches("cannot share Cargo's job tokens")
        .count()
}

/// A fifo that blocks nobody who opens it: the returned handle holds both ends.
fn fifo(path: &Path) -> fs::File {
    let status = Command::new("mkfifo").arg(path).status().unwrap();
    assert!(status.success());
    let flags = OFlags::RDWR | OFlags::NONBLOCK | OFlags::CLOEXEC;
    rustix::fs::open(path, flags, Mode::empty()).unwrap().into()
}

/// Asserts that the jobserver holds exactly the one token the test put in.
fn assert_one_token(mut jobserver: impl Read) {
    let mut tokens = [0; 8];
    assert_eq!(jobserver.read(&mut tokens).unwrap(), 1);
    assert_eq!(tokens[0], b'+');
    let error = jobserver.read(&mut tokens).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
}

#[test]
fn clang_and_rustc_share_cargos_job_count() {
    let game = Game::new("cargo");
    let output = run(&mut game.cargo(2));
    // Both at once while the dependency compiles, then two clang jobs.
    assert_eq!(game.peaks(), (2, 2));
    assert_eq!(warnings(&output), 0);
}

#[test]
fn one_cargo_job_runs_one_clang_whatever_the_pool_size() {
    let game = Game::new("single");
    let mut cargo = game.cargo(1);
    run(cargo.env("ALCHEMII_LLVM_JOBS", "4").env("JOBS_OVERLAP", ""));
    assert_eq!(game.peaks(), (1, 1));
}

#[test]
fn clang_takes_tokens_from_an_inherited_pipe_that_does_not_block() {
    let game = Game::new("pipe");
    let (read, mut write) = io::pipe().unwrap();
    rustix::fs::fcntl_setfl(&read, OFlags::NONBLOCK).unwrap();
    rustix::io::fcntl_setfd(&read, FdFlags::empty()).unwrap();
    rustix::io::fcntl_setfd(&write, FdFlags::empty()).unwrap();
    write.write_all(b"+").unwrap();
    let auth = format!("{},{}", read.as_raw_fd(), write.as_raw_fd());
    let output = run(game
        .cargo(8)
        .env("CARGO_MAKEFLAGS", format!("-j --jobserver-auth={auth}")));
    assert_eq!(game.peaks(), (2, 2));
    assert_eq!(warnings(&output), 0);
    assert_one_token(read);
}

#[test]
fn clang_takes_tokens_from_a_fifo() {
    let game = Game::new("fifo");
    let path = game.path("jobserver");
    let mut tokens = fifo(&path);
    tokens.write_all(b"+").unwrap();
    let auth = format!("-j --jobserver-auth=fifo:{}", path.display());
    let output = run(game.cargo(8).env("CARGO_MAKEFLAGS", auth));
    assert_eq!(game.peaks(), (2, 2));
    assert_eq!(warnings(&output), 0);
    assert_one_token(tokens);
}

#[test]
fn a_jobserver_that_cannot_be_opened_is_reported_once() {
    let game = Game::new("missing");
    let path = game.path("jobserver");
    let mut tokens = fifo(&path);
    tokens.write_all(b"+").unwrap();
    let auth = format!("-j --jobserver-auth=fifo:{}", path.display());
    // Cargo has the fifo open before it starts rustc, which then unlinks it.
    let output = run(game
        .cargo(3)
        .env("CARGO_MAKEFLAGS", auth)
        .env("JOBS_REMOVE", &path));
    assert_eq!(game.peaks().1, 3);
    assert_eq!(warnings(&output), 1);
    assert_one_token(tokens);
}
