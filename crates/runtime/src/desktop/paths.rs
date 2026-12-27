//! Where the desktop shell keeps its storage area (spec 09 section 3): the platform's usual
//! per-user data directory, unless the configuration file names another (`storage`).

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

/// The per-user Wii storage area, `Alchemii/Wii` in the platform's data directory. On macOS
/// that is `~/Library/Application Support`, where earlier builds kept it, so saves remain.
pub(super) fn wii_storage() -> Result<PathBuf, String> {
    Ok(alchemii_directory()?.join("Wii"))
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn settings() -> Result<PathBuf, String> {
    Ok(alchemii_directory()?.join("settings.json"))
}

fn alchemii_directory() -> Result<PathBuf, String> {
    match test_directory(std::env::current_exe().ok().as_deref(), std::env::vars_os()) {
        Some(scratch) => Ok(scratch),
        // This crate's own tests, wherever Cargo put them.
        None if cfg!(test) => Ok(std::env::temp_dir().join("alchemii/test-storage")),
        None => Ok(data_directory()?.join("Alchemii")),
    }
}

/// Names the folder tests use instead of `test-storage` beside the build. Only tests heed it.
const TEST_DIRECTORY: &str = "ALCHEMII_TEST_DIRECTORY";

/// Under `cargo test` the player's own library, saves and settings are out of reach, whatever a
/// test forgets: a folder in the build directory stands in for them. A test program is one in
/// Cargo's `deps` folder, or in `build/<package>/<hash>/out` with Cargo's newer layout. What it
/// starts, at any depth, inherits the `CARGO_BIN_EXE_<name>` that
/// Cargo (1.94 and later) sets for integration tests, and not for `cargo run`.
fn test_directory(
    program: Option<&Path>,
    variables: impl Iterator<Item = (OsString, OsString)>,
) -> Option<PathBuf> {
    let mut chosen = None;
    let mut build = program
        .and_then(Path::parent)
        .and_then(|folder| {
            let above = if folder.ends_with("deps") {
                1
            } else if folder.ends_with("out") && folder.ancestors().nth(3)?.ends_with("build") {
                4
            } else {
                return None;
            };
            folder.ancestors().nth(above)
        })
        .map(Path::to_owned);
    for (name, value) in variables {
        if name == TEST_DIRECTORY {
            chosen = Some(PathBuf::from(value));
        } else if build.is_none() && name.to_string_lossy().starts_with("CARGO_BIN_EXE_") {
            build = Path::new(&value).parent().map(Path::to_owned);
        }
    }
    let build = build?;
    Some(chosen.unwrap_or_else(|| build.join("test-storage")))
}

fn home() -> Result<PathBuf, String> {
    std::env::home_dir()
        .filter(|home| !home.as_os_str().is_empty())
        .ok_or_else(|| "could not locate the per-user home directory".into())
}

/// A directory named by an environment variable, used only when absolute.
#[cfg(target_os = "windows")]
fn absolute(variable: Option<std::ffi::OsString>) -> Option<PathBuf> {
    variable
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

#[cfg(target_os = "macos")]
fn data_directory() -> Result<PathBuf, String> {
    Ok(home()?.join("Library/Application Support"))
}

/// `$XDG_DATA_HOME` when absolute (as the XDG base directory rules require), else
/// `~/.local/share`.
#[cfg(target_os = "linux")]
fn data_directory() -> Result<PathBuf, String> {
    linux_data_directory(std::env::var_os("XDG_DATA_HOME"), home())
}

#[cfg(any(target_os = "linux", test))]
fn linux_data_directory(
    xdg: Option<std::ffi::OsString>,
    home: Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    match xdg.map(PathBuf::from).filter(|path| path.is_absolute()) {
        Some(path) => Ok(path),
        None => Ok(home?.join(".local/share")),
    }
}

/// `%APPDATA%` (the roaming application data folder), else `AppData/Roaming` in the home folder.
#[cfg(target_os = "windows")]
fn data_directory() -> Result<PathBuf, String> {
    match absolute(std::env::var_os("APPDATA")) {
        Some(path) => Ok(path),
        None => Ok(home()?.join("AppData").join("Roaming")),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn data_directory() -> Result<PathBuf, String> {
    Ok(home()?.join(".alchemii"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_and_what_they_start_never_get_the_players_folder() {
        assert!(wii_storage().unwrap().ends_with("test-storage/Wii"));
        assert!(settings().unwrap().ends_with("test-storage/settings.json"));

        let scratch = |program: &str, variables: &[(&str, &str)]| {
            test_directory(
                Some(Path::new(program)),
                variables
                    .iter()
                    .map(|(name, value)| (name.into(), value.into())),
            )
        };
        let cargo = ("CARGO_BIN_EXE_alchemii", "/t/debug/alchemii");
        let own = (TEST_DIRECTORY, "/own");
        assert_eq!(
            scratch("/t/debug/deps/disc-0123", &[]),
            Some("/t/debug/test-storage".into())
        );
        assert_eq!(
            scratch("/t/debug/build/alchemii-runtime/0123/out/disc-0123", &[]),
            Some("/t/debug/test-storage".into())
        );
        assert_eq!(scratch("/games/out/alchemii-game", &[]), None);
        assert_eq!(
            scratch("/game/alchemii-game", &[cargo]),
            Some("/t/debug/test-storage".into())
        );
        assert_eq!(
            scratch("/game/alchemii-game", &[own, cargo]),
            Some("/own".into())
        );
        // The app itself, also from `cargo run`.
        assert_eq!(
            scratch("/t/debug/alchemii", &[("CARGO_PKG_NAME", "alchemii"), own]),
            None
        );
    }

    #[test]
    fn linux_uses_absolute_xdg_data_home_else_local_share() {
        let home = || Ok(PathBuf::from("/home/player"));
        assert_eq!(
            linux_data_directory(Some("/data".into()), home()),
            Ok(PathBuf::from("/data"))
        );
        assert_eq!(
            linux_data_directory(Some("relative".into()), home()),
            Ok(PathBuf::from("/home/player/.local/share"))
        );
        assert_eq!(
            linux_data_directory(None, home()),
            Ok(PathBuf::from("/home/player/.local/share"))
        );
    }
}
