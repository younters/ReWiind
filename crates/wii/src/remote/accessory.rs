//! A real Remote's own accessory in place of the emulated extension port (spec 03f section 6).
//!
//! The emulated Remote and the driver of the real one share a link. The guest's accesses to the
//! accessory's registers go out through it unchanged and in order, and the real Remote's answers
//! come back whole. Nothing here reads, makes up or keeps an answer: what the real Remote does
//! not answer stays unanswered.

use std::{
    collections::VecDeque,
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// Requests that may wait for the real Remote; the guest gets no answer to more.
const MAX_WAITING: usize = 64;

/// Where the accessory's bytes are in a data report, its ID included: start and length.
pub fn accessory_bytes(mode: u8) -> Option<(usize, usize)> {
    match mode {
        0x32 => Some((3, 8)),
        0x34 => Some((3, 19)),
        0x35 => Some((6, 16)),
        0x36 => Some((13, 9)),
        0x37 => Some((16, 6)),
        0x3D => Some((1, 21)),
        _ => None,
    }
}

/// What the guest asks of the real Remote, in the order it asked.
#[derive(Clone, PartialEq, Eq)]
pub enum Request {
    /// The guest's reporting mode.
    Mode(u8),
    /// A read (0x17) or write (0x16) of the accessory's registers, as the guest sent it.
    Access { id: u64, report: Vec<u8> },
}

/// What the real Remote did.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Event {
    /// A whole 0x21 or 0x22 report; `last` when the access is complete.
    Answer {
        id: u64,
        report: Vec<u8>,
        last: bool,
    },
    /// The real Remote did not answer.
    Unanswered { id: u64 },
    /// An accessory was plugged in or taken off.
    Present(bool),
}

/// Bytes from an accessory, left out of debug output.
#[derive(Clone, Default, PartialEq)]
pub(super) struct Bytes(pub Vec<u8>);

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}

#[derive(Default)]
struct State {
    ready: bool,
    closed: bool,
    present: bool,
    silent: bool,
    next_id: u64,
    /// The first access of the current guest connection: answers to older ones are dropped.
    first_id: u64,
    requests: VecDeque<Request>,
    events: VecDeque<Event>,
    /// The newest accessory bytes and the reporting mode they came in.
    sample: Option<(u8, Vec<u8>)>,
}

/// One connection of a real Remote whose own accessory the guest uses.
#[derive(Clone, Default)]
pub struct Accessory(Arc<Mutex<State>>);

/// Without the contents: they are never written anywhere.
impl fmt::Debug for Accessory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Accessory")
    }
}

/// The same connection.
impl PartialEq for Accessory {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Accessory {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // The driver's side.

    /// The real Remote is set up: the guest may connect to it.
    pub fn set_ready(&self) {
        self.state().ready = true;
    }

    /// The real Remote went away: nothing more is taken or answered.
    pub fn close(&self) {
        let mut state = self.state();
        *state = State {
            closed: true,
            ..State::default()
        };
    }

    pub fn take_request(&self) -> Option<Request> {
        self.state().requests.pop_front()
    }

    /// Hands the guest a whole 0x21 or 0x22 report; `last` completes the access.
    pub fn answer(&self, id: u64, report: &[u8], last: bool) {
        self.push(
            id,
            Event::Answer {
                id,
                report: report.to_vec(),
                last,
            },
        );
    }

    pub fn unanswered(&self, id: u64) {
        self.push(id, Event::Unanswered { id });
    }

    fn push(&self, id: u64, event: Event) {
        let mut state = self.state();
        if !state.closed && id >= state.first_id {
            state.events.push_back(event);
        }
    }

    /// The accessory flag of a status report. The guest hears of a change while it uses the
    /// Remote, not of what was found while the Remote was set up.
    pub fn set_present(&self, present: bool) {
        let mut state = self.state();
        if state.closed {
            return;
        }
        if !state.ready {
            state.present = present;
            return;
        }
        let last = state.events.iter().rev().find_map(|event| match event {
            Event::Present(present) => Some(*present),
            _ => None,
        });
        if last.unwrap_or(state.present) != present {
            state.sample = None;
            state.events.push_back(Event::Present(present));
        }
    }

    /// The accessory's bytes from a data report in `mode`.
    pub fn set_sample(&self, mode: u8, bytes: &[u8]) {
        let mut state = self.state();
        if state.closed {
            return;
        }
        match &mut state.sample {
            Some((last, sample)) if *last == mode && sample.len() == bytes.len() => {
                sample.copy_from_slice(bytes);
            }
            sample => *sample = Some((mode, bytes.to_vec())),
        }
    }

    /// The guest tried the accessory for a while and nothing answered.
    pub fn set_silent(&self) {
        self.state().silent = true;
    }

    // The session's side.

    pub fn is_ready(&self) -> bool {
        self.state().ready
    }

    /// Whether to tell the player that no accessory answers; true once.
    pub fn take_silent(&self) -> bool {
        std::mem::take(&mut self.state().silent)
    }

    // The guest's side.

    /// A new guest connection: what an earlier one asked for is dropped.
    pub(super) fn restart(&self) {
        let mut state = self.state();
        state.first_id = state.next_id;
        state.requests.clear();
        // The flag of a change the guest will not hear of any more.
        while let Some(event) = state.events.pop_front() {
            if let Event::Present(present) = event {
                state.present = present;
            }
        }
        state.sample = None;
        if !state.closed {
            state.requests.push_back(Request::Mode(0x30));
        }
    }

    pub(super) fn set_mode(&self, mode: u8) {
        let mut state = self.state();
        if state.closed {
            return;
        }
        state.sample = None;
        // Only the newest of several modes in a row matters.
        if let Some(Request::Mode(last)) = state.requests.back_mut() {
            *last = mode;
        } else {
            state.requests.push_back(Request::Mode(mode));
        }
    }

    /// Queues an access; its number, or none when it cannot be sent.
    pub(super) fn access(&self, report: &[u8]) -> Option<u64> {
        let mut state = self.state();
        if state.closed || state.requests.len() >= MAX_WAITING {
            return None;
        }
        let id = state.next_id;
        state.next_id += 1;
        state.requests.push_back(Request::Access {
            id,
            report: report.to_vec(),
        });
        Some(id)
    }

    pub(super) fn present(&self) -> bool {
        self.state().present
    }

    /// The next thing the real Remote did. An answer only while the guest's next report is
    /// the answer to an access (`waiting`).
    pub(super) fn take_event(&self, waiting: bool) -> Option<Event> {
        let mut state = self.state();
        if !waiting && !matches!(state.events.front(), Some(Event::Present(_))) {
            return None;
        }
        let event = state.events.pop_front();
        if let Some(Event::Present(present)) = event {
            state.present = present;
        }
        event
    }

    /// Copies the newest bytes that came in `mode` to `out`. False when there are none yet.
    pub(super) fn sample(&self, mode: u8, out: &mut [u8]) -> bool {
        match &self.state().sample {
            Some((from, bytes)) if *from == mode && bytes.len() == out.len() => {
                out.copy_from_slice(bytes);
                true
            }
            _ => false,
        }
    }
}
