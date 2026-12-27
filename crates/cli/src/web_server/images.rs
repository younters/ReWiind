use super::{
    Result,
    site::{BuildIdentity, Site, open_source},
    valid_key,
};
use alchemii_disc::Disc;
use alchemii_runtime::desktop::executable_hash;
use std::{
    collections::HashMap,
    fs::{File, Metadata},
    io,
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

pub(super) struct Image {
    pub identity: BuildIdentity,
    pub length: u64,
    file: File,
    stamp: Stamp,
    disc: Mutex<Option<Disc>>,
}

#[derive(PartialEq, Eq)]
struct Stamp {
    length: u64,
    modified: SystemTime,
}

impl Stamp {
    fn read(metadata: Metadata) -> io::Result<Self> {
        Ok(Self {
            length: metadata.len(),
            modified: metadata.modified()?,
        })
    }
}

impl Image {
    fn open(path: &Path) -> Result<Self> {
        // Both the decoder and the change detector refer to the same open file.
        let file = open_source(&path.canonicalize()?)?;
        let stamp = Stamp::read(file.metadata()?)?;
        let disc = Disc::from_dump_source(Box::new(file.try_clone()?))?;
        if Stamp::read(file.metadata()?)? != stamp {
            return Err("source changed during verification".into());
        }
        Ok(Self {
            identity: BuildIdentity::for_disc(&disc),
            length: disc.image_size(),
            file,
            stamp,
            disc: Mutex::new(Some(disc)),
        })
    }

    fn check(&self, disc: &mut Option<Disc>) -> bool {
        if disc.is_none() {
            return false;
        }
        if self
            .file
            .metadata()
            .and_then(Stamp::read)
            .is_ok_and(|now| now == self.stamp)
        {
            return true;
        }
        eprintln!(
            "Disc {} disabled because the source changed or became unreadable.",
            self.identity.id.escape_default()
        );
        *disc = None;
        false
    }

    pub fn invalidate(&self) {
        self.disc.lock().expect("disc reader lock").take();
    }

    pub fn available(&self) -> bool {
        self.check(&mut self.disc.lock().expect("disc reader lock"))
    }

    pub fn read(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        let mut state = self.disc.lock().expect("disc reader lock");
        if !self.check(&mut state) {
            return Err(io::Error::other("disc source unavailable"));
        }
        let result = state
            .as_mut()
            .expect("image was just opened")
            .read_image(offset, bytes);
        if result.is_err() {
            eprintln!(
                "Disc {} disabled because an image read failed.",
                self.identity.id.escape_default()
            );
            *state = None;
        }
        result?;
        if self.check(&mut state) {
            Ok(())
        } else {
            Err(io::Error::other("disc source changed during read"))
        }
    }
}

pub(super) fn resolve(
    site: &Site,
    storage: Option<&Path>,
    overrides: &[PathBuf],
) -> HashMap<String, Image> {
    let mut images = HashMap::new();
    if !site.trusted() {
        return images;
    }
    let titles = match site.catalog() {
        Ok(titles) => titles,
        Err(error) => {
            if !error
                .downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                eprintln!(
                    "Disc catalog unavailable. {}",
                    error.to_string().escape_default()
                );
            }
            return images;
        }
    };
    let expected: Vec<_> = titles
        .into_iter()
        .filter(|title| valid_key(&title.key) && title.disc_title())
        .filter_map(|title| match site.identity(&title.key) {
            Ok(build) => Some((title.key, build)),
            Err(error) => {
                eprintln!(
                    "No disc for title {}. {}",
                    title.code.escape_default(),
                    error.to_string().escape_default()
                );
                None
            }
        })
        .collect();

    // Walk in command-line order so the last valid override replaces earlier ones.
    for path in overrides {
        match Image::open(path) {
            Ok(image) => {
                if let Some((key, _)) = expected.iter().find(|(_, build)| *build == image.identity)
                {
                    images.insert(key.clone(), image);
                } else {
                    rejected(path, "image identity does not match a registered build");
                }
            }
            Err(error) => rejected(path, &error.to_string()),
        }
    }
    if expected.iter().all(|(key, _)| images.contains_key(key)) {
        return images;
    }

    let entries = match storage
        .map_or_else(alchemii_runtime::desktop::default_storage_path, |path| {
            Ok(path.to_owned())
        })
        .map_err(Into::<Box<dyn std::error::Error>>::into)
        .and_then(|path| crate::library::read(&path))
    {
        Ok(mut entries) => {
            entries.sort_by_key(|entry| std::cmp::Reverse(entry.built));
            entries
        }
        Err(error) => {
            eprintln!(
                "Disc library unavailable. {}",
                error.to_string().escape_default()
            );
            Vec::new()
        }
    };
    for (key, build) in expected {
        if images.contains_key(&key) {
            continue;
        }
        let image = entries
            .iter()
            .filter(|entry| {
                entry.identity.identifier == build.id && entry.identity.console == build.console
            })
            .find_map(|entry| {
                Image::open(&entry.source)
                    .ok()
                    .filter(|image| image.identity == build)
            });
        if let Some(image) = image {
            images.insert(key, image);
        } else {
            eprintln!(
                "No verified source for title {}.",
                build.id.escape_default()
            );
        }
    }
    images
}

fn rejected(path: &Path, reason: &str) {
    eprintln!(
        "Rejected disc override {path:?}. {}",
        reason.escape_default()
    );
}

impl BuildIdentity {
    fn for_disc(disc: &Disc) -> Self {
        let identity = &disc.identity;
        Self::new(identity, &executable_hash(disc))
    }
}
