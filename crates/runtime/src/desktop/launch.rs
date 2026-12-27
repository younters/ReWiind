//! Process hand-over from native titles to the home screen (spec 07 section 2).

use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};

pub use alchemii_wii::services::WII_MENU_TITLE as HOME_TITLE;
/// In place of a title: the player switched the console off in the Wii Menu, and Alchemii's own
/// home screen comes next (spec 03h section 5.6).
pub const SWITCHED_OFF: u64 = 0;
/// Exit status indicating that a title has written a hand-over record.
pub const HANDOVER_STATUS: u8 = 42;

#[derive(Deserialize, Serialize)]
enum Reason {
    #[serde(rename = "launch")]
    Launch,
}

/// A request to start another title after the current process has flushed storage.
#[derive(Deserialize, Serialize)]
pub struct Handover {
    /// Title identifier of the requested next title.
    pub title: u64,
    reason: Reason,
}

/// With `ALCHEMII_RUNE_HANDOFF_TRACE`, writes when a step of a hand-over between the home
/// screen and a game happened, in milliseconds both processes share.
pub fn trace_handoff(step: impl std::fmt::Display) {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *WANTED.get_or_init(|| std::env::var_os("ALCHEMII_RUNE_HANDOFF_TRACE").is_some()) {
        use std::io::Write as _;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let line = format!("handoff {} {step}\n", now.as_millis());
        let _ = std::io::stderr().write_all(line.as_bytes());
    }
}

pub(super) fn finish(
    title: u64,
    root: Option<&Path>,
    record: Option<&Path>,
    config: Option<&Path>,
    real_remotes: bool,
) -> Result<u8, String> {
    let save = |path: &Path| {
        let bytes = serde_json::to_vec(&Handover {
            title,
            reason: Reason::Launch,
        })?;
        super::write_host_file(path, &bytes)
    };
    if let Some(record) = record {
        save(record).map_err(|error| format!("write hand-over: {error}"))?;
        return Ok(HANDOVER_STATUS);
    }

    let root = root.map_or_else(super::default_storage_path, |path| Ok(path.to_owned()))?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| error.to_string())?;
    let record = root.join(format!(
        ".handover-{}-{}.json",
        std::process::id(),
        stamp.as_nanos()
    ));
    save(&record).map_err(|error| format!("write hand-over: {error}"))?;
    let launcher = fs::read(root.join("launcher.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<PathBuf>(&bytes).ok())
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("alchemii"));
    let mut command = Command::new(launcher);
    command
        .arg("home")
        .arg("--storage")
        .arg(&root)
        .arg("--handover")
        .arg(&record);
    if let Some(config) = config {
        command.arg("--config").arg(config);
    }
    if real_remotes {
        command.arg("--real-remotes");
    }
    if let Err(error) = command.spawn() {
        let _ = fs::remove_file(record);
        return Err(format!("start Alchemii home: {error}"));
    }
    Ok(HANDOVER_STATUS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guest_wii_menu_launch_writes_a_handover_instead_of_starting_a_title() {
        let scratch =
            std::env::temp_dir().join(format!("alchemii-home-handover-{}", std::process::id()));
        fs::create_dir_all(&scratch).unwrap();
        let path = scratch.join("handover.json");
        assert_eq!(
            finish(HOME_TITLE, Some(&scratch), Some(&path), None, false),
            Ok(HANDOVER_STATUS)
        );
        let handover: Handover = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(handover.title, 0x0000_0001_0000_0002);
        let _ = fs::remove_dir_all(scratch);
    }
}
