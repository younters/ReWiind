mod menu;

use crate::storage::{Origin, StorageError};
use std::borrow::Cow;

use super::{
    Buffer, Control, Effect, RequestContext, Response, State, WII_MENU_TITLE, data_directory,
    ticket_path, title_directory, word,
};

const INVALID: i32 = -1017;
const MISSING: i32 = -106;
const TOO_MANY: i32 = -1016;

pub(super) fn control(state: &mut State, call: &Control<'_>, cx: &RequestContext<'_>) -> Response {
    if cx.environment.disc.is_menu()
        && let Some(response) = menu::control(state, call, cx)
    {
        return response;
    }
    let number = call.number;
    let (input_sizes, output_size): (&[u32], u32) = match number {
        0x07 | 0x0e | 0x2e | 0x39 => (&[], 4),
        0x08 => (&[8, 0xd8], 0),
        0x09 => (&[2], 0),
        0x0a | 0x0b | 0x0f | 0x3a => (&[4], 0),
        0x10 | 0x12 | 0x14 | 0x34 => (&[8], 4),
        0x11 if cx.environment.disc.installed_title.is_none() => {
            return Response::unsupported(INVALID);
        }
        0x11 | 0x13 | 0x15 | 0x35 => (&[8, 4], 0),
        0x16 => (&[8], 0),
        0x1b if call.inputs.is_empty() => (&[], 0xd8),
        0x1b if call.inputs[0].length == 0 => (&[0], 0xd8),
        0x1b => (&[0xd8], 0xd8),
        0x1d => (&[8], 0x1e),
        0x20 => (&[], 8),
        0x21 => (&[8], 0),
        0x23 => (&[4, 4, 4], 0),
        0x24 => (&[8, 0xd8, 2], 0),
        _ => return Response::unsupported(INVALID),
    };
    let outputs = match number {
        0x16 => 2,
        0x08 | 0x09 | 0x0b | 0x21 | 0x23 | 0x24 => 0,
        _ => 1,
    };
    if !call.shape(input_sizes.len(), outputs)
        || call
            .inputs
            .iter()
            .zip(input_sizes)
            .any(|(buffer, size)| buffer.length < *size)
        || call
            .outputs
            .iter()
            .any(|buffer| buffer.length < output_size)
    {
        return Response::result(INVALID);
    }
    if number == 0x16
        && (call.inputs[0].length != 8
            || !call.outputs[0].length.is_multiple_of(8)
            || call.outputs[1].length != 4)
    {
        return Response::result(INVALID);
    }
    let input = |index: usize, size| {
        let buffer = call.inputs[index];
        cx.memory
            .read(buffer.address, size)
            .expect("validated ES input vector")
    };
    let count = |index| word(input(index, 4));
    let disc = &cx.environment.disc;
    let running = disc.title();
    // The system software the running title's metadata names counts as installed with one
    // ticket view (03b section 4, inferred from game code).
    let system = disc
        .metadata()
        .get(0x184..0x18c)
        .map(|bytes| u64::from_be_bytes(bytes.try_into().expect("fixed-width slice")))
        .filter(|&system| system >> 32 == 1);
    let has_title = input_sizes.first() == Some(&8);
    let title = || u64::from_be_bytes(input(0, 8).try_into().expect("fixed-width slice"));
    let is_system = |title: u64| system == Some(title);
    // The launcher supplies the Wii Menu, so a guest can request its ticket view before
    // handing over to the launcher (spec 07 section 2).
    let has_virtual_ticket =
        |target: u64| is_system(target) || (target == WII_MENU_TITLE && target != running);
    let mut required = output_size;
    match number {
        0x0f | 0x11 | 0x13 | 0x15 | 0x35 | 0x3a => {
            let buffer = call.inputs[input_sizes.len() - 1];
            if !cx.valid(buffer) {
                return Response::result(-4);
            }
            required = match number {
                0x0f => count(0).saturating_mul(8),
                0x11 => count(1).saturating_mul(4),
                0x13 => count(1).saturating_mul(0xd8),
                _ => count(input_sizes.len() - 1),
            };
        }
        _ => {}
    }
    if call.outputs.iter().any(|buffer| buffer.length < required) {
        return Response::result(INVALID);
    }
    if call
        .inputs
        .iter()
        .chain(call.outputs)
        .any(|&buffer| !cx.valid(buffer))
    {
        return Response::result(-4);
    }
    if number == 0x08 {
        let Some(bytes) = cx
            .memory
            .read(call.inputs[0].address, 8)
            .and_then(|bytes| <[u8; 8]>::try_from(bytes).ok())
        else {
            return Response::result(-4);
        };
        let target = u64::from_be_bytes(bytes);
        // The menu loaded the disc's program into its own memory. The host starts the game
        // instead.
        if disc.is_menu() && matches!(target, 0x1_0000_0003..=0x1_0000_0100) {
            // For a GameCube disc it leaves no game code in memory (spec 03h section 5.4).
            let code = if target == 0x1_0000_0100 {
                disc.identifier.first_chunk()
            } else {
                cx.memory.read(0x3180, 4).and_then(<[u8]>::first_chunk)
            };
            return code.map_or_else(
                || Response::result(-4),
                |code| Response::result(0).effect(Effect::LaunchDisc(*code)),
            );
        }
        // Launching the system software the disc names reloads it in place and the program
        // continues (03b section 4, inferred from game code); any other title is a launch.
        if disc.installed_title.is_none() && is_system(target) {
            return Response::result(0).effect(Effect::ReloadIos);
        }
        return Response::result(0).effect(Effect::Launch(target));
    }
    if has_title
        && title() != running
        && !matches!(number, 0x12 | 0x1d | 0x21 | 0x24)
        && !(number == 0x13 && has_virtual_ticket(title()))
    {
        return Response::result(MISSING);
    }
    if matches!(number, 0x0a | 0x0b | 0x23) {
        let Some(slot) = state.es_contents.get_mut(count(0) as usize) else {
            return Response::result(INVALID);
        };
        let Some(handle) = *slot else {
            return Response::result(INVALID);
        };
        return match number {
            0x0a => {
                let output = call.outputs[0];
                match state.storage.read(handle, output.length) {
                    Ok(bytes) if bytes.is_empty() => Response::result(0),
                    Ok(bytes) => Response::result(bytes.len() as i32).write(output, bytes),
                    Err(_) => Response::result(INVALID),
                }
            }
            0x0b => match state.storage.close(handle) {
                Ok(()) => {
                    *slot = None;
                    Response::result(0)
                }
                Err(_) => Response::result(INVALID),
            },
            _ => {
                let origin = match count(2) {
                    0 => Origin::Start,
                    1 => Origin::Current,
                    2 => Origin::End,
                    _ => return Response::result(INVALID),
                };
                let position = state.storage.seek(handle, count(1) as i32, origin);
                Response::result(position.map_or(INVALID, |position| position as i32))
            }
        };
    }
    if matches!(number, 0x09 | 0x24) {
        let (target, vector) = if number == 0x24 {
            (title(), 2)
        } else if disc.installed_title.is_some() {
            (running, 0)
        } else {
            return Response::result(MISSING);
        };
        let index = if call.inputs[vector].length >= 4 {
            let Ok(index) = u16::try_from(count(vector)) else {
                return Response::result(MISSING);
            };
            index
        } else {
            u16::from_be_bytes(input(vector, 2).try_into().expect("fixed-width slice"))
        };
        return open_content(state, &content_directory(target), index);
    }
    let content = content_directory(running);
    let stored_metadata = || state.storage.file_contents(&format!("{content}/title.tmd"));
    let disc_ticket = || {
        disc.ticket
            .as_ref()
            .filter(|(_, bytes)| bytes.len() == 0x2a4)
            .map(|(version, bytes)| (*version, Cow::Borrowed(bytes.as_slice())))
    };
    let ticket = || {
        if disc.installed_title.is_some() {
            state
                .storage
                .file_contents(&ticket_path(running))
                .filter(|bytes| bytes.len() == 0x2a4)
                .map(|bytes| (bytes[0x1bc], bytes))
        } else {
            disc_ticket()
        }
    };
    let data = match number {
        0x07 => cx.environment.device_id.to_be_bytes().to_vec(),
        0x0e => 1u32.to_be_bytes().to_vec(),
        0x0f if count(0) == 0 => return Response::result(0),
        0x0f if count(0) == 1 => running.to_be_bytes().to_vec(),
        0x11 if count(1) == 0 => return Response::result(0),
        0x10 | 0x11 => {
            let Ok(names) = state.storage.read_directory(&content) else {
                return Response::result(MISSING);
            };
            let installed = |name: &str| state.storage.has_file(&format!("{content}/{name}"));
            if disc.installed_title.is_none() {
                // Retain the stored-file count for disc titles.
                let count = names
                    .iter()
                    .filter(|name| *name != "title.tmd" && installed(name))
                    .count();
                (count as u32).to_be_bytes().to_vec()
            } else {
                let mut ids: Vec<_> = names
                    .iter()
                    .filter_map(|name| {
                        let id = name.strip_suffix(".app")?;
                        if id.len() != 8 || !installed(name) {
                            return None;
                        }
                        u32::from_str_radix(id, 16).ok()
                    })
                    .collect();
                // Contents it shares with other titles are not in its own directory.
                let metadata = stored_metadata();
                let records = metadata.as_deref().and_then(content_records);
                for record in records.unwrap_or_default().as_chunks::<0x24>().0 {
                    let id = word(record);
                    if !ids.contains(&id)
                        && content_path(&state.storage, &content, id, &record[16..]).is_some()
                    {
                        ids.push(id);
                    }
                }
                if number == 0x10 {
                    (ids.len() as u32).to_be_bytes().to_vec()
                } else if count(1) as usize <= ids.len() {
                    ids.into_iter()
                        .take(count(1) as usize)
                        .flat_map(u32::to_be_bytes)
                        .collect()
                } else {
                    return Response::result(INVALID);
                }
            }
        }
        0x34 | 0x35 => {
            let Some(data) = stored_metadata() else {
                return Response::result(MISSING);
            };
            if number == 0x34 {
                (data.len() as u32).to_be_bytes().to_vec()
            } else {
                data.to_vec()
            }
        }
        0x12 => {
            u32::from((title() == running && ticket().is_some()) || has_virtual_ticket(title()))
                .to_be_bytes()
                .to_vec()
        }
        0x13 if count(1) == 0 => return Response::result(0),
        0x13 if count(1) != 1 => return Response::result(INVALID),
        0x13 if has_virtual_ticket(title()) => {
            // Project-made: version 0, the title identifier at the ticket's offset 0x1DC.
            let mut view = vec![0; 0xd8];
            view[0x10..0x18].copy_from_slice(&title().to_be_bytes());
            view
        }
        0x13 | 0x1b => {
            let installed_view = !cx.disc_present
                && disc.installed_title.is_some()
                && call.inputs.first().is_none_or(|input| input.length == 0);
            let selected = if number == 0x13 || installed_view {
                ticket()
            } else if cx.disc_present {
                disc_ticket()
            } else {
                None
            };
            let Some((version, bytes)) = selected else {
                return Response::result(MISSING);
            };
            let mut view = Vec::from(u32::from(version).to_be_bytes());
            view.extend_from_slice(&bytes[0x1d0..]);
            view
        }
        0x14 | 0x15 => {
            let view = if disc.installed_title.is_some() {
                stored_metadata().as_deref().and_then(metadata_view)
            } else {
                metadata_view(disc.metadata())
            };
            let Some(view) = view else {
                return Response::result(MISSING);
            };
            if number == 0x14 {
                (view.len() as u32).to_be_bytes().to_vec()
            } else {
                view
            }
        }
        0x16 => return Response::result(0).write(call.outputs[1], 0u32.to_be_bytes().to_vec()),
        0x1d => {
            let mut path = data_directory(title()).into_bytes();
            path.push(0);
            path
        }
        0x20 => running.to_be_bytes().to_vec(),
        0x21 if title() == running => {
            state.owner = Some(running);
            return Response::result(0);
        }
        0x21 => return Response::result(INVALID),
        0x2e => 4u32.to_be_bytes().to_vec(),
        0x39 | 0x3a if disc.installed_title.is_some() => return Response::result(MISSING),
        0x39 => (disc.metadata().len() as u32).to_be_bytes().to_vec(),
        0x3a => disc.metadata().to_vec(),
        _ => return Response::result(INVALID),
    };
    if data.len() > required as usize {
        return Response::result(INVALID);
    }
    Response::result(0).write(call.outputs[0], data)
}

fn content_directory(title: u64) -> String {
    format!("{}/content", title_directory(title))
}

/// Where a title's content is: its own file, or the one it shares with other titles (spec 03h
/// section 1.3).
fn content_path(
    storage: &crate::storage::Storage,
    directory: &str,
    id: u32,
    sha1: &[u8],
) -> Option<String> {
    let own = format!("{directory}/{id:08x}.app");
    if storage.has_file(&own) {
        return Some(own);
    }
    let map = storage.file_contents("/shared1/content.map")?;
    map.as_chunks::<0x1c>()
        .0
        .iter()
        .filter(|record| record[8..] == *sha1)
        .filter_map(|record| std::str::from_utf8(&record[..8]).ok())
        .map(|name| format!("/shared1/{name}.app"))
        .find(|path| storage.has_file(path))
}

fn open_content(state: &mut State, directory: &str, index: u16) -> Response {
    let id = state
        .storage
        .file_contents(&format!("{directory}/title.tmd"))
        .as_deref()
        .and_then(content_records)
        .and_then(|records| {
            records
                .as_chunks::<0x24>()
                .0
                .iter()
                .find(|record| record[4..6] == index.to_be_bytes())
                .map(|record| {
                    (
                        word(record),
                        <[u8; 20]>::try_from(&record[16..]).unwrap_or_default(),
                    )
                })
        });
    let Some((id, sha1)) = id else {
        return Response::result(MISSING);
    };
    let Some(path) = content_path(&state.storage, directory, id, &sha1) else {
        return Response::result(MISSING);
    };
    let Some((descriptor, slot)) = state
        .es_contents
        .iter_mut()
        .enumerate()
        .find(|(_, slot)| slot.is_none())
    else {
        return Response::result(TOO_MANY);
    };
    match state.storage.open_content(&path) {
        Ok(handle) => {
            *slot = Some(handle);
            Response::result(descriptor as i32)
        }
        Err(StorageError::TooManyOpen) => Response::result(TOO_MANY),
        Err(_) => Response::result(MISSING),
    }
}

fn content_records(metadata: &[u8]) -> Option<&[u8]> {
    let count = u16::from_be_bytes(
        metadata
            .get(0x1de..0x1e0)?
            .try_into()
            .expect("fixed-width slice"),
    ) as usize;
    metadata.get(0x1e4..0x1e4 + count * 0x24)
}

fn metadata_view(metadata: &[u8]) -> Option<Vec<u8>> {
    let header = metadata.get(..0x1e4)?;
    let count =
        u16::from_be_bytes(header[0x1de..0x1e0].try_into().expect("fixed-width slice")) as usize;
    let records = content_records(metadata)?;
    let mut view = Vec::with_capacity(0x5c + count * 0x10);
    view.extend([header[0x180], 0, 0, 0]);
    view.extend_from_slice(&header[0x184..0x1d8]);
    view.extend_from_slice(&header[0x1dc..0x1e0]);
    for record in records.as_chunks::<0x24>().0 {
        view.extend_from_slice(&record[..0x10]);
    }
    Some(view)
}

#[cfg(test)]
mod channel_tests;
