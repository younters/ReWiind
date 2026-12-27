//! Which compiler writes a game's machine code, and the threads that run our own
//! (`alchemii-codegen`). Game libraries for ARM Macs and ARM Linux use ours, every other native
//! build LLVM's (clang). `alchemii build --compiler <name>` or `ALCHEMII_COMPILER=<name>`
//! chooses:
//!
//! - `alchemii`: our own. Clang compiles the functions it refuses.
//! - `alchemii-strict`: our own. A refused function stops the build; for tests and benches. Leaves
//!   the text of a program's modules in its build folder.
//! - `alchemii:100-200`: our own for the functions with these indices only, to find a bad one.
//! - `llvm`: clang.

use alchemii_codegen::{Options, Target};
use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::{fs, io, thread};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compiler {
    Llvm,
    Alchemii {
        strict: bool,
        range: Option<(u32, u32)>,
    },
}

impl Compiler {
    pub fn parse(text: &str) -> io::Result<Self> {
        let own = |strict, range| Ok(Self::Alchemii { strict, range });
        match text {
            "llvm" => return Ok(Self::Llvm),
            "alchemii" => return own(false, None),
            "alchemii-strict" => return own(true, None),
            _ => {}
        }
        let range = text.strip_prefix("alchemii:").and_then(|range| {
            let (low, high) = range.split_once('-')?;
            Some((low.parse().ok()?, high.parse().ok()?))
        });
        if range.is_some() {
            return own(false, range);
        }
        Err(io::Error::other(format!(
            "unknown compiler {text:?}: use alchemii, alchemii-strict, alchemii:100-200 or llvm"
        )))
    }

    /// The compiler of a build that names none on its command line: the environment's, else
    /// ours for a game library where it is measured to be as good.
    pub fn default(target: &str, library: bool) -> io::Result<Self> {
        match std::env::var("ALCHEMII_COMPILER") {
            Ok(text) if !text.is_empty() => Self::parse(&text),
            _ if library
                && matches!(target, "aarch64-apple-darwin" | "aarch64-unknown-linux-gnu") =>
            {
                Ok(Self::Alchemii {
                    strict: false,
                    range: None,
                })
            }
            _ => Ok(Self::Llvm),
        }
    }
}

#[derive(Clone)]
pub struct Setting {
    target: Target,
    strict: bool,
    range: Option<(u32, u32)>,
    /// Whether to leave the text of each module next to its object: the tests read it. Not for
    /// a library, whose text is large.
    text: bool,
}

static SETTING: OnceLock<Option<Setting>> = OnceLock::new();

/// Takes the compiler for a build of `target`. Returns what the stage keys must include.
pub fn configure(
    target: &str,
    play: bool,
    library: bool,
    compiler: Compiler,
) -> io::Result<Option<String>> {
    let setting = match SETTING.get() {
        Some(setting) => setting,
        None => {
            // Wasm code has its own emitter, and ours writes Play code only.
            let read = if play && !target.starts_with("wasm32") {
                setting(target, library, compiler)?
            } else {
                None
            };
            SETTING.get_or_init(|| read)
        }
    };
    Ok(setting.as_ref().map(|s| {
        format!(
            "alchemii-code={VERSION}:strict={}:{:?}:{:?}",
            s.strict, s.range, s.target
        )
    }))
}

fn setting(triple: &str, library: bool, compiler: Compiler) -> io::Result<Option<Setting>> {
    let Compiler::Alchemii { strict, range } = compiler else {
        return Ok(None);
    };
    let target = Target::from_triple(triple).ok_or_else(|| {
        io::Error::other(format!(
            "Alchemii's own compiler does not write code for {triple}. Use --compiler llvm"
        ))
    })?;
    Ok(Some(Setting {
        target,
        strict,
        range,
        text: strict && !library,
    }))
}

/// The version of our code generator. The stage keys also hold a digest of this executable,
/// so a change without a new version reuses nothing either.
const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The file in the emitted source that says what our code generator compiled.
pub const SUMMARY: &str = "compiled.json";

/// What our code generator did in one build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct Summary {
    /// Functions it compiled.
    pub own: usize,
    /// Functions clang has to compile.
    pub clang: usize,
}

/// The function index in a name the emitter gives a region's code.
fn index(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("alchemii_play_f").or_else(|| {
        let (shard, index) = name.strip_prefix("alchemii_shard")?.split_once("::f")?;
        shard.parse::<u32>().ok()?;
        Some(index)
    })?;
    digits.parse().ok()
}

/// One line for each refused function: where the game has it, and the reason.
fn list(left: &[(String, String)], place: &dyn Fn(u32) -> Option<String>) -> String {
    const SHOWN: usize = 20;
    let mut text = String::new();
    for (name, why) in left.iter().take(SHOWN) {
        let place = index(name).and_then(place);
        let place = place
            .map(|place| format!(" at {place}"))
            .unwrap_or_default();
        text += &format!("\n  {name}{place}: {why}");
    }
    if left.len() > SHOWN {
        text += &format!("\n  and {} more", left.len() - SHOWN);
    }
    text
}

/// Every function a module defines, for a module that is refused whole.
fn defined(text: &str) -> impl Iterator<Item = &str> {
    text.lines().filter_map(|line| {
        let name = line.strip_prefix("define ")?.split_once('@')?.1;
        Some(name.split_once('(')?.0.trim_matches('"'))
    })
}

pub fn enabled() -> bool {
    target().is_some()
}

/// What our code generator writes code for, if this build uses it.
pub fn target() -> Option<Target> {
    SETTING.get()?.as_ref().map(|setting| setting.target)
}

/// The build script's line that links the objects written here.
pub const LINK: &str = r#"for entry in fs::read_dir(&source).unwrap().flatten() {
        if entry.path().extension().is_some_and(|extension| extension == "o") {
            println!("cargo:rustc-link-arg-bins={}", entry.path().display());
        }
    }
    println!("cargo:rerun-if-changed=llvm");"#;

/// Compiles modules on several threads as they are written.
pub struct Pool<'a> {
    setting: &'a Setting,
    send: Mutex<Option<SyncSender<(PathBuf, String)>>>,
    receive: Mutex<Receiver<(PathBuf, String)>>,
    functions: AtomicUsize,
    bytes: AtomicU64,
    left: Mutex<Vec<(String, String)>>,
    failure: Mutex<Option<io::Error>>,
    progress: Progress,
    busy: AtomicU64,
    counts: Mutex<alchemii_codegen::Counts>,
}

impl Pool<'_> {
    fn work(&self) {
        loop {
            let next = self.receive.lock().map(|r| r.recv());
            let Ok(Ok((path, text))) = next else { return };
            let start = std::time::Instant::now();
            if let Err(error) = self.compile(&path, &text) {
                eprintln!("{}: {error}", path.display());
                if let Ok(mut failure) = self.failure.lock() {
                    *failure = Some(error);
                }
            }
            self.progress.step();
            let spent = start.elapsed().as_millis() as u64;
            self.busy.fetch_add(spent, Ordering::Relaxed);
        }
    }

    /// Our code generator's answer for a module. A panic in it is a refusal like any other.
    fn generate(
        &self,
        text: &str,
        options: &Options<'_>,
    ) -> Result<alchemii_codegen::Output, String> {
        catch_unwind(AssertUnwindSafe(|| {
            alchemii_codegen::compile(text, options)
        }))
        .unwrap_or_else(|_| Err("the code generator crashed".into()))
        .map_err(|error| error.to_string())
    }

    fn compile(&self, path: &Path, text: &str) -> io::Result<()> {
        if self.setting.text {
            fs::write(path.with_extension("ll.txt"), text)?;
        }
        match self.compile_module(path, text)? {
            None => Ok(()),
            Some(why) if self.setting.strict => Err(io::Error::other(why)),
            Some(why) => {
                if let Ok(mut left) = self.left.lock() {
                    left.extend(defined(text).map(|name| (name.to_owned(), why.clone())));
                }
                fs::write(path, text)
            }
        }
    }

    /// Writes the module's object, and what is left for clang. Returns why when nothing in it
    /// can be compiled.
    fn compile_module(&self, path: &Path, text: &str) -> io::Result<Option<String>> {
        let wanted = |name: &str| {
            let index = name
                .starts_with("alchemii_play_f")
                .then(|| index(name))
                .flatten();
            match (self.setting.range, index) {
                (Some((low, high)), Some(n)) => low <= n && n <= high,
                (Some(_), None) => false,
                (None, _) => true,
            }
        };
        let options = |part| Options {
            target: self.setting.target,
            want: if part { Some(&wanted) } else { None },
        };
        let limited = self.setting.range.is_some();
        let left = |out: &alchemii_codegen::Output| {
            if let Ok(mut left) = self.left.lock() {
                left.extend_from_slice(&out.rejected);
            }
        };
        let mut out = match self.generate(text, &options(limited)) {
            Ok(out) => out,
            Err(why) => return Ok(Some(why)),
        };
        let whole = out.complete() && !limited;
        if !whole && self.setting.strict {
            left(&out);
            return Ok(None);
        }
        if !whole && !limited {
            // The tables stay with what clang compiles.
            let refused = std::mem::take(&mut out.rejected);
            out = match self.generate(text, &options(true)) {
                Ok(out) => out,
                Err(why) => return Ok(Some(why)),
            };
            if let Ok(mut left) = self.left.lock() {
                left.extend(refused);
            }
        }
        if !whole {
            let gone: HashSet<&str> = out.compiled.iter().map(|c| c.0.as_str()).collect();
            fs::write(path, alchemii_codegen::strip(text, &gone))?;
        }
        if !out.compiled.is_empty() {
            fs::write(path.with_extension("o"), &out.object)?;
        }
        self.functions
            .fetch_add(out.compiled.len(), Ordering::Relaxed);
        let bytes: u64 = out.compiled.iter().map(|c| u64::from(c.1)).sum();
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
        if let Ok(mut counts) = self.counts.lock() {
            *counts += out.counts;
        }
        if limited {
            left(&out);
        }
        Ok(None)
    }

    /// Hands over a module that would be written to `path` for clang.
    pub fn add(&self, path: PathBuf, text: String) {
        if let Ok(send) = self.send.lock()
            && let Some(send) = &*send
        {
            let _ = send.send((path, text));
        }
    }
}

/// "<done> <total>" modules in the file `ALCHEMII_PROGRESS` names, for the home menu.
struct Progress {
    file: Option<PathBuf>,
    done: Mutex<usize>,
    total: usize,
}

impl Progress {
    fn new(total: usize) -> Self {
        let progress = Self {
            file: std::env::var_os("ALCHEMII_PROGRESS").map(PathBuf::from),
            done: Mutex::new(0),
            total,
        };
        progress.write(0);
        progress
    }

    fn write(&self, done: usize) {
        if let Some(file) = &self.file {
            let _ = fs::write(file, format!("{done} {}", self.total));
        }
    }

    fn step(&self) {
        // Written under the lock, so the count never goes back.
        if let Ok(mut done) = self.done.lock() {
            *done += 1;
            self.write(*done);
        }
    }
}

/// Runs `body`, which hands over `modules` modules, with the pool if this build uses our code
/// generator, and says what it compiled. `place` tells where the game has the function with an
/// index.
pub fn with_pool(
    modules: usize,
    place: &dyn Fn(u32) -> Option<String>,
    body: impl FnOnce(Option<&Pool<'_>>) -> io::Result<()>,
) -> io::Result<Option<Summary>> {
    match SETTING.get().and_then(Option::as_ref) {
        Some(setting) => {
            let clang = || match crate::pipeline::clang() {
                Ok(_) => Ok(()),
                Err(error) => Err(error.to_string()),
            };
            run(setting, modules, place, &clang, |pool| body(Some(pool))).map(Some)
        }
        None => body(None).map(|()| None),
    }
}

fn run(
    setting: &Setting,
    modules: usize,
    place: &dyn Fn(u32) -> Option<String>,
    clang: &dyn Fn() -> Result<(), String>,
    body: impl FnOnce(&Pool<'_>) -> io::Result<()>,
) -> io::Result<Summary> {
    let jobs = crate::pipeline::cargo_jobs()
        .or_else(|| std::env::var("CARGO_BUILD_JOBS").ok()?.parse().ok())
        .unwrap_or(4)
        .max(1);
    let (send, receive) = sync_channel(jobs);
    let pool = Pool {
        setting,
        send: Mutex::new(Some(send)),
        receive: Mutex::new(receive),
        functions: AtomicUsize::new(0),
        bytes: AtomicU64::new(0),
        left: Mutex::new(Vec::new()),
        failure: Mutex::new(None),
        progress: Progress::new(modules),
        busy: AtomicU64::new(0),
        counts: Mutex::default(),
    };
    thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| pool.work());
        }
        let result = body(&pool);
        if let Ok(mut send) = pool.send.lock() {
            *send = None;
        }
        result
    })?;
    if let Ok(Some(error)) = pool.failure.into_inner() {
        return Err(error);
    }
    let mut left = pool.left.into_inner().unwrap_or_default();
    // The threads finish in any order.
    left.sort_unstable();
    let summary = Summary {
        own: pool.functions.into_inner(),
        clang: left.len(),
    };
    eprintln!(
        "native code: {} functions, {:.1} MB, {:.1} s of compiling; {} refused",
        summary.own,
        pool.bytes.into_inner() as f64 / 1e6,
        pool.busy.into_inner() as f64 / 1e3,
        left.iter().filter(|l| l.1 != NOT_ASKED).count(),
    );
    eprintln!("  added: {}", pool.counts.into_inner().unwrap_or_default());
    if left.is_empty() {
        return Ok(summary);
    }
    let count = match left.len() {
        1 => "1 function".to_owned(),
        n => format!("{n} functions"),
    };
    if setting.strict {
        return Err(io::Error::other(format!(
            "Alchemii's own compiler refused {count} (--compiler alchemii gives them to clang):{}",
            list(&left, place)
        )));
    }
    if let Err(error) = clang() {
        return Err(io::Error::other(format!(
            "Alchemii's own compiler could not compile {count} of this game, and clang, which \
             compiles such functions, cannot run. {error}:{}",
            list(&left, place)
        )));
    }
    left.retain(|l| l.1 != NOT_ASKED);
    eprintln!("{count} go to clang:{}", list(&left, place));
    Ok(summary)
}

/// The generator's reason for a function outside the asked range.
const NOT_ASKED: &str = "not asked for";

#[cfg(test)]
mod tests {
    use super::*;

    const ARM: &str = "aarch64-apple-darwin";
    const ARM_LINUX: &str = "aarch64-unknown-linux-gnu";

    #[test]
    fn compilers_have_names() {
        let own = |strict, range| Compiler::Alchemii { strict, range };
        for (text, compiler) in [
            ("llvm", Compiler::Llvm),
            ("alchemii", own(false, None)),
            ("alchemii-strict", own(true, None)),
            ("alchemii:100-200", own(false, Some((100, 200)))),
        ] {
            assert_eq!(Compiler::parse(text).unwrap(), compiler);
        }
        for text in ["", "1", "clang", "alchemii:", "alchemii:7"] {
            assert!(Compiler::parse(text).is_err(), "{text}");
        }
        let odd = "riscv64gc-unknown-linux-gnu";
        assert!(setting(odd, true, own(false, None)).is_err());
        assert!(setting(odd, true, Compiler::Llvm).unwrap().is_none());
        assert!(setting(ARM, true, own(false, None)).unwrap().is_some());
    }

    #[test]
    fn only_arm_libraries_default_to_ours() {
        if std::env::var_os("ALCHEMII_COMPILER").is_some() {
            return;
        }
        let ours = |target, library| Compiler::default(target, library).unwrap() != Compiler::Llvm;
        for arm in [ARM, ARM_LINUX] {
            assert!(ours(arm, true));
            assert!(!ours(arm, false));
        }
        assert!(!ours("x86_64-unknown-linux-gnu", true));
        assert!(!ours("x86_64-apple-darwin", true));
    }

    #[test]
    fn refusals_name_the_place() {
        let left = [
            ("alchemii_play_f7".to_owned(), "too large".to_owned()),
            ("alchemii_shard001::f8".to_owned(), "odd".to_owned()),
            ("play_flush_3".to_owned(), "other".to_owned()),
        ];
        let text = list(&left, &|index| Some(format!("0x8000{index:04x}")));
        assert!(text.contains("\n  alchemii_play_f7 at 0x80000007: too large"));
        assert!(text.contains("\n  alchemii_shard001::f8 at 0x80000008: odd"));
        assert!(text.contains("\n  play_flush_3: other"));
    }

    /// One function of the module is beyond our generator: clang gets that one, a strict build
    /// stops, and a build without clang says so.
    #[test]
    fn clang_gets_only_what_ours_refuses() {
        refused_functions_go_to_clang(ARM, "arm64-apple-macosx11.0");
        refused_functions_go_to_clang(ARM_LINUX, "aarch64-unknown-linux-gnu");
    }

    fn refused_functions_go_to_clang(target: &str, triple: &str) {
        const FUNCTIONS: &str = "\
define i64 @alchemii_play_f1(i64 %a) {
  %b = add i64 %a, 1
  ret i64 %b
}

define i64 @alchemii_play_f2(i64 %a) {
  %b = call i64 asm \"nop\", \"=r,0\"(i64 %a)
  ret i64 %b
}
";
        let module = format!("target triple = \"{triple}\"\n\n{FUNCTIONS}");
        let dir = crate::pipeline::Temporary::new(&std::env::temp_dir(), "native").unwrap();
        let path = dir.0.join("shard000.ll");
        let go = |text: &str, strict, clang: &dyn Fn() -> Result<(), String>| {
            let _ = fs::remove_file(&path);
            let _ = fs::remove_file(path.with_extension("o"));
            let compiler = Compiler::Alchemii {
                strict,
                range: None,
            };
            let setting = setting(target, true, compiler).unwrap().unwrap();
            let place = |index| Some(format!("0x8000{index:04x}"));
            run(&setting, 1, &place, clang, |pool| {
                pool.add(path.clone(), text.to_owned());
                Ok(())
            })
        };
        let there = || Ok(());
        assert_eq!(
            go(&module, false, &there).unwrap(),
            Summary { own: 1, clang: 1 }
        );
        let rest = fs::read_to_string(&path).unwrap();
        assert!(rest.contains("define i64 @alchemii_play_f2"), "{rest}");
        assert!(!rest.contains("define i64 @alchemii_play_f1"), "{rest}");
        assert!(path.with_extension("o").is_file());

        let error = go(&module, true, &there).unwrap_err().to_string();
        assert!(error.contains("alchemii_play_f2 at 0x80000002"), "{error}");
        let error = go(&module, false, &|| Err("No clang".into()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("1 function of this game"), "{error}");
        assert!(error.contains("No clang"), "{error}");

        // Text the generator cannot read at all goes to clang whole.
        let odd = format!("{module}\n@odd\n");
        assert_eq!(
            go(&odd, false, &there).unwrap(),
            Summary { own: 0, clang: 2 }
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), odd);
        assert!(go(&odd, true, &there).is_err());
    }
}
