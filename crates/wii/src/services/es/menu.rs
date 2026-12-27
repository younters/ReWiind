//! Title requests only the Wii Menu makes, or gets another answer to (spec 03h section 4.2).

use super::super::menu::{INVALID, protected};
use super::*;

/// Installing, exporting to a card, and the console's own keys. None is possible here.
fn refused(number: u32) -> bool {
    matches!(
        number,
        0x01..=0x06 | 0x1e | 0x1f | 0x26..=0x2d | 0x30 | 0x31
    )
}

/// System software is not installed and counts as if it were (spec 03h section 3.2).
fn system_software(title: u64) -> bool {
    matches!(title, 0x1_0000_0003..=0x1_0000_00ff)
}

/// GameCube support, which only has a ticket (spec 03h section 4.4).
const GAMECUBE: u64 = 0x1_0000_0100;

/// None for a request that every title makes the same way.
pub(super) fn control(
    state: &mut State,
    call: &Control<'_>,
    cx: &RequestContext<'_>,
) -> Option<Response> {
    let number = call.number;
    if refused(number) {
        return Some(Response::unsupported(INVALID));
    }
    let (inputs, outputs): (&[u32], &[u32]) = match number {
        0x0c | 0x0e | 0x36 => (&[], &[4]),
        0x0d | 0x0f | 0x37 => (&[4], &[0]),
        0x10 | 0x12 | 0x14 | 0x34 => (&[8], &[4]),
        0x11 | 0x13 | 0x15 | 0x35 => (&[8, 4], &[0]),
        0x16 => (&[8], &[0, 4]),
        0x17 | 0x21 | 0x22 => (&[8], &[]),
        0x18 => (&[0xd8], &[]),
        0x19 | 0x32 => (&[0x1e4], &[4]),
        0x1a | 0x33 => (&[0x1e4, 4], &[0]),
        0x3e => (&[8, 4], &[]),
        // The check a console makes at its start.
        0x45 => return Some(Response::result(INVALID)),
        // Nothing is ever being installed.
        0x2f => return Some(Response::result(0)),
        _ => return None,
    };
    let short = |buffers: &[Buffer], sizes: &[u32]| {
        buffers
            .iter()
            .zip(sizes)
            .any(|(buffer, size)| buffer.length < *size)
    };
    if !call.shape(inputs.len(), outputs.len())
        || short(call.inputs, inputs)
        || short(call.outputs, outputs)
    {
        return Some(Response::result(INVALID));
    }
    let mut data = Vec::new();
    for &buffer in call.inputs {
        let Some(bytes) = cx.memory.read(buffer.address, buffer.length as usize) else {
            return Some(Response::result(-4));
        };
        data.push(bytes);
    }
    if call.outputs.iter().any(|&buffer| !cx.valid(buffer)) {
        return Some(Response::result(-4));
    }
    Some(answer(state, number, &data, call.outputs).unwrap_or_else(Response::result))
}

fn answer(
    state: &mut State,
    number: u32,
    inputs: &[&[u8]],
    outputs: &[Buffer],
) -> Result<Response, i32> {
    let title = || {
        inputs
            .first()
            .and_then(|bytes| bytes.first_chunk::<8>())
            .map(|bytes| u64::from_be_bytes(*bytes))
            .ok_or(INVALID)
    };
    // The most entries the caller has room for, or bytes of title metadata.
    let limit = inputs.last().map_or(0, |bytes| {
        bytes
            .first_chunk::<4>()
            .map_or(0, |b| u32::from_be_bytes(*b)) as usize
    });
    let write = |bytes: Vec<u8>| match outputs.first() {
        Some(output) if bytes.len() <= output.length as usize => {
            Ok(Response::result(0).write(*output, bytes))
        }
        _ => Err(INVALID),
    };
    let count = |count: usize| write((count as u32).to_be_bytes().to_vec());
    let list = |bytes: Vec<u8>, size: usize| {
        if limit * size > bytes.len() {
            return Err(INVALID);
        }
        write(bytes[..limit * size].to_vec())
    };
    let words = |ids: Vec<u32>| {
        ids.into_iter()
            .flat_map(u32::to_be_bytes)
            .collect::<Vec<_>>()
    };
    let long = |titles: Vec<u64>| {
        titles
            .into_iter()
            .flat_map(u64::to_be_bytes)
            .collect::<Vec<_>>()
    };
    let metadata = |state: &State, title| {
        state
            .storage
            .file_contents(&format!("{}/title.tmd", content_directory(title)))
            .map(Cow::into_owned)
            .ok_or(MISSING)
    };
    let done = |result: Result<(), StorageError>| {
        result
            .map(|()| Response::result(0))
            .map_err(StorageError::code)
    };
    let kept = |title| {
        if protected(title) {
            Err(INVALID)
        } else {
            Ok(title)
        }
    };
    match number {
        0x0c => count(state.titles_with_tickets().len()),
        0x0d => list(long(state.titles_with_tickets()), 8),
        0x0e => count(state.installed_titles().len()),
        0x0f => list(long(state.installed_titles()), 8),
        0x10 | 0x11 => {
            let title = title()?;
            let ids = if system_software(title) {
                vec![0]
            } else {
                let metadata = metadata(state, title)?;
                stored(state, title, &metadata)
            };
            if number == 0x10 {
                count(ids.len())
            } else {
                list(words(ids), 4)
            }
        }
        0x32 => count(stored_of(state, inputs[0])?.len()),
        0x33 => list(words(stored_of(state, inputs[0])?), 4),
        0x12 | 0x13 => {
            let title = title()?;
            let view = if system_software(title) || title == GAMECUBE {
                let mut view = vec![0; 0xd8];
                view[0x10..0x18].copy_from_slice(&title.to_be_bytes());
                Some(view)
            } else {
                state
                    .storage
                    .file_contents(&ticket_path(title))
                    .filter(|ticket| ticket.len() == 0x2a4)
                    .map(|ticket| {
                        let mut view = u32::from(ticket[0x1bc]).to_be_bytes().to_vec();
                        view.extend_from_slice(&ticket[0x1d0..]);
                        view
                    })
            };
            if number == 0x13 && limit != 0 && view.is_none() {
                return Err(MISSING);
            }
            if number == 0x12 {
                count(usize::from(view.is_some()))
            } else {
                list(view.unwrap_or_default(), 0xd8)
            }
        }
        0x14 | 0x15 => {
            let title = title()?;
            let view = if system_software(title) {
                let mut view = vec![0; 0x5c];
                view[0xc..0x14].copy_from_slice(&title.to_be_bytes());
                view[0x58..0x5a].copy_from_slice(&1u16.to_be_bytes());
                view
            } else {
                metadata_view(&metadata(state, title)?).ok_or(MISSING)?
            };
            if number == 0x14 {
                count(view.len())
            } else {
                write(view)
            }
        }
        0x19 => count(metadata_view(inputs[0]).ok_or(INVALID)?.len()),
        0x1a => write(metadata_view(inputs[0]).ok_or(INVALID)?),
        0x34 => count(metadata(state, title()?)?.len()),
        0x35 => write(metadata(state, title()?)?),
        0x16 => Ok(Response::result(0).write(outputs[1], vec![0; 4])),
        0x17 => {
            let title = kept(title()?)?;
            done(state.delete_title(title))
        }
        0x18 => {
            let title =
                u64::from_be_bytes(inputs[0][0x10..0x18].try_into().expect("fixed-width slice"));
            done(state.storage.delete(&ticket_path(kept(title)?)))
        }
        // Every title has an owner already: nothing changes (spec 03h section 4.1).
        0x21 => Ok(Response::result(0)),
        0x22 => {
            let directory = content_directory(kept(title()?)?);
            let names = state
                .storage
                .read_directory(&directory)
                .map_err(StorageError::code)?;
            for name in names.iter().filter(|name| name.ends_with(".app")) {
                state
                    .storage
                    .delete(&format!("{directory}/{name}"))
                    .map_err(StorageError::code)?;
            }
            Ok(Response::result(0))
        }
        0x3e => {
            let directory = content_directory(kept(title()?)?);
            done(
                state
                    .storage
                    .delete(&format!("{directory}/{limit:08x}.app")),
            )
        }
        0x36 | 0x37 => {
            let map = state.storage.file_contents("/shared1/content.map");
            let hashes: Vec<u8> = map
                .iter()
                .flat_map(|map| map.as_chunks::<0x1c>().0)
                .flat_map(|record| &record[8..])
                .copied()
                .collect();
            if number == 0x36 {
                count(hashes.len() / 20)
            } else {
                list(hashes, 20)
            }
        }
        _ => Err(INVALID),
    }
}

/// The contents in `metadata` that are there, the title's own or shared ones.
fn stored(state: &State, title: u64, metadata: &[u8]) -> Vec<u32> {
    let directory = content_directory(title);
    content_records(metadata)
        .unwrap_or_default()
        .as_chunks::<0x24>()
        .0
        .iter()
        .filter(|record| {
            content_path(&state.storage, &directory, word(*record), &record[16..]).is_some()
        })
        .map(|record| word(record))
        .collect()
}

fn stored_of(state: &State, metadata: &[u8]) -> Result<Vec<u32>, i32> {
    let title = metadata
        .get(0x18c..0x194)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u64::from_be_bytes)
        .ok_or(INVALID)?;
    content_records(metadata).ok_or(INVALID)?;
    Ok(stored(state, title, metadata))
}
