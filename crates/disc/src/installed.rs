//! A title in the storage area as the input of a build (spec 03h section 1.3): the record of
//! its title metadata stands for it, and its contents are read from beside it. Records are as
//! `alchemii_runtime::desktop::storage` writes them: one file for each path of the console's
//! storage, `n` and the path in hexadecimal, with a header before the contents.

#[cfg(feature = "nod-formats")]
use crate::{Result, Wad, WadContent, fail, wad};
#[cfg(feature = "nod-formats")]
use sha1::{Digest, Sha1};
#[cfg(feature = "nod-formats")]
use std::fs;
use std::{
    fmt::Write as _,
    path::{Path, PathBuf},
};

/// Before a file's contents in its record.
#[cfg(feature = "nod-formats")]
const HEADER: usize = 19;
/// The kind of record that is a whole file, at @8.
#[cfg(feature = "nod-formats")]
const FILE: u8 = 1;
pub const SHARED_MAP: &str = "/shared1/content.map";
/// A name of 8 digits and a SHA-1.
pub const SHARED_RECORD: usize = 0x1c;

/// The file name of the record for `path`.
pub fn record_name(path: &str) -> String {
    let mut name = String::from("n");
    for byte in path.bytes() {
        // Writing to a String cannot fail.
        let _ = write!(name, "{byte:02x}");
    }
    name
}

/// Where the title's directory in the storage area is.
fn title_path(title: u64) -> String {
    format!("/title/{:08x}/{:08x}", title >> 32, title as u32)
}

/// The record that stands for an installed title.
pub fn title_record(root: &Path, title: u64) -> PathBuf {
    root.join(record_name(&format!(
        "{}/content/title.tmd",
        title_path(title)
    )))
}

/// The title whose metadata `path` is the record of.
pub(crate) fn title_of(path: &Path) -> Option<u64> {
    let name = path.file_name()?.to_str()?;
    let digits = name.strip_prefix('n')?.as_bytes();
    let (pairs, []) = digits.as_chunks::<2>() else {
        return None;
    };
    let bytes = pairs
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<Vec<_>>>()?;
    let text = String::from_utf8(bytes).ok()?;
    let (high, rest) = text.strip_prefix("/title/")?.split_once('/')?;
    let low = rest.strip_suffix("/content/title.tmd")?;
    let half = |digits: &str| u32::from_str_radix(digits, 16).ok();
    let title = u64::from(half(high)?) << 32 | u64::from(half(low)?);
    (record_name(&format!("{}/content/title.tmd", title_path(title))) == name).then_some(title)
}

#[cfg(feature = "nod-formats")]
/// The file at `path` in the storage area. None when it isn't there.
fn read(root: &Path, path: &str) -> Result<Option<Vec<u8>>> {
    let mut bytes = match fs::read(root.join(record_name(path))) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if bytes.len() < HEADER || bytes[8] != FILE {
        return Err(fail(format!("invalid storage record of {path}")));
    }
    bytes.drain(..HEADER);
    Ok(Some(bytes))
}

/// The path of the shared content with this SHA-1, by `map`.
pub fn shared_content(map: &[u8], sha1: &[u8]) -> Option<String> {
    let record = map
        .as_chunks::<SHARED_RECORD>()
        .0
        .iter()
        .find(|record| record[8..] == *sha1)?;
    let name = std::str::from_utf8(&record[..8]).ok()?;
    name.bytes()
        .all(|digit| digit.is_ascii_hexdigit())
        .then(|| format!("/shared1/{name}.app"))
}

#[cfg(feature = "nod-formats")]
/// Opens the installed title whose metadata `path` is the record of, and checks its contents.
pub(crate) fn open(path: &Path) -> Result<Wad> {
    let title = title_of(path).ok_or_else(|| fail("not an installed title"))?;
    let root = path.parent().unwrap_or(Path::new("."));
    let directory = title_path(title);
    let missing = |what: &str| fail(format!("installed title {title:016x} has no {what}"));
    let metadata = read(root, &format!("{directory}/content/title.tmd"))?
        .ok_or_else(|| missing("title metadata"))?;
    let ticket = read(
        root,
        &format!("/ticket/{:08x}/{:08x}.tik", title >> 32, title as u32),
    )?
    .ok_or_else(|| missing("ticket"))?;
    let map = read(root, SHARED_MAP)?.unwrap_or_default();
    let mut contents = Vec::new();
    for record in wad::records(&metadata)? {
        let name = format!("content {:08x}", record.id);
        let mut bytes = read(root, &format!("{directory}/content/{:08x}.app", record.id))?;
        if bytes.is_none()
            && record.shared
            && let Some(path) = shared_content(&map, &record.sha1)
        {
            bytes = read(root, &path)?;
        }
        let Some(bytes) = bytes else {
            if record.optional {
                continue;
            }
            return Err(missing(&name));
        };
        if Sha1::digest(&bytes)[..] != record.sha1 {
            return Err(fail(format!(
                "installed title {title:016x}: {name} is damaged"
            )));
        }
        contents.push(WadContent {
            id: record.id,
            index: record.index,
            shared: record.shared,
            sha1: record.sha1,
            bytes,
        });
    }
    Wad::from_parts(title, metadata, ticket, contents, Vec::new())
}

#[cfg(all(test, feature = "nod-formats"))]
mod tests {
    use super::*;

    const TITLE: u64 = 0x0000_0001_5445_5354;

    fn put(root: &Path, path: &str, bytes: &[u8]) {
        let mut record = vec![0; HEADER];
        record[8] = FILE;
        record.extend(bytes);
        fs::write(root.join(record_name(path)), record).unwrap();
    }

    #[test]
    fn an_installed_title_opens_with_its_shared_contents() {
        let root = std::env::temp_dir().join(format!("alchemii-installed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let contents = [(3u32, 0u16, 1u16, &b"own"[..]), (7, 2, 0x8001, b"shared")];
        let mut metadata = vec![0; 0x1e4];
        metadata[0x18c..0x194].copy_from_slice(&TITLE.to_be_bytes());
        metadata[0x1dc..0x1de].copy_from_slice(&481u16.to_be_bytes());
        metadata[0x1de..0x1e0].copy_from_slice(&2u16.to_be_bytes());
        for (id, index, kind, bytes) in contents {
            metadata.extend(id.to_be_bytes());
            metadata.extend(index.to_be_bytes());
            metadata.extend(kind.to_be_bytes());
            metadata.extend((bytes.len() as u64).to_be_bytes());
            metadata.extend(Sha1::digest(bytes));
        }
        let content = "/title/00000001/54455354/content";
        put(&root, &format!("{content}/title.tmd"), &metadata);
        put(&root, "/ticket/00000001/54455354.tik", &[0; 0x2a4]);
        put(&root, &format!("{content}/00000003.app"), b"own");
        let record = title_record(&root, TITLE);
        assert!(Wad::is_path(&record));
        assert!(!Wad::is_path(&root.join("n2f7469746c65")));
        let error = |record: &Path| open(record).err().unwrap().to_string();
        assert!(error(&record).contains("content 00000007"));

        let mut map = b"00000004".to_vec();
        map.extend(Sha1::digest(b"shared"));
        put(&root, SHARED_MAP, &map);
        put(&root, "/shared1/00000004.app", b"shared");
        let wad = Wad::open(&record).unwrap();
        assert_eq!((wad.title, wad.version()), (TITLE, 481));
        assert_eq!(wad.contents[0].bytes, b"own");
        assert_eq!(wad.contents[1].bytes, b"shared");
        assert!(wad.contents[1].shared);

        put(&root, &format!("{content}/00000003.app"), b"bad");
        assert!(error(&record).contains("damaged"));
        fs::remove_dir_all(&root).unwrap();
    }
}
