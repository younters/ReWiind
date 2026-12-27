use super::{Buffer, Control, Memory, RequestContext, Response, State, word};
use crate::storage::{Attributes, StorageError};

const INVALID: i32 = -101;

fn path(data: &[u8]) -> Result<&str, StorageError> {
    let end = data
        .iter()
        .position(|&byte| byte == 0)
        .ok_or(StorageError::Invalid)?;
    std::str::from_utf8(&data[..end]).map_err(|_| StorageError::Invalid)
}

/// The path in the 64 bytes at `offset` of a request's input.
pub(super) fn path_at(input: &[u8], offset: usize) -> Option<&str> {
    path(input.get(offset..offset + 0x40)?).ok()
}

/// Paths named in a file-system control request, in argument order.
pub fn request_paths(
    number: u32,
    vectored: bool,
    input: Buffer,
    memory: &dyn Memory,
) -> Vec<String> {
    let offsets: &[u32] = match (vectored, number) {
        (true, 4 | 0x0c) | (false, 6 | 7) => &[0],
        (false, 3 | 5 | 9) => &[6],
        (false, 8) => &[0, 0x40],
        _ => &[],
    };
    offsets
        .iter()
        .filter_map(|&offset| {
            if input.length < offset + 0x40 {
                return None;
            }
            let data = memory.read(input.address.checked_add(offset)?, 0x40)?;
            path(data).ok().map(str::to_owned)
        })
        .collect()
}

fn attributes(data: &[u8]) -> Attributes {
    Attributes {
        owner: word(data),
        group: u16::from_be_bytes([data[4], data[5]]),
        owner_access: data[0x46],
        group_access: data[0x47],
        other_access: data[0x48],
        flags: data[0x49],
    }
}

pub(super) fn control(state: &mut State, call: &Control<'_>, cx: &RequestContext<'_>) -> Response {
    if state.fs_shutdown {
        return Response::result(-119);
    }
    let number = call.number;
    if !matches!(number, 1..=9 | 0x0c | 0x0d) {
        return Response::unsupported(-4);
    }
    if call
        .inputs
        .iter()
        .chain(call.outputs)
        .any(|&buffer| !cx.valid(buffer))
    {
        return Response::result(-4);
    }
    let read = |buffer: Buffer, len: u32| {
        if buffer.length < len {
            return Err(StorageError::Invalid);
        }
        cx.memory
            .read(buffer.address, len as usize)
            .ok_or(StorageError::Invalid)
    };
    let write = |buffer: Buffer, data: Vec<u8>| {
        if data.len() > buffer.length as usize {
            return Err(StorageError::Invalid);
        }
        Ok(Response::result(0).write(buffer, data))
    };
    let words = |values: &[u32]| {
        values
            .iter()
            .flat_map(|value| value.to_be_bytes())
            .collect()
    };
    let result = (|| {
        if call.vectored {
            return match (number, call.inputs, call.outputs) {
                (4, [name], [count]) => {
                    let names = state.storage.read_directory(path(read(*name, 0x40)?)?)?;
                    write(*count, words(&[names.len() as u32]))
                }
                (4, [name, max], [output, count]) => {
                    let names = state.storage.read_directory(path(read(*name, 0x40)?)?)?;
                    let max = word(read(*max, 4)?).min(names.len() as u32) as usize;
                    if output.length as usize / 13 < max {
                        return Err(StorageError::Invalid);
                    }
                    let mut data = Vec::new();
                    for name in names.iter().take(max) {
                        data.extend_from_slice(name.as_bytes());
                        data.push(0);
                    }
                    Ok(write(*count, words(&[max as u32]))?.write(*output, data))
                }
                (0x0c, [name], [clusters, inodes])
                    if clusters.length >= 4 && inodes.length >= 4 =>
                {
                    let (used, entries) = state.storage.usage(path(read(*name, 0x40)?)?)?;
                    Ok(Response::result(0)
                        .write(*clusters, words(&[used]))
                        .write(*inodes, words(&[entries])))
                }
                _ => Err(StorageError::Invalid),
            };
        }
        let ([input], [output]) = (call.inputs, call.outputs) else {
            return Err(StorageError::Invalid);
        };
        match number {
            1 => return Err(StorageError::Denied),
            2 => {
                let s = state.storage.stats();
                return write(
                    *output,
                    words(&[
                        s.cluster_size,
                        s.free_clusters,
                        s.used_clusters,
                        s.bad_clusters,
                        s.reserved_clusters,
                        s.free_inodes,
                        s.used_inodes,
                    ]),
                );
            }
            3 | 5 | 9 => {
                let data = read(*input, 0x4a)?;
                let name = path(&data[6..0x46])?;
                let attr = attributes(data);
                match number {
                    3 => state.storage.create_directory(name, attr)?,
                    5 => state.storage.set_attributes(name, attr)?,
                    _ => state.storage.create_file(name, attr)?,
                }
            }
            6 => {
                let name = path(read(*input, 0x40)?)?;
                let attr = state.storage.attributes(name)?;
                let mut data = vec![0; 0x4a];
                data[..4].copy_from_slice(&attr.owner.to_be_bytes());
                data[4..6].copy_from_slice(&attr.group.to_be_bytes());
                data[6..6 + name.len()].copy_from_slice(name.as_bytes());
                data[0x46..].copy_from_slice(&[
                    attr.owner_access,
                    attr.group_access,
                    attr.other_access,
                    attr.flags,
                ]);
                return write(*output, data);
            }
            7 => state.storage.delete(path(read(*input, 0x40)?)?)?,
            8 => {
                let pair = read(*input, 0x80)?;
                state
                    .storage
                    .rename(path(&pair[..0x40])?, path(&pair[0x40..])?)?;
            }
            0x0d => state.fs_shutdown = true,
            _ => return Ok(Response::result(INVALID)),
        }
        Ok(Response::result(0))
    })();
    result.unwrap_or_else(|error| Response::result(error.code()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::{BootFiles, DiscInfo, Environment, Service};
    use crate::storage::Change;

    struct UsageMemory([u8; 0x48]);

    impl Memory for UsageMemory {
        fn read(&self, address: u32, size: usize) -> Option<&[u8]> {
            let start = address as usize;
            self.0.get(start..start + size)
        }
    }

    fn assert_usage(state: &mut State, env: &Environment, name: &str, clusters: u32, inodes: u32) {
        let mut memory = UsageMemory([0; 0x48]);
        memory.0[..name.len()].copy_from_slice(name.as_bytes());
        let response = state.control(
            Service::Fs,
            Control {
                number: 0x0c,
                vectored: true,
                inputs: &[Buffer {
                    address: 0,
                    length: 0x40,
                }],
                outputs: &[
                    Buffer {
                        address: 0x40,
                        length: 4,
                    },
                    Buffer {
                        address: 0x44,
                        length: 4,
                    },
                ],
            },
            &RequestContext {
                memory: &memory,
                environment: env,
                time: 0,
                hz: 729_000_000,
                disc_present: false,
            },
        );
        assert_eq!(response.result, 0, "{name}");
        assert_eq!(response.writes.len(), 2);
        for (write, (address, count)) in response
            .writes
            .iter()
            .zip([(0x40, clusters), (0x44, inodes)])
        {
            assert_eq!(write.address, address);
            assert_eq!(write.data, count.to_be_bytes(), "{name}");
        }
    }

    #[test]
    fn boot_creates_save_directories_and_preserves_their_contents() {
        let mut identifier = [0; 32];
        identifier[..4].copy_from_slice(b"TEST");
        let env = Environment {
            disc: DiscInfo::extracted(identifier, 0, 58),
            device_id: 0,
            bytes_per_second: 0,
            seek_us: 0,
        };
        let files =
            BootFiles::new(env.disc.title(), &Default::default(), &Default::default()).unwrap();
        let directories: Vec<_> = ["/shared2/title".to_owned(), "/shared2/menu".to_owned()]
            .into_iter()
            .chain((0x0001_0000..=0x0001_0008).map(|kind| format!("/title/{kind:08x}")))
            .collect();

        let mut state = State::new(&env.disc);
        state.boot_storage(Vec::new(), &files).unwrap();
        for dir in &directories {
            // The running title contributes its own directory plus data and content.
            let inodes = if dir == "/title/00010000" { 4 } else { 1 };
            assert_usage(&mut state, &env, dir, 0, inodes);
        }

        let mut persisted = state.storage.take_changes();
        for dir in &directories {
            persisted.push(Change::File {
                path: format!("{dir}/save"),
                attributes: Attributes::default(),
                contents: vec![1],
            });
        }
        persisted.push(Change::File {
            path: "/tmp/boot-test".into(),
            attributes: Attributes::default(),
            contents: vec![1],
        });
        let mut rebooted = State::new(&env.disc);
        rebooted.boot_storage(persisted, &files).unwrap();
        for dir in &directories {
            let inodes = if dir == "/title/00010000" { 5 } else { 2 };
            assert_usage(&mut rebooted, &env, dir, 1, inodes);
        }
        assert_usage(&mut rebooted, &env, "/tmp", 0, 1);
    }
}
