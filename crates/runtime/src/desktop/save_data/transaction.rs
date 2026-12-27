//! Stage and sync new files before publishing a commit marker. The storage lock protects
//! readers that open a guest session. Recovery finishes the same plan before they load data.

use super::{card_path, system};
use crate::desktop::storage;
use serde::{Deserialize, Serialize};
#[cfg(any(feature = "window-shell", test))]
use std::{collections::BTreeMap, io::Write};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

const STAGING: &str = ".save-data-staging";
const COMMITTED: &str = ".save-data-committed";

#[derive(Deserialize, Serialize)]
struct Plan {
    write: Vec<String>,
    card: bool,
    #[serde(default)]
    remove: Vec<String>,
    #[serde(default)]
    remove_card: bool,
}

pub(super) fn pending(root: &Path) -> PathBuf {
    root.join(COMMITTED)
}

pub(super) fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

fn discard(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(any(feature = "window-shell", test))]
fn write_synced(path: &Path, parts: &[Vec<u8>]) -> io::Result<()> {
    let mut file = File::create_new(path)?;
    for part in parts {
        file.write_all(part)?;
    }
    file.sync_all()
}

#[cfg(any(feature = "window-shell", test))]
#[derive(Default)]
pub(super) struct Changes<'a> {
    pub write: BTreeMap<String, Vec<Vec<u8>>>,
    pub remove: Vec<String>,
    /// Outer absence leaves the card alone. Inner absence removes it.
    pub card: Option<Option<&'a [u8]>>,
}

#[cfg(any(feature = "window-shell", test))]
pub(super) enum Publish {
    Apply,
    RollBack,
}

#[cfg(any(feature = "window-shell", test))]
pub(super) fn commit(
    root: &Path,
    changes: Changes<'_>,
    before_commit: impl FnOnce() -> io::Result<()>,
    mut settings: impl FnMut(Publish) -> io::Result<()>,
) -> io::Result<()> {
    let stage = root.join(STAGING);
    discard(&stage)?;
    fs::create_dir(&stage)?;
    let publish = || -> io::Result<()> {
        let plan = Plan {
            write: changes.write.keys().cloned().collect(),
            card: changes.card.flatten().is_some(),
            remove: changes.remove,
            remove_card: matches!(changes.card, Some(None)),
        };
        for (path, record) in changes.write {
            write_synced(&stage.join(storage::encode(&path)), &record)?;
        }
        if let Some(card) = changes.card.flatten() {
            write_synced(&stage.join("card"), &[card.to_vec()])?;
        }
        write_synced(&stage.join("plan"), &[serde_json::to_vec(&plan)?])?;
        sync_dir(&stage)?;
        before_commit()?;
        let apply = settings(Publish::Apply).and_then(|()| fs::rename(&stage, pending(root)));
        if let Err(error) = apply {
            if let Err(rollback) = settings(Publish::RollBack) {
                return Err(io::Error::other(format!(
                    "{error}. Could not restore the previous settings: {rollback}"
                )));
            }
            return Err(error);
        }
        Ok(())
    };
    if let Err(error) = publish() {
        let _ = discard(&stage);
        return Err(error);
    }
    sync_dir(root)?;
    recover(root)
}

pub(in crate::desktop) fn recover(root: &Path) -> io::Result<()> {
    let committed = pending(root);
    let plan: Plan = match fs::read(committed.join("plan")) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound && !committed.try_exists()? => {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    if !plan
        .write
        .iter()
        .chain(&plan.remove)
        .all(|path| system(path))
        || (plan.card && plan.remove_card)
    {
        return Err(io::Error::other("Invalid save recovery plan."));
    }
    for path in plan.write {
        let name = storage::encode(&path);
        install(&committed.join(&name), &root.join(name))?;
    }
    for path in plan.remove {
        remove(&root.join(storage::encode(&path)))?;
    }
    if plan.card || plan.remove_card {
        let card = card_path(root)?;
        if plan.card {
            install(&committed.join("card"), &card)?;
        } else {
            remove(&card)?;
        }
        if let Some(parent) = card.parent() {
            sync_dir(parent)?;
        }
    }
    sync_dir(root)?;
    sync_dir(&committed)?;
    // Clear the marker as one rename. An interrupted cleanup is safe to discard later.
    let stage = root.join(STAGING);
    fs::rename(&committed, &stage)?;
    sync_dir(root)?;
    let _ = discard(&stage);
    Ok(())
}

fn remove(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn install(staged: &Path, destination: &Path) -> io::Result<()> {
    if staged.try_exists()? {
        fs::rename(staged, destination)
    } else if destination.is_file() {
        Ok(())
    } else {
        Err(io::Error::other("A file is missing from save recovery."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::save_data::tests::Scratch;

    #[test]
    fn save_data_recovers_after_the_first_file_was_installed() {
        let scratch = Scratch::new();
        let root = scratch.root();
        let one = "/title/00010000/41424344/data/one";
        let two = "/title/00010000/41424344/data/two";
        let first = root.join(storage::encode(one));
        let second = root.join(storage::encode(two));
        fs::write(&first, b"old first").unwrap();
        fs::write(&second, b"old second").unwrap();

        let stage = root.join(STAGING);
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join(storage::encode(one)), b"new first").unwrap();
        fs::write(stage.join(storage::encode(two)), b"new second").unwrap();
        let plan = Plan {
            write: vec![one.into(), two.into()],
            card: false,
            remove: Vec::new(),
            remove_card: false,
        };
        fs::write(stage.join("plan"), serde_json::to_vec(&plan).unwrap()).unwrap();
        recover(&root).unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"old first");
        assert_eq!(fs::read(&second).unwrap(), b"old second");

        let committed = pending(&root);
        fs::rename(&stage, &committed).unwrap();
        fs::rename(committed.join(storage::encode(one)), &first).unwrap();
        recover(&root).unwrap();
        assert_eq!(fs::read(first).unwrap(), b"new first");
        assert_eq!(fs::read(second).unwrap(), b"new second");
        assert!(!committed.exists());
    }
}
