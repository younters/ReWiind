use super::{Context, HeldRequest, IpcCall, PendingResponse};
use alchemii_wii::bluetooth::{Adapter, DEFAULT_ADDRESS};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;

pub(super) const PATH: &str = "/dev/usb/oh1/57e/305";

#[derive(Serialize, Deserialize)]
pub(super) enum Transfer {
    Hci(Vec<u8>),
    BulkOut(u16),
    BulkPacket(Vec<u8>),
    PassThrough(u16),
    EventRead { address: u32, length: u16 },
    BulkRead,
    BulkDataRead { address: u32, length: u16 },
    Removal,
    Close,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Bluetooth {
    pub adapter: Adapter,
    pub waiting: VecDeque<HeldRequest>,
    pub reported_bulk: bool,
    #[serde(skip)]
    pub poll: Option<u64>,
    #[serde(skip)]
    pub last_output: [(u8, bool); 4],
}

impl Default for Bluetooth {
    fn default() -> Self {
        Self::new(DEFAULT_ADDRESS)
    }
}

impl Bluetooth {
    pub fn new(address: [u8; 6]) -> Self {
        Self {
            adapter: Adapter::new(address),
            waiting: VecDeque::new(),
            reported_bulk: false,
            poll: None,
            last_output: [(0, false); 4],
        }
    }

    pub fn first_event_read(&self) -> Option<usize> {
        self.waiting.iter().position(|request| {
            matches!(
                request.pending.response,
                PendingResponse::Bluetooth(Transfer::EventRead { .. })
            )
        })
    }

    pub fn first_bulk_read(&self) -> Option<usize> {
        self.waiting.iter().position(|request| {
            matches!(
                request.pending.response,
                PendingResponse::Bluetooth(Transfer::BulkDataRead { .. })
            )
        })
    }

    pub fn deadline(&self) -> Option<u64> {
        if self.poll.is_some() {
            return self.poll;
        }
        let bulk = self
            .adapter
            .bulk_ready()
            .then(|| self.first_bulk_read())
            .flatten()
            .map(|index| self.waiting[index].due);
        [self.event_deadline(), bulk, self.adapter.link_deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    fn event_deadline(&self) -> Option<u64> {
        let queued = self.adapter.next_time()?;
        let first = self.first_event_read()?;
        Some(queued.max(self.waiting[first].due))
    }
}

fn vector_input_sizes(number: u32) -> Option<&'static [u32]> {
    match number {
        0 => Some(&[1, 1, 2, 2, 2, 1]),
        1 | 2 => Some(&[1, 2]),
        _ => None,
    }
}

pub(super) fn resolve_request_copies(
    cx: &mut Context<'_>,
    number: u32,
    inputs: u32,
    outputs: u32,
    table: u32,
) -> bool {
    let Some(sizes) = vector_input_sizes(number) else {
        return false;
    };
    if inputs as usize != sizes.len() || outputs != 1 {
        return false;
    }
    let count = sizes.len() + 1;
    let Some(table) = cx.read_dma_ram(table, count * 8) else {
        return false;
    };
    let mut buffers = [(0, 0); 7];
    for (buffer, entry) in buffers.iter_mut().zip(table.as_chunks::<8>().0) {
        *buffer = (super::word(entry, 0), super::word(entry, 1));
    }
    for (&(address, length), &expected) in buffers.iter().zip(sizes) {
        if length != expected || cx.read_dma_ram(address, length as usize).is_none() {
            return false;
        }
    }
    let (address, length) = buffers[sizes.len()];
    length == 0
        || u16::try_from(length).is_ok() && cx.read_dma_ram(address, length as usize).is_some()
}

pub(super) fn request(call: IpcCall<'_>, cx: &Context<'_>) -> Result<Transfer, ()> {
    let (number, inputs, outputs) = match call {
        IpcCall::Close => return Ok(Transfer::Close),
        IpcCall::Control {
            number: 26,
            input,
            output,
        } if input.length == 0 && output.length == 0 => return Ok(Transfer::Removal),
        IpcCall::VectoredControl {
            number: number @ 0..=2,
            inputs,
            outputs,
        } => (number, inputs, outputs),
        _ => return Err(()),
    };
    let sizes = vector_input_sizes(number).ok_or(())?;
    if inputs.iter().len() != sizes.len() || outputs.iter().len() != 1 {
        return Err(());
    }
    let mut fields = [[0; 2]; 6];
    for ((buffer, &size), field) in inputs.iter().zip(sizes).zip(&mut fields) {
        if buffer.length != size {
            return Err(());
        }
        let bytes = cx.read_ram(buffer.address, size as usize).ok_or(())?;
        field[..bytes.len()].copy_from_slice(bytes);
    }
    let length = if number == 0 {
        u16::from_le_bytes(fields[4])
    } else {
        u16::from_be_bytes(fields[1])
    };
    let data = outputs
        .iter()
        .next()
        .expect("Bluetooth request has a validated output vector");
    if data.length != u32::from(length) {
        return Err(());
    }
    let bytes = if length == 0 {
        &[]
    } else {
        cx.read_ram(data.address, usize::from(length)).ok_or(())?
    };
    match (number, fields[0][0]) {
        (0, 0x20) if fields[1][0] == 0 => Ok(Transfer::Hci(bytes.to_vec())),
        (0, _) => Ok(Transfer::PassThrough(length)),
        (1, 0x02) => Ok(Transfer::BulkPacket(bytes.to_vec())),
        (1, 0x82) => Ok(Transfer::BulkDataRead {
            address: data.address,
            length,
        }),
        (2, 0x81) => Ok(Transfer::EventRead {
            address: data.address,
            length,
        }),
        _ => Err(()),
    }
}
