use super::{Buffer, Control, DiscRead, DiscSource, Effect, RequestContext, Response, word};
use crate::disc_timing::positioning_us;
use serde::{Deserialize, Serialize};

const HASH_TABLE: u32 = 0x18000;
const SECURITY: i32 = 0x20;
const BAD_ARGUMENT: i32 = 0x80;
const SUCCESS: i32 = 1;
const DRIVE_ERROR: i32 = 2;
const SINGLE_LAYER: u64 = 0x1_1824_0000;
const DUAL_LAYER: u64 = 0x1_fb4e_0000;
const OUT_OF_RANGE: u32 = 0x0005_2100;

#[derive(Serialize, Deserialize)]
pub(super) struct Drive {
    partition: Option<u64>,
    identifier_read: bool,
    reset: bool,
    last_read_end: Option<(DiscSource, u64)>,
    transferred: u32,
    pub error: u32,
}

impl Drive {
    pub fn new(partition: Option<u64>) -> Self {
        Self {
            partition,
            identifier_read: partition.is_some(),
            reset: false,
            last_read_end: None,
            transferred: 0,
            error: 0,
        }
    }

    pub fn transferred(&mut self, read: &DiscRead, ok: bool) {
        if ok {
            self.transferred = read.size;
            self.last_read_end = Some((read.source, read.offset + u64::from(read.size)));
        } else {
            self.failed_transfer();
            self.error = OUT_OF_RANGE;
        }
    }

    pub fn failed_transfer(&mut self) {
        self.transferred = 0;
    }

    pub fn control(&mut self, call: &Control<'_>, cx: &RequestContext<'_>) -> Response {
        let mut response = self.command(call, cx);
        // Spec 03b §5 uses drive timing only for commands that operate the drive.
        response.delay = match (&response.effect, call.number) {
            (Effect::Read(read), _) => self.read_delay(read.source, read.offset, read.size, cx),
            (Effect::DriveError(_), 0x71 | 0x8d) => response.delay,
            (_, 0xab) => response.delay,
            (
                _,
                0x12 | 0x70 | 0x71 | 0x8a | 0x8b | 0x8d | 0x90 | 0x92 | 0x94 | 0xd2 | 0xdd | 0xe3,
            ) => cx.micros(1_000),
            _ => 0,
        };
        response
    }

    fn read_delay(
        &self,
        source: DiscSource,
        offset: u64,
        size: u32,
        cx: &RequestContext<'_>,
    ) -> u64 {
        let transfer = (u64::from(size) * u64::from(cx.hz))
            .div_ceil(u64::from(cx.environment.bytes_per_second.max(1)));
        transfer.saturating_add(self.positioning(source, offset, cx))
    }

    fn positioning(&self, source: DiscSource, offset: u64, cx: &RequestContext<'_>) -> u64 {
        let position = self
            .last_read_end
            .and_then(|(last, end)| (last == source).then_some(end));
        cx.micros(positioning_us(
            position,
            offset,
            cx.environment.seek_us,
            cx.environment.bytes_per_second,
        ))
    }

    /// The requests with which the Wii Menu loads a game (spec 03h section 4.3). They answer from
    /// the disc's own data; what is opened need not be checked again.
    fn loading(&mut self, call: &Control<'_>, cx: &RequestContext<'_>) -> Response {
        let disc = &cx.environment.disc;
        let (inputs, outputs): (_, &[u32]) = match call.number {
            0x90 => (3, &[0x2a4, 4, 0, 4, 0, 4, HASH_TABLE]),
            0x92 => (1, &[4, 4]),
            _ => (4, &[0x20]),
        };
        if !call.vectored || !call.shape(inputs, outputs.len()) || call.inputs[0].length < 0x20 {
            return Response::result(BAD_ARGUMENT);
        }
        let mut buffers = call.inputs.iter().chain(call.outputs);
        if buffers.any(|&buffer| !cx.valid(buffer)) {
            return Response::result(-4);
        }
        let Some(command) = cx.memory.read(call.inputs[0].address, 0x20) else {
            return Response::result(-4);
        };
        if !cx.disc_present {
            return Response::result(DRIVE_ERROR).effect(Effect::DriveError(0x0102_3a00));
        }
        let offset = u64::from(word(&command[4..])) * 4;
        let mut short = call.outputs.iter().zip(outputs);
        let Some(partition) = disc
            .partitions
            .get(&offset)
            .filter(|_| short.all(|(buffer, size)| buffer.length >= *size))
        else {
            return Response::result(SECURITY);
        };
        let metadata = &partition.metadata;
        let length = (metadata.len() as u32).to_be_bytes();
        let success = Response::result(SUCCESS);
        match call.number {
            0x90 => {
                if metadata.len() > call.outputs[2].length as usize {
                    return Response::result(SECURITY);
                }
                let ticket = disc
                    .ticket
                    .as_ref()
                    .filter(|_| offset == disc.game_partition)
                    .map(|(_, ticket)| ticket.clone())
                    .filter(|ticket| ticket.len() == 0x2a4)
                    .unwrap_or_else(|| vec![0; 0x2a4]);
                // The source has neither the certificates nor the hash table.
                success
                    .write(call.outputs[0], ticket)
                    .write(call.outputs[1], length)
                    .write(call.outputs[2], metadata.clone())
                    .write(call.outputs[3], [0; 4])
                    .write(
                        call.outputs[5],
                        ((partition.data_offset / 4) as u32).to_be_bytes(),
                    )
                    .write(call.outputs[6], vec![0; HASH_TABLE as usize])
            }
            0x92 => success
                .write(call.outputs[0], length)
                .write(call.outputs[1], [0; 4]),
            _ => {
                if !self.identifier_read || self.partition.is_some() {
                    return Response::result(BAD_ARGUMENT);
                }
                self.partition = Some(offset);
                success.write(call.outputs[0], [0; 4])
            }
        }
    }

    fn command(&mut self, call: &Control<'_>, cx: &RequestContext<'_>) -> Response {
        let number = call.number;
        if matches!(number, 0x90 | 0x92 | 0x94) && cx.environment.disc.is_menu() {
            return self.loading(call, cx);
        }
        let output_size = match number {
            0x12 | 0x70 => 0x20,
            0x7a | 0x83 | 0x84 | 0x88 | 0x95 | 0x96 | 0xdb | 0xdc | 0xe0 | 0xe1 | 0xe2 | 0xe4 => 4,
            0x8b => 0x49e4,
            0xda => 0x40,
            0x71
            | 0x79
            | 0x7e
            | 0x85..=0x87
            | 0x89
            | 0x8a
            | 0x8c
            | 0x8d
            | 0xa4
            | 0xab
            | 0xd2
            | 0xdd
            | 0xe3 => 0,
            _ => return Response::unsupported(BAD_ARGUMENT),
        };
        let fail = |result| {
            let response = Response::result(result);
            if matches!(number, 0x71 | 0x8d) {
                response.effect(Effect::TransferFailed)
            } else {
                response
            }
        };
        if call.vectored != (number == 0x8b)
            || if call.vectored {
                !(1..=3).contains(&call.inputs.len()) || call.outputs.len() != 2
            } else {
                !call.shape(1, 1)
            }
        {
            return fail(BAD_ARGUMENT);
        }
        let (input, output) = (call.inputs[0], call.outputs[0]);
        if input.length < 0x20 {
            return fail(BAD_ARGUMENT);
        }
        if !cx.valid(input) {
            return fail(-4);
        }
        let Some(command) = cx.memory.read(input.address, 0x20) else {
            return fail(-4);
        };
        let arg = |index: usize| word(&command[index * 4..]);
        let size = arg(1);
        let offset = u64::from(arg(2)) * 4;
        if number == 0x8d && (size % 32 != 0 || output.address % 32 != 0) {
            return fail(BAD_ARGUMENT);
        }
        let required = if matches!(number, 0x71 | 0x8d) {
            size
        } else {
            output_size
        };
        if output.length < required || (call.vectored && call.outputs[1].length < 0x20) {
            return fail(SECURITY);
        }
        if call
            .inputs
            .iter()
            .chain(call.outputs)
            .any(|&buffer| !cx.valid(buffer))
        {
            return fail(-4);
        }

        let success = Response::result(SUCCESS);
        let disc = &cx.environment.disc;
        let zeros = || Response::result(SUCCESS).write(output, vec![0; output_size as usize]);
        // The menu tells an open cover from a drive without a disc (spec 03h section 4.5).
        let no_disc = if disc.is_menu() {
            0x0102_3a00
        } else {
            0x0302_3a00
        };
        match number {
            // A disc that went in must be made ready with a reset (spec 03h section 4.5).
            0x70 | 0x8b | 0x8d | 0xab
                if disc.is_menu() && cx.disc_present && !self.reset && !self.identifier_read =>
            {
                Response::result(DRIVE_ERROR).effect(Effect::DriveError(0x0206_2800))
            }
            0x8b | 0xab if disc.is_menu() && !cx.disc_present => {
                Response::result(DRIVE_ERROR).effect(Effect::DriveError(no_disc))
            }
            0x12 => {
                let mut inquiry = [0; 32];
                inquiry[4..8].copy_from_slice(&0x2002_0402u32.to_be_bytes());
                success.write(output, inquiry)
            }
            0x70 if cx.disc_present => {
                self.identifier_read = true;
                self.reset = false;
                success.write(output, disc.identifier)
            }
            0x70 => Response::result(DRIVE_ERROR).effect(Effect::DriveError(no_disc)),
            0x71 => {
                let Some(partition) = self.partition else {
                    return fail(SECURITY);
                };
                let source = DiscSource::Partition(partition);
                let error = if !cx.disc_present {
                    Some(no_disc)
                } else if disc
                    .partitions
                    .get(&partition)
                    .is_none_or(|part| offset + u64::from(size) > part.size)
                {
                    Some(OUT_OF_RANGE)
                } else {
                    None
                };
                if let Some(error) = error {
                    let mut response =
                        Response::result(DRIVE_ERROR).effect(Effect::DriveError(error));
                    response.delay = self.read_delay(source, offset, size, cx);
                    return response;
                }
                read(source, offset, output, size)
            }
            0x79 if cx.disc_present => Response::result(4),
            0x79 => Response::result(4).effect(Effect::WaitCover),
            0x7a => success.write(output, u32::from(!cx.disc_present).to_be_bytes()),
            0x7e | 0x8a | 0x8c => {
                self.partition = None;
                self.last_read_end = None;
                if number == 0x8a {
                    self.identifier_read = false;
                    self.reset = true;
                }
                success
            }
            0x83 => success.write(output, self.transferred.to_be_bytes()),
            0x88 => {
                let status = if self.reset {
                    0u32
                } else if cx.disc_present {
                    2
                } else {
                    1
                };
                success.write(output, status.to_be_bytes())
            }
            0x8b => {
                if !self.identifier_read || self.partition.is_some() {
                    return fail(BAD_ARGUMENT);
                }
                let offset = u64::from(arg(1)) * 4;
                let Some(partition) = disc.partitions.get(&offset) else {
                    return fail(SECURITY);
                };
                let mut metadata = vec![0; output_size as usize];
                let Some(target) = metadata.get_mut(..partition.metadata.len()) else {
                    return fail(SECURITY);
                };
                target.copy_from_slice(&partition.metadata);
                self.partition = Some(offset);
                success
                    .write(output, metadata)
                    .write(call.outputs[1], [0; 4])
            }
            0x8d if disc.installed_title.is_some() && !cx.disc_present => {
                Response::result(DRIVE_ERROR).effect(Effect::DriveError(no_disc))
            }
            0x8d => {
                let end = offset + u64::from(size);
                if ![
                    (0, 0x50000),
                    (0x118280000, 0x118280020),
                    (0x1fb500000, 0x1fb500020),
                ]
                .into_iter()
                .any(|(start, limit)| offset >= start && end <= limit)
                {
                    return fail(SECURITY);
                }
                let capacity = if disc.raw_size > SINGLE_LAYER {
                    DUAL_LAYER
                } else {
                    SINGLE_LAYER
                };
                if end > capacity {
                    let mut response =
                        Response::result(DRIVE_ERROR).effect(Effect::DriveError(OUT_OF_RANGE));
                    response.delay = self.read_delay(DiscSource::Raw, offset, size, cx);
                    return response;
                }
                read(DiscSource::Raw, offset, output, size)
            }
            0xa4 => Response::result(DRIVE_ERROR).effect(Effect::DriveError(0x0005_2000)),
            0xab => {
                let offset = u64::from(arg(1)) * 4;
                if self
                    .partition
                    .and_then(|id| disc.partitions.get(&id))
                    .is_some_and(|part| offset >= part.size)
                {
                    let mut response =
                        Response::result(DRIVE_ERROR).effect(Effect::DriveError(OUT_OF_RANGE));
                    response.delay = cx.micros(cx.environment.seek_us);
                    response
                } else {
                    let source = self
                        .partition
                        .map_or(DiscSource::Raw, DiscSource::Partition);
                    let mut response = success;
                    response.delay = self.positioning(source, offset, cx);
                    self.last_read_end = Some((source, offset));
                    response
                }
            }
            0xe0 => success.write(output, self.error.to_be_bytes()),
            _ if output_size != 0 => zeros(),
            _ => success,
        }
    }
}

fn read(source: DiscSource, offset: u64, output: Buffer, size: u32) -> Response {
    Response::result(SUCCESS).effect(Effect::Read(DiscRead {
        source,
        offset,
        address: output.address,
        size,
    }))
}
