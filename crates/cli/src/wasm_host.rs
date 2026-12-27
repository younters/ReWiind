//! Desktop games built once as the browser's module (`build --desktop --wasm`), played by the
//! native wasm host (docs/wasm-host-abi.md).

use crate::pipeline::{self, BuildPolicy, Options};
use std::{
    path::{Path, PathBuf},
    process::Command,
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const NAME: &str = "alchemii-wasm-host";

/// Builds the game's module into `out` and returns it: the same file a site serves.
pub(crate) fn build(
    input: &Path,
    out: &Path,
    options: &Options,
    tier_options: &crate::tiers::TierOptions,
    policy: BuildPolicy,
) -> Result<PathBuf> {
    // The module chooses its renderer at run time; the host's window is the desktop's.
    let mut module = options.clone();
    module.window = false;
    module.gpu = false;
    let executable = pipeline::build(input, out, "web", &module, tier_options, policy, None)?;
    Ok(executable.with_file_name("alchemii-game.wasm"))
}

/// The host executable: next to this one when built with it, else built once from this
/// source tree into the storage area (as the browser's graphics worker is).
pub(crate) fn binary(root: &Path) -> Result<PathBuf> {
    let name = format!("{NAME}{}", std::env::consts::EXE_SUFFIX);
    let sibling = std::env::current_exe()?.with_file_name(&name);
    if sibling.is_file() {
        return Ok(sibling);
    }
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../Cargo.toml")
        .canonicalize()?;
    let target = root.join("wasm-host");
    let mut cargo = Command::new("cargo");
    cargo.args(["build", "--locked", "--release", "-p", NAME]);
    if let Some(jobs) = pipeline::cargo_jobs() {
        cargo.arg("--jobs").arg(jobs.to_string());
    }
    let status = cargo
        .arg("--manifest-path")
        .arg(&manifest)
        .arg("--target-dir")
        .arg(&target)
        .status()?;
    if !status.success() {
        return Err(format!("wasm host Cargo build failed with {status}").into());
    }
    Ok(target.join("release").join(name))
}

/// Compiles the module to this machine's code now, so the first launch starts at once. A host
/// of another Wasmtime version or CPU compiles again on its first launch.
pub(crate) fn precompile(host: &Path, module: &Path) -> Result<()> {
    let status = Command::new(host)
        .arg("--precompile")
        .arg(module)
        .status()?;
    if !status.success() {
        return Err(format!("precompiling {} failed with {status}", module.display()).into());
    }
    Ok(())
}
