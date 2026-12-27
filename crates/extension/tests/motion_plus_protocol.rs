#![allow(clippy::unwrap_used)]
use alchemii_extension::{Block, KeySource, Kind, Port};

const X: [u8; 64] = [
    0x10, 0xaa, 0xbc, 0x48, 0x37, 0x0d, 0xdf, 0xbc, 0x33, 0xa5, 0xcd, 0xf1, 0x40, 0x85, 0x57, 0x9f,
    0x78, 0x6c, 0x44, 0x3c, 0xd4, 0xd6, 0x29, 0x5f, 0x61, 0xe3, 0xae, 0xff, 0x17, 0x5e, 0x2c, 0xfd,
    0xe7, 0xc7, 0x50, 0xa4, 0x98, 0xf5, 0x05, 0xab, 0x8e, 0x9e, 0x51, 0xe3, 0xc5, 0x92, 0x71, 0x46,
    0x2b, 0xe8, 0x7a, 0xfa, 0xbc, 0x40, 0x49, 0x4f, 0x96, 0x19, 0x06, 0xac, 0x31, 0x19, 0x00, 0x00,
];
const Y0: [u8; 64] = [
    0x44, 0x43, 0x42, 0x41, 0x2d, 0x36, 0x32, 0x30, 0x32, 0x2d, 0x45, 0x47, 0x4e, 0x45, 0x4c, 0x4c,
    0x41, 0x48, 0x43, 0x2d, 0x50, 0x4d, 0x2d, 0x45, 0x53, 0x49, 0x4f, 0x50, 0x52, 0x4f, 0x50, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];
const Y1: [u8; 64] = [
    0x6d, 0xae, 0x7a, 0x4e, 0x6a, 0x86, 0x53, 0x50, 0xa8, 0x18, 0xeb, 0x97, 0xe1, 0x26, 0x28, 0x51,
    0x6d, 0xb9, 0x23, 0x13, 0xc3, 0xb7, 0x89, 0xc7, 0x92, 0x5e, 0x21, 0x30, 0x02, 0x92, 0x48, 0x5b,
    0xf8, 0xac, 0x0c, 0xb6, 0xd5, 0x87, 0xe0, 0x4b, 0xf5, 0x2f, 0xf4, 0xa8, 0xa3, 0x27, 0xff, 0xfe,
    0xa0, 0x97, 0x48, 0x6d, 0x13, 0x6b, 0x2d, 0x65, 0x62, 0xcd, 0xdc, 0x7a, 0x83, 0x08, 0x02, 0x2e,
];

fn no_keys() -> KeySource<'static> {
    &|_| None
}

fn started(kind: Kind) -> Port {
    let mut port = Port::new();
    port.plug(kind, true);
    port.write(Block::Motion, 0xF0, &[0x55]).unwrap();
    port.write(Block::Motion, 0xFE, &[4]).unwrap();
    port.advance(20_000);
    while port.take_status_event().is_some() {}
    port
}

fn answers(port: &mut Port) -> [u8; 64] {
    let mut bytes = [0; 64];
    port.read(Block::Standard, 0x50, &mut bytes, no_keys())
        .unwrap();
    bytes
}

fn stage(port: &mut Port) -> u8 {
    let mut value = [0];
    port.read(Block::Standard, 0xF7, &mut value, no_keys())
        .unwrap();
    value[0]
}

#[test]
fn activation_is_hidden_for_20ms_and_reports_edges() {
    let mut port = Port::new();
    port.plug(Kind::Nunchuk, true);
    while port.take_status_event().is_some() {}
    port.write(Block::Motion, 0xF0, &[0x55]).unwrap();
    port.write(Block::Motion, 0xFE, &[5]).unwrap();
    assert_eq!(port.take_status_event(), Some(false));
    assert!(!port.present());
    let mut id = [0u8; 6];
    assert_eq!(port.read(Block::Standard, 0xFA, &mut id, no_keys()), Err(7));
    assert_eq!(port.read(Block::Motion, 0xFA, &mut id, no_keys()), Err(7));
    let mut stream = [0xAA; 10];
    port.stream(&mut stream, no_keys());
    assert_eq!(stream, [0; 10]);
    port.advance(19_999);
    assert!(!port.present());
    assert_eq!(port.take_status_event(), None);
    port.advance(1);
    assert!(port.present());
    assert_eq!(port.take_status_event(), Some(true));
    assert_eq!(port.take_status_event(), None);
    port.read(Block::Standard, 0xFA, &mut id, no_keys())
        .unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA4, 0x20, 0x05, 0x05]);
    assert_eq!(port.write(Block::Motion, 0xF0, &[0x55]), Err(7));

    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    assert_eq!(port.take_status_event(), Some(false));
    assert_eq!(port.take_status_event(), Some(true));
    port.write(Block::Motion, 0xFE, &[4]).unwrap();
    assert_eq!(port.take_status_event(), Some(false));
    assert_eq!(port.take_status_event(), None);
    port.advance(10_000);
    port.cancel_pending_activation();
    port.advance(20_000);
    assert!(port.present());
    assert_eq!(port.take_status_event(), None);
    port.read(Block::Motion, 0xFA, &mut id, no_keys()).unwrap();
    assert_eq!(id, [0x00, 0x00, 0xA6, 0x20, 0x05, 0x05]);
    let mut stage = [0];
    port.read(Block::Motion, 0xF7, &mut stage, no_keys())
        .unwrap();
    assert_eq!(stage[0], 0x02);
}

#[test]
fn challenge_first_stage_and_second_stage_timing() {
    let mut port = started(Kind::None);
    assert_eq!(stage(&mut port), 0x02);
    assert_eq!(answers(&mut port), [0; 64]);
    port.write(Block::Standard, 0xF1, &[0x33]).unwrap();
    assert_eq!(stage(&mut port), 0x02);
    let mut stored = [0];
    port.read(Block::Standard, 0xF1, &mut stored, no_keys())
        .unwrap();
    assert_eq!(stored, [0x33]);
    port.advance(499_999);
    assert_eq!(stage(&mut port), 0x02);
    assert_eq!(answers(&mut port), [0; 64]);
    port.advance(1);
    assert_eq!(stage(&mut port), 0x0E);
    assert_eq!(answers(&mut port), X);
    for offset in 0x50..0x90 {
        let mut byte = [0];
        port.read(Block::Standard, offset, &mut byte, no_keys())
            .unwrap();
        assert_eq!(byte[0], X[usize::from(offset - 0x50)]);
    }
    let mut partial = [0; 17];
    port.read(Block::Standard, 0x77, &mut partial, no_keys())
        .unwrap();
    assert_eq!(&partial, &X[0x27..0x38]);
    port.write(Block::Standard, 0xF1, &[1]).unwrap();
    assert_eq!(stage(&mut port), 0x14);
    assert_eq!(answers(&mut port), X);
    port.advance(499_999);
    assert_eq!(stage(&mut port), 0x14);
    assert_eq!(answers(&mut port), X);
    port.advance(1);
    assert_eq!(stage(&mut port), 0x1A);
    assert_eq!(answers(&mut port), Y1);
    port.write(Block::Standard, 0xF2, &[0x77]).unwrap();
    port.read(Block::Standard, 0xF2, &mut stored, no_keys())
        .unwrap();
    assert_eq!(stored, [0x77]);
    assert_eq!(stage(&mut port), 0x1A);
    port.advance(10_000_000);
    assert_eq!(stage(&mut port), 0x1A);
}

#[test]
fn challenge_zero_selects_y0_after_30ms() {
    let mut port = started(Kind::None);
    port.advance(500_000);
    assert_eq!(stage(&mut port), 0x0E);
    port.write(Block::Standard, 0xF1, &[0]).unwrap();
    assert_eq!(stage(&mut port), 0x14);
    assert_eq!(answers(&mut port), X);
    port.advance(29_999);
    assert_eq!(stage(&mut port), 0x14);
    assert_eq!(answers(&mut port), X);
    port.advance(1);
    assert_eq!(stage(&mut port), 0x1A);
    assert_eq!(answers(&mut port), Y0);
}

#[test]
fn deactivation_cancels_challenge_and_keeps_answers_until_replaced() {
    let mut port = started(Kind::None);
    port.advance(500_000);
    assert_eq!(stage(&mut port), 0x0E);
    assert_eq!(answers(&mut port), X);
    port.write(Block::Standard, 0xF1, &[0]).unwrap();
    assert_eq!(stage(&mut port), 0x14);
    port.advance(10_000);
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    assert_eq!(port.take_status_event(), Some(false));
    assert_eq!(port.take_status_event(), Some(false));
    let mut inactive = [0];
    port.read(Block::Motion, 0xF7, &mut inactive, no_keys())
        .unwrap();
    assert_eq!(inactive, [0x14]);
    port.advance(30_000);
    port.read(Block::Motion, 0xF7, &mut inactive, no_keys())
        .unwrap();
    assert_eq!(inactive, [0x14]);
    port.write(Block::Motion, 0xFE, &[4]).unwrap();
    port.advance(20_000);
    assert_eq!(stage(&mut port), 0x02);
    assert_eq!(answers(&mut port), X);
    port.advance(500_000);
    assert_eq!(stage(&mut port), 0x0E);
    port.write(Block::Standard, 0xF1, &[0]).unwrap();
    port.advance(30_000);
    assert_eq!(stage(&mut port), 0x1A);
    assert_eq!(answers(&mut port), Y0);
    port.write(Block::Standard, 0xF1, &[1]).unwrap();
    assert_eq!(stage(&mut port), 0x1A);
    assert_eq!(answers(&mut port), Y0);
    port.write(Block::Standard, 0xF0, &[0x55]).unwrap();
    while port.take_status_event().is_some() {}
    port.write(Block::Motion, 0xFE, &[4]).unwrap();
    port.advance(20_000);
    assert_eq!(stage(&mut port), 0x02);
    assert_eq!(answers(&mut port), Y0);
    port.advance(500_000);
    assert_eq!(stage(&mut port), 0x0E);
    assert_eq!(answers(&mut port), X);
    port.plug(Kind::None, false);
    port.plug(Kind::None, true);
    let mut inactive = [0];
    port.read(Block::Motion, 0xF7, &mut inactive, no_keys())
        .unwrap();
    assert_eq!(inactive, [0x00]);
    port.write(Block::Motion, 0xF0, &[0x55]).unwrap();
    port.read(Block::Motion, 0xF7, &mut inactive, no_keys())
        .unwrap();
    assert_eq!(inactive, [0x00]);
    port.write(Block::Motion, 0xFE, &[4]).unwrap();
    port.advance(20_000);
    assert_eq!(stage(&mut port), 0x02);
    assert_eq!(answers(&mut port), [0; 64]);
}

#[test]
fn restored_pending_and_challenge_states_keep_exact_deadlines() {
    let mut pending = Port::new();
    pending.plug(Kind::None, true);
    pending.write(Block::Motion, 0xF0, &[0x55]).unwrap();
    pending.write(Block::Motion, 0xFE, &[5]).unwrap();
    let mut restored: Port =
        serde_json::from_slice(&serde_json::to_vec(&pending).unwrap()).unwrap();
    assert_eq!(pending, restored);
    assert!(restored.valid_state());
    pending.advance(19_999);
    restored.advance(19_999);
    assert!(!pending.present());
    assert!(!restored.present());
    pending.advance(1);
    restored.advance(1);
    assert_eq!(pending.take_status_event(), Some(true));
    assert_eq!(restored.take_status_event(), Some(true));
    assert_eq!(stage(&mut pending), 0x02);
    assert_eq!(stage(&mut restored), 0x02);

    let mut port = started(Kind::Nunchuk);
    let mut restored: Port = serde_json::from_slice(&serde_json::to_vec(&port).unwrap()).unwrap();
    assert_eq!(port, restored);
    assert!(restored.valid_state());
    port.advance(499_999);
    restored.advance(499_999);
    assert_eq!(stage(&mut port), 0x02);
    assert_eq!(stage(&mut restored), 0x02);
    port.advance(1);
    restored.advance(1);
    assert_eq!(stage(&mut port), 0x0E);
    assert_eq!(stage(&mut restored), 0x0E);
    assert_eq!(answers(&mut port), X);
    assert_eq!(answers(&mut restored), X);
}
