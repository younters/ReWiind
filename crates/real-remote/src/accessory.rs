//! The driver's side of a real Remote's own accessory (spec 03f section 6): sends the guest's
//! accesses to the Remote one at a time, as the guest wrote them, and hands the Remote's
//! answers back whole. Log lines name addresses, sizes, results and times, never data.

use alchemii_wii::remote::{Accessory, AccessoryRequest, accessory_bytes};

/// How long the Remote may take for each answer before the next access goes out.
pub(crate) const ANSWER_MS: u64 = 1_000;
/// How long the guest's accesses may all fail before the player is told.
pub(crate) const SILENT_MS: u64 = 5_000;
/// Lines about accesses in the log of one connection.
const MAX_LINES: usize = 400;

/// Whether an output report writes to the accessory's registers, or an input report may carry
/// what is in them. Both are written to the log without their data.
pub(crate) fn carries_accessory_data(report: &[u8]) -> bool {
    match report {
        [0x21, ..] => true,
        [0x16, flags, block, ..] => flags & 0x0C != 0 && matches!(block & 0xFE, 0xA4 | 0xA6),
        _ => false,
    }
}

/// An access the Remote has not fully answered.
struct Outstanding {
    id: u64,
    write: bool,
    address: [u8; 3],
    size: usize,
    /// Bytes of a read already answered.
    answered: usize,
    sent_ms: u64,
    since_ms: u64,
}

impl Outstanding {
    fn name(&self) -> String {
        let [block, high, low] = self.address;
        format!(
            "{} {} bytes at {block:02x}{high:02x}{low:02x}",
            if self.write { "write" } else { "read" },
            self.size
        )
    }
}

pub(crate) struct OwnAccessory {
    pub link: Accessory,
    /// The reporting mode the real Remote should be in.
    pub mode: u8,
    outstanding: Option<Outstanding>,
    /// The first access that failed, while none has worked.
    failed_ms: Option<u64>,
    worked: bool,
    told: bool,
    lines: usize,
}

/// What to do next for the guest.
pub(crate) enum Next {
    SetMode,
    Send(Vec<u8>),
}

impl OwnAccessory {
    pub fn new() -> Self {
        Self {
            link: Accessory::new(),
            mode: 0x37,
            outstanding: None,
            failed_ms: None,
            worked: false,
            told: false,
            lines: 0,
        }
    }

    fn log(&mut self, logs: &mut Vec<String>, line: impl FnOnce() -> String) {
        if self.lines < MAX_LINES {
            self.lines += 1;
            logs.push(line());
        }
    }

    fn finished(&mut self, worked: bool, now_ms: u64) {
        self.worked |= worked;
        if !worked {
            self.failed_ms.get_or_insert(now_ms);
        }
    }

    /// Takes the guest's next request once the last access is answered or given up.
    pub fn next(&mut self, name: &str, now_ms: u64, logs: &mut Vec<String>) -> Option<Next> {
        if let Some(late) = self
            .outstanding
            .take_if(|waiting| now_ms.saturating_sub(waiting.sent_ms) >= ANSWER_MS)
        {
            self.link.unanswered(late.id);
            self.finished(false, now_ms);
            self.log(logs, || format!("{name}: {}: no answer", late.name()));
        }
        if !self.worked
            && !self.told
            && self
                .failed_ms
                .is_some_and(|at| now_ms.saturating_sub(at) >= SILENT_MS)
        {
            self.told = true;
            self.link.set_silent();
        }
        while self.outstanding.is_none() {
            match self.link.take_request()? {
                AccessoryRequest::Mode(guest) => {
                    // Without accessory bytes the guest's reports are made here, from the mode
                    // with buttons, acceleration and camera.
                    let mode = accessory_bytes(guest).map_or(0x37, |_| guest);
                    if mode != self.mode {
                        self.mode = mode;
                        return Some(Next::SetMode);
                    }
                }
                AccessoryRequest::Access { id, report } => {
                    let write = report[0] == 0x16;
                    self.outstanding = Some(Outstanding {
                        id,
                        write,
                        address: [report[2], report[3], report[4]],
                        size: if write {
                            usize::from(report[5])
                        } else {
                            usize::from(u16::from_be_bytes([report[5], report[6]]))
                        },
                        answered: 0,
                        sent_ms: now_ms,
                        since_ms: now_ms,
                    });
                    return Some(Next::Send(report));
                }
            }
        }
        None
    }

    /// Hands an answer (0x21 or 0x22) to the guest, if it is the one the guest waits for.
    pub fn answer(&mut self, name: &str, report: &[u8], now_ms: u64, logs: &mut Vec<String>) {
        let (result, address) = match report {
            [0x22, _, _, 0x16, result, ..] => (*result, None),
            [0x21, _, _, size, high, low, ..] => {
                (size & 0x0F, Some(u16::from_be_bytes([*high, *low])))
            }
            _ => return,
        };
        let expected = self.outstanding.take_if(|waiting| match address {
            None => waiting.write,
            Some(address) => {
                let start = u16::from_be_bytes([waiting.address[1], waiting.address[2]]);
                !waiting.write && address == start.wrapping_add(waiting.answered as u16)
            }
        });
        let Some(mut waiting) = expected else {
            // Another program, or the system's own driver, uses this Remote too.
            self.log(logs, || match address {
                Some(address) => format!(
                    "{name}: answer to a read Alchemii did not send, address {address:04x}, result {result}"
                ),
                None => format!(
                    "{name}: answer to a write Alchemii did not send, result {result}"
                ),
            });
            return;
        };
        waiting.answered += 16;
        let last = waiting.write || result != 0 || waiting.answered >= waiting.size;
        self.link.answer(waiting.id, report, last);
        if last {
            self.finished(result == 0, now_ms);
            let took = now_ms.saturating_sub(waiting.since_ms);
            self.log(logs, || {
                format!("{name}: {}: result {result}, {took} ms", waiting.name())
            });
        } else {
            waiting.sent_ms = now_ms;
            self.outstanding = Some(waiting);
        }
    }

    /// Hands the guest the accessory's bytes in a data report.
    pub fn data(&self, report: &[u8]) {
        if let Some((start, length)) = accessory_bytes(report[0])
            && let Some(bytes) = report.get(start..start + length)
        {
            self.link.set_sample(report[0], bytes);
        }
    }
}

/// The Remote is gone, or its accessory is no longer the guest's.
impl Drop for OwnAccessory {
    fn drop(&mut self) {
        self.link.close();
    }
}
