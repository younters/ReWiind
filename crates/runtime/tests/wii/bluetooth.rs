use super::{
    services::{boot, finish, open},
    *,
};

const PATH: &str = "/dev/usb/oh1/57e/305";
const EVENT_SIZE: usize = 260;

fn buffer(slot: usize) -> u32 {
    0x20_000 + slot as u32 * 0x1000
}

fn vectors(m: &mut Machine, slot: usize, number: u32, inputs: &[&[u8]], data: &[u8]) -> u64 {
    let address = buffer(slot);
    let table = address + 0x400;
    let mut entries = Vec::new();
    m.write_physical(address, data).unwrap();
    for (i, field) in inputs.iter().enumerate() {
        let ptr = address + 0x200 + 4 * i as u32;
        m.write_physical(ptr, field).unwrap();
        entries.extend(ptr.to_be_bytes());
        entries.extend((field.len() as u32).to_be_bytes());
    }
    entries.extend(address.to_be_bytes());
    entries.extend((data.len() as u32).to_be_bytes());
    m.write_physical(table, &entries).unwrap();
    request(m, slot, [7, 0, 0, number, inputs.len() as u32, 1, table, 0]);
    submit(m, slot) + 100
}

fn transfer(m: &mut Machine, slot: usize, kind: [u8; 2], data: &[u8]) -> u64 {
    vectors(
        m,
        slot,
        0,
        &[
            &kind[..1],
            &kind[1..],
            &[0; 2],
            &[0; 2],
            &(data.len() as u16).to_le_bytes(),
            &[0],
        ],
        data,
    )
}

fn endpoint(m: &mut Machine, slot: usize, number: u32, endpoint: u8, size: usize) -> u64 {
    vectors(
        m,
        slot,
        number,
        &[&[endpoint], &(size as u16).to_be_bytes()],
        &vec![0xa5; size],
    )
}

fn hci(m: &mut Machine, opcode: u16, parameters: &[u8]) -> u64 {
    let mut packet = Vec::from(opcode.to_le_bytes());
    packet.push(parameters.len() as u8);
    packet.extend(parameters);
    let due = transfer(m, 0, [0x20, 0], &packet);
    finish(m, due, 0, 7, packet.len() as i32);
    due
}

fn check_event(m: &mut Machine, due: u64, slot: usize, bytes: &[u8]) {
    finish(m, due, slot, 7, bytes.len() as i32);
    assert_eq!(m.ram(buffer(slot), bytes.len()).unwrap(), bytes);
}

fn complete(opcode: u16, status: u8, returned: &[u8]) -> Vec<u8> {
    let [lo, hi] = opcode.to_le_bytes();
    let mut bytes = vec![0x0e, 4 + returned.len() as u8, 1, lo, hi, status];
    bytes.extend(returned);
    bytes
}

#[test]
fn bluetooth_guest_command_table_translated_and_fallback() {
    let addr = [1, 2, 3, 4, 5, 6];
    let mut keys = vec![1];
    keys.extend(addr);
    keys.extend([0xa9; 16]);
    let mut read_keys = Vec::from(addr);
    read_keys.push(0);
    let mut key_event = vec![0x15, 23, 1];
    key_event.extend(&keys[1..]);
    let cases: &[(u16, &[u8], u8, &[u8])] = &[
        (0x0401, &[0x33, 0x8b, 0x9e, 1, 0], 0, &[]),
        (0x0402, &[], 0, &[]),
        (0x0405, &[0; 13], 0, &[]),
        (0x0406, &[0; 3], 2, &[]),
        (0x0408, &addr, 2, &addr),
        (0x0409, &[0; 7], 2, &[]),
        (0x040a, &[0; 7], 2, &[]),
        (0x040b, &[0; 22], 0, &[0; 6]),
        (0x040c, &addr, 0, &addr),
        (0x040d, &[0; 23], 0, &[0; 6]),
        (0x040e, &addr, 0, &addr),
        (0x0419, &[0; 10], 0, &[]),
        (0x041b, &[0; 2], 2, &[]),
        (0x041d, &[0; 2], 2, &[]),
        (0x0c01, &[0; 8], 0, &[]),
        (0x0c03, &[], 0, &[]),
        (0x0c05, &[0], 0, &[]),
        (0x0c0a, &[1], 0, &[]),
        (0x0c09, &[], 0, &[1]),
        (0x0c11, &keys, 0, &[1]),
        (0x0c0d, &read_keys, 0, &[255, 0, 1, 0]),
        (0x0c12, &read_keys, 0, &[1, 0]),
        (0x0c13, &[0xab; 248], 0, &[]),
        (0x0c14, &[], 0, &[0xab; 248]),
        (0x0c16, &[0; 2], 0, &[]),
        (0x0c18, &[0; 2], 0, &[]),
        (0x0c1a, &[3], 0, &[]),
        (0x0c19, &[], 0, &[3]),
        (0x0c1c, &[0; 4], 0, &[]),
        (0x0c1e, &[0; 4], 0, &[]),
        (0x0c20, &[0], 0, &[]),
        (0x0c22, &[0], 0, &[]),
        (0x0c24, &[1, 2, 3], 0, &[]),
        (0x0c23, &[], 0, &[1, 2, 3]),
        (0x0c26, &[0; 2], 0, &[]),
        (0x0c2d, &[0; 3], 2, &[0; 3]),
        (0x0c31, &[0], 0, &[]),
        (0x0c33, &[0; 7], 0, &[]),
        (0x0c3a, &[0], 0, &[]),
        (0x0c37, &[0; 4], 2, &[0; 2]),
        (0x0c43, &[0], 0, &[]),
        (0x0c45, &[0], 0, &[]),
        (0x0c47, &[0], 0, &[]),
        (0x080d, &[0; 4], 2, &[0; 2]),
        (0x080f, &[0; 2], 0, &[]),
        (0x1001, &[], 0, &[3, 0x0a, 4, 3, 0x0f, 0, 0x61, 0x20]),
        (
            0x1003,
            &[],
            0,
            &[0xff, 0xff, 0x8d, 0xfe, 0x9b, 0xf9, 0, 0x80],
        ),
        (0x1005, &[], 0, &[0x53, 1, 64, 10, 0, 0, 0]),
        (0x1009, &[], 0, &[0x52, 0x4f, 0x50, 0x7d, 0x1a, 0]),
        (0xfc4c, &[1, 2], 0, &[]),
        (0xfc4f, &[], 0, &[]),
        (0xfc5a, &[], 0, &[]),
        (0xfcff, &[], 0, &[]),
    ];
    let mut logs = Vec::new();
    for fallback in [false, true] {
        let log = Log::default();
        let mut m = boot(log.clone(), false);
        m.force_fallback(fallback);
        open(&mut m, PATH, 0);
        open(&mut m, PATH, -2);
        hci(&mut m, 0x0c35, &[0]);
        for (i, &(opcode, parameters, status, returned)) in cases.iter().enumerate() {
            let [lo, hi] = opcode.to_le_bytes();
            let event = if matches!(
                opcode,
                0x0401 | 0x0405 | 0x0406 | 0x0409 | 0x040a | 0x0419 | 0x041b | 0x041d
            ) {
                vec![0x0f, 4, status, 1, lo, hi]
            } else {
                complete(opcode, status, returned)
            };
            if i % 2 == 0 && opcode != 0x0c0d {
                let due = endpoint(&mut m, 1, 2, 0x81, EVENT_SIZE);
                at(&mut m, due);
                assert_eq!(get(&mut m, BLOCKS[1], 4), 7);
                hci(&mut m, opcode, parameters);
                let due = m.time;
                check_event(&mut m, due, 1, &event);
            } else {
                hci(&mut m, opcode, parameters);
                let due = endpoint(&mut m, 1, 2, 0x81, EVENT_SIZE);
                if opcode == 0x0c0d {
                    check_event(&mut m, due, 1, &key_event);
                    let due = endpoint(&mut m, 1, 2, 0x81, EVENT_SIZE);
                    check_event(&mut m, due, 1, &event);
                } else {
                    check_event(&mut m, due, 1, &event);
                }
            }
        }
        for (opcode, parameters, delay, event) in [
            (
                0x0401,
                &[0x33, 0x8b, 0x9e, 1, 0][..],
                1_280_000,
                vec![1, 1, 0],
            ),
            (
                0x0405,
                &[0; 13][..],
                5_120_000,
                vec![3, 11, 4, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0],
            ),
            (0x0419, &[0; 10][..], 5_120_000, {
                let mut bytes = vec![7, 255, 4];
                bytes.resize(257, 0);
                bytes
            }),
        ] {
            let due = hci(&mut m, opcode, parameters) + delay;
            let first = endpoint(&mut m, 1, 2, 0x81, EVENT_SIZE);
            let [lo, hi] = opcode.to_le_bytes();
            check_event(&mut m, first, 1, &[0x0f, 4, 0, 1, lo, hi]);
            let second = endpoint(&mut m, 2, 2, 0x81, EVENT_SIZE);
            at(&mut m, second);
            at(&mut m, due - 1);
            assert_eq!(get(&mut m, BLOCKS[2], 4), 7);
            check_event(&mut m, due, 2, &event);
        }
        assert_eq!(m.translated == 0, fallback);
        assert_eq!(m.fallback == 0, !fallback);
        logs.push(log);
    }
    assert_eq!(*logs[0].0.borrow(), *logs[1].0.borrow());
}

#[test]
fn bluetooth_waiting_reads_reset_close_and_restore() {
    let log = Log::default();
    let mut m = boot(log, false);
    open(&mut m, PATH, 0);
    let bulk = endpoint(&mut m, 3, 1, 0x82, 32);
    at(&mut m, bulk + 1);
    let due = endpoint(&mut m, 1, 2, 0x81, 2);
    at(&mut m, due + 1);
    let due = endpoint(&mut m, 2, 2, 0x81, EVENT_SIZE);
    at(&mut m, due + 1);
    let state = m.save_state().unwrap();
    let check = |m: &mut Machine| {
        hci(m, 0x0c1a, &[3]);
        check_event(m, m.time, 1, &[0x0e, 4]);
        hci(m, 0x0c19, &[]);
        check_event(m, m.time, 2, &complete(0x0c19, 0, &[3]));
    };
    check(&mut m);
    m.restore_state(&state).unwrap();
    check(&mut m);
    drop(state);

    hci(&mut m, 0x1001, &[]);
    hci(&mut m, 0x0401, &[0x33, 0x8b, 0x9e, 1, 0]);
    let state = m.save_state().unwrap();
    m.restore_state(&state).unwrap();
    drop(state);
    hci(&mut m, 0x0c03, &[]);
    let due = endpoint(&mut m, 1, 2, 0x81, EVENT_SIZE);
    check_event(&mut m, due, 1, &complete(0x0c03, 0, &[]));

    let due = endpoint(&mut m, 1, 2, 0x81, EVENT_SIZE);
    at(&mut m, due + 1);
    request(&mut m, 2, [6, 0, 0, 26, 0, 0, 0, 0]);
    let ack = submit(&mut m, 2);
    at(&mut m, ack + 101);
    request(&mut m, 0, [2, 0, 0, 0, 0, 0, 0, 0]);
    let ack = submit(&mut m, 0);
    let state = m.save_state().unwrap();
    m.restore_state(&state).unwrap();
    finish(&mut m, ack + 100, 3, 7, -6);
    let due = m.time;
    finish(&mut m, due, 1, 7, -6);
    let due = m.time;
    finish(&mut m, due, 2, 6, -6);
    let due = m.time;
    finish(&mut m, due, 0, 2, 0);
    open(&mut m, PATH, 0);
}

#[test]
fn bluetooth_guest_bad_requests_and_diagnostics() {
    let log = Log::default();
    let mut m = boot(log.clone(), false);
    open(&mut m, PATH, 0);
    for (number, endpoint_address) in [(1, 0x81), (2, 0x82), (3, 0x82), (26, 0x81)] {
        let due = endpoint(&mut m, 0, number, endpoint_address, 5);
        finish(&mut m, due, 0, 7, -4);
    }
    for (inputs, data) in [
        (&[&[0x81][..]][..], &[0][..]),
        (&[&[0x81, 0][..], &[0, 1]][..], &[0][..]),
        (&[&[0x81][..], &[1, 0]][..], &[0][..]),
    ] {
        let due = vectors(&mut m, 0, 2, inputs, data);
        finish(&mut m, due, 0, 7, -4);
    }
    for _ in 0..2 {
        let due = endpoint(&mut m, 0, 1, 0x02, 5);
        finish(&mut m, due, 0, 7, 5);
        hci(&mut m, 0xffff, &[]);
        let due = endpoint(&mut m, 1, 2, 0x81, EVENT_SIZE);
        check_event(&mut m, due, 1, &complete(0xffff, 1, &[]));
        let due = transfer(&mut m, 0, [0x20, 0], &[9, 0x10, 1]);
        finish(&mut m, due, 0, 7, 3);
        let due = endpoint(&mut m, 1, 2, 0x81, EVENT_SIZE);
        check_event(&mut m, due, 1, &complete(0x1009, 0x12, &[]));
    }
    let due = transfer(&mut m, 0, [0x20, 1], &[9, 0x10, 0]);
    finish(&mut m, due, 0, 7, 3);
    hci(&mut m, 0x1005, &[]);
    let due = endpoint(&mut m, 1, 2, 0x81, EVENT_SIZE);
    check_event(
        &mut m,
        due,
        1,
        &complete(0x1005, 0, &[0x53, 1, 64, 10, 0, 0, 0]),
    );
    let lines = log.0.borrow();
    for prefix in [
        "bluetooth dropped",
        "bluetooth unknown opcode",
        "bluetooth bad command length",
    ] {
        assert_eq!(lines.iter().filter(|s| s.starts_with(prefix)).count(), 1);
    }
}

#[test]
fn bluetooth_close_rejects_a_second_in_flight_close_and_cancels_a_late_read() {
    let mut m = boot(Log::default(), false);
    open(&mut m, PATH, 0);
    request(&mut m, 0, [2, 0, 0, 0, 0, 0, 0, 0]);
    request(&mut m, 1, [2, 0, 0, 0, 0, 0, 0, 0]);
    let close = submit(&mut m, 0) + 100;
    let second = submit(&mut m, 1) + 100;
    let read = endpoint(&mut m, 2, 2, 0x81, EVENT_SIZE);
    finish(&mut m, close, 0, 2, 0);
    finish(&mut m, second, 1, 2, -4);
    finish(&mut m, read, 2, 7, -6);
    open(&mut m, PATH, 0);
}

const REMOTE: [u8; 6] = [0x51, 0x4f, 0x50, 0xab, 0x17, 0];

fn read_event(m: &mut Machine, earliest: u64, bytes: &[u8]) {
    let due = endpoint(m, 1, 2, 0x81, EVENT_SIZE);
    check_event(m, due.max(earliest), 1, bytes);
}

fn acl_packet(flags: u8, bytes: &[u8]) -> Vec<u8> {
    let mut packet = vec![1, flags];
    packet.extend((bytes.len() as u16).to_le_bytes());
    packet.extend(bytes);
    packet
}

fn l2cap_frame(cid: u16, bytes: &[u8]) -> Vec<u8> {
    let mut frame = (bytes.len() as u16).to_le_bytes().to_vec();
    frame.extend(cid.to_le_bytes());
    frame.extend(bytes);
    frame
}

fn acl_write(m: &mut Machine, flags: u8, bytes: &[u8]) -> u64 {
    let packet = acl_packet(flags, bytes);
    let due = vectors(
        m,
        0,
        1,
        &[&[2], &(packet.len() as u16).to_be_bytes()],
        &packet,
    );
    finish(m, due, 0, 7, packet.len() as i32);
    read_event(m, due + 500, &[0x13, 5, 1, 1, 1, 1, 0]);
    due
}

fn acl_read(m: &mut Machine, earliest: u64, cid: u16, bytes: &[u8]) {
    let packet = acl_packet(0x21, &l2cap_frame(cid, bytes));
    let due = endpoint(m, 2, 1, 0x82, 80);
    check_event(m, earliest.max(due), 2, &packet);
}

fn signal_write(m: &mut Machine, bytes: &[u8]) -> u64 {
    acl_write(m, 0x21, &l2cap_frame(1, bytes))
}

fn roundtrip(m: &mut Machine) {
    let state = m.save_state().unwrap();
    m.restore_state(&state).unwrap();
}

fn check_camera_projection(m: &mut Machine, log: &Log, initial: u64) {
    use alchemii_wii::remote::{Input, Pointer};

    let send = |m: &mut Machine, report: &[u8]| acl_write(m, 0x21, &l2cap_frame(0x41, report));
    let read_next = |m: &mut Machine, report: &[u8]| {
        let next = initial + ((m.time - initial) / 10_000 + 1) * 10_000;
        acl_read(m, next, 0x61, report);
    };
    send(m, &[0xa2, 0x13, 4]);
    send(m, &[0xa2, 0x1a, 4]);
    let mut format = vec![0xa2, 0x16, 4, 0xb0, 0, 0x33, 1, 3];
    format.resize(23, 0);
    send(m, &format);
    read_next(m, &[0xa1, 0x22, 0, 0, 0x16, 0]);

    let mut data = vec![0xa1, 0x33, 0, 0, 0x80, 0x80, 0x9a];
    data.resize(19, 0xff);
    send(m, &[0xa2, 0x12, 0, 0x33]);
    read_next(m, &data);

    open(m, "/shared2/sys/SYSCONF", 1);
    let config = alchemii_wii::sysconf(&Default::default());
    let write_setting = |m: &mut Machine, name: &[u8], value| {
        let offset = config
            .windows(name.len())
            .position(|item| item == name)
            .unwrap()
            + name.len();
        request(m, 0, [5, 0, 1, offset as u32, 0, 0, 0, 0]);
        let due = submit(m, 0) + 100;
        finish(m, due, 0, 5, offset as i32);
        let address = buffer(0);
        m.write_physical(address, &[value]).unwrap();
        request(m, 0, [4, 0, 1, address, 1, 0, 0, 0]);
        let due = submit(m, 0) + 100;
        finish(m, due, 0, 4, 1);
    };
    for (bar, y, high) in [(0, 210, 0x00), (1, 213, 0x40)] {
        write_setting(m, b"BT.BAR", bar);
        for aspect in [0, 1] {
            write_setting(m, b"IPL.AR", aspect);
            *log.1.borrow_mut() = Some(Input {
                pointer: Pointer::picture([0.5, 0.5]),
                ..Input::default()
            });
            data[7..13].copy_from_slice(&[0x80, y, high | 0x12, 0x80, y, high | 0x22]);
            read_next(m, &data);

            *log.1.borrow_mut() = Some(Input {
                pointer: Some(Pointer::Plain([0.5, 0.5])),
                ..Input::default()
            });
            data[7..13].copy_from_slice(&[0x80, 0x44, 0x52, 0x80, 0x44, 0x62]);
            read_next(m, &data);

            *log.1.borrow_mut() = Some(Input::default());
            data[7..13].fill(0xff);
            read_next(m, &data);
        }
    }
    *log.1.borrow_mut() = Some(Input {
        pointer: Pointer::picture([0.5, 0.5]),
        ..Input::default()
    });
    data[7..13].copy_from_slice(&[0x80, 213, 0x52, 0x80, 213, 0x62]);
    read_next(m, &data);
    write_setting(m, b"BT.BAR", 2);
    data[7..13].copy_from_slice(&[0x80, 210, 0x12, 0x80, 210, 0x22]);
    read_next(m, &data);
}

#[test]
fn remote_usb_link_fragmented_hid_and_reconnect_match_in_both_executors() {
    use alchemii_wii::remote::{Buttons, Input};

    let mut logs = Vec::new();
    for fallback in [false, true] {
        let log = Log::default();
        let mut m = boot(log.clone(), false);
        m.force_fallback(fallback);
        *log.1.borrow_mut() = Some(Input::default());
        open(&mut m, PATH, 0);
        let scan = hci(&mut m, 0x0c1a, &[2]);
        read_event(&mut m, scan, &complete(0x0c1a, 0, &[]));
        let mut connection_request = vec![4, 10];
        connection_request.extend(REMOTE);
        connection_request.extend([4, 0x25, 0, 1]);
        roundtrip(&mut m);
        read_event(&mut m, scan + 500_000, &connection_request);

        let mut address_role = REMOTE.to_vec();
        address_role.push(0);
        let accept = hci(&mut m, 0x0409, &address_role);
        read_event(&mut m, accept, &[0x0f, 4, 0, 1, 9, 4]);
        let mut role = vec![0x12, 8, 0];
        role.extend(&address_role);
        read_event(&mut m, accept + 1_000, &role);
        let mut connected = vec![3, 11, 0, 1, 1];
        connected.extend(REMOTE);
        connected.extend([1, 0]);
        roundtrip(&mut m);
        read_event(&mut m, accept + 2_000, &connected);
        roundtrip(&mut m);
        acl_read(&mut m, accept + 4_000, 1, &[2, 1, 4, 0, 0x11, 0, 0x40, 0]);

        let auth = hci(&mut m, 0x0411, &[1, 1]);
        read_event(&mut m, auth, &[0x0f, 4, 0, 1, 0x11, 4]);
        let mut key_request = vec![0x17, 6];
        key_request.extend(REMOTE);
        read_event(&mut m, auth + 1_000, &key_request);
        let key = hci(&mut m, 0x040b, &[REMOTE.as_slice(), &[0xdd; 16]].concat());
        read_event(&mut m, key, &complete(0x040b, 0, &REMOTE));
        read_event(&mut m, key + 1_000, &[6, 3, 0, 1, 1]);

        signal_write(&mut m, &[3, 1, 8, 0, 0x60, 0, 0x40, 0, 1, 0, 0, 0]);
        signal_write(&mut m, &[3, 1, 8, 0, 0x60, 0, 0x40, 0, 0, 0, 0, 0]);
        acl_read(&mut m, 0, 1, &[4, 2, 8, 0, 0x60, 0, 0, 0, 1, 2, 0x80, 2]);
        signal_write(&mut m, &[4, 7, 8, 0, 0x40, 0, 0, 0, 1, 2, 0x80, 1]);
        acl_read(
            &mut m,
            0,
            1,
            &[5, 7, 10, 0, 0x60, 0, 0, 0, 0, 0, 1, 2, 0x80, 1],
        );
        roundtrip(&mut m);
        signal_write(&mut m, &[5, 2, 6, 0, 0x40, 0, 0, 0, 0, 0]);
        acl_read(&mut m, 0, 1, &[2, 3, 4, 0, 0x13, 0, 0x41, 0]);
        signal_write(&mut m, &[3, 3, 8, 0, 0x61, 0, 0x41, 0, 0, 0, 0, 0]);
        acl_read(&mut m, 0, 1, &[4, 4, 8, 0, 0x61, 0, 0, 0, 1, 2, 0x80, 2]);
        signal_write(&mut m, &[4, 8, 4, 0, 0x41, 0, 0, 0]);
        acl_read(&mut m, 0, 1, &[5, 8, 6, 0, 0x61, 0, 0, 0, 0, 0]);
        let ready = signal_write(&mut m, &[5, 4, 6, 0, 0x41, 0, 0, 0, 0, 0]);
        let initial = ready + 10_000;
        acl_read(&mut m, initial, 0x61, &[0xa1, 0x30, 0, 0]);

        let output = l2cap_frame(0x41, &[0xa2, 0x15, 0]);
        acl_write(&mut m, 0x21, &output[..2]);
        roundtrip(&mut m);
        acl_write(&mut m, 0x11, &output[2..]);
        acl_read(
            &mut m,
            initial + 10_000,
            0x61,
            &[0xa1, 0x20, 0, 0, 0, 0, 0, 200],
        );

        check_camera_projection(&mut m, &log, initial);

        let due = hci(&mut m, 0x0406, &[1, 1, 0x13]);
        read_event(&mut m, due, &[0x0f, 4, 0, 1, 6, 4]);
        read_event(&mut m, due + 1_000, &[5, 4, 0, 1, 1, 0x16]);
        let idle_until = m.time + 500_001;
        at(&mut m, idle_until);
        let due = hci(&mut m, 0x0c19, &[]);
        read_event(&mut m, due, &complete(0x0c19, 0, &[2]));
        *log.1.borrow_mut() = Some(Input {
            buttons: Buttons(Buttons::A),
            ..Default::default()
        });
        let due = hci(&mut m, 0x0c19, &[]);
        read_event(&mut m, due, &connection_request);
        read_event(&mut m, due, &complete(0x0c19, 0, &[2]));
        assert_eq!(m.translated == 0, fallback);
        assert_eq!(m.fallback == 0, !fallback);
        logs.push(log);
    }
    assert_eq!(*logs[0].0.borrow(), *logs[1].0.borrow());
}

fn guest_link_status(m: &mut Machine, opcode: u16, parameters: &[u8]) -> u64 {
    let due = hci(m, opcode, parameters);
    let [lo, hi] = opcode.to_le_bytes();
    read_event(m, due, &[0x0f, 4, 0, 1, lo, hi]);
    due
}

fn guest_link_commands(m: &mut Machine) {
    let cases: &[(u16, &[u8], &[u8])] = &[
        (0x0413, &[1, 1, 1], &[8, 4, 0, 1, 1, 1]),
        (
            0x041b,
            &[1, 1],
            &[0x0b, 11, 0, 1, 1, 0xbc, 2, 4, 0x38, 8, 0, 0, 0],
        ),
        (0x041d, &[1, 1], &[0x0c, 8, 0, 1, 1, 2, 0xf, 0, 0x29, 2]),
        (0x041f, &[1, 1], &[0x1c, 5, 0, 1, 1, 0, 0]),
        (0x040f, &[1, 1, 0x18, 0xcc], &[0x1d, 5, 0, 1, 1, 0x18, 0xcc]),
        (
            0x080b,
            &[0x51, 0x4f, 0x50, 0xab, 0x17, 0, 1],
            &[0x12, 8, 0, 0x51, 0x4f, 0x50, 0xab, 0x17, 0, 1],
        ),
        (
            0x0803,
            &[1, 1, 8, 0, 8, 0, 1, 0, 0, 0],
            &[0x14, 6, 0, 1, 1, 2, 8, 0],
        ),
        (0x0804, &[1, 1], &[0x14, 6, 0, 1, 1, 0, 0, 0]),
        (
            0x0807,
            &[
                1, 1, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17,
            ],
            &[
                0x0d, 21, 0, 1, 1, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17,
            ],
        ),
    ];
    for &(opcode, parameters, event) in cases {
        let due = guest_link_status(m, opcode, parameters);
        roundtrip(m);
        read_event(m, due + 1_000, event);
    }
    for opcode in [0x080d, 0x0c28, 0x0c37, 0x0c2d] {
        let due = hci(m, opcode, &[1, 1, 0, 0]);
        let returned: &[u8] = if opcode == 0x0c2d {
            &[1, 1, 0]
        } else {
            &[1, 1]
        };
        read_event(m, due, &complete(opcode, 0, returned));
    }

    for negative in [true, false] {
        let due = guest_link_status(m, 0x0411, &[1, 1]);
        read_event(m, due + 1_000, &[&[0x17, 6][..], &REMOTE].concat());
        let due = hci(m, 0x040c, &REMOTE);
        read_event(m, due, &complete(0x040c, 0, &REMOTE));
        read_event(m, due + 1_000, &[&[0x16, 6][..], &REMOTE].concat());
        roundtrip(m);
        if negative {
            let due = hci(m, 0x040e, &REMOTE);
            read_event(m, due, &complete(0x040e, 0, &REMOTE));
            read_event(m, due + 1_000, &[6, 3, 6, 1, 1]);
        } else {
            let due = hci(m, 0x040d, &[&REMOTE[..], &[0; 17]].concat());
            read_event(m, due, &complete(0x040d, 0, &REMOTE));
            read_event(
                m,
                due + 1_000,
                &[&[0x18, 23], &REMOTE[..], &[1; 16], &[0]].concat(),
            );
            read_event(m, due + 2_000, &[6, 3, 0, 1, 1]);
        }
    }
}

#[test]
fn remote_overlapping_channels_and_rejection_match_in_both_executors() {
    use alchemii_wii::remote::{Buttons, Input};

    for fallback in [false, true] {
        let log = Log::default();
        let mut m = boot(log.clone(), false);
        m.force_fallback(fallback);
        *log.1.borrow_mut() = Some(Input {
            buttons: Buttons(Buttons::TWO),
            ..Default::default()
        });
        open(&mut m, PATH, 0);
        let name = guest_link_status(&mut m, 0x0419, &[&REMOTE[..], &[0; 4]].concat());
        let mut name_event = vec![7, 255, 0];
        name_event.extend(REMOTE);
        name_event.extend(b"Nintendo RVL-CNT-01");
        name_event.resize(257, 0);
        roundtrip(&mut m);
        read_event(&mut m, name + 1_000, &name_event);
        let scan = hci(&mut m, 0x0c1a, &[2]);
        read_event(&mut m, scan, &complete(0x0c1a, 0, &[]));
        let mut connection_request = vec![4, 10];
        connection_request.extend(REMOTE);
        connection_request.extend([4, 0x25, 0, 1]);
        read_event(&mut m, scan, &connection_request);

        let mut address_reason = REMOTE.to_vec();
        address_reason.push(0x0f);
        let reject = hci(&mut m, 0x040a, &address_reason);
        read_event(&mut m, reject, &[0x0f, 4, 0, 1, 0x0a, 4]);
        read_event(
            &mut m,
            reject + 1_000,
            &[3, 11, 0x0f, 0, 0, 0x51, 0x4f, 0x50, 0xab, 0x17, 0, 1, 0],
        );
        roundtrip(&mut m);
        read_event(&mut m, reject + 10_000_000, &connection_request);

        let mut create_parameters = REMOTE.to_vec();
        create_parameters.extend([0; 7]);
        let create = hci(&mut m, 0x0405, &create_parameters);
        read_event(&mut m, create, &[0x0f, 4, 0, 1, 5, 4]);
        roundtrip(&mut m);
        read_event(
            &mut m,
            create + 20_000,
            &[3, 11, 0, 1, 1, 0x51, 0x4f, 0x50, 0xab, 0x17, 0, 1, 0],
        );

        let mut ready = 0;
        for (offset, psm) in [0x11, 0x13].into_iter().enumerate() {
            let connection = 2 * offset as u8 + 1;
            let configuration = connection + 1;
            let local = 0x40 + offset as u8;
            let remote = 0x70 + offset as u8;
            acl_read(
                &mut m,
                if offset == 0 { create + 22_000 } else { 0 },
                1,
                &[2, connection, 4, 0, psm, 0, local, 0],
            );
            signal_write(&mut m, &[2, 0x33, 4, 0, psm, 0, remote, 0]);
            acl_read(
                &mut m,
                0,
                1,
                &[3, 0x33, 8, 0, local, 0, remote, 0, 0, 0, 0, 0],
            );
            acl_read(
                &mut m,
                0,
                1,
                &[4, configuration, 8, 0, remote, 0, 0, 0, 1, 2, 0x80, 2],
            );
            signal_write(
                &mut m,
                &[3, connection, 8, 0, remote, 0, local, 0, 0, 0, 0, 0],
            );
            signal_write(&mut m, &[4, 0x34, 4, 0, local, 0, 0, 0]);
            acl_read(&mut m, 0, 1, &[5, 0x34, 6, 0, remote, 0, 0, 0, 0, 0]);
            roundtrip(&mut m);
            ready = signal_write(&mut m, &[5, configuration, 6, 0, local, 0, 0, 0, 0, 0]);
        }
        let output = endpoint(&mut m, 2, 1, 0x82, 80);
        at(&mut m, output + 1);
        roundtrip(&mut m);
        let packet = acl_packet(0x21, &l2cap_frame(0x71, &[0xa1, 0x30, 0, 1]));
        check_event(&mut m, ready + 10_000, 2, &packet);
        acl_write(&mut m, 0x21, &l2cap_frame(0x40, &[0x52, 0x15, 0]));
        acl_read(&mut m, 0, 0x70, &[0]);
        acl_read(
            &mut m,
            ready + 20_000,
            0x71,
            &[0xa1, 0x20, 0, 1, 0, 0, 0, 200],
        );
        guest_link_commands(&mut m);
        for (request, response) in [
            (&[8, 5, 2, 0, 0xef, 0xfe][..], &[9, 5, 2, 0, 0xef, 0xfe][..]),
            (
                &[10, 6, 2, 0, 2, 0][..],
                &[11, 6, 8, 0, 2, 0, 0, 0, 0, 0, 0, 0][..],
            ),
            (&[10, 7, 2, 0, 3, 0][..], &[11, 7, 4, 0, 3, 0, 1, 0][..]),
            (&[0xff, 8, 0, 0][..], &[1, 8, 2, 0, 0, 0][..]),
        ] {
            signal_write(&mut m, request);
            acl_read(&mut m, 0, 1, response);
        }
        signal_write(&mut m, &[2, 0x33, 4, 0, 1, 0, 0x72, 0]);
        acl_read(&mut m, 0, 1, &[3, 0x33, 8, 0, 0x42, 0, 0x72, 0, 0, 0, 0, 0]);
        acl_read(&mut m, 0, 1, &[4, 5, 8, 0, 0x72, 0, 0, 0, 1, 2, 0x80, 2]);
        acl_write(&mut m, 0x21, &l2cap_frame(0x42, &[2, 0x12, 0x34, 0, 0]));
        acl_read(&mut m, 0, 0x72, &[1, 0x12, 0x34, 0, 2, 0, 3]);
        signal_write(&mut m, &[6, 9, 4, 0, 0x42, 0, 0x72, 0]);
        acl_read(&mut m, 0, 1, &[7, 9, 4, 0, 0x42, 0, 0x72, 0]);
        acl_write(&mut m, 0x21, &l2cap_frame(0x40, &[0x42]));
        acl_read(&mut m, 0, 0x70, &[3]);

        *log.1.borrow_mut() = None;
        let due = hci(&mut m, 0x0c19, &[]);
        read_event(&mut m, due, &[5, 4, 0, 1, 1, 0x15]);
        read_event(&mut m, due, &complete(0x0c19, 0, &[2]));
        assert_eq!(m.translated == 0, fallback);
        assert_eq!(m.fallback == 0, !fallback);
    }
}

#[test]
fn dedicated_radio_orders_sync_and_bulk_without_emulated_completions() {
    use alchemii_runtime::hw::Radio;
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };
    #[derive(Default)]
    struct Fake {
        received: Mutex<[VecDeque<Vec<u8>>; 2]>,
        sent: Mutex<Vec<(bool, Vec<u8>)>>,
        delivered: Mutex<Vec<(bool, Vec<u8>)>>,
    }
    impl Radio for Fake {
        fn sync(&self) {
            self.received.lock().unwrap()[1].push_back(vec![255, 1, 8]);
        }
        fn clear(&self) {
            *self.received.lock().unwrap() = Default::default();
        }
        fn send(&self, command: bool, data: &[u8]) -> i32 {
            self.sent.lock().unwrap().push((command, data.to_vec()));
            if data.len() == 9 {
                -4
            } else {
                data.len() as i32
            }
        }
        fn delivered(&self, event: bool, data: &[u8]) {
            self.delivered.lock().unwrap().push((event, data.to_vec()));
        }
        fn receive(&self, event: bool) -> Option<Vec<u8>> {
            self.received.lock().unwrap()[event as usize].pop_front()
        }
    }
    let radio = Arc::new(Fake::default());
    let log = Log(Default::default(), Default::default(), Some(radio.clone()));
    let mut m = boot(log, false);
    open(&mut m, PATH, 0);
    hci(&mut m, 0x1001, &[]);
    let due = endpoint(&mut m, 0, 1, 2, 5);
    finish(&mut m, due, 0, 7, 5);
    assert_eq!(
        *radio.sent.lock().unwrap(),
        [(true, vec![1, 16, 0]), (false, vec![0xa5; 5])]
    );
    let bulk = endpoint(&mut m, 3, 1, 0x82, 6);
    at(&mut m, bulk + 1);
    let read = endpoint(&mut m, 1, 2, 0x81, 2);
    at(&mut m, read + 1001);
    radio.sync();
    check_event(&mut m, read + 1500, 1, &[255, 1]);
    radio.sync();
    let due = endpoint(&mut m, 2, 2, 0x81, EVENT_SIZE);
    check_event(&mut m, due, 2, &[255, 1, 8]);
    radio.received.lock().unwrap()[0].push_back(vec![1, 0, 1, 0, 42]);
    check_event(&mut m, due + 500, 3, &[1, 0, 1, 0, 42]);
    assert_eq!(
        *radio.delivered.lock().unwrap(),
        [
            (true, vec![255, 1]),
            (true, vec![255, 1, 8]),
            (false, vec![1, 0, 1, 0, 42])
        ]
    );
    let due = endpoint(&mut m, 0, 1, 2, 9);
    finish(&mut m, due, 0, 7, -4);
    assert_eq!(radio.sent.lock().unwrap().len(), 3);
    let read = endpoint(&mut m, 1, 2, 0x81, EVENT_SIZE);
    at(&mut m, read + 1001);
    request(&mut m, 0, [2, 0, 0, 0, 0, 0, 0, 0]);
    let ack = submit(&mut m, 0);
    finish(&mut m, ack + 100, 1, 7, -6);
    let due = m.time;
    finish(&mut m, due, 0, 2, 0);
}
