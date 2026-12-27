//! Small pictures of the game beside its state slots (spec 06e section 3). Saving a slot asks
//! for one; the next frame handed to the shell is copied once, and a thread of its own scales
//! it and writes the file. While a game plays, each frame costs one relaxed load.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

/// The widest picture, in pixels.
const WIDTH: usize = 320;

/// Where the game lies in a frame: x, y, width and height in its pixels.
type Bounds = [f32; 4];

/// A slot waiting for its picture.
pub(super) struct Job {
    /// The game's states directory.
    pub directory: PathBuf,
    pub slot: u8,
    /// The state's own time, which the file's name carries: the picture of a state that was
    /// since replaced, by any build, is never taken for the new one's.
    pub created: u64,
    /// The picture inside the frame, without the bars beside it; read when the frame comes.
    pub bounds: Arc<Mutex<Option<Bounds>>>,
}

#[derive(Default)]
pub(super) struct Pictures {
    wanted: AtomicBool,
    job: Mutex<Option<Job>>,
    directory: Mutex<Option<PathBuf>>,
    written: AtomicU64,
}

impl Pictures {
    /// Where this game's pictures are.
    pub fn open(&self, directory: PathBuf) {
        *lock(&self.directory) = Some(directory);
    }

    /// The next frame becomes `job`'s picture.
    pub fn want(&self, job: Job) {
        *lock(&self.job) = Some(job);
        self.wanted.store(true, Ordering::Release);
    }

    /// Whether a frame is waited for: the one check on the frame path.
    pub fn wanted(&self) -> bool {
        self.wanted.load(Ordering::Relaxed)
    }

    /// Counts the pictures written, so that a shell knows when to look again.
    pub fn written(&self) -> u64 {
        self.written.load(Ordering::Acquire)
    }

    /// The picture of `slot`'s state saved at `created`.
    pub fn path(&self, slot: u8, created: u64) -> Option<PathBuf> {
        let path = lock(&self.directory).as_ref()?.join(name(slot, created));
        path.exists().then_some(path)
    }

    pub fn take(&self) -> Option<Job> {
        self.wanted
            .swap(false, Ordering::Acquire)
            .then(|| lock(&self.job).take())
            .flatten()
    }

    pub fn finished(&self) {
        self.written.fetch_add(1, Ordering::Release);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn name(slot: u8, created: u64) -> String {
    format!("slot-{slot}-{created}.png")
}

/// Scales a BGRA frame and writes it as `job`'s picture, in place of the slot's older ones.
pub(super) fn write(job: &Job, bgra: &[u8], pitch: usize, size: [u32; 2]) -> Result<(), String> {
    let bounds = *lock(&job.bounds);
    let (width, height, rgb) =
        shrink(bgra, pitch, size, bounds).ok_or("the frame has no picture")?;
    let path = job.directory.join(name(job.slot, job.created));
    let describe = |error: std::io::Error| format!("{}: {error}", path.display());
    let temporary = path.with_extension("partial");
    fs::write(&temporary, super::capture::png(width, height, &rgb)).map_err(describe)?;
    fs::rename(&temporary, &path).map_err(describe)?;
    remove_older(&job.directory, job.slot, job.created);
    Ok(())
}

/// Removes the pictures of `slot` whose states are gone.
fn remove_older(directory: &Path, slot: u8, created: u64) {
    let prefix = format!("slot-{slot}-");
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let file = entry.file_name();
        let time = file
            .to_str()
            .and_then(|file| file.strip_prefix(&prefix)?.strip_suffix(".png"))
            .and_then(|time| time.parse::<u64>().ok());
        if time.is_some_and(|time| time < created) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// The game's part of the frame, at most [`WIDTH`] wide in the shape it has on screen, each
/// pixel the mean of those it covers.
fn shrink(
    bgra: &[u8],
    pitch: usize,
    [width, height]: [u32; 2],
    bounds: Option<Bounds>,
) -> Option<(usize, usize, Vec<u8>)> {
    let (width, height) = (width as usize, height as usize);
    if width == 0 || height == 0 || pitch < width * 4 || bgra.len() < pitch * height {
        return None;
    }
    let [x, y, w, h] = bounds.unwrap_or([0., 0., width as f32, height as f32]);
    let left = (x.max(0.).round() as usize).min(width - 1);
    let top = (y.max(0.).round() as usize).min(height - 1);
    let w = (w.max(1.).round() as usize).min(width - left);
    let h = (h.max(1.).round() as usize).min(height - top);
    let out_w = w.min(WIDTH);
    let out_h = (h * out_w).div_ceil(w).max(1);
    let mut rgb = Vec::with_capacity(out_w * out_h * 3);
    for row in 0..out_h {
        let rows = top + row * h / out_h..top + ((row + 1) * h).div_ceil(out_h);
        for column in 0..out_w {
            let columns = left + column * w / out_w..left + ((column + 1) * w).div_ceil(out_w);
            let mut sum = [0u32; 3];
            for line in rows.clone() {
                let line = &bgra[line * pitch..];
                for pixel in line[columns.start * 4..columns.end * 4].as_chunks::<4>().0 {
                    for (sum, value) in sum.iter_mut().zip([pixel[2], pixel[1], pixel[0]]) {
                        *sum += u32::from(value);
                    }
                }
            }
            let count = (rows.len() * columns.len()) as u32;
            rgb.extend(sum.map(|sum| (sum / count) as u8));
        }
    }
    Some((out_w, out_h, rgb))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_leaves_the_bars_out_and_keeps_the_shape_on_screen() {
        // 1280 by 800 with a 4:3 game between black bars, red over blue.
        let (width, height, left, game) = (1280usize, 800usize, 107usize, 1066usize);
        let pitch = width * 4 + 64;
        let mut frame = vec![0; pitch * height];
        for y in 0..height {
            for x in left..left + game {
                let pixel = if y < height / 2 {
                    [0, 0, 255, 255]
                } else {
                    [255, 0, 0, 255]
                };
                frame[y * pitch + x * 4..][..4].copy_from_slice(&pixel);
            }
        }
        let bounds = [left as f32, 0., game as f32, height as f32];
        let (w, h, rgb) = shrink(&frame, pitch, [1280, 800], Some(bounds)).unwrap();
        assert_eq!((w, h), (320, 241));
        assert_eq!(rgb[..3], [255, 0, 0]);
        assert_eq!(rgb[(w - 1) * 3..w * 3], [255, 0, 0]);
        assert_eq!(rgb[rgb.len() - 3..], [0, 0, 255]);
        assert!(shrink(&frame, pitch, [0, 0], None).is_none());
        assert!(shrink(&frame[..100], pitch, [1280, 800], None).is_none());
    }

    #[test]
    fn a_picture_belongs_to_one_state_and_replaces_the_slots_older_ones() {
        let directory = std::env::temp_dir().join(format!("alchemii-shots-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        let pictures = Pictures::default();
        pictures.open(directory.clone());
        assert!(!pictures.wanted() && pictures.take().is_none());
        for (slot, created) in [(1, 10), (2, 15), (1, 20)] {
            pictures.want(Job {
                directory: directory.clone(),
                slot,
                created,
                bounds: Arc::default(),
            });
            let job = pictures.take().unwrap();
            assert!(!pictures.wanted());
            write(&job, &[9; 4 * 4 * 3], 16, [4, 3]).unwrap();
        }
        assert!(pictures.path(1, 10).is_none(), "replaced with its state");
        assert!(pictures.path(1, 20).is_some() && pictures.path(2, 15).is_some());
        // A state another build saved over the slot has no picture.
        assert!(pictures.path(1, 30).is_none());
        fs::remove_dir_all(&directory).unwrap();
    }
}
