//! Standard output for the shells' run loops. The emulation thread hands each slice's lines to
//! a writer thread as one batch, so a slow standard output (a file on an SD card waiting on
//! writeback, a paused terminal, a journal) never stalls a field. The writer writes each
//! batch, and whatever else is already queued, with one `write_all` and one flush.
//!
//! Every stdout line a shell prints during a run goes through one `Lines`, so their order is
//! the order of the calls. Relative order against stderr is not kept: a stdout line can reach
//! a shared file or terminal after stderr lines printed later.
//!
//! [`Lines::finish`] (or dropping the `Lines`) writes and flushes everything queued before it
//! returns. A write error stops the writing, the rest is discarded so senders never block,
//! and `finish` returns the first error.

use std::io::{self, Write};
#[cfg(not(target_arch = "wasm32"))]
use std::{
    sync::mpsc::{self, Receiver, SyncSender},
    thread::{self, JoinHandle},
};

/// Batches queued before a sender blocks. A slice queues at most one batch, so this is seconds
/// of output even when the writer stalls.
#[cfg(not(target_arch = "wasm32"))]
const QUEUED_BATCHES: usize = 4096;

/// Bytes gathered from the queue before the writer writes them.
#[cfg(not(target_arch = "wasm32"))]
const WRITE_CHUNK: usize = 1 << 20;

#[cfg(not(target_arch = "wasm32"))]
struct Queue {
    sender: SyncSender<Vec<String>>,
    writer: JoinHandle<io::Result<()>>,
}

pub(super) struct Lines {
    #[cfg(not(target_arch = "wasm32"))]
    queue: Option<Queue>,
}

impl Lines {
    /// Lines for this process's standard output.
    pub(super) fn stdout() -> Self {
        #[cfg(not(target_arch = "wasm32"))]
        return Self::spawn(io::stdout());
        // No threads: print in place.
        #[cfg(target_arch = "wasm32")]
        Self {}
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn spawn<W: Write + Send + 'static>(out: W) -> Self {
        let (sender, receiver) = mpsc::sync_channel(QUEUED_BATCHES);
        let spawned = thread::Builder::new()
            .name("stdout".into())
            .spawn(move || write_batches(receiver, out));
        match spawned {
            Ok(writer) => Self {
                queue: Some(Queue { sender, writer }),
            },
            Err(error) => {
                eprintln!("stdout writer: {error}; printing in place");
                Self { queue: None }
            }
        }
    }

    /// Queues lines, in order, each to be followed by a newline.
    pub(super) fn send(&self, batch: Vec<String>) {
        if batch.is_empty() {
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(queue) = &self.queue {
            // A send fails only when the writer has gone, which `finish` reports.
            let _ = queue.sender.send(batch);
            return;
        }
        let mut out = io::stdout().lock();
        for line in batch {
            writeln!(out, "{line}").expect("failed printing to stdout");
        }
    }

    pub(super) fn line(&self, line: String) {
        self.send(vec![line]);
    }

    /// Writes and flushes everything queued. Later lines print in place.
    pub(super) fn finish(&mut self) -> io::Result<()> {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(Queue { sender, writer }) = self.queue.take() {
            drop(sender);
            return writer
                .join()
                .unwrap_or_else(|_| Err(io::Error::other("stdout writer panicked")));
        }
        Ok(())
    }
}

impl Drop for Lines {
    fn drop(&mut self) {
        if let Err(error) = self.finish() {
            eprintln!("stdout: {error}");
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn write_batches(receiver: Receiver<Vec<String>>, mut out: impl Write) -> io::Result<()> {
    let mut failed = None;
    let mut bytes = Vec::new();
    while let Ok(batch) = receiver.recv() {
        let mut next = Some(batch);
        while let Some(batch) = next {
            if failed.is_none() {
                for line in batch {
                    bytes.extend_from_slice(line.as_bytes());
                    bytes.push(b'\n');
                }
            }
            next = if bytes.len() < WRITE_CHUNK {
                receiver.try_recv().ok()
            } else {
                None
            };
        }
        if failed.is_none()
            && let Err(error) = out.write_all(&bytes).and_then(|()| out.flush())
        {
            failed = Some(error);
        }
        bytes.clear();
    }
    failed.map_or(Ok(()), Err)
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// Collects written bytes and counts flushes; fails writes after `fail_after` bytes.
    #[derive(Clone, Default)]
    struct Shared {
        bytes: Arc<Mutex<Vec<u8>>>,
        flushes: Arc<Mutex<usize>>,
        fail_after: Option<usize>,
        gate: Option<Arc<Mutex<()>>>,
    }

    impl Write for Shared {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            if let Some(gate) = &self.gate {
                drop(gate.lock().unwrap());
            }
            let mut bytes = self.bytes.lock().unwrap();
            if self
                .fail_after
                .is_some_and(|limit| bytes.len() + data.len() > limit)
            {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
            }
            bytes.extend_from_slice(data);
            Ok(data.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            *self.flushes.lock().unwrap() += 1;
            Ok(())
        }
    }

    fn text(shared: &Shared) -> String {
        String::from_utf8(shared.bytes.lock().unwrap().clone()).unwrap()
    }

    #[test]
    fn lines_keep_their_order_and_finish_flushes() {
        let shared = Shared::default();
        let mut lines = Lines::spawn(shared.clone());
        let mut expected = String::new();
        for slice in 0..2000 {
            let batch: Vec<String> = (0..slice % 4)
                .map(|i| format!("line {slice} {i}"))
                .collect();
            for line in &batch {
                expected.push_str(line);
                expected.push('\n');
            }
            lines.send(batch);
            if slice % 100 == 0 {
                lines.line(format!("stm {slice}"));
                expected.push_str(&format!("stm {slice}\n"));
            }
        }
        lines.finish().unwrap();
        assert_eq!(text(&shared), expected);
        assert!(*shared.flushes.lock().unwrap() >= 1);
        // A second finish has nothing left to do.
        lines.finish().unwrap();
    }

    #[test]
    fn dropping_writes_everything_queued() {
        let gate = Arc::new(Mutex::new(()));
        let shared = Shared {
            gate: Some(gate.clone()),
            ..Shared::default()
        };
        let held = gate.lock().unwrap();
        {
            let lines = Lines::spawn(shared.clone());
            for i in 0..100 {
                lines.line(format!("{i}"));
            }
            // The writer is stalled; the lines are queued, not lost.
            drop(held);
        }
        let expected: String = (0..100).map(|i| format!("{i}\n")).collect();
        assert_eq!(text(&shared), expected);
    }

    #[test]
    fn a_stalled_writer_does_not_block_senders() {
        let gate = Arc::new(Mutex::new(()));
        let shared = Shared {
            gate: Some(gate.clone()),
            ..Shared::default()
        };
        let held = gate.lock().unwrap();
        let mut lines = Lines::spawn(shared.clone());
        // Fewer batches than the queue holds return at once while the writer is stalled.
        for i in 0..QUEUED_BATCHES / 2 {
            lines.line(format!("{i}"));
        }
        drop(held);
        lines.finish().unwrap();
        assert_eq!(text(&shared).lines().count(), QUEUED_BATCHES / 2);
    }

    #[test]
    fn a_write_error_is_returned_and_later_lines_are_dropped() {
        let shared = Shared {
            fail_after: Some(4),
            ..Shared::default()
        };
        let mut lines = Lines::spawn(shared.clone());
        lines.line("ab".into());
        lines.finish().unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(text(&shared), "ab\n");

        let shared = Shared {
            fail_after: Some(4),
            ..Shared::default()
        };
        let mut lines = Lines::spawn(shared.clone());
        for i in 0..1000 {
            lines.line(format!("line {i}"));
        }
        let error = lines.finish().unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(text(&shared), "");
        // Finishing again reports nothing new.
        lines.finish().unwrap();
    }

    #[test]
    fn empty_batches_write_nothing() {
        let shared = Shared::default();
        let mut lines = Lines::spawn(shared.clone());
        lines.send(Vec::new());
        lines.finish().unwrap();
        assert_eq!(text(&shared), "");
        assert_eq!(*shared.flushes.lock().unwrap(), 0);
    }
}
