use super::{Result, valid_key};
use crate::web::{FILES, SITE_FILES, SiteTitle};
use alchemii_disc::Console;
use serde::Deserialize;
use std::{
    fs::File,
    io,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

#[derive(Deserialize, PartialEq, Eq)]
pub(super) struct BuildIdentity {
    pub id: String,
    pub console: Console,
    pub scope: String,
    #[serde(default)]
    channel: bool,
}

impl BuildIdentity {
    pub fn new(identity: &alchemii_disc::Identity, hash: &[u8; 32]) -> Self {
        Self {
            id: identity.identifier.clone(),
            console: identity.console,
            scope: crate::web::disc_scope(identity, hash),
            channel: false,
        }
    }
}

pub(super) struct Site {
    #[cfg(unix)]
    root: File,
    #[cfg(not(unix))]
    root: std::path::PathBuf,
    trusted: AtomicBool,
}

impl Site {
    pub fn open(path: &Path) -> Result<Self> {
        let symlink = path.symlink_metadata()?.is_symlink();
        let path = path.canonicalize()?;
        let site = Self {
            #[cfg(unix)]
            root: unix::directory(rustix::fs::CWD, &path)?,
            #[cfg(not(unix))]
            root: path,
            trusted: AtomicBool::new(true),
        };
        if symlink {
            site.disable("the site directory is a symbolic link");
        }
        #[cfg(unix)]
        rustix::fs::statat(
            &site.root,
            "index.html",
            rustix::fs::AtFlags::SYMLINK_NOFOLLOW,
        )
        .map_err(|_| "web build is missing index.html")?;
        #[cfg(not(unix))]
        site.root
            .join("index.html")
            .symlink_metadata()
            .map_err(|_| "web build is missing index.html")?;
        Ok(site)
    }

    fn disable(&self, reason: &str) {
        if self.trusted.swap(false, Ordering::AcqRel) {
            eprintln!("Disc serving disabled. {reason}");
        }
    }

    pub fn enabled(&self) -> bool {
        self.trusted.load(Ordering::Acquire)
    }

    pub fn trusted(&self) -> bool {
        if self.enabled()
            && let Err(error) = self.audit()
        {
            self.disable(&format!("Unsafe site ({error})."));
        }
        self.enabled()
    }

    pub fn catalog(&self) -> Result<Vec<SiteTitle>> {
        Ok(serde_json::from_reader(self.asset("site.json")?)?)
    }

    pub fn identity(&self, key: &str) -> Result<BuildIdentity> {
        debug_assert!(valid_key(key));
        let identity: BuildIdentity =
            serde_json::from_reader(self.asset(&format!("titles/{key}/build.json"))?)?;
        if identity.channel {
            return Err("channel uses file selection".into());
        }
        Ok(identity)
    }

    #[cfg(unix)]
    pub fn asset(&self, name: &str) -> io::Result<File> {
        let mut directories = Vec::new();
        let mut parts = name.split('/').peekable();
        let mut parent = &self.root;
        while let Some(part) = parts.next() {
            if parts.peek().is_some() {
                let directory = unix::directory(parent, part)?;
                self.check(&directory, name);
                directories.push(directory);
                parent = directories.last().expect("directory just pushed");
            } else {
                let file = unix::open(parent, part)?;
                if !file.metadata()?.is_file() {
                    return Err(io::Error::other("not a regular static file"));
                }
                self.check(&file, name);
                return Ok(file);
            }
        }
        Err(io::Error::other("missing asset name"))
    }

    #[cfg(unix)]
    fn check(&self, file: &File, name: &str) {
        if let Err(error) = rustix::fs::fstat(file)
            .map_err(io::Error::from)
            .and_then(|stat| unix::permissions(&stat))
            .and_then(|()| unix::extra_permissions(file))
        {
            self.disable(&format!("Unsafe site asset {name:?} ({error})."));
        }
    }

    #[cfg(unix)]
    fn audit(&self) -> io::Result<()> {
        use rustix::fs::{Dir, FileType};

        fn files(
            dir: &File,
            names: impl IntoIterator<Item = &'static &'static str>,
        ) -> io::Result<()> {
            for name in names {
                unix::check_entry(dir, name, FileType::RegularFile)?;
            }
            Ok(())
        }

        unix::permissions(&rustix::fs::fstat(&self.root)?)?;
        unix::extra_permissions(&self.root)?;
        files(&self.root, FILES.iter().chain(SITE_FILES))?;
        if !unix::check_entry(&self.root, "titles", FileType::Directory)? {
            return Ok(());
        }
        let titles = unix::directory(&self.root, "titles")?;
        unix::permissions(&rustix::fs::fstat(&titles)?)?;
        unix::extra_permissions(&titles)?;
        for entry in Dir::read_from(&titles)? {
            let entry = entry?;
            let Ok(key) = entry.file_name().to_str() else {
                continue;
            };
            if !valid_key(key) {
                continue;
            }
            if unix::check_entry(&titles, key, FileType::Directory)? {
                let title = unix::directory(&titles, key)?;
                unix::permissions(&rustix::fs::fstat(&title)?)?;
                unix::extra_permissions(&title)?;
                files(&title, FILES)?;
            }
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn audit(&self) -> io::Result<()> {
        Err(io::Error::other(
            "site ownership and writability cannot be verified on this platform",
        ))
    }

    #[cfg(not(unix))]
    pub fn asset(&self, name: &str) -> io::Result<File> {
        let mut path = self.root.join(name);
        let file = path.symlink_metadata()?;
        if !file.is_file() {
            return Err(io::Error::other("not a regular static file"));
        }
        while path.pop() && path != self.root {
            if !path.symlink_metadata()?.is_dir() {
                return Err(io::Error::other("not a static directory"));
            }
        }
        File::open(self.root.join(name))
    }
}

pub(super) fn open_source(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    let file = unix::open(rustix::fs::CWD, path)?;
    #[cfg(not(unix))]
    let file = File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a disc image file"));
    }
    Ok(file)
}

#[cfg(unix)]
mod unix {
    use rustix::fs::{AtFlags, FileType, Mode, OFlags, Stat, openat, statat};
    use std::{fs::File, io, os::fd::AsFd};

    pub fn open(parent: impl AsFd, name: impl rustix::path::Arg) -> io::Result<File> {
        Ok(openat(parent, name, flags(), Mode::empty())?.into())
    }

    pub fn directory(parent: impl AsFd, name: impl rustix::path::Arg) -> io::Result<File> {
        Ok(openat(parent, name, flags() | OFlags::DIRECTORY, Mode::empty())?.into())
    }

    fn flags() -> OFlags {
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK
    }

    pub fn permissions(stat: &Stat) -> io::Result<()> {
        if stat.st_uid != rustix::process::geteuid().as_raw() {
            return Err(io::Error::other("owned by another user"));
        }
        if Mode::from_bits_truncate(stat.st_mode as _).intersects(Mode::WGRP | Mode::WOTH) {
            return Err(io::Error::other("writable by other users"));
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn extra_permissions(_file: &File) -> io::Result<()> {
        Ok(())
    }

    // macOS extended ACLs can grant write access even when POSIX mode bits do not.
    #[cfg(target_os = "macos")]
    #[allow(unsafe_code)]
    pub fn extra_permissions(file: &File) -> io::Result<()> {
        use std::{
            ffi::{c_int, c_void},
            os::fd::AsRawFd,
        };

        const ACL_TYPE_EXTENDED: c_int = 0x100;
        unsafe extern "C" {
            fn acl_get_fd_np(fd: c_int, kind: c_int) -> *mut c_void;
            fn acl_free(acl: *mut c_void) -> c_int;
        }

        // SAFETY: file owns the live descriptor. The ACL handle, when present,
        // belongs to this call and is released with the matching system function.
        let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
        if acl.is_null() {
            let error = io::Error::last_os_error();
            return if error.kind() == io::ErrorKind::NotFound {
                Ok(())
            } else {
                Err(error)
            };
        }
        // SAFETY: acl is the non-null handle returned by acl_get_fd_np above.
        unsafe { acl_free(acl) };
        Err(io::Error::other("an extended ACL may grant write access"))
    }

    pub fn check_entry(parent: &File, name: &str, kind: FileType) -> io::Result<bool> {
        match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(stat) => {
                let actual = FileType::from_raw_mode(stat.st_mode as _);
                let result = if actual == FileType::Symlink {
                    Err(io::Error::other("symbolic link"))
                } else if actual != kind {
                    Err(io::Error::other("unexpected file type"))
                } else {
                    #[cfg(not(target_os = "macos"))]
                    {
                        permissions(&stat)
                    }
                    #[cfg(target_os = "macos")]
                    permissions(&stat).and_then(|()| {
                        if kind == FileType::RegularFile {
                            let file = open(parent, name)?;
                            permissions(&rustix::fs::fstat(&file)?)?;
                            extra_permissions(&file)?;
                        }
                        Ok(())
                    })
                };
                result.map_err(|error| io::Error::other(format!("{name:?}: {error}")))?;
                Ok(true)
            }
            Err(rustix::io::Errno::NOENT) => Ok(false),
            Err(error) => Err(error.into()),
        }
    }
}
