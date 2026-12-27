use crate::{
    emit::{self, native::Compiler},
    lift,
};
use alchemii_disc::{Disc, Metadata, Wad};
use alchemii_runtime::{Config, INTERFACE_VERSION};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Instant,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

pub use alchemii_runtime::desktop::Settings as Options;

/// The `--jobs` value for a Cargo build Alchemii starts (spec 05 section 8.4), or `None`
/// when `CARGO_BUILD_JOBS` is set and Cargo uses that.
pub(crate) fn cargo_jobs() -> Option<usize> {
    std::env::var_os("CARGO_BUILD_JOBS")
        .is_none()
        .then(crate::jobs::machine_jobs)
}

fn rustc(args: &[&str]) -> Result<String> {
    let result = Command::new("rustc").args(args).output().map_err(|error| {
        format!(
            "Rust toolchain unavailable ({error}). Install it with rustup toolchain install stable"
        )
    })?;
    if result.status.success() {
        Ok(String::from_utf8(result.stdout)?)
    } else {
        Err(format!(
            "rustc {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&result.stderr)
        )
        .into())
    }
}

pub fn host_target() -> Result<String> {
    rustc(&["-vV"])?
        .lines()
        .find_map(|line| line.strip_prefix("host: ").map(str::to_owned))
        .ok_or_else(|| "rustc did not report a host target".into())
}

fn check_target(target: &str) -> Result<()> {
    let path = rustc(&["--print", "target-libdir", "--target", target])?;
    let dir = Path::new(path.trim());
    let available = fs::read_dir(dir).ok().is_some_and(|files| {
        files
            .flatten()
            .any(|file| file.file_name().to_string_lossy().starts_with("libstd-"))
    });
    if !available {
        return Err(format!(
            "Rust target {target} is missing. Install it with rustup target add {target}"
        )
        .into());
    }
    Ok(())
}

/// The clang that compiles translated code in stage 5 (spec 01 section 2), and its version
/// output, which identifies the build for the cache key.
pub(crate) fn clang() -> Result<(String, String)> {
    let path = crate::clang::path();
    let install = if cfg!(target_os = "macos") {
        "xcode-select --install"
    } else if cfg!(windows) {
        "winget install LLVM.LLVM"
    } else {
        "your system's clang package (for example apt install clang)"
    };
    let result = Command::new(&path)
        .arg("--version")
        .output()
        .map_err(|error| {
            format!("clang unavailable ({error}). Install it with {install}, or set ALCHEMII_CLANG")
        })?;
    if !result.status.success() {
        return Err(format!(
            "clang unavailable ({path} --version: {}). Install it with {install}, or set ALCHEMII_CLANG",
            String::from_utf8_lossy(&result.stderr).trim()
        )
        .into());
    }
    Ok((path, String::from_utf8(result.stdout)?))
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn fingerprint(input: &Path) -> io::Result<String> {
    fn add(hash: &mut Sha256, path: &Path, relative: &Path) -> io::Result<()> {
        let name = relative.as_os_str().as_encoded_bytes();
        hash.update((name.len() as u64).to_be_bytes());
        hash.update(name);
        if path.is_dir() {
            hash.update(b"d");
            let mut entries = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
            entries.sort_unstable_by_key(|entry| entry.file_name());
            for entry in entries {
                if entry.file_type()?.is_symlink() {
                    return Err(io::Error::other(format!(
                        "disc or runtime input contains a symbolic link: {}",
                        entry.path().display()
                    )));
                }
                add(hash, &entry.path(), &relative.join(entry.file_name()))?;
            }
            hash.update(b"e");
        } else {
            hash.update(b"f");
            let file = File::open(path)?;
            if !file.metadata()?.is_file() {
                return Err(io::Error::other(format!(
                    "{} is not a regular file",
                    path.display()
                )));
            }
            hash.update(file.metadata()?.len().to_be_bytes());
            let mut reader = io::BufReader::with_capacity(1024 * 1024, file);
            loop {
                let data = reader.fill_buf()?;
                if data.is_empty() {
                    break;
                }
                hash.update(data);
                let size = data.len();
                reader.consume(size);
            }
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    if input.is_dir() {
        for path in ["sys", "files"] {
            add(&mut hash, &input.join(path), Path::new(path))?;
        }
    } else {
        add(&mut hash, input, Path::new(""))?;
    }
    Ok(hex(hash.finalize()))
}

// No other user needs access to build scratch space. In particular the
// server's site audit cannot tell where a cached script came from.
fn private_builder() -> fs::DirBuilder {
    #[cfg(unix)]
    {
        let mut builder = fs::DirBuilder::new();
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder
    }
    #[cfg(not(unix))]
    fs::DirBuilder::new()
}

pub(crate) fn private_directory(path: &Path) -> io::Result<()> {
    private_builder().recursive(true).create(path)?;
    #[cfg(unix)]
    {
        use rustix::fs::{Mode, OFlags, fchmod, fstat, open};
        let dir = open(
            path,
            OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let stat = fstat(&dir)?;
        if stat.st_uid != rustix::process::geteuid().as_raw() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "web cache belongs to another user",
            ));
        }
        let mode = Mode::from_raw_mode(stat.st_mode as _);
        if mode.intersects(Mode::RWXG | Mode::RWXO) {
            fchmod(dir, mode - (Mode::RWXG | Mode::RWXO))?;
        }
    }
    Ok(())
}

// Seal only newly generated bytes inside our private staging directory.
// Previously shared entries might already have changed. Rebuild them.
#[cfg(unix)]
fn cache_permissions(path: &Path, fresh: bool) -> io::Result<bool> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let meta = path.symlink_metadata()?;
    if meta.uid() != rustix::process::geteuid().as_raw() || !(meta.is_file() || meta.is_dir()) {
        return Ok(false);
    }
    if meta.mode() & 0o022 != 0 {
        if !fresh || meta.is_file() && meta.nlink() > 1 {
            return Ok(false);
        }
        fs::set_permissions(path, fs::Permissions::from_mode(meta.mode() & !0o022))?;
    }
    if meta.is_dir() {
        for entry in fs::read_dir(path)? {
            if !cache_permissions(&entry?.path(), fresh)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

struct Cache {
    #[cfg(unix)]
    web: bool,
    path: PathBuf,
    seed: String,
    uncached: Option<Temporary>,
    /// Bytes of the entries this build made, by stage.
    written: RefCell<BTreeMap<u8, u64>>,
}

impl Cache {
    fn new(out: &Path, no_cache: bool, web: bool) -> Result<Self> {
        let shared = out.join(".cache");
        if web {
            private_directory(out)?;
            private_directory(&shared)?;
        } else {
            fs::create_dir_all(&shared)?;
        }
        let uncached = if no_cache {
            Some(Temporary::new(&shared, "uncached")?)
        } else {
            None
        };
        let path = uncached.as_ref().map_or(shared, |temp| temp.0.clone());
        let mut hash = Sha256::new();
        hash.update(fs::read(std::env::current_exe()?)?);
        let seed = hex(hash.finalize());
        Ok(Self {
            #[cfg(unix)]
            web,
            path,
            seed,
            uncached,
            written: RefCell::default(),
        })
    }

    fn reusable(&self, path: &Path) -> bool {
        #[cfg(unix)]
        if self.web {
            return cache_permissions(path, false).unwrap_or(false);
        }
        #[cfg(not(unix))]
        let _ = path;
        true
    }

    fn key(&self, stage: u8, input: &str) -> String {
        stage_key(&self.seed, stage, INTERFACE_VERSION, input)
    }

    fn source_keys(&self, digest: &str, learned: &str, config: Config) -> [String; 4] {
        let open = self.key(1, digest);
        let discover = self.key(2, &format!("{open}:learned:{learned}"));
        let lower = self.key(3, &discover);
        let emit = self.key(4, &format!("{lower}:{config:?}"));
        [open, discover, lower, emit]
    }

    fn build_key(&self, source: &str, target: &str, compiler: &str) -> String {
        self.key(5, &format!("{source}:{target}:{compiler}"))
    }

    fn json<T: Serialize + DeserializeOwned>(
        &self,
        stage: u8,
        key: &str,
        produce: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let started = Instant::now();
        let path = self.path.join(format!("{stage}-{key}.json"));
        if self.reusable(&path)
            && let Ok(file) = File::open(&path)
            && let Ok(value) = serde_json::from_reader(io::BufReader::new(file))
        {
            report(stage, true, started);
            return Ok(value);
        }
        let value = produce()?;
        if self.uncached.is_some() {
            // Nothing would read the file.
            report(stage, false, started);
            return Ok(value);
        }
        let temp = Temporary::new(&self.path, "json")?;
        let mut file = io::BufWriter::new(crate::web::create_asset(&temp.0.join("data"))?);
        serde_json::to_writer(&mut file, &value)?;
        file.flush()?;
        file.get_ref().sync_all()?;
        self.wrote(stage, file.get_ref().metadata()?.len());
        fs::rename(temp.0.join("data"), &path)?;
        report(stage, false, started);
        Ok(value)
    }

    fn directory(
        &self,
        stage: u8,
        key: &str,
        produce: impl FnOnce(&Path) -> Result<()>,
    ) -> Result<PathBuf> {
        let started = Instant::now();
        let path = self.path.join(format!("{stage}-{key}"));
        if path.join(".complete").is_file() && self.reusable(&path) {
            report(stage, true, started);
            return Ok(path);
        }
        let temp = Temporary::new(&self.path, "directory")?;
        if path.symlink_metadata().is_ok() && !self.reusable(&path) {
            fs::rename(&path, temp.0.join("rejected"))?;
        }
        let artifact = temp.0.join("artifact");
        private_builder().create(&artifact)?;
        produce(&artifact)?;
        File::create(artifact.join(".complete"))?.sync_all()?;
        self.wrote(stage, tree_size(&artifact)?);
        #[cfg(unix)]
        if self.web && !cache_permissions(&artifact, true)? {
            return Err("unexpected file in generated web cache entry".into());
        }
        if let Err(error) = fs::rename(&artifact, &path)
            && !(path.join(".complete").is_file() && self.reusable(&path))
        {
            return Err(error.into());
        }
        report(stage, false, started);
        Ok(path)
    }
}

impl Cache {
    fn wrote(&self, stage: u8, bytes: u64) {
        *self.written.borrow_mut().entry(stage).or_default() += bytes;
    }

    /// Prints what the build wrote, without the files Cargo makes, and the most memory it held.
    /// `copied` is what it wrote outside its cache.
    fn report_cost(&self, copied: u64) {
        let written = self.written.borrow();
        let total = written.values().sum::<u64>() + copied;
        let mut text = format!("disk: {} written", size(total));
        let mut before = " (";
        for (stage, &bytes) in written.iter() {
            text += &format!("{before}stage {stage} {}", size(bytes));
            before = ", ";
        }
        text += &format!("{before}copies {})", size(copied));
        if let Some([own, child]) = peak_memory() {
            text += &format!(
                "; peak memory: {}, largest program it ran {}",
                size(own),
                size(child)
            );
        }
        eprintln!("{text}");
    }
}

fn size(bytes: u64) -> String {
    let megabytes = bytes as f64 / 1e6;
    if megabytes < 1000.0 {
        format!("{megabytes:.1} MB")
    } else {
        format!("{:.2} GB", megabytes / 1e3)
    }
}

/// The bytes of the files under `path`.
fn tree_size(path: &Path) -> io::Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        total += if entry.file_type()?.is_dir() {
            tree_size(&entry.path())?
        } else {
            entry.metadata()?.len()
        };
    }
    Ok(total)
}

/// The most resident memory this process held, and the most any program it waited for held.
#[cfg(unix)]
#[allow(unsafe_code)]
fn peak_memory() -> Option<[u64; 2]> {
    let peak = |who| {
        let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
        // SAFETY: getrusage fills the structure it is given, which is valid when zeroed.
        let usage = unsafe {
            if libc::getrusage(who, usage.as_mut_ptr()) != 0 {
                return None;
            }
            usage.assume_init()
        };
        // Bytes on Apple systems, KiB elsewhere.
        let unit = if cfg!(target_vendor = "apple") {
            1
        } else {
            1024
        };
        Some(u64::try_from(usage.ru_maxrss).ok()? * unit)
    };
    Some([peak(libc::RUSAGE_SELF)?, peak(libc::RUSAGE_CHILDREN)?])
}

#[cfg(not(unix))]
fn peak_memory() -> Option<[u64; 2]> {
    None
}

fn stage_key(seed: &str, stage: u8, interface: u32, input: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(seed.as_bytes());
    hash.update([stage]);
    hash.update(interface.to_be_bytes());
    hash.update(input.as_bytes());
    hex(hash.finalize())
}

pub(crate) struct Temporary(pub(crate) PathBuf);
impl Temporary {
    pub(crate) fn new(parent: &Path, purpose: &str) -> io::Result<Self> {
        for count in 0.. {
            let path = parent.join(format!(".{purpose}-{}-{count}.tmp", std::process::id()));
            match private_builder().create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        unreachable!("exhausted temporary directory names");
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn report(stage: u8, hit: bool, started: Instant) {
    eprintln!(
        "stage {stage}: {} ({:.3}s)",
        if hit { "cache hit" } else { "built" },
        started.elapsed().as_secs_f64()
    );
}

/// Digest of the crate sources that stage 5 compiles into a game: every file under `root`
/// (the workspace's `crates` directory) by relative path and contents, skipping `target`,
/// `tests` and hidden directories, which no game build reads.
fn source_tree_digest(root: &Path) -> io::Result<String> {
    fn add(hash: &mut Sha256, root: &Path, directory: &Path) -> io::Result<()> {
        let mut entries = fs::read_dir(directory)?.collect::<io::Result<Vec<_>>>()?;
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = entry.path();
            let name = entry.file_name();
            let kind = entry.file_type()?;
            if kind.is_dir() {
                let name = name.to_string_lossy();
                if !(name.starts_with('.') || name == "target" || name == "tests") {
                    add(hash, root, &path)?;
                }
            } else if kind.is_file() {
                let relative = path.strip_prefix(root).unwrap_or(&path);
                let relative = relative.to_string_lossy();
                let bytes = fs::read(&path)?;
                hash.update((relative.len() as u64).to_le_bytes());
                hash.update(relative.as_bytes());
                hash.update((bytes.len() as u64).to_le_bytes());
                hash.update(&bytes);
            }
        }
        Ok(())
    }
    let mut hash = Sha256::new();
    add(&mut hash, root, root)?;
    Ok(hex(hash.finalize()))
}

/// Copies stage 4's source, with `link_code` linking the translated shards (IR and objects)
/// where the file system can. Returns the bytes copied.
fn copy_source(from: &Path, to: &Path, link_code: bool) -> io::Result<u64> {
    let mut copied = 0;
    fs::create_dir_all(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".complete" {
            continue;
        }
        let destination = to.join(name);
        if entry.file_type()?.is_dir() {
            copied += copy_source(&entry.path(), &destination, link_code)?;
        } else if !link_code
            || entry
                .path()
                .extension()
                .is_none_or(|ext| ext != "ll" && ext != "o")
            || fs::hard_link(entry.path(), &destination).is_err()
        {
            copied += fs::copy(entry.path(), destination)?;
        }
    }
    Ok(copied)
}

/// Deletes the objects our own code generator wrote to a source directory.
fn remove_objects(source: &Path) -> io::Result<()> {
    for directory in ["llvm", "library"] {
        let directory = source.join(directory);
        if directory.is_dir() {
            for object in crate::clang::files(&directory, "o")? {
                fs::remove_file(object)?;
            }
        }
    }
    Ok(())
}

fn output_file(out: &Path, target: &str) -> PathBuf {
    out.join(if target.starts_with("wasm32") {
        "alchemii-game.wasm"
    } else if target.contains("windows") {
        "alchemii-game.exe"
    } else {
        "alchemii-game"
    })
}

/// The file name of a game library (spec 01b).
const LIBRARY_FILE: &str = if cfg!(target_os = "macos") {
    "alchemii-game.dylib"
} else {
    "alchemii-game.so"
};

/// Whether the game library of `source` needs clang: to compile what our own code generator did
/// not, or, except on macOS, to run the linker.
fn needs_clang(source: &Path) -> Result<bool> {
    Ok(cfg!(not(target_os = "macos"))
        || source.join("library/game.ll").is_file()
        || !crate::clang::files(&source.join("llvm"), "ll")?.is_empty())
}

/// Compiles the shards in `source` and links them into the game library `output`. The linker
/// signs the library ad hoc on macOS, which Apple Silicon needs to load it. Returns the
/// objects.
fn link_library(
    source: &Path,
    scratch: &Path,
    output: &Path,
    target: &str,
    clang: &str,
) -> Result<Vec<PathBuf>> {
    let shards = source.join("llvm");
    let mut modules = crate::clang::files(&shards, "ll")?;
    let mut ready = crate::clang::files(&shards, "o")?;
    let library = source.join("library");
    modules.extend(crate::clang::files(&library, "ll")?);
    ready.extend(crate::clang::files(&library, "o")?);
    let number = |name| std::env::var(name).ok()?.parse::<usize>().ok();
    let jobs = number("ALCHEMII_LLVM_JOBS")
        .or_else(|| number("CARGO_BUILD_JOBS"))
        .unwrap_or_else(crate::jobs::clang_jobs)
        .max(1);
    let mut objects =
        crate::clang::compile(clang, target, &modules, scratch, jobs, &|_, work| work())?;
    // Objects an emitter wrote without going through clang.
    objects.extend(ready);
    let symbol = alchemii_runtime::game_library::SYMBOL;
    let mut linker = if cfg!(target_os = "macos") {
        // Apple's driver knows where the system libraries are.
        let mut linker = Command::new("cc");
        linker.args([
            "-dynamiclib",
            "-Wl,-dead_strip",
            &format!("-Wl,-exported_symbol,_{symbol}"),
            &format!("-Wl,-install_name,@rpath/{LIBRARY_FILE}"),
        ]);
        linker
    } else {
        // Only the descriptor is visible, so calls between shards are direct.
        let exports = scratch.join("exports");
        fs::write(&exports, format!("{{ global: {symbol}; local: *; }};\n"))?;
        let mut linker = Command::new(clang);
        linker.args(["-shared", "-Wl,--gc-sections", "-Wl,-z,defs"]);
        linker.arg(format!("-Wl,--version-script={}", exports.display()));
        if crate::clang::lld_installed() {
            linker.arg("-fuse-ld=lld");
        }
        linker
    };
    linker
        .arg(format!("--target={}", crate::clang::triple(target)))
        .arg("-o")
        .arg(output)
        .args(&objects);
    if cfg!(target_os = "linux") {
        linker.arg("-lm");
    }
    let result = linker
        .output()
        .map_err(|error| format!("cannot run the linker ({error})"))?;
    if !result.status.success() {
        return Err(format!(
            "linking the game library: {}",
            String::from_utf8_lossy(&result.stderr)
        )
        .into());
    }
    Ok(objects)
}

/// A list a run wrote to the build cache, and the digest of its bytes (empty when absent).
fn run_list(cache_root: &Path, name: &str) -> (Vec<alchemii_runtime::LearnedEntry>, String) {
    let path = cache_root.join(".cache").join(name);
    let bytes = fs::read(&path).unwrap_or_default();
    let list = if bytes.is_empty() {
        Vec::new()
    } else {
        serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            eprintln!("ignoring {}: {error}", path.display());
            Vec::new()
        })
    };
    (list, hex(Sha256::digest(&bytes)))
}

#[derive(Clone, Copy)]
pub struct BuildPolicy {
    pub no_cache: bool,
    pub translate: bool,
    /// Make a game library for the installed app instead of an executable (spec 01b).
    pub split: bool,
    /// What compiles native Play code.
    pub compiler: Compiler,
}

/// What compiled a game library, in `LIBRARY_RECORD` beside it.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub(crate) struct Compiled {
    /// `alchemii` (our own code generator) or `llvm`.
    pub compiler: String,
    pub version: String,
    /// The clang that compiled the functions our own code generator refused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clang: Option<String>,
    /// Functions each of the two compiled, when `compiler` is `alchemii`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub functions: Option<emit::native::Summary>,
}

/// The file beside a game library that says what compiled it.
const LIBRARY_RECORD: &str = "alchemii-game.json";

impl Compiled {
    /// `source` is stage 4's output, `clang` the version text of the clang that stage 5 ran and
    /// `seed` the digest of this executable, which tells development versions apart.
    fn new(source: &Path, clang: Option<&str>, seed: &str) -> Result<Self> {
        let clang = clang.map(|text| text.lines().next().unwrap_or_default().to_owned());
        let summary = source.join(emit::native::SUMMARY);
        Ok(if summary.is_file() {
            Self {
                compiler: "alchemii".into(),
                version: format!("{} ({})", env!("CARGO_PKG_VERSION"), &seed[..12]),
                clang,
                functions: Some(serde_json::from_slice(&fs::read(summary)?)?),
            }
        } else {
            Self {
                compiler: "llvm".into(),
                version: clang.unwrap_or_default(),
                clang: None,
                functions: None,
            }
        })
    }

    /// The record beside `library`.
    pub fn beside(library: &Path) -> Option<Self> {
        let bytes = fs::read(library.with_file_name(LIBRARY_RECORD)).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

impl std::fmt::Display for Compiled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.compiler, self.version)?;
        if let Some(functions) = self.functions {
            write!(
                f,
                ", {} functions, {} by clang",
                functions.own + functions.clang,
                functions.clang
            )?;
        }
        if let Some(clang) = &self.clang {
            write!(f, " ({clang})")?;
        }
        Ok(())
    }
}

type TierReport = (Vec<emit::Tier>, [(usize, usize); 2]);

pub fn build(
    input: &Path,
    out: &Path,
    target: &str,
    options: &Options,
    tier_options: &crate::tiers::TierOptions,
    BuildPolicy {
        no_cache,
        translate,
        split,
        compiler: native_compiler,
    }: BuildPolicy,
    web_cache: Option<&Path>,
) -> Result<PathBuf> {
    if tier_options
        .policy
        .is_some_and(|policy| policy != crate::tiers::Policy::Full)
        && !options.play_codegen
    {
        return Err("--play-tiers needs --play".into());
    }
    if split && !(options.play_codegen && translate) {
        return Err("--split needs --play and translated code".into());
    }
    if split && (cfg!(not(unix)) || target != crate::launcher::host()?) {
        return Err("--split builds for this system only, on macOS and Linux".into());
    }
    // Spec 05c §4.1: an explicit `--play-tiers` wins; else `profile` for the web where a
    // `--play-profile` marks a region hot, and `full` elsewhere.
    let web = target == "web";
    let policy = if options.play_codegen {
        tier_options.policy(web)
    } else {
        crate::tiers::Policy::Full
    };
    let variant;
    let out = if options.play_codegen && web_cache.is_none() {
        variant = out.join("play-v2");
        &variant
    } else if options.fast_float && web_cache.is_none() {
        variant = out.join("fast-float");
        &variant
    } else {
        out
    };
    if web && (options.window || options.gpu) {
        return Err("--target web selects its renderer at run time".into());
    }
    let requested_target = target;
    let target = if web {
        "wasm32-unknown-unknown"
    } else {
        target
    };
    let cache_root = if web {
        crate::web::output_directory(out, web_cache)?
    } else {
        out.into()
    };
    let start = Instant::now();
    let cache = Cache::new(&cache_root, no_cache, web)?;
    let digest = fingerprint(input)?;
    eprintln!("input fingerprint: {:.3}s", start.elapsed().as_secs_f64());
    let key1 = cache.key(1, &digest);
    let read_input = || -> Result<(Metadata, [u8; 32])> {
        let mut disc = Disc::open(input)?;
        disc.add_loadable_code()?;
        if fingerprint(input)? != digest {
            return Err("input changed while reading metadata".into());
        }
        let hash = alchemii_runtime::desktop::executable_hash(&disc);
        Ok((disc.into_metadata(), hash))
    };
    let channel = Wad::is_path(input);
    let (disc, executable_hash) = if channel {
        // Validate on every build and keep the decoded executable out of the cache.
        read_input()?
    } else {
        cache.json(1, &key1, read_input)?
    };
    let config = options.config(disc.identity.console)?;
    // Lists that runs of this build directory left in its cache: fallback entries to use as
    // discovery roots (spec 05 section 3.1 item 4) and sampled code to optimise (section 6).
    let (learned, learned_digest) = run_list(&cache_root, "learned-entries.json");
    let (mut sampled, mut sampled_digest) = run_list(&cache_root, "sampled-offsets.json");
    // Spec 05c §3: the profile is the union of each `--play-profile` and the cache's list.
    if !tier_options.profiles.is_empty() {
        let mut lists = vec![sampled];
        for path in &tier_options.profiles {
            lists.push(crate::tiers::read_profile(path)?);
        }
        sampled = crate::tiers::union(&lists);
        sampled_digest = hex(Sha256::digest(serde_json::to_vec(&sampled)?));
    }
    let tiered = translate && options.play_codegen && policy != crate::tiers::Policy::Full;
    // Without tiers a list only tells clang which code to optimise, and web builds have no clang.
    // There it would split the shards and change the source key, and so the order of the module.
    if web && !tiered {
        sampled.clear();
    }
    let [_, key2, key3, translated_key] = cache.source_keys(&digest, &learned_digest, config);
    let translated_key = if sampled.is_empty() {
        translated_key
    } else {
        cache.key(4, &format!("{translated_key}:sampled:{sampled_digest}"))
    };
    let key4 = if translate {
        translated_key
    } else {
        cache.key(4, &format!("fallback:{key1}:{config:?}"))
    };
    let target_wasm = target.starts_with("wasm32");
    let key4 = if options.play_codegen {
        cache.key(4, &format!("{key4}:play:wasm={target_wasm}"))
    } else if options.fast_float {
        cache.key(4, &format!("{key4}:fast-float"))
    } else {
        key4
    };
    let key4 = if translate {
        let native = emit::native::configure(target, options.play_codegen, split, native_compiler)?;
        let backend = if target_wasm {
            "direct-wasm"
        } else {
            native.as_deref().unwrap_or("llvm")
        };
        cache.key(4, &format!("{key4}:{backend}"))
    } else {
        key4
    };
    // A tiered build that falls back (spec 05c §4) is the build without `--play-tiers`, under
    // that build's key.
    let untiered_key4 = key4.clone();
    let mut key4 = if tiered {
        cache.key(
            4,
            &format!("{key4}:tiers={}:profile={sampled_digest}", policy.name()),
        )
    } else {
        key4
    };
    let key3 = if options.play_codegen {
        cache.key(3, &format!("{key3}:play-v2:wasm={target_wasm}"))
    } else {
        key3
    };
    // Spec 05c §7: each region's tier and the per-tier counts, for the build report.
    let mut tier_report: Option<TierReport> = None;
    let source = if translate {
        let regions = lift::regions(&disc);
        let discovered = cache.json(2, &key2, || Ok(lift::discover(&disc, &regions, &learned)))?;
        let lower = || {
            if options.play_codegen {
                lift::lower_regions_play(&regions, &discovered.marks, target_wasm)
            } else {
                lift::lower_regions(&regions, &discovered.marks)
            }
        };
        // Lowering takes a second at most, reading gigabytes of its result back far more.
        // `ALCHEMII_KEEP_PROGRAM` writes it to the cache to look at.
        let program: lift::Program = if std::env::var_os("ALCHEMII_KEEP_PROGRAM").is_some() {
            cache.json(3, &key3, || Ok(lower()))?
        } else {
            let started = Instant::now();
            let program = lower();
            report(3, false, started);
            program
        };
        let report = &discovered.report;
        eprintln!(
            "discovery: {} functions; {} confirmed and {} candidate instructions ({} candidates accepted, {} rejected with {} words); gap sweep added {} functions, {} instructions; {} words of inline data; {} learned roots ({} not matching a section)",
            report.functions,
            report.confirmed_instructions,
            report.candidate_instructions,
            report.accepted_candidates,
            report.rejected_candidates,
            report.rejected_words,
            report.swept_functions,
            report.swept_instructions,
            report.inline_data_words,
            report.learned_roots,
            report.learned_unmatched
        );
        let stats = &program.stats;
        eprintln!(
            "discovered {} instruction sites ({} supported, {} invalid, {} unsupported), {} / {} executable bytes uncovered",
            stats.discovered_instructions,
            stats.decoded_instructions,
            stats.invalid_encodings,
            stats.unsupported_instructions,
            stats.uncovered_executable_bytes,
            stats.executable_bytes
        );
        for (mnemonic, count) in &stats.unsupported_mnemonics {
            eprintln!("  {mnemonic}: {count} unsupported sites");
        }
        for note in &disc.notes {
            eprintln!("{note}");
        }
        for diagnostic in &program.stats.unsupported {
            eprintln!(
                "unsupported {} at {:#010x} (module {}, section {})",
                diagnostic.instruction.as_deref().unwrap_or("instruction"),
                diagnostic.address,
                diagnostic.module,
                diagnostic.section
            );
        }
        let selection = if tiered {
            let selection = crate::tiers::select(policy, &regions, &program, &sampled, &learned)?;
            let default = tier_options.is_default();
            // The default that finds no hot region says so in one line (`check`).
            if !default || selection.any_hot {
                eprintln!(
                    "play tiers: policy {}{}; profile files {}; profile entries {} used, {} ignored",
                    policy.name(),
                    if default {
                        " (from --play-profile)"
                    } else {
                        ""
                    },
                    if tier_options.profiles.is_empty() {
                        "none (the build directory's list only)".to_owned()
                    } else {
                        tier_options
                            .profiles
                            .iter()
                            .map(|path| path.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    },
                    selection.used,
                    selection.ignored
                );
            }
            if selection.check(policy, default, web_cache.is_some())? {
                tier_options.fell_back.set(true);
                key4 = untiered_key4;
                None
            } else {
                let counts = crate::tiers::counts(&program, &selection.tiers);
                for (name, (regions, instructions)) in crate::tiers::TIER_NAMES.iter().zip(counts) {
                    eprintln!(
                        "play tiers: selected {name}: {regions} regions, {instructions} guest instructions"
                    );
                }
                tier_report = Some((selection.tiers.clone(), counts));
                let record = crate::tiers::record(policy, &regions, &program, &selection);
                let path = cache_root.join(".cache").join(TIERS_RECORD);
                if web {
                    // This summary lives outside the sealed stage directories.
                    // Replace any previous entry without following its links.
                    let temp = Temporary::new(&cache.path, "tiers")?;
                    let staged = temp.0.join(TIERS_RECORD);
                    let mut file = crate::web::create_asset(&staged)?;
                    file.write_all(&serde_json::to_vec(&record)?)?;
                    drop(file);
                    fs::rename(staged, path)?;
                } else {
                    fs::write(path, serde_json::to_vec(&record)?)?;
                }
                Some(selection)
            }
        } else {
            None
        };
        let hot = (selection.is_none() && !sampled.is_empty()).then(|| {
            let lists: Vec<_> = sampled.iter().chain(&learned).cloned().collect();
            emit::hot_regions(&regions, &program, &lists)
        });
        let hot = hot.filter(|hot| hot.contains(&true));
        if let Some(hot) = &hot {
            let count = |want: bool| {
                hot.iter()
                    .zip(&program.compiled)
                    .filter(|&(&h, _)| h == want)
                    .map(|(_, region)| region.instruction_count())
                    .sum::<usize>()
            };
            eprintln!(
                "optimisation: {} instructions in sampled code at -O1, {} unoptimised",
                count(true),
                count(false)
            );
        }
        cache.directory(4, &key4, |root| {
            Ok(emit::write(
                root,
                &key4,
                &disc.identity,
                executable_hash,
                Some((&regions, &program)),
                hot.as_deref(),
                selection
                    .as_ref()
                    .map(|selection| (policy.name(), &selection.tiers[..])),
                config,
                options.fast_float || options.play_codegen,
                options.play_codegen,
                target_wasm,
            )?)
        })?
    } else {
        eprintln!("stages 2–3: skipped (--no-translate)");
        cache.directory(4, &key4, |root| {
            Ok(emit::write(
                root,
                &key4,
                &disc.identity,
                executable_hash,
                None,
                None,
                None,
                config,
                options.fast_float || options.play_codegen,
                options.play_codegen,
                target_wasm,
            )?)
        })?
    };
    let mut copied = 0;
    if !web {
        let published = out.join("generated");
        let temp = Temporary::new(out, "source")?;
        // The translated shards are nearly all of the source (1.7 GB for World of Goo, 5.5 GB
        // for the Internet Channel) and nothing writes them after stage 4: link them to the
        // cache entry instead of keeping a second copy, as stage 5's private tree does.
        copied += copy_source(&source, &temp.0.join("source"), true)?;
        if published.exists() {
            fs::remove_dir_all(&published)?;
        }
        fs::rename(temp.0.join("source"), published)?;
    }
    eprintln!("stages 1–4: {:.3}s", start.elapsed().as_secs_f64());

    if !split {
        check_target(target)?;
    }
    let start = Instant::now();
    // Spec 09 section 3: the desktop shell builds for the host system on macOS, Linux and
    // Windows; building it for another system is not required.
    if options.window
        && !(target.ends_with("-apple-darwin")
            || target.contains("-linux-")
            || target.contains("-windows-"))
    {
        return Err("the desktop shell supports macOS, Linux and Windows targets".into());
    }
    let compiler = if split {
        String::new()
    } else {
        rustc(&["-vV"])?
    };
    let own = split && !needs_clang(&source)?;
    let clang = (translate && !target_wasm && !own)
        .then(clang)
        .transpose()?;
    let gpu = options.window || options.gpu;
    // The GUI build's windows are Rune's (docs/rune-gui-rust.md); ALCHEMII_GAME_ONLY=1 or a
    // CLI built without `gui` makes game-only executables with the winit window.
    let gui = options.window
        && cfg!(feature = "gui")
        && std::env::var_os("ALCHEMII_GAME_ONLY").is_none_or(|value| value == "0");
    let backend = match &clang {
        Some((_, version)) => format!("{version}llvm-opt=-O1,"),
        None if own => "own-code,".to_owned(),
        None if translate => "direct-wasm,".to_owned(),
        None => String::new(),
    };
    let keep_names = web && std::env::var_os("ALCHEMII_WASM_KEEP_NAMES").is_some();
    // Stage 5 compiles the runtime and the shell crates from this source tree, so a change
    // there must give a new key even when it leaves the CLI executable (the cache seed) as it is.
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the CLI crate is in the workspace");
    let details = if split {
        format!("{backend}split")
    } else {
        format!(
            "{compiler}{backend}window={},gpu={gpu},gui={gui},webgpu-stream={web},keep-names={keep_names},sources={}",
            options.window,
            source_tree_digest(crates)?,
        )
    };
    let key5 = cache.build_key(&key4, requested_target, &details);
    let build = cache.directory(5, &key5, |root| {
        let temp = Temporary::new(&cache.path, "cargo")?;
        if split {
            let clang = clang.as_ref().map_or("clang", |(path, _)| path);
            let objects = link_library(&source, &temp.0, &root.join(LIBRARY_FILE), target, clang)?;
            // Clang's objects, which go with the scratch directory.
            cache.wrote(5, tree_size(&temp.0)?);
            if tier_report.is_some() {
                let size = crate::code_size::measure(&objects)?;
                fs::write(root.join(CODE_SIZE), serde_json::to_vec(&size)?)?;
            }
            if no_cache {
                // The library holds the code now, and no later build reads these.
                remove_objects(&source)?;
                remove_objects(&out.join("generated"))?;
            }
            return Ok(());
        }
        let generated = temp.0.join("source");
        // SDL's build from source hands Cargo its pkg-config flags split on whitespace, so a
        // target directory with a space in it (macOS's "Application Support") fails to link
        // SDL3. A private target goes to the system temporary directory instead.
        let mut _spaced_target = None;
        let (output, _shared_build) = if let Some(path) = std::env::var_os("CARGO_TARGET_DIR") {
            let output = std::path::absolute(path)?;
            fs::create_dir_all(&output)?;
            // Cargo releases its lock before we copy the same-named game binary.
            let lock = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(output.join(".alchemii-build.lock"))?;
            lock.lock()?;
            (output, Some(lock))
        } else {
            let output = temp.0.canonicalize()?.join("target");
            if output.to_string_lossy().contains(char::is_whitespace) {
                let target = Temporary::new(&std::env::temp_dir(), "alchemii-target")?;
                let output = target.0.join("target");
                _spaced_target = Some(target);
                (output, None)
            } else {
                (output, None)
            }
        };
        // The compiler only reads the generated shards. Share it with the private build tree
        // so a build does not need a second copy of every translated shard (2 GB or more
        // for a large title).
        copy_source(&source, &generated, true)?;
        let mut cargo = Command::new("cargo");
        cargo.arg("build");
        if web {
            crate::web::prepare(&generated, &disc, executable_hash, config)?;
            cargo.args(["--bins", "--features"]);
            cargo.arg("alchemii-runtime/desktop");
        } else {
            let features = [("window", options.window), ("gpu", gpu), ("gui", gui)]
                .into_iter()
                .filter_map(|(name, enabled)| enabled.then_some(name))
                .collect::<Vec<_>>()
                .join(",");
            if !features.is_empty() {
                cargo.args(["--features", &features]);
            }
        }
        cargo
            .args(["--release", "--target", target, "--target-dir"])
            .arg(&output);
        // Spec 05 section 8.4. The build script sizes its clang pool from the same count.
        if let Some(jobs) = cargo_jobs() {
            cargo.arg("--jobs").arg(jobs.to_string());
        }
        if web {
            let rustflags = if keep_names {
                "-C target-feature=+simd128,+bulk-memory"
            } else {
                "-C target-feature=+simd128,+bulk-memory -C strip=symbols"
            };
            cargo.env("CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUSTFLAGS", rustflags);
        }
        if let Some((path, _)) = &clang {
            cargo.env("ALCHEMII_CLANG", path);
        }
        let status = cargo
            .current_dir(&generated)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .status()?;
        if !status.success() {
            return Err(format!("generated Cargo build failed with {status}").into());
        }
        if tier_report.is_some() {
            let objects = if target_wasm {
                fs::read_dir(source.join("wasm"))?
                    .map(|e| e.map(|e| e.path()))
                    .collect::<std::io::Result<Vec<_>>>()?
            } else {
                crate::code_size::objects(&output.join(target).join("release"))?
            };
            let size = crate::code_size::measure(&objects)?;
            fs::write(root.join(CODE_SIZE), serde_json::to_vec(&size)?)?;
        }
        let artifact = output_file(&output.join(target).join("release"), target);
        let binary = output_file(root, target);
        if web {
            // Spec 05 section 8.1.
            fs::write(binary, crate::branch_hints::add(&fs::read(artifact)?)?)?;
            fs::copy(
                output.join(target).join("release/audio-stream.wasm"),
                root.join("audio-stream.wasm"),
            )?;
            crate::web::build_graphics(&output, root)?;
            crate::web::package(
                root,
                &disc,
                executable_hash,
                config.pal,
                options.fast_float,
                options.play_codegen,
            )?;
        } else {
            fs::copy(artifact, binary)?;
        }
        Ok(())
    })?;
    eprintln!("stage 5: {:.3}s", start.elapsed().as_secs_f64());
    let artifact = |out: &Path| {
        if split {
            out.join(LIBRARY_FILE)
        } else {
            output_file(out, target)
        }
    };
    if let Some((tiers, counts)) = &tier_report {
        report_tiers(&build, &artifact(&build), web, tiers, counts)?;
    }
    if web {
        let temp = Temporary::new(&cache.path, "site")?;
        for name in crate::web::FILES {
            let source = build.join(name);
            if source.is_file() {
                let mut asset = crate::web::create_asset(&temp.0.join(name))?;
                io::copy(&mut fs::File::open(source)?, &mut asset)?;
            }
        }
        for name in crate::web::FILES.iter().chain(crate::web::RETIRED_FILES) {
            let source = temp.0.join(name);
            if source.is_file() {
                fs::rename(source, out.join(name))?;
            } else if out.join(name).is_file() {
                fs::remove_file(out.join(name))?;
            }
        }
        cache.report_cost(copied);
        return Ok(out.join("index.html"));
    }
    let destination = artifact(out);
    let temp = Temporary::new(out, "binary")?;
    let binary = artifact(&temp.0);
    copied += fs::copy(artifact(&build), &binary)?;
    if split {
        let version = clang.as_ref().map(|(_, version)| version.as_str());
        let compiled = Compiled::new(&source, version, &cache.seed)?;
        eprintln!("compiler: {compiled}");
        let record = temp.0.join(LIBRARY_RECORD);
        fs::write(&record, serde_json::to_vec_pretty(&compiled)?)?;
        fs::rename(record, out.join(LIBRARY_RECORD))?;
    }
    fs::rename(binary, &destination)?;
    cache.report_cost(copied);
    Ok(destination)
}

/// The stage-5 file that holds the code size of each Play v2 region (spec 05c §7).
/// The selection record of a tiered build, in the cache (`tiers::record`).
const TIERS_RECORD: &str = "play-tiers.json";
const CODE_SIZE: &str = "play-code-size.json";

/// Spec 05c §7: per tier, regions, guest instructions, bytes of code and bytes per guest
/// instruction; then the size of the final module or executable.
fn report_tiers(
    build: &Path,
    artifact: &Path,
    web: bool,
    tiers: &[emit::Tier],
    counts: &[(usize, usize); 2],
) -> Result<()> {
    let size: crate::code_size::CodeSize = fs::read(build.join(CODE_SIZE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut bytes = [0u64; 2];
    for &(index, code) in &size.regions {
        if let Some(&tier) = tiers.get(index) {
            bytes[crate::tiers::tier_index(tier)] += code;
        }
    }
    let unit = if web { "function bodies" } else { "text" };
    for (index, &(regions, instructions)) in counts.iter().enumerate() {
        let name = crate::tiers::TIER_NAMES[index];
        if !size.measured {
            eprintln!(
                "play tiers: {name}: {regions} regions, {instructions} guest instructions; code size not measured for this object format"
            );
        } else if instructions == 0 {
            eprintln!(
                "play tiers: {name}: {regions} regions, 0 guest instructions, {} bytes of {unit}",
                bytes[index]
            );
        } else {
            eprintln!(
                "play tiers: {name}: {regions} regions, {instructions} guest instructions, {} bytes of {unit}, {:.1} bytes per guest instruction",
                bytes[index],
                bytes[index] as f64 / instructions as f64
            );
        }
    }
    if size.measured && size.compact_shared > 0 {
        eprintln!(
            "play tiers: shared compact helpers: {} bytes (excluded from both tiers)",
            size.compact_shared
        );
    }
    if web {
        let module = |suffix: &str| {
            fs::metadata(build.join(format!("alchemii-game.wasm{suffix}"))).map(|meta| meta.len())
        };
        let sizes = [module(""), module(".br"), module(".gz")];
        let shown: Vec<_> = sizes
            .iter()
            .zip(["", " brotli", " gzip"])
            .filter_map(|(size, name)| size.as_ref().ok().map(|size| format!("{size} bytes{name}")))
            .collect();
        eprintln!("play tiers: module {}", shown.join(", "));
    } else {
        let bytes = fs::metadata(artifact)?.len();
        eprintln!("play tiers: executable {bytes} bytes");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alchemii_runtime::Profile;

    #[test]
    fn source_digest_follows_compiled_sources_only() -> Result<()> {
        let root = std::env::temp_dir().join(format!("alchemii-sources-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (path, text) in [
            ("runtime/src/lib.rs", "a"),
            ("runtime/tests/check.rs", "t"),
            ("runtime/target/out", "o"),
            ("gx/Cargo.toml", "g"),
        ] {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, text)?;
        }
        let first = source_tree_digest(&root)?;
        assert_eq!(source_tree_digest(&root)?, first);
        fs::write(root.join("runtime/tests/check.rs"), "changed")?;
        fs::write(root.join("runtime/target/out"), "changed")?;
        assert_eq!(source_tree_digest(&root)?, first);
        fs::write(root.join("runtime/src/lib.rs"), "b")?;
        let second = source_tree_digest(&root)?;
        assert_ne!(second, first);
        fs::rename(root.join("gx/Cargo.toml"), root.join("gx/Cargo2.toml"))?;
        assert_ne!(source_tree_digest(&root)?, second);
        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn published_source_shares_the_shards() -> Result<()> {
        let scratch = Temporary::new(&std::env::temp_dir(), "copy-test")?;
        let (from, to) = (scratch.0.join("from"), scratch.0.join("to"));
        for (path, text) in [
            ("Cargo.toml", "package"),
            ("llvm/shard000.o", "object"),
            ("llvm/shard001.ll", "text"),
            ("library/game.o", "tables"),
        ] {
            let path = from.join(path);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, text)?;
        }
        assert_eq!(copy_source(&from, &to, true)?, "package".len() as u64);
        assert_eq!(tree_size(&to)?, tree_size(&from)?);
        remove_objects(&to)?;
        assert!(!to.join("llvm/shard000.o").exists() && !to.join("library/game.o").exists());
        assert!(to.join("llvm/shard001.ll").is_file());
        assert!(from.join("llvm/shard000.o").is_file());
        Ok(())
    }

    #[test]
    #[ignore = "subprocess fixture for interrupted_writer_cannot_publish_a_partial_entry"]
    fn write_until_killed() -> Result<()> {
        let root = std::env::current_dir()?;
        if !root.join("cache-writer-fixture").is_file() {
            return Ok(());
        }
        let cache = Cache::new(&root, false, false)?;
        cache.directory(4, "fixed-key", |artifact| {
            fs::write(artifact.join("source.rs"), b"partial")?;
            fs::write(cache.path.join("ready"), b"")?;
            loop {
                std::thread::park();
            }
        })?;
        unreachable!();
    }

    #[test]
    fn interrupted_writer_cannot_publish_a_partial_entry() -> Result<()> {
        let scratch = Temporary::new(&std::env::temp_dir(), "cache-test")?;
        fs::write(scratch.0.join("cache-writer-fixture"), b"")?;
        let cache = Cache::new(&scratch.0, false, false)?;
        let ready = cache.path.join("ready");
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "--ignored",
                "--exact",
                "pipeline::tests::write_until_killed",
            ])
            .current_dir(&scratch.0)
            .stdout(Stdio::null())
            .spawn()?;
        let start = Instant::now();
        while !ready.exists() && start.elapsed() < std::time::Duration::from_secs(10) {
            assert!(
                child.try_wait()?.is_none(),
                "cache writer exited before publishing scratch"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        child.kill()?;
        assert!(!child.wait()?.success());
        fs::remove_file(ready)?;

        let entries = fs::read_dir(&cache.path)?.collect::<io::Result<Vec<_>>>()?;
        assert_eq!(entries.len(), 1);
        assert!(entries[0].path().join("artifact/source.rs").is_file());
        assert!(!cache.path.join("4-fixed-key").exists());
        let finished = cache.directory(4, "fixed-key", |artifact| {
            fs::write(artifact.join("source.rs"), b"complete")?;
            Ok(())
        })?;
        assert_eq!(fs::read(finished.join("source.rs"))?, b"complete");
        assert!(finished.join(".complete").is_file());
        Ok(())
    }

    #[test]
    fn interface_version_is_in_every_cache_key() {
        for stage in 1..=5 {
            assert_ne!(
                stage_key("test tool", stage, 1, "input"),
                stage_key("test tool", stage, 2, "input")
            );
        }
    }

    #[test]
    fn same_backend_target_triples_share_emission_but_not_cargo() {
        let cache = Cache {
            #[cfg(unix)]
            web: false,
            path: PathBuf::new(),
            seed: "test tool".into(),
            uncached: None,
            written: RefCell::default(),
        };
        let keys = |target, cycles_per_instruction| {
            let config = Config {
                cycles_per_instruction,
                ..Config::new(Profile::GameCube)
            };
            let source = cache.source_keys("test disc", "no learned entries", config);
            let cargo = cache.build_key(&source[3], target, "test compiler");
            (source, cargo)
        };
        let (native, native_build) = keys("aarch64-apple-darwin", 1);
        let (linux, linux_build) = keys("aarch64-unknown-linux-gnu", 1);
        assert_eq!(native, linux);
        assert_ne!(native_build, linux_build);
        let (option, option_build) = keys("aarch64-apple-darwin", 2);
        assert_eq!(native[..3], option[..3]);
        assert_ne!(native[3], option[3]);
        assert_ne!(native_build, option_build);
    }
}
