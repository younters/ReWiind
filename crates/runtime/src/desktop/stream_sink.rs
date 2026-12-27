//! Host side of the render stream a game module sends through `render_submit`
//! (docs/wasm-host-abi.md, "Graphics"): the packets of [`super::worker_graphics`], decoded
//! and handed to any [`Sink`], such as the desktop GPU worker. The browser's graphics worker
//! decodes the same packets for WebGPU.

use super::worker_graphics::{
    CAPTURE, COMMANDS, CONFIGURE, COPY, FIELD, PEEK, RESET, WINDOW_FIELD,
};
use crate::rendering::{Command, Range, Sink, WindowField, stream::Reader};
use alchemii_gx::State;
use std::io::Cursor;

/// Render packets in, replies out: what a host does with `render_submit`.
pub trait PacketSink {
    /// Handles one packet and returns the length of its reply.
    fn packet(&mut self, kind: u32, bytes: &[u8]) -> Result<usize, String>;
    /// The last packet's reply.
    fn reply(&self) -> &[u8];
}

pub struct StreamSink<S> {
    sink: S,
    reader: Reader<Cursor<Vec<u8>>>,
    reply: Vec<u8>,
}

impl<S: Sink> StreamSink<S> {
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            reader: Reader::for_worker(Cursor::new(Vec::new())),
            reply: Vec::new(),
        }
    }

    fn commands(&mut self, bytes: &[u8]) -> Result<(), String> {
        let mut buffer = std::mem::take(self.reader.inner_mut().get_mut());
        buffer.clear();
        buffer.extend_from_slice(bytes);
        *self.reader.inner_mut() = Cursor::new(buffer);
        let sink = &mut self.sink;
        while let Some(command) = self
            .reader
            .read_with_draw(|draw| sink.submit(Command::Draw(Box::new(draw.clone()))))
            .map_err(|error| format!("render stream: {error}"))?
        {
            sink.submit(command);
        }
        Ok(())
    }
}

impl<S: Sink> PacketSink for StreamSink<S> {
    fn packet(&mut self, kind: u32, bytes: &[u8]) -> Result<usize, String> {
        self.reply.clear();
        match kind {
            COMMANDS | FIELD | RESET | CAPTURE => {
                if kind == CAPTURE {
                    return Err("captures need the headless shell".into());
                }
                self.commands(bytes)?;
            }
            WINDOW_FIELD => {
                let field: WindowField =
                    serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
                self.sink.window_field(field);
            }
            // The desktop worker takes its fast options from the session's arguments.
            CONFIGURE => {}
            PEEK => {
                let [format, address] = [0, 4].map(|at| {
                    bytes
                        .get(at..at + 4)
                        .map_or(0, |b| u32::from_le_bytes(b.try_into().expect("four bytes")))
                });
                let mut pe = [0u16; 5];
                for (value, b) in pe.iter_mut().zip(bytes.get(8..18).unwrap_or(&[]).chunks(2)) {
                    *value = u16::from_le_bytes([b[0], b[1]]);
                }
                // The reply depends on the pixel format alone (BP 0x43, as the browser's
                // `EfbSnapshot::read_format`).
                let mut state = alchemii_gx::Decoder::new().state().clone();
                let bp_start = State::REGISTER_SNAPSHOT_WORDS - 257;
                state.apply_register_changes_mut(&[(bp_start + 0x43, format & 7)]);
                let value = self.sink.read_efb(&state, &pe, address);
                self.reply.extend(value.to_le_bytes());
            }
            COPY => {
                let range: Range =
                    serde_json::from_slice(bytes).map_err(|error| error.to_string())?;
                // An unavailable copy answers 0×0: the guest then reads memory as it is.
                let pixels = self.sink.read_copy(range);
                let (size, rgba) = pixels.map_or(([0, 0], Vec::new()), |p| (p.size, p.rgba));
                self.reply.extend((size[0] as u32).to_le_bytes());
                self.reply.extend((size[1] as u32).to_le_bytes());
                self.reply.extend(rgba);
            }
            _ => return Err(format!("unknown render packet {kind}")),
        }
        self.sink.returning_to_host();
        Ok(self.reply.len())
    }

    fn reply(&self) -> &[u8] {
        &self.reply
    }
}
