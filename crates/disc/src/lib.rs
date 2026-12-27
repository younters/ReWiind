#![cfg_attr(test, allow(clippy::unwrap_used))]

//! Disc images, executable formats, and title banners (specs 01, 03e, and 07).

#![forbid(unsafe_code)]

pub mod banner;
#[cfg(not(target_arch = "wasm32"))]
mod cache;
mod executable;
#[cfg(all(
    any(test, feature = "fake"),
    feature = "nod-formats",
    not(target_arch = "wasm32")
))]
pub mod fake;
#[cfg(all(feature = "nod-formats", not(target_arch = "wasm32")))]
pub mod flash;
pub mod icon;
pub mod installed;
pub mod jingle;
#[cfg(not(target_arch = "wasm32"))]
mod profile;
#[cfg(all(feature = "nod-formats", not(target_arch = "wasm32")))]
pub mod update;
mod wad;
#[cfg(feature = "nod-formats")]
mod wii_crypt;
mod yaz0;

pub use wad::{Content as WadContent, Wad};

pub use executable::{Dol, Rel, Relocation, Section, main_address};

#[cfg(not(target_arch = "wasm32"))]
pub use cache::{BLOCK as CACHE_BLOCK, CacheLimit, CacheOptions, CacheStats, Space};
#[cfg(not(target_arch = "wasm32"))]
pub use profile::{Profile, ProfileEntry};

#[cfg(feature = "nod-formats")]
use nod::{
    common::{Format, PartitionKind},
    read::{DiscOptions, DiscReader, DiscStream, PartitionEncryption, PartitionOptions},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    ops::Range,
    path::Path,
};

pub type Result<T> = io::Result<T>;

fn fail(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn end_offset(offset: u64, size: u64, len: u64) -> Result<u64> {
    offset
        .checked_add(size)
        .filter(|end| *end <= len)
        .ok_or_else(|| {
            fail(format!(
                "range at {offset:#x}, size {size:#x} exceeds length {len:#x}"
            ))
        })
}

fn range(offset: u64, size: u64, len: u64) -> Result<Range<usize>> {
    let end = end_offset(offset, size, len)?;
    let end = usize::try_from(end).map_err(|_| fail("memory range exceeds the address space"))?;
    Ok(offset as usize..end)
}

fn buffer(size: u64) -> Result<Vec<u8>> {
    let size =
        usize::try_from(size).map_err(|_| fail("disc read size exceeds the address space"))?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(size).map_err(io::Error::other)?;
    bytes.resize(size, 0);
    Ok(bytes)
}

fn word(bytes: &[u8], offset: usize) -> Result<u32> {
    let bounds = range(offset as u64, 4, bytes.len() as u64)?;
    Ok(u32::from_be_bytes(
        bytes[bounds].try_into().expect("fixed-width slice"),
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Console {
    GameCube,
    Wii,
}

impl Console {
    pub fn offset(self, word: u32) -> u64 {
        (word as u64) << if self == Self::Wii { 2 } else { 0 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub identifier: String,
    pub disc_number: u8,
    pub revision: u8,
    pub console: Console,
}

impl Identity {
    pub fn parse(header: &[u8]) -> Result<Self> {
        let wii = word(header, 0x18)?;
        let gc = word(header, 0x1c)?;
        let console = if wii == 0x5d1c9ea3 {
            Console::Wii
        } else if gc == 0xc2339f3d {
            Console::GameCube
        } else {
            return Err(fail(format!("invalid disc magic {wii:#010x} / {gc:#010x}")));
        };
        let identifier = std::str::from_utf8(&header[..6]).map_err(io::Error::other)?;
        Ok(Self {
            identifier: identifier.into(),
            disc_number: header[6],
            revision: header[7],
            console,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub path: String,
    pub offset: u64,
    pub size: u32,
}

fn parse_fst(fst: &[u8], console: Console) -> Result<(Vec<FileEntry>, Vec<String>)> {
    let count = word(fst, 8)? as u64;
    let table = range(0, count * 12, fst.len() as u64)?;
    if count == 0 || word(fst, 0)? != 0x0100_0000 || word(fst, 4)? != 0 {
        return Err(fail(format!("invalid FST root with {count} entries")));
    }
    let names = &fst[table.end..];
    let mut parents = vec![(0, count as usize, String::new())];
    let mut paths = BTreeSet::new();
    let mut files = Vec::new();
    let mut directories = Vec::new();
    for index in 1..count as usize {
        while parents.last().is_some_and(|parent| parent.1 == index) {
            parents.pop();
        }
        let (parent_index, parent_end, prefix) =
            parents.last().ok_or_else(|| fail("missing FST parent"))?;
        let node = word(fst, index * 12)?;
        let first = word(fst, index * 12 + 4)?;
        let second = word(fst, index * 12 + 8)?;
        let name_offset = (node & 0xff_ffff) as usize;
        let name = names
            .get(name_offset..)
            .and_then(|tail| tail.split_inclusive(|b| *b == 0).next());
        let name = name
            .and_then(|name| name.strip_suffix(&[0]))
            .ok_or_else(|| {
                fail(format!(
                    "FST entry {index} name offset {name_offset:#x} has no terminated name"
                ))
            })?;
        let name = String::from_utf8_lossy(name);
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            return Err(fail(format!("FST entry {index} has invalid name {name:?}")));
        }
        let path = if prefix.is_empty() {
            name.into_owned()
        } else {
            format!("{prefix}/{name}")
        };
        if !paths.insert(path.clone()) {
            return Err(fail(format!("FST repeats path {path:?}")));
        }
        match node >> 24 {
            0 => files.push(FileEntry {
                path,
                offset: console.offset(first),
                size: second,
            }),
            1 if first as usize == *parent_index
                && second as usize > index
                && second as usize <= *parent_end =>
            {
                directories.push(path.clone());
                parents.push((index, second as usize, path));
            }
            _ => {
                return Err(fail(format!(
                    "FST entry {index} has invalid kind or parent range ({node:#x}, {first:#x}, {second:#x})"
                )));
            }
        }
    }
    Ok((files, directories))
}

/// The compressed and plain readers share this random-access interface.
pub trait ByteSource: Send {
    fn len(&mut self) -> Result<u64>;
    fn is_empty(&mut self) -> Result<bool> {
        self.len().map(|len| len == 0)
    }
    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> Result<()>;
}

impl ByteSource for File {
    fn len(&mut self) -> Result<u64> {
        Ok(self.metadata()?.len())
    }
    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> Result<()> {
        self.seek(SeekFrom::Start(offset))?;
        self.read_exact(output)
    }
}

fn read_slice(source: &[u8], offset: u64, output: &mut [u8]) -> Result<()> {
    let bounds = range(offset, output.len() as u64, source.len() as u64)?;
    output.copy_from_slice(&source[bounds]);
    Ok(())
}

impl ByteSource for Vec<u8> {
    fn len(&mut self) -> Result<u64> {
        Ok(self.as_slice().len() as u64)
    }
    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> Result<()> {
        read_slice(self, offset, output)
    }
}

impl ByteSource for std::sync::Arc<[u8]> {
    fn len(&mut self) -> Result<u64> {
        Ok(self.as_ref().len() as u64)
    }
    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> Result<()> {
        read_slice(self, offset, output)
    }
}

#[cfg(feature = "nod-formats")]
trait ReadSeek: Read + Seek + Send {}
#[cfg(feature = "nod-formats")]
impl<T: Read + Seek + Send> ReadSeek for T {}

#[cfg(feature = "nod-formats")]
#[derive(Clone)]
struct NodSource(SharedSource);

#[cfg(feature = "nod-formats")]
type SharedSource = std::sync::Arc<std::sync::Mutex<Box<dyn ByteSource>>>;

#[cfg(feature = "nod-formats")]
impl DiscStream for NodSource {
    fn read_exact_at(&mut self, buf: &mut [u8], offset: u64) -> Result<()> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("disc source is unavailable"))?
            .read_exact_at(offset, buf)
    }

    fn stream_len(&mut self) -> Result<u64> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("disc source is unavailable"))?
            .len()
    }
}

struct Extent {
    offset: u64,
    size: u64,
    source: Box<dyn ByteSource>,
}

enum Storage {
    Plain(Box<dyn ByteSource>),
    #[cfg(feature = "nod-formats")]
    Image(Box<dyn ReadSeek>),
    Extracted(Vec<Extent>),
}

impl Storage {
    fn read(&mut self, offset: u64, output: &mut [u8]) -> Result<()> {
        match self {
            Self::Plain(source) => source.read_exact_at(offset, output)?,
            #[cfg(feature = "nod-formats")]
            Self::Image(reader) => {
                reader.seek(SeekFrom::Start(offset))?;
                reader.read_exact(output)?;
            }
            Self::Extracted(extents) => {
                output.fill(0);
                let end = offset + output.len() as u64;
                let first = extents.partition_point(|e| e.offset + e.size <= offset);
                for e in &mut extents[first..] {
                    if e.offset >= end {
                        break;
                    }
                    let start = e.offset.max(offset);
                    let stop = (e.offset + e.size).min(end);
                    e.source.read_exact_at(
                        start - e.offset,
                        &mut output[(start - offset) as usize..(stop - offset) as usize],
                    )?;
                }
            }
        }
        Ok(())
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Metadata {
    pub identity: Identity,
    pub fst: Vec<u8>,
    pub files: Vec<FileEntry>,
    pub directories: Vec<String>,
    pub dol: Dol,
    pub dol_bytes: Vec<u8>,
    pub modules: Vec<(String, Rel, Vec<u8>)>,
    /// Executables besides the main one, which a title may load over it (spec 01 section 1).
    #[serde(default)]
    pub executables: Vec<(String, Dol, Vec<u8>)>,
    /// Files that looked like compressed modules but were not used, and why.
    #[serde(default)]
    pub notes: Vec<String>,
}

#[cfg(feature = "nod-formats")]
pub struct WiiPartition {
    pub offset: u64,
    pub size: u64,
    /// Where its data begins, from its own start.
    pub data_offset: u64,
    pub metadata: Vec<u8>,
    index: usize,
}

#[cfg(feature = "nod-formats")]
pub struct WiiImage {
    /// The whole-image reader. nod keeps the sector groups it has read (2 MiB each), so an
    /// image that can be opened again drops it between uses (`release_image_reader`).
    reader: Option<DiscReader>,
    reopen: Option<(SharedSource, DiscOptions)>,
    pub raw_size: u64,
    pub identifier: [u8; 32],
    pub game_partition: u64,
    pub partitions: Vec<WiiPartition>,
    pub ticket: Option<(u8, Vec<u8>)>,
}

#[cfg(feature = "nod-formats")]
impl WiiImage {
    fn reader(&mut self) -> Result<&mut DiscReader> {
        if self.reader.is_none() {
            let (source, options) = self
                .reopen
                .as_ref()
                .ok_or_else(|| fail("Wii image reader unavailable"))?;
            let stream = NodSource(source.clone());
            self.reader =
                Some(DiscReader::new_stream(Box::new(stream), options).map_err(image_error)?);
        }
        self.reader
            .as_mut()
            .ok_or_else(|| fail("Wii image reader unavailable"))
    }
}

pub struct Disc {
    metadata: Metadata,
    pub boot: [u8; 0x440],
    pub ios_number: Option<u16>,
    pub channel: Option<Wad>,
    #[cfg(feature = "nod-formats")]
    pub wii_image: Option<WiiImage>,
    len: u64,
    /// The disc in the drive while `channel` runs.
    inserted: Option<Box<Disc>>,
    storage: Storage,
    #[cfg(not(target_arch = "wasm32"))]
    cache: Option<std::sync::Arc<cache::ReadCache>>,
}

/// A disc's read cache, for another reader of the same disc ([`Disc::use_cache`]).
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub struct SharedCache(std::sync::Arc<cache::ReadCache>);

impl std::ops::Deref for Disc {
    type Target = Metadata;

    fn deref(&self) -> &Self::Target {
        &self.metadata
    }
}

fn fst_fields(boot: &[u8], console: Console) -> Result<(u64, u64)> {
    Ok((
        console.offset(word(boot, 0x424)?),
        console.offset(word(boot, 0x428)?),
    ))
}

#[cfg(feature = "nod-formats")]
fn image_error(error: nod::Error) -> io::Error {
    fail(error.to_string())
}

fn open_file(path: &Path) -> Result<File> {
    File::open(path)
        .map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

impl Disc {
    pub fn into_metadata(self) -> Metadata {
        self.metadata
    }

    pub fn open(path: &Path) -> Result<Self> {
        if path.is_dir() {
            return Self::from_directory(path);
        }
        if Wad::is_path(path) {
            return Self::from_wad(Wad::open(path)?);
        }
        let file = open_file(path)?;
        #[cfg(feature = "nod-formats")]
        let file = {
            let mut file = file;
            let mut header = [0; 0x20];
            if file.read_exact_at(0, &mut header).is_ok()
                && !matches!(Identity::parse(&header), Ok(identity) if identity.console == Console::GameCube)
            {
                file.rewind()?;
                if DiscReader::detect(&mut file)? == Some(Format::Nfs) {
                    return Self::from_nod(
                        DiscReader::new(path, &DiscOptions::default()).map_err(image_error)?,
                        None,
                    );
                }
            }
            file
        };
        Self::from_source(Box::new(file))
    }

    pub fn from_wad(wad: Wad) -> Result<Self> {
        let (dol, dol_bytes) = wad.executable()?;
        let mut boot = [0; 0x440];
        boot[..4].copy_from_slice(&(wad.title as u32).to_be_bytes());
        boot[4..6].copy_from_slice(&wad.group);
        Ok(Self {
            metadata: Metadata {
                identity: Identity {
                    identifier: format!("{:016x}", wad.title),
                    disc_number: 0,
                    revision: 0,
                    console: Console::Wii,
                },
                fst: Vec::new(),
                files: Vec::new(),
                directories: Vec::new(),
                dol,
                dol_bytes,
                modules: Vec::new(),
                executables: Vec::new(),
                notes: Vec::new(),
            },
            boot,
            ios_number: Some(wad.ios_number),
            channel: Some(wad),
            inserted: None,
            #[cfg(feature = "nod-formats")]
            wii_image: None,
            len: 0,
            storage: Storage::Plain(Box::new(Vec::new())),
            #[cfg(not(target_arch = "wasm32"))]
            cache: None,
        })
    }

    pub fn from_source(source: Box<dyn ByteSource>) -> Result<Self> {
        Self::from_image(source, false)
    }

    /// Open an image for whole-disc reads in the layout of an encrypted plain Wii dump.
    pub fn from_dump_source(source: Box<dyn ByteSource>) -> Result<Self> {
        Self::from_image(source, true)
    }

    fn from_image(mut source: Box<dyn ByteSource>, _encrypted_dump: bool) -> Result<Self> {
        let mut header = [0; 0x20];
        source.read_exact_at(0, &mut header).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("disc header at 0, size 0x20: {error}"),
            )
        })?;
        if let Ok(identity) = Identity::parse(&header)
            && identity.console == Console::GameCube
        {
            let len = source.len()?;
            return Self::load(Storage::Plain(source), len, Some(identity), None);
        }
        #[cfg(feature = "nod-formats")]
        {
            let source = std::sync::Arc::new(std::sync::Mutex::new(source));
            let stream = NodSource(source.clone());
            let partition_encryption = if _encrypted_dump {
                PartitionEncryption::ForceEncrypted
            } else {
                PartitionEncryption::Original
            };
            #[cfg(target_arch = "wasm32")]
            let options = DiscOptions {
                partition_encryption,
            };
            #[cfg(not(target_arch = "wasm32"))]
            let options = DiscOptions {
                partition_encryption,
                ..DiscOptions::default()
            };
            Self::from_nod(
                DiscReader::new_stream(Box::new(stream), &options).map_err(image_error)?,
                Some((source, options)),
            )
        }
        #[cfg(not(feature = "nod-formats"))]
        Err(fail(
            "unsupported or invalid disc image. Build with the nod-formats feature or extract the disc first",
        ))
    }

    #[cfg(feature = "nod-formats")]
    /// `raw` is the image's own bytes and nod's options, when nod reads it through
    /// [`NodSource`].
    fn from_nod(mut reader: DiscReader, raw: Option<(SharedSource, DiscOptions)>) -> Result<Self> {
        let mut header = [0; 0x20];
        reader.read_exact(&mut header)?;
        let identity = Identity::parse(&header)?;
        reader.rewind()?;
        if identity.console == Console::Wii {
            let game = reader
                .partitions()
                .iter()
                .find(|part| part.kind == PartitionKind::Data)
                .ok_or_else(|| fail("Wii disc has no game data partition"))?;
            let game_index = game.index;
            let crypt =
                (reader.meta().format == Format::Iso && game.has_encryption && game.has_hashes)
                    .then_some(raw.as_ref())
                    .flatten()
                    .map(|(raw, _)| {
                        let raw = raw.clone();
                        wii_crypt::WiiCrypt::new(
                            raw,
                            u64::from(game.data_start_sector) * 0x8000,
                            u64::from(game.data_end_sector - game.data_start_sector) * 0x7c00,
                            game.key,
                        )
                    });
            let raw_boot = game.raw_boot.clone();
            let game_partition = u64::from(game.start_sector) * 0x8000;
            let mut partitions = reader
                .partitions()
                .iter()
                .map(|info| {
                    let sectors = info
                        .data_end_sector
                        .checked_sub(info.data_start_sector)
                        .ok_or_else(|| fail("invalid Wii partition sector range"))?;
                    Ok((
                        WiiPartition {
                            offset: u64::from(info.start_sector) * 0x8000,
                            size: u64::from(sectors)
                                * if info.has_hashes { 0x7c00 } else { 0x8000 },
                            data_offset: u64::from(
                                info.data_start_sector.saturating_sub(info.start_sector),
                            ) * 0x8000,
                            index: info.index,
                            metadata: Vec::new(),
                        },
                        info.header.tmd_off(),
                        info.header.tmd_size(),
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            let mut partition = reader
                .open_partition(game_index, &PartitionOptions::default())
                .map_err(image_error)?;
            let meta = partition.meta().map_err(image_error)?;
            let ios_number = meta.tmd_header().and_then(|tmd| {
                u16::try_from(u32::from_be_bytes(
                    tmd.ios_id[4..].try_into().expect("fixed-width slice"),
                ))
                .ok()
            });
            let ticket = meta
                .ticket()
                .zip(meta.raw_ticket.as_ref())
                .map(|(ticket, bytes)| (ticket.version, bytes.to_vec()));
            let mut len = 0;
            for (info, offset, size) in &mut partitions {
                if info.index == game_index {
                    info.metadata = meta.raw_tmd.as_deref().unwrap_or(&[]).to_vec();
                    len = info.size;
                } else if *size <= 0x49e4 && *size != 0 {
                    let mut metadata = vec![0; *size as usize];
                    if reader.seek(SeekFrom::Start(info.offset + *offset)).is_ok()
                        && reader.read_exact(&mut metadata).is_ok()
                    {
                        info.metadata = metadata;
                    }
                }
            }
            // Prefer the sector reader when it reproduces nod's partition header.
            let storage: Box<dyn ReadSeek> = match crypt {
                Some(mut crypt) => {
                    let mut boot = [0; 0x440];
                    if crypt.read_exact(&mut boot).is_ok() && boot[..] == raw_boot[..0x440] {
                        Box::new(crypt)
                    } else {
                        Box::new(partition)
                    }
                }
                None => Box::new(partition),
            };
            let mut disc = Self::load(Storage::Image(storage), len, Some(identity), None)?;
            disc.ios_number = ios_number;
            disc.wii_image = Some(WiiImage {
                raw_size: reader.disc_size(),
                // The sector groups read while opening are not needed again.
                reader: if raw.is_some() { None } else { Some(reader) },
                reopen: raw,
                identifier: header,
                game_partition,
                partitions: partitions.into_iter().map(|(info, _, _)| info).collect(),
                ticket,
            });
            Ok(disc)
        } else {
            let len = reader.disc_size();
            Self::load(Storage::Image(Box::new(reader)), len, Some(identity), None)
        }
    }

    fn from_directory(root: &Path) -> Result<Self> {
        Self::from_directory_source(|name| Ok(Box::new(open_file(&root.join(name))?)))
    }

    /// Open the files of an extracted disc through a random-access provider.
    pub fn from_directory_source(
        mut open: impl FnMut(&str) -> Result<Box<dyn ByteSource>>,
    ) -> Result<Self> {
        let mut boot_source = open("sys/boot.bin")?;
        if boot_source.len()? != 0x440 {
            return Err(fail("boot.bin length must be 0x440"));
        }
        let mut boot = [0; 0x440];
        boot_source.read_exact_at(0, &mut boot)?;
        let identity = Identity::parse(&boot)?;
        let (fst_offset, fst_size) = fst_fields(&boot, identity.console)?;
        let dol_offset = identity.console.offset(word(&boot, 0x420)?);
        let mut dol = open("sys/main.dol")?;
        let dol_size = dol.len()?;
        let mut app = open("sys/apploader.img")?;
        let app_size = app.len()?;
        let mut fst_source = open("sys/fst.bin")?;
        if fst_source.len()? != fst_size {
            return Err(fail(format!("fst.bin length must be {fst_size:#x}")));
        }
        let mut fst = buffer(fst_size)?;
        fst_source.read_exact_at(0, &mut fst)?;
        let mut extents = vec![
            extent(boot_source, 0, 0x440)?,
            extent(open("sys/bi2.bin")?, 0x440, 0x2000)?,
            extent(app, 0x2440, app_size)?,
            extent(dol, dol_offset, dol_size)?,
            extent(fst_source, fst_offset, fst_size)?,
        ];
        for file in parse_fst(&fst, identity.console)?.0 {
            extents.push(extent(
                open(&format!("files/{}", file.path))?,
                file.offset,
                file.size as u64,
            )?);
        }
        extents.retain(|e| e.size != 0);
        extents.sort_by_key(|e| e.offset);
        let mut len = 0;
        for e in &extents {
            if e.offset < len {
                return Err(fail(format!(
                    "extracted extent at {:#x} overlaps earlier extent ending at {len:#x}",
                    e.offset
                )));
            }
            len = e.offset + e.size;
        }
        Self::load(
            Storage::Extracted(extents),
            len,
            Some(identity),
            Some(dol_size),
        )
    }

    fn load(
        mut storage: Storage,
        len: u64,
        identity: Option<Identity>,
        dol_size: Option<u64>,
    ) -> Result<Self> {
        let mut boot = [0; 0x440];
        read_into(&mut storage, len, 0, &mut boot)?;
        let identity = match identity {
            Some(identity) => identity,
            None => Identity::parse(&boot)?,
        };
        let console = identity.console;
        let (fst_offset, fst_size) = fst_fields(&boot, console)?;
        let fst = read_vec(&mut storage, len, fst_offset, fst_size)?;
        let (files, directories) = parse_fst(&fst, console)?;
        let app = read_vec(&mut storage, len, 0x2440, 0x20)?;
        end_offset(
            0x2440,
            0x20 + word(&app, 0x14)? as u64 + word(&app, 0x18)? as u64,
            len,
        )?;
        let dol_offset = console.offset(word(&boot, 0x420)?);
        let header = read_vec(&mut storage, len, dol_offset, 0x100)?;
        let dol = Dol::header(&header, console)?;
        let min_dol_size = dol
            .sections
            .iter()
            .map(|s| s.file_offset as u64 + s.size as u64)
            .max()
            .unwrap_or(0x100);
        if let Some(file_size) = dol_size {
            end_offset(0, min_dol_size, file_size)?;
        } else {
            // Images have no separate DOL length. The next occupied extent limits it.
            let following = std::iter::once(fst_offset)
                .chain(files.iter().map(|file| file.offset))
                .filter(|offset| *offset > dol_offset)
                .min()
                .unwrap_or(len);
            end_offset(dol_offset, min_dol_size, following)?;
        }
        let dol_bytes = read_vec(&mut storage, len, dol_offset, min_dol_size)?;
        let mut modules = Vec::new();
        let mut module_ids = BTreeSet::new();
        for file in &files {
            end_offset(file.offset, file.size as u64, len)?;
            if file
                .path
                .rsplit_once('.')
                .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("rel"))
            {
                let bytes = read_vec(&mut storage, len, file.offset, file.size as u64)?;
                let rel =
                    Rel::parse(&bytes).map_err(|error| fail(format!("{}: {error}", file.path)))?;
                if !module_ids.insert(rel.id) {
                    return Err(fail(format!(
                        "{} repeats REL module ID {}",
                        file.path, rel.id
                    )));
                }
                modules.push((file.path.clone(), rel, bytes));
            }
        }
        Ok(Self {
            metadata: Metadata {
                identity,
                fst,
                files,
                directories,
                dol,
                dol_bytes,
                modules,
                executables: Vec::new(),
                notes: Vec::new(),
            },
            boot,
            ios_number: None,
            channel: None,
            inserted: None,
            #[cfg(feature = "nod-formats")]
            wii_image: None,
            len,
            storage,
            #[cfg(not(target_arch = "wasm32"))]
            cache: None,
        })
    }

    pub fn logical_size(&self) -> u64 {
        self.len
    }

    /// Length of the decoded whole image, including Wii partition encryption and hash blocks.
    /// Use with discs opened from an image source.
    pub fn image_size(&self) -> u64 {
        #[cfg(feature = "nod-formats")]
        if let Some(image) = &self.wii_image {
            return image.raw_size;
        }
        self.len
    }

    /// Read from the whole image in the layout of an equivalent plain dump.
    pub fn read_image(&mut self, offset: u64, output: &mut [u8]) -> Result<()> {
        #[cfg(all(feature = "nod-formats", not(target_arch = "wasm32")))]
        if self.wii_image.is_some()
            && let Some(cache) = self.cache.clone()
        {
            return cache.read(Space::Image, offset, output, |offset, output| {
                self.read_image_uncached(offset, output)
            });
        }
        self.read_image_uncached(offset, output)
    }

    fn read_image_uncached(&mut self, offset: u64, output: &mut [u8]) -> Result<()> {
        #[cfg(feature = "nod-formats")]
        if let Some(image) = &mut self.wii_image {
            end_offset(offset, output.len() as u64, image.raw_size)?;
            let reader = image.reader()?;
            reader.seek(SeekFrom::Start(offset))?;
            return reader.read_exact(output);
        }
        self.read(offset, output)
    }

    /// Adds the code a title can load besides its main executable and plain `.rel` files:
    /// other executables (spec 01 section 1) and Yaz0-compressed modules (spec 05 section 3.1
    /// item 2). It reads the start of every file, so only translation calls it, not running a
    /// game.
    pub fn add_loadable_code(&mut self) -> Result<()> {
        let console = self.metadata.identity.console;
        let mut executables: Vec<_> = self
            .channel
            .iter()
            .flat_map(Wad::other_executables)
            .collect();
        let len = self.len;
        let mut module_ids: BTreeSet<_> = self
            .metadata
            .modules
            .iter()
            .map(|(_, rel, _)| rel.id)
            .collect();
        let mut decoded_total = 0;
        let mut found = Vec::new();
        let mut notes = Vec::new();
        for file in &self.metadata.files {
            let is_rel = file
                .path
                .rsplit_once('.')
                .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("rel"));
            if is_rel || (file.size as usize) < yaz0::HEADER {
                continue;
            }
            let start = u64::from(file.size).min(DOL_HEADER);
            let header = read_vec(&mut self.storage, len, file.offset, start)?;
            if Dol::header(&header, console).is_ok_and(|dol| dol.enters_code(console)) {
                // Sections that run past the file make it something else.
                let bytes = read_vec(&mut self.storage, len, file.offset, file.size.into())?;
                if let Ok(dol) = Dol::parse(&bytes, console) {
                    executables.push((file.path.clone(), dol, bytes));
                }
                continue;
            }
            if yaz0::decoded_size(&header).is_none() {
                continue;
            }
            match compressed_module(&mut self.storage, len, file, &mut decoded_total) {
                Ok(Some((rel, bytes))) if module_ids.insert(rel.id) => {
                    found.push((file.path.clone(), rel, bytes));
                }
                Ok(Some((rel, _))) => notes.push(format!(
                    "{}: repeats REL module ID {}, ignored",
                    file.path, rel.id
                )),
                Ok(None) => {}
                Err(note) => notes.push(format!("{}: {note}", file.path)),
            }
        }
        // Many discs keep a copy of the main executable, or one per language.
        let mut distinct: Vec<(String, Dol, Vec<u8>)> = Vec::new();
        let mut total = 0;
        for (path, dol, bytes) in executables {
            if bytes.starts_with(&self.metadata.dol_bytes)
                || distinct.iter().any(|(_, _, other)| *other == bytes)
            {
                continue;
            }
            if total + bytes.len() > EXECUTABLE_TOTAL_LIMIT {
                notes.push(format!(
                    "{path}: executables are over the size limit, ignored"
                ));
                continue;
            }
            total += bytes.len();
            distinct.push((path, dol, bytes));
        }
        self.metadata.executables = distinct;
        self.metadata.modules.extend(found);
        self.metadata.notes.extend(notes);
        Ok(())
    }

    pub fn read(&mut self, offset: u64, output: &mut [u8]) -> Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(cache) = &self.cache {
            let (storage, len) = (&mut self.storage, self.len);
            return cache.read(Space::Main, offset, output, |offset, output| {
                read_into(storage, len, offset, output)
            });
        }
        self.read_uncached(offset, output)
    }

    fn read_uncached(&mut self, offset: u64, output: &mut [u8]) -> Result<()> {
        read_into(&mut self.storage, self.len, offset, output)
    }

    /// Keeps decoded blocks in memory and decodes the blocks after each read on a background
    /// thread, which reads its own copy of the disc from `open` (usually [`Disc::open`] on the
    /// same path). Reads return the same bytes and errors as before; only host time changes.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn enable_cache(
        &mut self,
        open: Box<dyn FnOnce() -> Result<Disc> + Send>,
        options: CacheOptions,
    ) {
        #[cfg_attr(not(feature = "nod-formats"), allow(unused_mut))]
        let mut sizes = vec![(Space::Main, self.len)];
        #[cfg(feature = "nod-formats")]
        if let Some(image) = &self.wii_image {
            if options.image {
                sizes.clear();
                sizes.push((Space::Image, image.raw_size));
            } else {
                sizes.extend(
                    image
                        .partitions
                        .iter()
                        .filter(|info| info.offset != image.game_partition)
                        .map(|info| (Space::Partition(info.offset), info.size)),
                );
            }
        }
        self.cache = None;
        self.cache = Some(std::sync::Arc::new(cache::ReadCache::new(
            Box::new(move || {
                let disc = open()?;
                Ok(Box::new(disc) as Box<dyn cache::SpaceReader>)
            }),
            sizes,
            options,
        )));
    }

    /// The cache, for another copy of this disc that does the reading.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn shared_cache(&self) -> Option<SharedCache> {
        self.cache.clone().map(SharedCache)
    }

    /// Reads through the cache of another copy of this disc from now on. Whole-image reads of a
    /// Wii disc need one enabled with [`CacheOptions::image`], and both copies opened with
    /// [`Disc::from_dump_source`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn use_cache(&mut self, cache: SharedCache) {
        self.cache = Some(cache.0);
    }

    /// The cache's counts, when [`Disc::enable_cache`] is on.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn cache_stats(&self) -> Option<CacheStats> {
        self.cache.as_ref().map(|cache| cache.stats())
    }

    /// Changes how much the cache keeps while it is in use.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn cache_limit(&self) -> Option<CacheLimit> {
        self.cache.as_ref().map(|cache| cache.limit())
    }

    /// Sets the guest time the cache records for the reads that follow (see [`Profile`]).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_guest_time(&self, now: u64) {
        if let Some(cache) = &self.cache {
            cache.set_time(now);
        }
    }

    /// The blocks read since [`Disc::enable_cache`], in first-touch order.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn read_profile(&self) -> Option<Profile> {
        self.cache.as_ref().map(|cache| cache.profile())
    }

    /// Drops the whole-image reader and the sector groups it keeps, when the image can be
    /// opened again for the next read that needs it. Reads return the same bytes either way.
    pub fn release_image_reader(&mut self) {
        #[cfg(feature = "nod-formats")]
        if let Some(image) = &mut self.wii_image
            && image.reopen.is_some()
        {
            image.reader = None;
        }
    }

    /// Puts `disc` in the drive while an installed title runs (spec 03h section 3.5).
    pub fn insert(&mut self, disc: Self) {
        self.inserted = Some(Box::new(disc));
    }

    pub fn inserted(&self) -> Option<&Self> {
        self.inserted.as_deref()
    }

    pub fn read_wii_partition(
        &mut self,
        partition: u64,
        offset: u64,
        output: &mut [u8],
    ) -> Result<()> {
        if let Some(disc) = &mut self.inserted {
            return disc.read_wii_partition(partition, offset, output);
        }
        #[cfg(feature = "nod-formats")]
        if let Some(image) = &self.wii_image {
            if partition == image.game_partition {
                return self.read(offset, output);
            }
            #[cfg(not(target_arch = "wasm32"))]
            if let Some(cache) = self.cache.take() {
                let result = cache.read(Space::Partition(partition), offset, output, |o, b| {
                    self.read_wii_partition_uncached(partition, o, b)
                });
                self.cache = Some(cache);
                return result;
            }
        }
        self.read_wii_partition_uncached(partition, offset, output)
    }

    fn read_wii_partition_uncached(
        &mut self,
        partition: u64,
        offset: u64,
        output: &mut [u8],
    ) -> Result<()> {
        #[cfg(feature = "nod-formats")]
        if let Some(image) = &mut self.wii_image {
            if partition == image.game_partition {
                return self.read_uncached(offset, output);
            }
            let info = image
                .partitions
                .iter()
                .find(|info| info.offset == partition)
                .ok_or_else(|| fail("no such Wii partition"))?;
            if offset
                .checked_add(output.len() as u64)
                .is_none_or(|end| end > info.size)
            {
                return Err(fail("read exceeds Wii partition"));
            }
            let index = info.index;
            let mut partition = image
                .reader()?
                .open_partition(index, &PartitionOptions::default())
                .map_err(image_error)?;
            partition.seek(SeekFrom::Start(offset))?;
            return partition.read_exact(output);
        }
        if partition == 0 {
            self.read(offset, output)
        } else {
            Err(fail("no such Wii partition"))
        }
    }

    pub fn read_wii_unencrypted(&mut self, offset: u64, output: &mut [u8]) {
        if let Some(disc) = &mut self.inserted {
            return disc.read_wii_unencrypted(offset, output);
        }
        output.fill(0);
        #[cfg(feature = "nod-formats")]
        if let Some(image) = &mut self.wii_image {
            if let Ok(reader) = image.reader()
                && reader.seek(SeekFrom::Start(offset)).is_ok()
            {
                // Any suffix the media cannot supply keeps the initial zero fill.
                let mut remaining = output;
                while !remaining.is_empty() {
                    match reader.read(remaining) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => remaining = &mut remaining[count..],
                    }
                }
            }
            return;
        }
        if self.identity.console == Console::GameCube {
            if self.read(offset, output).is_err() {
                output.fill(0);
            }
            return;
        }
        if offset < 0x20 {
            let available = output.len().min(0x20 - offset as usize);
            output[..available].copy_from_slice(&self.boot[offset as usize..][..available]);
        }
    }

    pub fn read_file(&mut self, path: &str, offset: u64, output: &mut [u8]) -> Result<()> {
        let file = self
            .files
            .iter()
            .find(|file| file.path == path)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, format!("disc file {path:?}"))
            })?;
        end_offset(offset, output.len() as u64, file.size as u64)?;
        self.read(file.offset + offset, output)
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl cache::SpaceReader for Disc {
    fn read_space(&mut self, space: Space, offset: u64, output: &mut [u8]) -> Result<()> {
        match space {
            Space::Main => self.read_uncached(offset, output),
            Space::Image => self.read_image_uncached(offset, output),
            Space::Partition(partition) => {
                self.read_wii_partition_uncached(partition, offset, output)
            }
        }
    }
}

fn extent(mut source: Box<dyn ByteSource>, offset: u64, size: u64) -> Result<Extent> {
    end_offset(0, size, source.len()?)?;
    end_offset(offset, size, u64::MAX)?;
    Ok(Extent {
        offset,
        size,
        source,
    })
}

fn read_into(storage: &mut Storage, len: u64, offset: u64, output: &mut [u8]) -> Result<()> {
    end_offset(offset, output.len() as u64, len)?;
    storage.read(offset, output).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!(
                "disc read at {offset:#x}, size {:#x}: {error}",
                output.len()
            ),
        )
    })
}

// Spec 05 section 3.1 item 2: limits on decoding, so a disc cannot exhaust memory.
const DOL_HEADER: u64 = 0x100;
const EXECUTABLE_TOTAL_LIMIT: usize = 128 << 20;
const COMPRESSED_MODULE_LIMIT: usize = 64 << 20;
const COMPRESSED_TOTAL_LIMIT: usize = 512 << 20;

/// A Yaz0 file that decodes to a module. `Ok(None)` when it decodes to something else.
fn compressed_module(
    storage: &mut Storage,
    len: u64,
    file: &FileEntry,
    decoded_total: &mut usize,
) -> std::result::Result<Option<(Rel, Vec<u8>)>, String> {
    let error = |error: io::Error| error.to_string();
    // The REL header comes first; most Yaz0 files are archives and fail on it.
    let prefix =
        read_vec(storage, len, file.offset, (file.size as u64).min(0x200)).map_err(error)?;
    let size = yaz0::decoded_size(&prefix).unwrap_or(0);
    let Some(head) = yaz0::decode(&prefix, 0x4c) else {
        return Err("malformed Yaz0 data, ignored".into());
    };
    if !rel_header_plausible(&head, size) {
        return Ok(None);
    }
    if size > COMPRESSED_MODULE_LIMIT || *decoded_total + size > COMPRESSED_TOTAL_LIMIT {
        return Err(format!("decoded size {size} is over the limit, ignored"));
    }
    *decoded_total += size;
    let bytes = read_vec(storage, len, file.offset, file.size as u64).map_err(error)?;
    let Some(decoded) = yaz0::decode(&bytes, size).filter(|decoded| decoded.len() == size) else {
        return Err("malformed Yaz0 data, ignored".into());
    };
    match Rel::parse(&decoded) {
        Ok(rel) => Ok(Some((rel, decoded))),
        Err(rel_error) => Err(format!("decodes to an invalid REL ({rel_error}), ignored")),
    }
}

// The REL header checks of spec 01 section 1.2 that need only the header.
fn rel_header_plausible(head: &[u8], size: usize) -> bool {
    let (Ok(id), Ok(count), Ok(table), Ok(version)) = (
        word(head, 0),
        word(head, 0xc),
        word(head, 0x10),
        word(head, 0x1c),
    ) else {
        return false;
    };
    let in_bounds = |offset: u32, bytes: u64| u64::from(offset) + bytes <= size as u64;
    id != 0
        && (1..=3).contains(&version)
        && count != 0
        && in_bounds(table, u64::from(count) * 8)
        && word(head, 0x28)
            .ok()
            .zip(word(head, 0x2c).ok())
            .is_some_and(|(imports, import_size)| in_bounds(imports, u64::from(import_size)))
}

fn read_vec(storage: &mut Storage, len: u64, offset: u64, size: u64) -> Result<Vec<u8>> {
    end_offset(offset, size, len)?;
    let mut bytes = buffer(size)?;
    read_into(storage, len, offset, &mut bytes)?;
    Ok(bytes)
}

#[cfg(all(test, feature = "nod-formats", not(target_arch = "wasm32")))]
mod shared_cache_tests {
    use super::*;

    /// Set ALCHEMII_WII_ISO to a Wii image of any format to check it.
    #[test]
    fn cached_image_reads_match_uncached_ones_on_a_real_wii_image() {
        let Some(path) = std::env::var_os("ALCHEMII_WII_ISO") else {
            return;
        };
        let open = move || Disc::from_dump_source(Box::new(File::open(&path)?));
        let mut plain = open().unwrap();
        let mut session = open().unwrap();
        let mut host = open().unwrap();
        session.enable_cache(
            Box::new(open),
            CacheOptions {
                budget: 32 << 20,
                image: true,
                ..CacheOptions::default()
            },
        );
        host.use_cache(session.shared_cache().unwrap());
        let len = plain.image_size();
        let mut random = 0x1234_5678_9abc_def0u64;
        let mut offset = 0;
        for _ in 0..300 {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            let size = 1 + (random >> 40) as usize % 0x5_0000;
            // Sequential runs meet the read-ahead; jumps miss.
            if random & 7 == 0 || offset + size as u64 > len {
                offset = (random >> 3) % (len - size as u64);
            }
            let (mut a, mut b) = (vec![0; size], vec![0; size]);
            plain.read_image(offset, &mut a).unwrap();
            host.read_image(offset, &mut b).unwrap();
            assert!(a == b, "{offset:#x} {size:#x}");
            offset += size as u64;
        }
        let stats = session.cache_stats().unwrap();
        assert!(stats.hits > 0 && stats.prefetched > 0, "{stats:?}");
        assert!(!session.read_profile().unwrap().is_empty());
        assert!(host.read_image(len, &mut [0]).is_err());
    }
}
