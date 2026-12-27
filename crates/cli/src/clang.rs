//! How translated shards become objects: one set of clang flags for every build.
//!
//! The CLI compiles a game library's shards with this. Each generated native game crate gets a
//! copy as its build script's `clang` module, so both kinds of build hold the same code.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
};

/// `ALCHEMII_CLANG`, else Homebrew's clang, else the one on the search path.
pub fn path() -> String {
    env::var("ALCHEMII_CLANG").unwrap_or_else(|_| {
        [
            "/opt/homebrew/opt/llvm/bin/clang",
            "/usr/local/opt/llvm/bin/clang",
        ]
        .into_iter()
        .find(|path| Path::new(path).is_file())
        .unwrap_or("clang")
        .into()
    })
}

/// The clang triple for a Rust target. Apple targets carry the deployment version Rust links
/// for, so the linker does not see objects built for a newer system.
pub fn triple(target: &str) -> String {
    let apple = |arch: &str, default: &str| {
        let version = env::var("MACOSX_DEPLOYMENT_TARGET").unwrap_or_else(|_| default.into());
        format!("{arch}-apple-macosx{version}")
    };
    match target {
        "aarch64-apple-darwin" => apple("arm64", "11.0"),
        "x86_64-apple-darwin" => apple("x86_64", "10.12"),
        _ => target.into(),
    }
}

/// Whether `ld.lld` is on the search path, where the C compiler driver looks for it.
pub fn lld_installed() -> bool {
    env::var_os("PATH")
        .is_some_and(|path| env::split_paths(&path).any(|dir| dir.join("ld.lld").is_file()))
}

/// The files of `directory` with this extension, in order.
pub fn files(directory: &Path, extension: &str) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.extension().is_some_and(|found| found == extension) {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// Compiles LLVM modules into `out`, up to `workers` at a time, and returns the objects in
/// order. `with_token(worker, work)` runs a worker's loop, when it may run at all.
/// `ALCHEMII_PROGRESS=<file>` (set by the home menu) names a file for "<done> <total>".
pub fn compile(
    clang: &str,
    target: &str,
    modules: &[PathBuf],
    out: &Path,
    workers: usize,
    with_token: &(dyn Fn(usize, &mut dyn FnMut()) + Sync),
) -> Result<Vec<PathBuf>, String> {
    let mut common = vec![format!("--target={}", triple(target)), "-c".into()];
    if !target.contains("windows") {
        common.push("-fPIC".into());
    }

    // Order each function's blocks by the ext-TSP model over the emitted branch weights.
    // The default placement keeps a cold block (a store-hook call, a slow access) between
    // a hot block and its hot successor inside loops, so the hot path jumps over it and
    // the cold bytes share its cache lines. Translated code is fetch-bound on the larger
    // games, and the layout changes no result.
    common.extend(["-mllvm".into(), "-enable-ext-tsp-block-placement".into()]);

    common.push("-Wno-override-module".into());
    let objects: Vec<PathBuf> = modules
        .iter()
        .filter_map(|module| Some(out.join(module.file_name()?).with_extension("o")))
        .collect();
    let next = AtomicUsize::new(0);
    let progress = env::var_os("ALCHEMII_PROGRESS").map(PathBuf::from);
    let compiled = AtomicUsize::new(0);
    let report = |done: usize| {
        if let Some(path) = &progress {
            let _ = fs::write(path, format!("{done} {}", modules.len()));
        }
    };
    if modules.is_empty() {
        // Nothing left to compile.
        if let Some(path) = &progress {
            let _ = fs::write(path, "1 1");
        }
        return Ok(objects);
    }
    report(0);
    let failure = Mutex::new(None);
    let work = || {
        loop {
            let index = next.fetch_add(1, Ordering::Relaxed);
            let (Some(module), Some(object)) = (modules.get(index), objects.get(index)) else {
                return;
            };
            // Spec 05 section 6: code no recorded run reached.
            let cold = module
                .file_stem()
                .is_some_and(|stem| stem.to_string_lossy().ends_with("-cold"));
            let result = Command::new(clang)
                .args(&common)
                .arg(if cold { "-O0" } else { "-O1" })
                .arg("-o")
                .arg(object)
                .arg(module)
                .output();
            let error = match result {
                Ok(output) if output.status.success() => {
                    report(compiled.fetch_add(1, Ordering::Relaxed) + 1);
                    continue;
                }
                Ok(output) => format!(
                    "{clang} failed on {}: {}",
                    module.display(),
                    String::from_utf8_lossy(&output.stderr)
                ),
                Err(error) => {
                    format!("cannot run {clang} ({error}); install clang or set ALCHEMII_CLANG")
                }
            };
            *failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
            // The other workers stop at their next module.
            next.store(modules.len(), Ordering::Relaxed);
            return;
        }
    };
    std::thread::scope(|scope| {
        for worker in 0..workers.min(modules.len()) {
            let work = &work;
            scope.spawn(move || with_token(worker, &mut || work()));
        }
    });
    match failure.into_inner().unwrap_or_else(PoisonError::into_inner) {
        Some(error) => Err(error),
        None => Ok(objects),
    }
}
