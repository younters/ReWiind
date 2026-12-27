//! Optional on-disk Metal pipeline archive (`zig/gfx/metal/archive.zig`). The driver compiles
//! any miss or stale entry normally. The archive is saved to a temporary file and renamed, so
//! an interrupted run leaves the previous archive intact.

use std::path::{Path, PathBuf};
use std::ptr;

use objc2::msg_send_id;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2_foundation::{NSArray, NSError, NSString, NSURL};
use objc2_metal::{
    MTLBinaryArchive, MTLBinaryArchiveDescriptor, MTLDevice as _, MTLPipelineOption,
    MTLRenderPipelineDescriptor,
};

use crate::device::Device;

pub type MtlArchive = ProtocolObject<dyn MTLBinaryArchive>;

pub struct Archive {
    archive: Retained<MtlArchive>,
    /// The archive as it was on disk at start-up, searched by every compile.
    search: Option<Retained<MtlArchive>>,
    path: PathBuf,
    dirty: bool,
}

fn url(path: &Path) -> Retained<NSURL> {
    // SAFETY: a class method taking a path string.
    unsafe { NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy())) }
}

impl Archive {
    /// Opens (or starts) the archive at `path`. `None` when Metal cannot make one.
    pub fn open(device: &Device, path: &Path) -> Option<Archive> {
        let desc = MTLBinaryArchiveDescriptor::new();
        let exists = path.exists();
        if exists {
            desc.setUrl(Some(&url(path)));
        }
        let archive = match device.device.newBinaryArchiveWithDescriptor_error(&desc) {
            Ok(archive) => archive,
            Err(error) => {
                eprintln!(
                    "Metal pipeline archive unavailable ({})",
                    error.localizedDescription()
                );
                return None;
            }
        };
        let search = if exists {
            device
                .device
                .newBinaryArchiveWithDescriptor_error(&desc)
                .ok()
        } else {
            None
        };
        Some(Archive {
            archive,
            search,
            path: path.to_owned(),
            dirty: false,
        })
    }

    /// Lets a compile take functions from the start-up archive.
    pub fn use_for(&self, descriptor: &MTLRenderPipelineDescriptor) {
        if let Some(search) = &self.search {
            descriptor.setBinaryArchives(Some(&NSArray::from_slice(&[&**search])));
        }
    }

    /// Adds a successfully compiled pipeline's functions unless the writable archive already
    /// has them (probing it also catches functions added earlier in this run).
    pub fn record(&mut self, device: &Device, descriptor: &MTLRenderPipelineDescriptor) {
        descriptor.setBinaryArchives(Some(&NSArray::from_slice(&[&*self.archive])));
        let options = MTLPipelineOption::FailOnBinaryArchiveMiss;
        let reflection: *mut *mut AnyObject = ptr::null_mut();
        // SAFETY: `newRenderPipelineStateWithDescriptor:options:reflection:error:` takes a
        // descriptor, an option mask, an optional reflection out-pointer (null: none) and an
        // error out-pointer, and returns a +1 pipeline state or nil.
        let hit: Result<Retained<AnyObject>, Retained<NSError>> = unsafe {
            msg_send_id![&device.device, newRenderPipelineStateWithDescriptor: descriptor, options: options, reflection: reflection, error: _]
        };
        if hit.is_err()
            && self
                .archive
                .addRenderPipelineFunctionsWithDescriptor_error(descriptor)
                .is_ok()
        {
            self.dirty = true;
        }
        descriptor.setBinaryArchives(None);
        self.use_for(descriptor);
    }

    fn save(&self) -> bool {
        let temp = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        let saved = self.archive.serializeToURL_error(&url(&temp)).is_ok()
            && std::fs::rename(&temp, &self.path).is_ok();
        let _ = std::fs::remove_file(&temp);
        saved
    }
}

impl Drop for Archive {
    fn drop(&mut self) {
        if self.dirty && !self.save() {
            eprintln!(
                "could not save Metal pipeline archive {}",
                self.path.display()
            );
        }
    }
}
