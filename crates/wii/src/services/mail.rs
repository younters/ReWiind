use crate::storage::{Attributes, Change};

const ROOT: &str = "/shared2/wc24";

fn put(bytes: &mut [u8], offset: usize, word: u32) {
    bytes[offset..offset + 4].copy_from_slice(&word.to_be_bytes());
}

fn dense(name: &str, contents: Vec<u8>) -> Change {
    Change::File {
        path: format!("{ROOT}/{name}"),
        attributes: Attributes::default(),
        contents,
    }
}

fn blob(length: usize, magic: &[u8; 4], words: &[(usize, u32)]) -> Vec<u8> {
    let mut bytes = vec![0; length];
    bytes[..4].copy_from_slice(magic);
    for &(offset, word) in words {
        put(&mut bytes, offset, word);
    }
    bytes
}

pub(super) fn files() -> Vec<Change> {
    let mut message = blob(0x400, b"WcCf", &[(4, 8), (8, 1), (12, 1), (0x14, 1)]);
    message[0x18..0x20].copy_from_slice(b"@wii.com");
    let sum = message[..0x3fc]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&word| u32::from_be_bytes(word))
        .fold(0, u32::wrapping_add);
    put(&mut message, 0x3fc, sum);
    let mut files = vec![
        dense("nwc24msg.cfg", message.clone()),
        dense("nwc24msg.cbk", message),
    ];
    for (name, entries, control_len, container_len) in [
        ("wc24send", 127, 0x4000, 0x200000),
        ("wc24recv", 255, 0x8000, 0x700000),
    ] {
        files.push(dense(
            &format!("mbox/{name}.ctl"),
            blob(
                control_len as usize,
                b"WcTf",
                &[
                    (4, 4),
                    (0xc, entries),
                    (0x14, control_len),
                    (0x18, 1),
                    (0x1c, 0x80),
                ],
            ),
        ));
        files.push(Change::SparseFile {
            path: format!("{ROOT}/mbox/{name}.mbx"),
            attributes: Attributes::default(),
            prefix: b"VFF ".to_vec(),
            length: container_len,
        });
    }
    let mut download = blob(
        0xf800,
        b"WcDl",
        &[(4, 1), (0x10, 0x0020_0008), (0x14, 0x0078_0000)],
    );
    for (index, entry) in download[0x800..]
        .as_chunks_mut::<0x200>()
        .0
        .iter_mut()
        .enumerate()
    {
        entry[..2].copy_from_slice(&(index as u16).to_be_bytes());
        entry[2] = 0xff;
    }
    files.extend([
        dense("nwc24fl.bin", blob(0x8460, b"WcFl", &[(4, 2), (8, 100)])),
        dense("nwc24fls.bin", blob(0x800, b"WcFs", &[(4, 2)])),
        dense("nwc24dl.bin", download),
        dense("misc.bin", vec![0; 0x400]),
    ]);
    files
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        services::{BootFiles, DiscInfo, State},
        storage::Origin,
    };

    #[test]
    fn generated_mail_files_match_layout_and_preserve_existing_data() {
        let files =
            BootFiles::new(0x1000050505358, &Default::default(), &Default::default()).unwrap();
        let disc = DiscInfo::extracted([0; 0x20], 0, 36);
        let mut state = State::new(&disc);
        state.boot_storage(Vec::new(), &files).unwrap();
        let storage = &mut state.storage;
        let path = |name: &str| format!("{ROOT}/{name}");
        let read = |storage: &crate::storage::Storage, name: &str| {
            storage.file_contents(&path(name)).unwrap().into_owned()
        };

        let cfg = read(storage, "nwc24msg.cfg");
        assert_eq!(cfg, read(storage, "nwc24msg.cbk"));
        assert_eq!(cfg.len(), 0x400);
        assert_eq!(
            &cfg[..32],
            b"WcCf\0\0\0\x08\0\0\0\x01\0\0\0\x01\0\0\0\0\0\0\0\x01@wii.com"
        );
        assert!(cfg[32..0x3fc].iter().all(|&byte| byte == 0));
        assert_eq!(&cfg[0x3fc..], &0xc63e1c47u32.to_be_bytes());

        for (name, length, entries, box_length) in [
            ("send", 0x4000, 127, 0x200000),
            ("recv", 0x8000, 255, 0x700000),
        ] {
            let control = read(storage, &format!("mbox/wc24{name}.ctl"));
            assert_eq!(control.len(), length as usize);
            assert_eq!(
                control[..32],
                [0x57635466u32, 4, 0, entries, 0, length, 1, 128]
                    .into_iter()
                    .flat_map(u32::to_be_bytes)
                    .collect::<Vec<_>>()
            );
            assert!(control[32..].iter().all(|&byte| byte == 0));

            let mailbox = path(&format!("mbox/wc24{name}.mbx"));
            assert_eq!(storage.usage(&mailbox), Ok((box_length / 16384, 1)));
            let handle = storage.open(&mailbox, true, true).unwrap();
            assert_eq!(storage.position(handle).unwrap(), (box_length, 0));
            assert_eq!(storage.read(handle, 8).unwrap(), b"VFF \0\0\0\0");
            storage.seek(handle, -2, Origin::End).unwrap();
            assert_eq!(storage.read(handle, 4).unwrap(), [0, 0]);
            storage.close(handle).unwrap();
        }
        assert!(storage.take_changes().iter().any(|change| matches!(
            change, Change::SparseFile { length: 0x700000, prefix, .. } if prefix == b"VFF "
        )));
        let fl = read(storage, "nwc24fl.bin");
        assert_eq!(fl.len(), 0x8460);
        assert_eq!(&fl[..16], b"WcFl\0\0\0\x02\0\0\0\x64\0\0\0\0");
        assert!(fl[16..].iter().all(|&byte| byte == 0));
        let fls = read(storage, "nwc24fls.bin");
        assert_eq!(fls.len(), 0x800);
        assert_eq!(&fls[..8], b"WcFs\0\0\0\x02");
        assert!(fls[8..].iter().all(|&byte| byte == 0));
        let dl = read(storage, "nwc24dl.bin");
        assert_eq!(dl.len(), 0xf800);
        assert_eq!(&dl[..8], b"WcDl\0\0\0\x01");
        assert_eq!(&dl[0x10..0x16], &[0, 32, 0, 8, 0, 120]);
        for (number, entry) in dl[0x800..].as_chunks::<0x200>().0.iter().enumerate() {
            assert_eq!(&entry[..3], &[0, number as u8, 0xff]);
            assert!(entry[3..].iter().all(|&byte| byte == 0));
        }
        assert_eq!(read(storage, "misc.bin"), [0; 0x400]);
        let existing = dense("misc.bin", vec![0xb5; 11]);
        state.boot_storage(vec![existing], &files).unwrap();
        assert_eq!(read(&state.storage, "misc.bin"), [0xb5; 11]);
    }
}
