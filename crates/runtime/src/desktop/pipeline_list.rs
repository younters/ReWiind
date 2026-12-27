//! Each game's list of the draw states whose pipelines it needed, kept in the storage area.
//! The next run compiles them in the background from the start
//! ([`alchemii_gpu::Renderer::compile_ahead`]), so scenes seen before do not wait for shaders.
//! The list only ever saves time: a missing, damaged or outdated file changes no picture.

use std::{
    io::Write as _,
    path::{Path, PathBuf},
    thread::JoinHandle,
    time::{Duration, Instant},
};

/// The file's first bytes. A change of the descriptions' meaning needs another number.
const MAGIC: &[u8; 8] = b"PPIPES\0\x01";
/// The most states kept, the first ones used.
const MOST: usize = 512;
/// New states wait this long for company before they are written.
const SETTLE: Duration = Duration::from_secs(10);

pub(super) fn path(root: &Path, game: &crate::states::GameIdentity) -> PathBuf {
    root.join("pipelines")
        .join(format!("{}.pppipes", game.directory()))
}

fn encode(states: &[Vec<u32>]) -> Vec<u8> {
    let words = states.first().map_or(0, Vec::len) as u32;
    let mut bytes = MAGIC.to_vec();
    bytes.extend(words.to_le_bytes());
    bytes.extend(states.iter().flatten().flat_map(|word| word.to_le_bytes()));
    bytes
}

fn decode(bytes: &[u8]) -> Option<Vec<Vec<u32>>> {
    let (words, states) = bytes.strip_prefix(MAGIC)?.split_first_chunk::<4>()?;
    let size = (u32::from_le_bytes(*words) as usize).checked_mul(4)?;
    if size == 0 || states.len() % size != 0 {
        return None;
    }
    let states = states.chunks_exact(size).take(MOST);
    Some(
        states
            .map(|state| {
                let words = state.as_chunks::<4>().0;
                words.iter().map(|word| u32::from_le_bytes(*word)).collect()
            })
            .collect(),
    )
}

pub(super) struct PipelineList {
    path: PathBuf,
    states: Vec<Vec<u32>>,
    /// When the oldest state not yet written came.
    unwritten: Option<Instant>,
    writer: Option<JoinHandle<()>>,
}

impl PipelineList {
    pub fn open(path: PathBuf) -> Self {
        let states = std::fs::read(&path)
            .ok()
            .and_then(|bytes| decode(&bytes))
            .unwrap_or_default();
        Self {
            path,
            states,
            unwritten: None,
            writer: None,
        }
    }

    pub fn states(&self) -> &[Vec<u32>] {
        &self.states
    }

    /// Adds the states a field needed. Now and then the list is written, on another thread.
    pub fn add(&mut self, states: Vec<Vec<u32>>) {
        for state in states {
            let same_version = self.states.first().is_none_or(|s| s.len() == state.len());
            if !same_version {
                self.states.clear();
            }
            if self.states.len() < MOST && !self.states.contains(&state) {
                self.states.push(state);
                self.unwritten.get_or_insert_with(Instant::now);
            }
        }
        if self.unwritten.is_some_and(|since| since.elapsed() > SETTLE)
            && self.writer.as_ref().is_none_or(JoinHandle::is_finished)
        {
            self.unwritten = None;
            let (path, bytes) = (self.path.clone(), encode(&self.states));
            self.writer = std::thread::Builder::new()
                .name("alchemii-save-shaders".into())
                .spawn(move || write(&path, &bytes))
                .ok();
        }
    }
}

impl Drop for PipelineList {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        if self.unwritten.is_some() {
            write(&self.path, &encode(&self.states));
        }
    }
}

/// Best effort: a failure only costs the next run its head start.
fn write(path: &Path, bytes: &[u8]) {
    if let Err(error) = super::storage::atomic_write(path, |file| file.write_all(bytes)) {
        eprintln!(
            "graphics: could not save the pipeline list {}: {error}",
            path.display()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_survives_a_run_and_damage_empties_it() {
        let root = std::env::temp_dir().join(format!("alchemii-pipes-{}", std::process::id()));
        let path = root.join("game.pppipes");
        let mut list = PipelineList::open(path.clone());
        assert!(list.states().is_empty());
        list.add(vec![vec![1, 2, 3], vec![4, 5, 6], vec![1, 2, 3]]);
        drop(list);
        let mut list = PipelineList::open(path.clone());
        assert_eq!(list.states(), [[1, 2, 3], [4, 5, 6]]);
        // Another version's states replace the list.
        list.add(vec![vec![7, 8]]);
        drop(list);
        assert_eq!(PipelineList::open(path.clone()).states(), [[7, 8]]);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes.pop();
        std::fs::write(&path, bytes).unwrap();
        assert!(PipelineList::open(path).states().is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }
}
