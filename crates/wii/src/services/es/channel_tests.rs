use super::super::{BootFiles, Buffer, DiscInfo, Environment, Memory, Service};
use super::*;
use crate::storage::{Attributes, Change};

const TITLE: u64 = 0x0001_0002_5445_5354;
const APP: &str = "/title/00010002/54455354/content/00000005.app";
const TMD: &str = "/title/00010002/54455354/content/title.tmd";
const TICKET: &str = "/ticket/00010002/54455354.tik";

struct Guest([u8; 0x300]);
impl Memory for Guest {
    fn read(&self, address: u32, size: usize) -> Option<&[u8]> {
        let start = address as usize;
        if start == 0x1000 {
            return [0; 0x2a4].get(..size);
        }
        self.0.get(start..start.checked_add(size)?)
    }
}

#[test]
fn installs_missing_files_and_reports_the_installed_title() {
    let env = Environment {
        disc: DiscInfo::channel(TITLE),
        device_id: 0,
        bytes_per_second: 1,
        seek_us: 0,
    };
    let boot = BootFiles::new(TITLE, &Default::default(), &Default::default()).unwrap();
    let mut state = State::new(&env.disc);
    state.boot_storage(Vec::new(), &boot).unwrap();

    let mut metadata = vec![0; 0x1e4 + 0x24];
    metadata[0x180] = 3;
    metadata[0x18c..0x194].copy_from_slice(&TITLE.to_be_bytes());
    metadata[0x1de..0x1e0].copy_from_slice(&1u16.to_be_bytes());
    metadata[0x1e4..0x1e8].copy_from_slice(&5u32.to_be_bytes());
    metadata[0x1e8..0x1ea].copy_from_slice(&2u16.to_be_bytes());
    let mut ticket = vec![0; 0x2a4];
    ticket[0x1bc] = 2;
    ticket[0x1d0] = 0x7b;
    state
        .install_channel(TITLE, &metadata, &ticket, [(5, &b"resource"[..])])
        .unwrap();
    assert_eq!(state.storage.file_contents(TMD).unwrap().as_ref(), metadata);
    assert_eq!(
        state.storage.file_contents(TICKET).unwrap().as_ref(),
        ticket
    );
    assert!(
        state
            .storage
            .read_directory(&data_directory(TITLE))
            .unwrap()
            .is_empty()
    );
    let file = state.storage.open(APP, true, false).unwrap();
    assert_eq!(state.storage.read(file, 32).unwrap(), b"resource");
    state.storage.close(file).unwrap();

    let changes = state.storage.take_changes();
    let mut state = State::new(&env.disc);
    state.boot_storage(changes, &boot).unwrap();
    assert!(state.storage.take_changes().is_empty());
    state
        .install_channel(TITLE, &[], &[], [(5, &b"replacement"[..])])
        .unwrap();
    assert!(state.storage.take_changes().is_empty());
    assert_eq!(
        state.storage.file_contents(APP).unwrap().as_ref(),
        b"resource"
    );

    state
        .storage
        .create_file(
            "/title/00010002/54455354/content/other",
            Attributes::default(),
        )
        .unwrap();
    state
        .storage
        .import(Change::Directory {
            path: "/title/00010002/54455354/content/00000009.app".into(),
            attributes: Attributes::default(),
        })
        .unwrap();

    let es = |state: &mut State, number, words: &[&[u8]], output: Option<u32>| {
        let mut mem = Guest([0; 0x300]);
        let inputs: Vec<_> = words
            .iter()
            .enumerate()
            .map(|(i, word)| {
                let offset = i * 0x100;
                mem.0[offset..offset + word.len()].copy_from_slice(word);
                Buffer {
                    address: offset as u32,
                    length: word.len() as u32,
                }
            })
            .collect();
        let outputs: Vec<_> = output
            .into_iter()
            .map(|length| Buffer {
                address: 0x1000,
                length,
            })
            .collect();
        state.control(
            Service::Es,
            Control {
                number,
                vectored: true,
                inputs: &inputs,
                outputs: &outputs,
            },
            &RequestContext {
                memory: &mem,
                environment: &env,
                time: 0,
                hz: 729_000_000,
                disc_present: false,
            },
        )
    };
    let title = TITLE.to_be_bytes();
    let count = 1u32.to_be_bytes();
    let mut ticket_view = vec![0, 0, 0, 2];
    ticket_view.extend_from_slice(&ticket[0x1d0..]);
    for (number, inputs, expected) in [
        (0x0e, &[][..], count.as_slice()),
        (0x0f, &[count.as_slice()][..], title.as_slice()),
        (0x10, &[title.as_slice()][..], count.as_slice()),
        (0x11, &[title.as_slice(), &count][..], &5u32.to_be_bytes()),
        (0x12, &[title.as_slice()][..], count.as_slice()),
        (
            0x13,
            &[title.as_slice(), &count][..],
            ticket_view.as_slice(),
        ),
        (0x14, &[title.as_slice()][..], &0x6cu32.to_be_bytes()),
        (0x1b, &[][..], ticket_view.as_slice()),
        (0x1b, &[&[][..]][..], ticket_view.as_slice()),
        (
            0x1d,
            &[title.as_slice()][..],
            b"/title/00010002/54455354/data\0",
        ),
        (0x20, &[][..], title.as_slice()),
        (
            0x34,
            &[title.as_slice()][..],
            &(metadata.len() as u32).to_be_bytes(),
        ),
        (
            0x35,
            &[title.as_slice(), &(metadata.len() as u32).to_be_bytes()][..],
            metadata.as_slice(),
        ),
    ] {
        let response = es(&mut state, number, inputs, Some(expected.len() as u32 + 1));
        assert_eq!(response.result, 0, "{number:#x}");
        assert_eq!(response.writes[0].data, expected, "{number:#x}");
    }
    assert_eq!(
        es(
            &mut state,
            0x15,
            &[&title, &0x6cu32.to_be_bytes()],
            Some(0x6c)
        )
        .writes[0]
            .data[0],
        3
    );
    assert_eq!(es(&mut state, 0x21, &[&title], None).result, 0);
    assert_eq!(state.owner, Some(TITLE));
    for (number, inputs, size, result) in [
        (0x11, &[title.as_slice(), &count][..], 3, INVALID),
        (
            0x11,
            &[title.as_slice(), &2u32.to_be_bytes()][..],
            8,
            INVALID,
        ),
        (0x11, &[&0u64.to_be_bytes()[..], &count][..], 4, MISSING),
        (0x1b, &[&[0; 0xd8][..]][..], 0xd8, MISSING),
        (0x39, &[][..], 4, MISSING),
    ] {
        let response = es(&mut state, number, inputs, Some(size));
        assert_eq!(response.result, result, "{number:#x}");
        assert!(response.writes.is_empty());
    }
    let index = 2u16.to_be_bytes();
    let word_index = 2u32.to_be_bytes();
    let zero = 0u32.to_be_bytes();
    let one = 1u32.to_be_bytes();
    assert_eq!(es(&mut state, 0x09, &[&zero], None).result, MISSING);
    assert_eq!(es(&mut state, 0x09, &[&index[..1]], None).result, INVALID);
    assert_eq!(es(&mut state, 0x09, &[&index], Some(0)).result, INVALID);
    assert_eq!(es(&mut state, 0x09, &[&word_index], None).result, 0);
    assert_eq!(es(&mut state, 0x09, &[&index], None).result, 1);

    let first = es(&mut state, 0x0a, &[&zero], Some(3));
    assert_eq!(first.result, 3);
    assert_eq!(first.writes[0].data, b"res");
    assert_eq!(es(&mut state, 0x0a, &[&zero], Some(0x300)).result, -4);

    let snapshot = serde_json::to_vec(&state).unwrap();
    let mut storage = std::mem::take(&mut state.storage);
    let saved = storage.save("/title/own/data");
    let mut state: State = serde_json::from_slice(&snapshot).unwrap();
    storage.accepts(&saved, true).unwrap();
    storage.restore(saved, true).unwrap();
    state.storage = storage;
    let rest = es(&mut state, 0x0a, &[&zero], Some(16));
    assert_eq!(rest.result, 5);
    assert_eq!(rest.writes[0].data, b"ource");
    let eof = es(&mut state, 0x0a, &[&zero], Some(16));
    assert_eq!(eof.result, 0);
    assert!(eof.writes.is_empty());
    assert_eq!(
        es(&mut state, 0x0a, &[&one], Some(3)).writes[0].data,
        b"res"
    );

    let seek = |state: &mut State, descriptor: u32, offset: i32, origin: u32| {
        es(
            state,
            0x23,
            &[
                &descriptor.to_be_bytes(),
                &offset.to_be_bytes(),
                &origin.to_be_bytes(),
            ],
            None,
        )
    };
    assert_eq!(seek(&mut state, 0, -3, 2).result, 5);
    assert_eq!(
        es(&mut state, 0x0a, &[&zero], Some(3)).writes[0].data,
        b"rce"
    );
    assert_eq!(seek(&mut state, 0, 2, 0).result, 2);
    assert_eq!(seek(&mut state, 0, 1, 1).result, 3);
    assert_eq!(seek(&mut state, 0, -4, 1).result, INVALID);
    assert_eq!(seek(&mut state, 0, 9, 0).result, INVALID);
    assert_eq!(seek(&mut state, 0, 0, 3).result, INVALID);
    assert_eq!(seek(&mut state, 16, 0, 0).result, INVALID);
    assert_eq!(
        es(&mut state, 0x0a, &[&zero], Some(2)).writes[0].data,
        b"ou"
    );

    for descriptor in 2..16 {
        assert_eq!(es(&mut state, 0x09, &[&index], None).result, descriptor);
    }
    assert_eq!(es(&mut state, 0x09, &[&index], None).result, TOO_MANY);
    let file = state.storage.open(APP, true, false).unwrap();
    state.storage.close(file).unwrap();
    for descriptor in 0..16u32 {
        assert_eq!(
            es(&mut state, 0x0b, &[&descriptor.to_be_bytes()], None).result,
            0
        );
    }
    assert_eq!(es(&mut state, 0x0a, &[&zero], Some(3)).result, INVALID);
    assert_eq!(es(&mut state, 0x0b, &[&zero], None).result, INVALID);
    assert_eq!(es(&mut state, 0x09, &[&index], None).result, 0);
    assert_eq!(es(&mut state, 0x0b, &[&zero], None).result, 0);
    state.storage.delete(APP).unwrap();
    assert_eq!(es(&mut state, 0x09, &[&index], None).result, MISSING);
    let other_title = TITLE + 1;
    let other = other_title.to_be_bytes();
    let unchecked_view = [0xab; 0xd8];
    assert_eq!(
        es(&mut state, 0x24, &[&other, &unchecked_view, &index], None).result,
        MISSING
    );
    let boot = BootFiles::new(other_title, &Default::default(), &Default::default()).unwrap();
    state.boot_storage(Vec::new(), &boot).unwrap();
    metadata[0x18c..0x194].copy_from_slice(&other);
    state
        .install_channel(other_title, &metadata, &ticket, [(5, &b"another"[..])])
        .unwrap();
    assert_eq!(
        es(
            &mut state,
            0x24,
            &[&other, &unchecked_view[..1], &index],
            None
        )
        .result,
        INVALID
    );
    assert_eq!(
        es(
            &mut state,
            0x24,
            &[&other, &unchecked_view, &word_index],
            None
        )
        .result,
        0
    );
    assert_eq!(
        es(&mut state, 0x24, &[&other, &unchecked_view, &index], None).result,
        1
    );
    assert_eq!(
        es(&mut state, 0x0a, &[&zero], Some(32)).writes[0].data,
        b"another"
    );
    assert_eq!(es(&mut state, 0x0b, &[&zero], None).result, 0);
    assert_eq!(es(&mut state, 0x0b, &[&one], None).result, 0);
}
