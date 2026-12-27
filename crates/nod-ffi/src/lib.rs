//! C ABI over the `nod` disc reader and WAD content decryption, for the Blood port. See README.md.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::{
    cell::RefCell,
    fs::File,
    io::{self, ErrorKind, Read, Seek, SeekFrom},
    path::Path,
    sync::{Arc, Mutex},
};

use aes::{
    Aes128,
    cipher::{BlockModeDecrypt, KeyIvInit, block_padding::NoPadding},
};
use nod::{
    common::{Format, PartitionKind},
    disc::wii::Ticket,
    read::{
        DiscOptions, DiscReader, DiscStream, PartitionEncryption, PartitionMeta, PartitionOptions,
        PartitionReader,
    },
};
use zerocopy::FromBytes;

/// Rust's memory comes from Blood in WebAssembly. Blood's allocator takes all of the linear memory for
/// itself, also pages that another allocator added.
#[cfg(target_arch = "wasm32")]
mod memory {
    use std::alloc::{GlobalAlloc, Layout};

    unsafe extern "C" {
        fn blood_alloc(size: usize, align: usize) -> *mut u8;
        fn blood_free(data: *mut u8, size: usize);
    }

    struct Blood;

    // SAFETY: Blood returns memory of the size and alignment that nothing else uses, or null, and
    // gets it back once with the same size.
    unsafe impl GlobalAlloc for Blood {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            // SAFETY: the size is not zero, by the contract of `alloc`.
            unsafe { blood_alloc(layout.size(), layout.align()) }
        }

        unsafe fn dealloc(&self, data: *mut u8, layout: Layout) {
            // SAFETY: `data` came from `alloc` with this layout.
            unsafe { blood_free(data, layout.size()) }
        }
    }

    #[global_allocator]
    static MEMORY: Blood = Blood;
}

const SECTOR: usize = 0x8000;
const HASHES: usize = 0x400;

thread_local! {
    static LAST_ERROR: RefCell<(ErrorKind, String)> =
        const { RefCell::new((ErrorKind::Other, String::new())) };
}

fn fail(message: impl Into<String>) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message.into())
}

fn image_error(error: nod::Error) -> io::Error {
    fail(error.to_string())
}

/// Runs `f` and keeps its error. No panic leaves the library.
fn guard<T>(f: impl FnOnce() -> io::Result<T>) -> Result<T, i32> {
    let (kind, message, status) = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(Ok(value)) => return Ok(value),
        Ok(Err(error)) => (error.kind(), error.to_string(), 1),
        Err(_) => (ErrorKind::Other, "disc reader panicked".into(), 2),
    };
    LAST_ERROR.set((kind, message));
    Err(status)
}

fn status(f: impl FnOnce() -> io::Result<()>) -> i32 {
    guard(f).err().unwrap_or(0)
}

fn input<'a>(data: *const u8, len: usize) -> &'a [u8] {
    if len == 0 {
        return &[];
    }
    // SAFETY: the caller passes a pointer that is valid for reads of `len` bytes during the call.
    unsafe { std::slice::from_raw_parts(data, len) }
}

fn output<'a>(data: *mut u8, len: usize) -> &'a mut [u8] {
    if len == 0 {
        return &mut [];
    }
    // SAFETY: the caller passes a pointer that only this call uses, valid for writes of `len`
    // initialized bytes.
    unsafe { std::slice::from_raw_parts_mut(data, len) }
}

/// Copies what fits and returns the whole length.
fn copy(bytes: &[u8], out: *mut u8, len: usize) -> usize {
    let count = bytes.len().min(len);
    output(out, count).copy_from_slice(&bytes[..count]);
    bytes.len()
}

// The page's functions. They return 0, or 1 at the end of the file, or 2 for any other failure.
#[cfg(target_arch = "wasm32")]
unsafe extern "C" {
    fn alchemii_page_read(file: u64, offset: u64, out: *mut u8, len: usize) -> i32;
    fn alchemii_page_size(file: u64, size: *mut u64) -> i32;
}

/// Where the bytes of an image are.
#[derive(Clone)]
enum Source {
    File(Arc<Mutex<File>>),
    /// Memory that the caller keeps until the image is closed.
    Memory {
        address: usize,
        len: usize,
    },
    /// A file that the page numbers.
    #[cfg(target_arch = "wasm32")]
    Page(u64),
}

#[cfg(target_arch = "wasm32")]
fn page_status(status: i32) -> io::Result<()> {
    match status {
        0 => Ok(()),
        // The text of `read_exact`.
        1 => Err(io::Error::new(
            ErrorKind::UnexpectedEof,
            "failed to fill whole buffer",
        )),
        _ => Err(io::Error::other("disc source is unavailable")),
    }
}

impl DiscStream for Source {
    fn read_exact_at(&mut self, buf: &mut [u8], offset: u64) -> io::Result<()> {
        match self {
            Self::File(file) => {
                let mut file = file
                    .lock()
                    .map_err(|_| io::Error::other("disc source is unavailable"))?;
                file.seek(SeekFrom::Start(offset))?;
                file.read_exact(buf)
            }
            Self::Memory { address, len } => {
                let bytes = input(std::ptr::with_exposed_provenance(*address), *len);
                let part = usize::try_from(offset)
                    .ok()
                    .and_then(|start| bytes.get(start..start.checked_add(buf.len())?))
                    .ok_or_else(|| {
                        let size = buf.len();
                        fail(format!(
                            "range at {offset:#x}, size {size:#x} exceeds length {len:#x}"
                        ))
                    })?;
                buf.copy_from_slice(part);
                Ok(())
            }
            #[cfg(target_arch = "wasm32")]
            // SAFETY: the page fills the `buf.len()` bytes at the pointer or fails.
            Self::Page(file) => page_status(unsafe {
                alchemii_page_read(*file, offset, buf.as_mut_ptr(), buf.len())
            }),
        }
    }

    fn stream_len(&mut self) -> io::Result<u64> {
        match self {
            Self::File(file) => Ok(file
                .lock()
                .map_err(|_| io::Error::other("disc source is unavailable"))?
                .metadata()?
                .len()),
            Self::Memory { len, .. } => Ok(*len as u64),
            #[cfg(target_arch = "wasm32")]
            Self::Page(file) => {
                let mut len = 0;
                // SAFETY: the page writes one number at the pointer or fails.
                page_status(unsafe { alchemii_page_size(*file, &mut len) })?;
                Ok(len)
            }
        }
    }
}

pub struct Image {
    /// Absent after `release`, until the next use.
    reader: Option<DiscReader>,
    reopen: Option<(Source, DiscOptions)>,
    size: u64,
    format: Format,
    partitions: Vec<nod::common::PartitionInfo>,
    /// The partition with the game, which stays open.
    game: Option<(usize, Box<dyn PartitionReader>, PartitionMeta)>,
}

impl Image {
    /// Returns the handle.
    fn keep(reader: DiscReader, reopen: Option<(Source, DiscOptions)>) -> u64 {
        let image = Self {
            size: reader.disc_size(),
            format: reader.meta().format,
            partitions: reader.partitions().to_vec(),
            reader: Some(reader),
            reopen,
            game: None,
        };
        Box::into_raw(Box::new(image)).expose_provenance() as u64
    }

    fn open(source: Source, as_dump: bool) -> io::Result<u64> {
        let partition_encryption = if as_dump {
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
        let reader =
            DiscReader::new_stream(Box::new(source.clone()), &options).map_err(image_error)?;
        Ok(Self::keep(reader, Some((source, options))))
    }

    /// The image of a handle.
    fn of<'a>(handle: u64) -> &'a mut Self {
        // SAFETY: the caller passes a handle from an `open` function that is not closed yet, and
        // uses it on one thread at a time.
        unsafe { &mut *std::ptr::with_exposed_provenance_mut(handle as usize) }
    }

    fn reader(&mut self) -> io::Result<&mut DiscReader> {
        if self.reader.is_none()
            && let Some((source, options)) = &self.reopen
        {
            let reader =
                DiscReader::new_stream(Box::new(source.clone()), options).map_err(image_error)?;
            self.reader = Some(reader);
        }
        self.reader
            .as_mut()
            .ok_or_else(|| fail("Wii image reader unavailable"))
    }

    fn partition(&self, index: u64) -> io::Result<&nod::common::PartitionInfo> {
        self.partitions
            .get(index as usize)
            .ok_or_else(|| fail("no such Wii partition"))
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_error_kind() -> i32 {
    LAST_ERROR.with_borrow(|(kind, _)| match kind {
        ErrorKind::NotFound => 0,
        ErrorKind::PermissionDenied => 1,
        ErrorKind::InvalidInput => 2,
        ErrorKind::InvalidData => 3,
        ErrorKind::UnexpectedEof => 4,
        _ => 5,
    })
}

/// Copies what fits of the error's text and returns its whole length.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_error_copy(out: *mut u8, len: usize) -> usize {
    LAST_ERROR.with_borrow(|(_, message)| copy(message.as_bytes(), out, len))
}

/// Whether the first bytes of a file are those of NFS, which must be opened by path.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_is_nfs(start: *const u8, len: usize) -> i32 {
    let detect = || DiscReader::detect(&mut io::Cursor::new(input(start, len)));
    i32::from(guard(detect) == Ok(Some(Format::Nfs)))
}

fn path(bytes: &[u8]) -> io::Result<&Path> {
    #[cfg(unix)]
    return Ok(Path::new(
        <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(bytes),
    ));
    #[cfg(not(unix))]
    std::str::from_utf8(bytes)
        .map(Path::new)
        .map_err(io::Error::other)
}

/// Opens an image that has several files.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_open_path(name: *const u8, len: usize) -> u64 {
    guard(|| {
        let reader = DiscReader::new(path(input(name, len))?, &DiscOptions::default());
        Ok(Image::keep(reader.map_err(image_error)?, None))
    })
    .unwrap_or(0)
}

/// Opens an image in one file. With `as_dump`, reads give Wii partitions in their encrypted form.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_open_file(name: *const u8, len: usize, as_dump: i32) -> u64 {
    guard(|| {
        let file = File::open(path(input(name, len))?)?;
        Image::open(Source::File(Arc::new(Mutex::new(file))), as_dump != 0)
    })
    .unwrap_or(0)
}

/// Opens an image in memory, which must stay as it is until the image is closed.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_open_memory(data: *const u8, len: usize, as_dump: i32) -> u64 {
    let address = data.expose_provenance();
    guard(|| Image::open(Source::Memory { address, len }, as_dump != 0)).unwrap_or(0)
}

/// Opens an image in a file of the page.
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_open_page(file: u64, as_dump: i32) -> u64 {
    guard(|| Image::open(Source::Page(file), as_dump != 0)).unwrap_or(0)
}

/// Makes an empty list of images that `close_group` closes together.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_open_group() -> u64 {
    Box::into_raw(Box::new(Vec::<u64>::new())).expose_provenance() as u64
}

/// Gives an image to a group. The handle stays good until the group is closed.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_keep(group: u64, image: u64) {
    // SAFETY: the caller passes a group that is not closed yet, on one thread at a time.
    let group = unsafe { &mut *std::ptr::with_exposed_provenance_mut::<Vec<u64>>(group as usize) };
    group.push(image);
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_close_group(group: u64) {
    let _ = guard(|| {
        // SAFETY: the group came from `open_group` and is closed once.
        let images = unsafe {
            Box::from_raw(std::ptr::with_exposed_provenance_mut::<Vec<u64>>(
                group as usize,
            ))
        };
        for image in *images {
            // SAFETY: the handle came from `Box::into_raw`, and only its group closes it.
            drop(unsafe {
                Box::from_raw(std::ptr::with_exposed_provenance_mut::<Image>(
                    image as usize,
                ))
            });
        }
        Ok(())
    });
}

/// Drops the reader of an image with one file, and the data it keeps. The next read opens it again.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_release(image: u64) {
    let image = Image::of(image);
    if image.reopen.is_some() {
        image.reader = None;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_size(image: u64) -> u64 {
    Image::of(image).size
}

/// Whether the image is a plain dump, not a container.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_is_plain(image: u64) -> i32 {
    i32::from(Image::of(image).format == Format::Iso)
}

/// 0 for a GameCube disc.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_partition_count(image: u64) -> u64 {
    Image::of(image).partitions.len() as u64
}

/// Describes a partition in seven numbers: its kind (0 holds the game), first sector, first and last
/// sector of data, whether it is encrypted (1) and has hashes (2), and the place and size of its
/// title metadata.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_partition_info(
    image: u64,
    index: u64,
    out: *mut u64,
    len: usize,
) -> i32 {
    status(|| {
        let info = Image::of(image).partition(index)?;
        let kind = match info.kind {
            PartitionKind::Data => 0,
            PartitionKind::Update => 1,
            PartitionKind::Channel => 2,
            PartitionKind::Other(kind) => kind,
        };
        let values = [
            kind.into(),
            info.start_sector.into(),
            info.data_start_sector.into(),
            info.data_end_sector.into(),
            u64::from(info.has_encryption) | u64::from(info.has_hashes) << 1,
            info.header.tmd_off(),
            info.header.tmd_size(),
        ];
        if len != values.len() {
            return Err(io::Error::other("partition information has another size"));
        }
        // SAFETY: the caller passes a pointer that only this call uses, valid for `len` numbers.
        unsafe { std::ptr::copy_nonoverlapping(values.as_ptr(), out, len) };
        Ok(())
    })
}

/// Copies what fits of the disc header of a partition. Returns its whole length, or 0.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_partition_boot(
    image: u64,
    index: u64,
    out: *mut u8,
    len: usize,
) -> usize {
    guard(|| {
        Ok(copy(
            &Image::of(image).partition(index)?.raw_boot[..],
            out,
            len,
        ))
    })
    .unwrap_or(0)
}

/// Opens the partition with the game, reads what describes it, and keeps it open.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_open_game(image: u64, index: u64) -> i32 {
    status(|| {
        let image = Image::of(image);
        let mut reader = image
            .reader()?
            .open_partition(index as usize, &PartitionOptions::default())
            .map_err(image_error)?;
        let meta = reader.meta().map_err(image_error)?;
        image.game = Some((index as usize, reader, meta));
        Ok(())
    })
}

/// Lets go of the partition with the game and what `open_game` read.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_close_game(image: u64) {
    Image::of(image).game = None;
}

fn copy_game(
    image: u64,
    part: impl Fn(&PartitionMeta) -> Option<&[u8]>,
    out: *mut u8,
    len: usize,
) -> usize {
    let game = &Image::of(image).game;
    let bytes = game.as_ref().and_then(|(_, _, meta)| part(meta));
    copy(bytes.unwrap_or_default(), out, len)
}

/// Copies what fits of the title metadata that `open_game` read, and returns its whole length.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_game_metadata(image: u64, out: *mut u8, len: usize) -> usize {
    copy_game(image, |meta| meta.raw_tmd.as_deref(), out, len)
}

/// Copies what fits of the ticket that `open_game` read, and returns its whole length.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_game_ticket(image: u64, out: *mut u8, len: usize) -> usize {
    copy_game(image, |meta| meta.raw_ticket.as_deref(), out, len)
}

/// Fills `out` from the image.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_read(image: u64, offset: u64, out: *mut u8, len: usize) -> i32 {
    status(|| {
        let reader = Image::of(image).reader()?;
        reader.seek(SeekFrom::Start(offset))?;
        reader.read_exact(output(out, len))
    })
}

/// Reads up to the first part that the image cannot supply. The rest of `out` stays as it is.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_read_available(
    image: u64,
    offset: u64,
    out: *mut u8,
    len: usize,
) {
    let _ = guard(|| {
        let reader = Image::of(image).reader()?;
        reader.seek(SeekFrom::Start(offset))?;
        let mut rest = output(out, len);
        while !rest.is_empty() {
            let count = reader.read(rest)?;
            if count == 0 {
                break;
            }
            rest = &mut rest[count..];
        }
        Ok(())
    });
}

/// Fills `out` from the decrypted data of a partition.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_read_partition(
    image: u64,
    index: u64,
    offset: u64,
    out: *mut u8,
    len: usize,
) -> i32 {
    fn read(reader: &mut dyn PartitionReader, offset: u64, out: &mut [u8]) -> io::Result<()> {
        reader.seek(SeekFrom::Start(offset))?;
        reader.read_exact(out)
    }
    status(|| {
        let image = Image::of(image);
        let index = index as usize;
        if let Some((_, reader, _)) = image.game.as_mut().filter(|game| game.0 == index) {
            return read(&mut **reader, offset, output(out, len));
        }
        let mut reader = image
            .reader()?
            .open_partition(index, &PartitionOptions::default())
            .map_err(image_error)?;
        read(&mut *reader, offset, output(out, len))
    })
}

/// Decrypts whole sectors of a partition in place. Their hash blocks stay encrypted.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_decrypt_sectors(
    image: u64,
    index: u64,
    data: *mut u8,
    len: usize,
) -> i32 {
    status(|| {
        let key = Image::of(image).partition(index)?.key;
        let (sectors, rest) = output(data, len).as_chunks_mut::<SECTOR>();
        if !rest.is_empty() {
            return Err(fail("invalid Wii sector size"));
        }
        for sector in sectors {
            let (hashes, data) = sector.split_at_mut(HASHES);
            let mut iv = [0; 16];
            iv.copy_from_slice(&hashes[0x3d0..0x3e0]);
            cbc::Decryptor::<Aes128>::new(&key.into(), &iv.into())
                .decrypt_padded::<NoPadding>(data)
                .map_err(|_| fail("invalid Wii sector size"))?;
        }
        Ok(())
    })
}

/// Decrypts the padded content `index` of a WAD in place. Without content, only finds out whether the
/// ticket names a known key.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_decrypt_content(
    ticket: *const u8,
    ticket_len: usize,
    index: u32,
    data: *mut u8,
    len: usize,
) -> i32 {
    status(|| {
        let key = Ticket::read_from_bytes(input(ticket, ticket_len))
            .map_err(|_| fail("invalid WAD ticket size"))?
            .decrypt_title_key()
            .map_err(image_error)?;
        let mut iv = [0; 16];
        iv[..2].copy_from_slice(&(index as u16).to_be_bytes());
        cbc::Decryptor::<Aes128>::new(&key.into(), &iv.into())
            .decrypt_padded::<NoPadding>(output(data, len))
            .map_err(|_| fail("invalid encrypted size"))?;
        Ok(())
    })
}

/// Decrypts AES-128-CBC blocks in place, with zeros as the block before the first.
#[unsafe(no_mangle)]
pub extern "C" fn alchemii_nodffi_decrypt_blocks(
    key: *const u8,
    key_len: usize,
    data: *mut u8,
    len: usize,
) -> i32 {
    status(|| {
        let key: [u8; 16] = input(key, key_len)
            .try_into()
            .map_err(|_| fail("invalid key size"))?;
        cbc::Decryptor::<Aes128>::new(&key.into(), &[0; 16].into())
            .decrypt_padded::<NoPadding>(output(data, len))
            .map_err(|_| fail("invalid encrypted size"))?;
        Ok(())
    })
}
