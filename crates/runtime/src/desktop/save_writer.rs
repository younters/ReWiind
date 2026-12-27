//! Writes saves on a background thread so file-system latency (an `fsync` on an SD card can
//! take hundreds of milliseconds) never holds up the machine thread.
//!
//! The machine thread hands over owned bytes and a destination. The writer keeps the atomic
//! temporary file, `sync_all` and rename of [`super::storage::atomic_write`]. Jobs for the same
//! destination coalesce: a newer job replaces a queued one in its place, so each file is
//! written in order and the latest contents always land. The first error is kept and returned
//! by the next [`check`] or [`flush`], which the save paths turn into the same messages as
//! before.
//!
//! [`flush`] waits until everything queued is on disk. The shells call it whenever a save must
//! be complete: the final save at exit, a reboot, before reading the storage area or a card
//! back, when an install lock is released, and before another title or a restarted process
//! starts. On SIGINT and SIGTERM (`ending`), when nothing else watches for them, the writer
//! finishes the queue and then lets the signal end the process as it would have.
//!
//! The browser build has no threads, so there jobs run at once on the calling thread.

use std::{fs, io, path::PathBuf};

pub(super) enum Job {
    /// Replace the file with `parts` written in order.
    Write(Vec<Vec<u8>>),
    /// Remove the file. A file that is already absent is fine.
    Remove,
}

struct Entry {
    job: Job,
    /// Prefix of an error message, for example `storage /path`.
    context: String,
}

fn run(destination: &std::path::Path, entry: Entry) -> Result<(), String> {
    use io::Write as _;
    let result = match entry.job {
        Job::Write(parts) => super::storage::atomic_write(destination, |file| {
            parts.iter().try_for_each(|part| file.write_all(part))
        }),
        Job::Remove => match fs::remove_file(destination) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        },
    };
    result.map_err(|error| format!("{}: {error}", entry.context))
}

#[cfg(target_arch = "wasm32")]
mod imp {
    use super::*;
    use std::cell::RefCell;

    thread_local! {
        static ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
    }

    pub(in super::super) fn submit(destination: PathBuf, job: Job, context: String) {
        if let Err(error) = run(&destination, Entry { job, context }) {
            ERROR.with(|slot| {
                slot.borrow_mut().get_or_insert(error);
            });
        }
    }

    pub(in super::super) fn submit_error(error: String) {
        ERROR.with(|slot| {
            slot.borrow_mut().get_or_insert(error);
        });
    }

    pub(in super::super) fn check() -> Result<(), String> {
        ERROR
            .with(|slot| slot.borrow_mut().take())
            .map_or(Ok(()), Err)
    }

    pub(in super::super) fn flush() -> Result<(), String> {
        check()
    }

    pub(in super::super) fn start() {}
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use super::*;
    use crate::desktop::ending;
    use std::{
        collections::{HashMap, VecDeque},
        sync::{Condvar, Mutex, MutexGuard, OnceLock},
        time::Duration,
    };

    #[derive(Default)]
    struct State {
        order: VecDeque<PathBuf>,
        pending: HashMap<PathBuf, Entry>,
        busy: bool,
        error: Option<String>,
    }

    #[derive(Default)]
    pub(super) struct Writer {
        state: Mutex<State>,
        work: Condvar,
        idle: Condvar,
    }

    impl Writer {
        pub(super) fn submit(&self, destination: PathBuf, job: Job, context: String) {
            let mut state = lock(self);
            let entry = Entry { job, context };
            if state.pending.insert(destination.clone(), entry).is_none() {
                state.order.push_back(destination);
            }
            drop(state);
            self.work.notify_one();
        }

        pub(super) fn flush(&self) -> Result<(), String> {
            let mut state = lock(self);
            while state.busy || !state.order.is_empty() {
                state = self
                    .idle
                    .wait(state)
                    .unwrap_or_else(|poison| poison.into_inner());
            }
            state.error.take().map_or(Ok(()), Err)
        }
    }

    static WRITER: OnceLock<Option<Writer>> = OnceLock::new();

    fn lock(writer: &Writer) -> MutexGuard<'_, State> {
        writer
            .state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// The writer, starting its thread on first use. `None` if no thread can start, in which
    /// case jobs run on the caller as before.
    fn writer() -> Option<&'static Writer> {
        WRITER
            .get_or_init(|| {
                std::thread::Builder::new()
                    .name("alchemii-save-writer".into())
                    .spawn(|| {
                        // The thread waits until the static is set.
                        let writer = loop {
                            if let Some(Some(writer)) = WRITER.get() {
                                break writer;
                            }
                            std::thread::sleep(Duration::from_millis(1));
                        };
                        work(writer);
                    })
                    .ok()?;
                Some(Writer::default())
            })
            .as_ref()
    }

    pub(super) fn work(writer: &Writer) {
        let mut state = lock(writer);
        loop {
            let Some(destination) = state.order.pop_front() else {
                if ending::requested() && !ending::claimed() {
                    ending::fall();
                }
                state = writer
                    .work
                    .wait_timeout(state, Duration::from_millis(50))
                    .unwrap_or_else(|poison| poison.into_inner())
                    .0;
                continue;
            };
            let Some(entry) = state.pending.remove(&destination) else {
                continue;
            };
            state.busy = true;
            drop(state);
            let result = run(&destination, entry);
            state = lock(writer);
            state.busy = false;
            if let Err(error) = result {
                state.error.get_or_insert(error);
            }
            if state.order.is_empty() {
                writer.idle.notify_all();
            }
        }
    }

    pub(in super::super) fn submit(destination: PathBuf, job: Job, context: String) {
        if let Some(writer) = writer() {
            writer.submit(destination, job, context);
        } else if let Err(error) = run(&destination, Entry { job, context }) {
            eprintln!("{error}");
        }
    }

    /// Keeps an error for the next check, unless an earlier one is waiting.
    pub(in super::super) fn submit_error(error: String) {
        match WRITER.get() {
            Some(Some(writer)) => {
                lock(writer).error.get_or_insert(error);
            }
            _ => eprintln!("{error}"),
        }
    }

    /// The first write error since the last check, without waiting.
    pub(in super::super) fn check() -> Result<(), String> {
        let Some(Some(writer)) = WRITER.get() else {
            return Ok(());
        };
        lock(writer).error.take().map_or(Ok(()), Err)
    }

    /// Waits until every queued job is on disk, then returns the first error.
    pub(in super::super) fn flush() -> Result<(), String> {
        match WRITER.get() {
            Some(Some(writer)) => writer.flush(),
            _ => Ok(()),
        }
    }

    /// Starts the writer and its signal handling before any window library installs its own.
    pub(in super::super) fn start() {
        if writer().is_some() {
            ending::install();
        }
    }
}

pub(super) use imp::{check, flush, start, submit, submit_error};

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    #[test]
    fn writes_coalesce_in_order_and_flush_reports_errors() {
        // Its own writer: tests beside this one share the process's, and would find its error.
        let writer: &'static imp::Writer = Box::leak(Box::default());
        std::thread::spawn(|| imp::work(writer));
        let (submit, flush) = (
            |to, job, context| writer.submit(to, job, context),
            || writer.flush(),
        );
        let root =
            std::env::temp_dir().join(format!("alchemii-save-writer-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let file = root.join("a");
        for round in 0..50u8 {
            submit(
                file.clone(),
                Job::Write(vec![vec![round], vec![round; 3]]),
                "test".into(),
            );
        }
        submit(
            root.join("b"),
            Job::Write(vec![b"b".to_vec()]),
            "test".into(),
        );
        submit(root.join("b"), Job::Remove, "test".into());
        submit(root.join("missing"), Job::Remove, "test".into());
        flush().unwrap();
        assert_eq!(fs::read(&file).unwrap(), [49; 4]);
        assert!(!root.join("b").exists());
        // A destination whose parent is a file cannot be written.
        submit(file.join("x"), Job::Write(vec![vec![1]]), "card x".into());
        let error = flush().unwrap_err();
        assert!(error.starts_with("card x: "), "{error}");
        flush().unwrap();
        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            1,
            "no temporary files remain"
        );
        fs::remove_dir_all(&root).unwrap();
    }
}
