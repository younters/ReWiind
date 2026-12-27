//! Resolves native title switches after the child process flushes saves (spec 07 section 2).

use crate::library;
use alchemii_runtime::{
    desktop::{HANDOVER_STATUS, HOME_TITLE, Handover, NAME_ENV, write_host_file},
    game_library::Refused,
};
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// Records this program as the one a game goes back to for the menu. One that plays or builds
/// outside the library (not `listed`) only does so when no working one is recorded, so a one-off
/// build with a development copy leaves the player's app in place.
pub(crate) fn remember(root: &Path, listed: bool) -> Result<()> {
    let record = root.join("launcher.json");
    let known = || {
        fs::read(&record)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<PathBuf>(&bytes).ok())
            .is_some_and(|path| path.is_file())
    };
    if listed || !known() {
        write_host_file(&record, &serde_json::to_vec(&std::env::current_exe()?)?)?;
    }
    Ok(())
}

pub(crate) struct Session(PathBuf);

impl Session {
    pub fn new(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        for index in 0..u32::MAX {
            let path = root.join(format!(".launcher-{}-{index}", std::process::id()));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path.canonicalize()?)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error.into()),
            }
        }
        Err("no available launcher session directory".into())
    }

    pub fn attach(&self, command: &mut Command) {
        command.arg("--handover").arg(self.0.join("handover.json"));
    }

    #[cfg(feature = "gui")]
    pub fn directory(&self) -> &Path {
        &self.0
    }

    /// Where an older build's settings go (`library::strict_settings`): beside the
    /// configuration file, which its relative paths start from.
    #[cfg(feature = "gui")]
    pub fn config(&self) -> PathBuf {
        self.0.with_extension("json")
    }

    #[cfg(feature = "gui")]
    pub fn window_handoff(&self) -> alchemii_gui_rune::handoff::Handoff {
        alchemii_gui_rune::handoff::Handoff::new(self.0.clone())
    }

    pub fn next(&self, status: ExitStatus) -> Result<Option<u64>> {
        if status.code() == Some(i32::from(HANDOVER_STATUS)) {
            return Ok(Some(read_handover(&self.0.join("handover.json"))?));
        }
        // The system asked the game to end, which it did.
        if matches!(status.code(), Some(130 | 143)) {
            return Ok(None);
        }
        if let Some(refused) = status.code().and_then(Refused::from_status) {
            return Err(refused.to_string().into());
        }
        if !status.success() {
            return Err(format!("guest process exited with {status}").into());
        }
        Ok(None)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        #[cfg(feature = "gui")]
        let _ = self.window_handoff().clear();
        let _ = fs::remove_file(self.0.join("handover.json"));
        let _ = fs::remove_file(self.0.with_extension("json"));
        let _ = fs::remove_dir(&self.0);
    }
}

pub(crate) fn read_handover(path: &Path) -> Result<u64> {
    let record: Handover = serde_json::from_slice(&fs::read(path)?)?;
    fs::remove_file(path)?;
    Ok(record.title)
}

/// The target triple titles are built for on this system. Only unusual systems ask rustc,
/// which building a game library does not need.
pub(crate) fn host() -> Result<String> {
    let arch = std::env::consts::ARCH;
    if cfg!(target_os = "macos") {
        Ok(format!("{arch}-apple-darwin"))
    } else if cfg!(all(
        target_os = "linux",
        target_env = "gnu",
        any(target_arch = "x86_64", target_arch = "aarch64")
    )) {
        Ok(format!("{arch}-unknown-linux-gnu"))
    } else {
        crate::pipeline::host_target()
    }
}

/// The build of `title` to hand over to: the newest working one, of the wanted kind (Play or
/// exact) when there is one. A channel whose own file is gone plays from the console's storage.
pub(crate) fn resolve(root: &Path, title: u64, play: bool) -> Result<Option<library::Entry>> {
    let host = host()?;
    let works = |entry: &library::Entry| {
        if entry.play_v2 {
            entry.ready(&host)
        } else {
            entry.target == host && !entry.fast_float && entry.unavailable().is_none()
        }
    };
    let (ready, others): (Vec<_>, Vec<_>) = library::read(root)?
        .into_iter()
        .filter(|entry| entry.title == Some(title))
        .partition(works);
    let newest = |entries: Vec<library::Entry>| {
        entries
            .into_iter()
            .max_by_key(|entry| (entry.play_v2 == play, entry.built))
    };
    Ok(newest(ready).or_else(|| {
        let installed = others
            .into_iter()
            .filter_map(|entry| entry.installed_copy(root));
        newest(installed.filter(works).collect())
    }))
}

pub(crate) fn missing_title(title: u64) -> String {
    let low = (title as u32).to_be_bytes();
    let code = if low.iter().all(u8::is_ascii_alphanumeric) {
        format!(" ({})", String::from_utf8_lossy(&low))
    } else {
        String::new()
    };
    format!(
        "Title {:08x}-{:08x}{code} is unavailable.",
        title >> 32,
        title as u32
    )
}

pub(crate) fn command(
    entry: &library::Entry,
    root: &Path,
    config: Option<&Path>,
    real_remotes: bool,
) -> Command {
    let mut child = match &entry.host {
        // A game library plays in this app, whichever version built it (spec 01b).
        _ if entry.interface.is_some() => {
            let app = std::env::current_exe().unwrap_or_else(|_| "alchemii".into());
            let mut child = Command::new(app);
            child.arg("play").arg(&entry.executable);
            child
        }
        // A game module plays in the native wasm host, with a game's arguments after it.
        Some(host) => {
            let mut child = Command::new(host);
            child.arg("--module").arg(&entry.executable);
            child
        }
        None => Command::new(&entry.executable),
    };
    child
        .arg(&entry.source)
        .arg("--storage")
        .arg(root)
        .arg("--launched");
    let name = &entry.banner.default.name;
    if name.is_empty() {
        child.env_remove(NAME_ENV);
    } else {
        child.env(NAME_ENV, name.lines().next().unwrap_or(name));
    }
    if let Some(path) = config {
        child.arg("--config").arg(path);
    }
    if real_remotes && entry.window {
        child.arg("--real-remotes");
    }
    child
}

pub(crate) fn run(
    root: &Path,
    config: Option<&Path>,
    mut child: Command,
    options: &[OsString],
) -> Result<()> {
    remember(root, false)?;
    let session = Session::new(root)?;
    let real_remotes = options.iter().any(|arg| arg == "--real-remotes");
    child.args(options);
    loop {
        session.attach(&mut child);
        let Some(title) = session.next(child.status()?)? else {
            return Ok(());
        };
        if title == HOME_TITLE {
            return crate::home(root, config, None, real_remotes);
        }
        if let Some(entry) = resolve(root, title, false)? {
            child = command(&entry, root, config, real_remotes);
            if entry.play_v2 {
                child.arg("--play");
            }
            library::mark_played(root, &entry.key())?;
        } else {
            return crate::home(root, config, Some(&missing_title(title)), real_remotes);
        }
    }
}

pub(crate) fn storage_argument(options: &[OsString]) -> Option<PathBuf> {
    options
        .windows(2)
        .rev()
        .find(|pair| pair[0] == "--storage")
        .map(|pair| PathBuf::from(&pair[1]))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_build_outside_the_library_leaves_the_working_app_recorded() {
        let root = std::env::temp_dir().join(format!("alchemii-launcher-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let record = root.join("launcher.json");
        let recorded =
            || -> PathBuf { serde_json::from_slice(&fs::read(&record).unwrap()).unwrap() };
        let this = std::env::current_exe().unwrap();
        let app = root.join("app");
        fs::write(&app, "").unwrap();

        remember(&root, false).unwrap();
        assert_eq!(recorded(), this);
        fs::write(&record, serde_json::to_vec(&app).unwrap()).unwrap();
        remember(&root, false).unwrap();
        assert_eq!(recorded(), app);
        remember(&root, true).unwrap();
        assert_eq!(recorded(), this);
        // An app that is gone is replaced.
        fs::write(&record, serde_json::to_vec(&root.join("gone")).unwrap()).unwrap();
        remember(&root, false).unwrap();
        assert_eq!(recorded(), this);
        fs::remove_dir_all(&root).unwrap();
    }
}
