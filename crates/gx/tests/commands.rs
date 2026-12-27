mod common;

use common::{Event, Log, Mem, bp, cp, setup};
use alchemii_gx::{Counts, Decoder, Primitive, Problem};

#[test]
fn basic_commands_cp_aliases_and_ignored_addresses() {
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    let memory = Mem::new(0);
    decoder.feed(&[0x00, 0x44, 0x48], &memory, &mut log);
    decoder.feed(&cp(0x3F, 0x1234_5678), &memory, &mut log);
    decoder.feed(&cp(0x57, 0x89AB_CDEF), &memory, &mut log);
    decoder.feed(&cp(0x67, 0x1020_3040), &memory, &mut log);
    decoder.feed(&cp(0x78, 0x1111_1111), &memory, &mut log);
    decoder.feed(&cp(0x88, 0x2222_2222), &memory, &mut log);
    decoder.feed(&cp(0x98, 0x3333_3333), &memory, &mut log);
    decoder.feed(&cp(0x6F, 0x4444_4444), &memory, &mut log);
    decoder.feed(&cp(0xA3, 0xFFFF_FFFF), &memory, &mut log);
    decoder.feed(&cp(0xB3, 0x1234_5678), &memory, &mut log);

    assert!(log.events.is_empty());
    assert_eq!(decoder.state().cp(0x30), 0x1234_5678);
    assert_eq!(decoder.state().cp(0x50), 0x89AB_CDEF);
    assert_eq!(decoder.state().cp(0x60), 0x1020_3040);
    assert_eq!(decoder.state().cp(0x78), 0);
    assert_eq!(decoder.state().cp(0x88), 0);
    assert_eq!(decoder.state().cp(0x98), 0);
    assert_eq!(decoder.state().cp(0x20), 0);
    assert_eq!(decoder.state().cp(0xA3), 0x1FFF_FFFF);
    assert_eq!(decoder.state().cp(0xB3), 0x78);
    assert_eq!(
        decoder.counts(),
        Counts {
            nops: 1,
            cp_loads: 9,
            cache_invalidates: 1,
            ignored_44: 1,
            ..Counts::default()
        }
    );
}

#[test]
fn xf_loads_cross_memory_holes_and_register_end() {
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    let memory = Mem::new(0);
    let mut command = vec![0x10, 0, 3, 0x00, 0xFE];
    for value in [0x1111_1111u32, 0x2222_2222, 0x3333_3333, 0x4444_4444] {
        command.extend_from_slice(&value.to_be_bytes());
    }
    decoder.feed(&command, &memory, &mut log);
    let mut command = vec![0x10, 0, 2, 0x0F, 0xFF];
    for value in [0x5555_5555u32, 0x6666_6666, 0x7777_7777] {
        command.extend_from_slice(&value.to_be_bytes());
    }
    decoder.feed(&command, &memory, &mut log);
    let mut command = vec![0x10, 0, 2, 0x10, 0x56];
    for value in [0x8888_8888u32, 0x9999_9999, 0xAAAA_AAAA] {
        command.extend_from_slice(&value.to_be_bytes());
    }
    decoder.feed(&command, &memory, &mut log);

    assert_eq!(decoder.state().xf(0x00FE), 0x1111_1111);
    assert_eq!(decoder.state().xf(0x00FF), 0x2222_2222);
    assert_eq!(decoder.state().xf(0x0100), 0);
    assert_eq!(decoder.state().xf(0x0FFF), 0);
    assert_eq!(decoder.state().xf(0x1000), 0x6666_6666);
    assert_eq!(decoder.state().xf(0x1001), 0x7777_7777);
    assert_eq!(decoder.state().xf(0x1056), 0x8888_8888);
    assert_eq!(decoder.state().xf(0x1057), 0x9999_9999);
    assert_eq!(decoder.state().xf(0x1058), 0);
    decoder.feed(
        &[0x10, 0, 1, 0xff, 0xff, 1, 2, 3, 4, 5, 6, 7, 8],
        &memory,
        &mut log,
    );
    assert_eq!(decoder.state().xf(0), 0);
    decoder.feed(&[0x10, 0, 0, 0x10, 0x27, 1, 2, 3, 4], &memory, &mut log);
    assert_eq!(decoder.state().xf(0x1027), 0);
    assert_eq!(decoder.counts().xf_loads, 5);
    assert!(log.events.is_empty());
}

#[test]
fn indexed_xf_loads_use_all_four_units() {
    let mut decoder = Decoder::new();
    let mut setup_commands = Vec::new();
    for unit in 0..4u8 {
        setup_commands.push(cp(0xAC + unit, 0x100 + unit as u32 * 0x100));
        setup_commands.push(cp(0xBC + unit, 0x10));
    }
    setup(&mut decoder, &setup_commands);
    let mut memory = Mem::new(0x800);
    for unit in 0..4u32 {
        let address = 0x120 + unit * 0x100;
        memory.put(address, &[0, 0, 0, unit as u8 + 1, 0, 0, 0, unit as u8 + 5]);
    }
    let mut log = Log::default();
    for unit in 0..4u16 {
        let command = [
            0x20 + unit as u8 * 8,
            0,
            2,
            0x10 | (unit >> 8) as u8,
            (0x10 + unit) as u8,
        ];
        decoder.feed(&command, &memory, &mut log);
        assert_eq!(decoder.state().xf(0x0010 + unit), unit as u32 + 1);
        assert_eq!(decoder.state().xf(0x0011 + unit), unit as u32 + 5);
    }
    assert_eq!(decoder.counts().indexed_xf_loads, 4);
    assert!(log.events.is_empty());
}

#[test]
fn unreadable_indexed_xf_is_zero_and_reported_once() {
    let mut decoder = Decoder::new();
    setup(&mut decoder, &[cp(0xAC, 0x7F4), cp(0xBC, 4)]);
    let memory = Mem::new(0x800);
    let mut log = Log::default();
    decoder.feed(&[0x20, 0, 2, 0x10, 0x03], &memory, &mut log);
    assert_eq!(decoder.state().xf(0x0003), 0);
    assert_eq!(decoder.state().xf(0x0004), 0);
    assert_eq!(
        log.events,
        [Event::Problem(Problem::UnreadableMemory {
            address: 0x7FC,
            length: 8
        })]
    );
    assert_eq!(decoder.counts().errors, 1);
}

#[test]
fn bp_mask_is_one_shot_and_mask_then_mask_replaces_it() {
    let mut decoder = Decoder::new();
    let memory = Mem::new(0);
    let mut log = Log::default();
    decoder.feed(&bp(0x40, 0x123456), &memory, &mut log);
    decoder.feed(&bp(0xFE, 0x00FF00), &memory, &mut log);
    decoder.feed(&bp(0x40, 0xABCD00), &memory, &mut log);
    assert_eq!(decoder.state().bp(0x40), 0x12CD56);
    assert_eq!(decoder.state().bp(0xFE), 0xFFFFFF);
    decoder.feed(&bp(0xFE, 0x0000FF), &memory, &mut log);
    decoder.feed(&bp(0xFE, 0xFF0000), &memory, &mut log);
    decoder.feed(&bp(0x40, 0x450000), &memory, &mut log);
    assert_eq!(decoder.state().bp(0x40), 0x45CD56);
    decoder.feed(&bp(0x40, 0x000001), &memory, &mut log);
    assert_eq!(decoder.state().bp(0x40), 0x000001);

    let writes: Vec<_> = log
        .events
        .iter()
        .map(|event| match event {
            Event::Bp(register, value, _) => (*register, *value),
            _ => panic!("unexpected event"),
        })
        .collect();
    assert_eq!(
        writes,
        [
            (0x40, 0x123456),
            (0xFE, 0x00FF00),
            (0x40, 0x12CD56),
            (0xFE, 0x0000FF),
            (0xFE, 0xFF0000),
            (0x40, 0x45CD56),
            (0x40, 0x000001),
        ]
    );
    assert_eq!(decoder.counts().bp_loads, 7);
}

#[test]
fn every_primitive_and_quad_extension_is_reported() {
    let opcodes = [0x80, 0x88, 0x90, 0x98, 0xA0, 0xA8, 0xB0, 0xB8];
    let primitives = [
        Primitive::Quads,
        Primitive::Quads,
        Primitive::Triangles,
        Primitive::TriangleStrip,
        Primitive::TriangleFan,
        Primitive::Lines,
        Primitive::LineStrip,
        Primitive::Points,
    ];
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    for opcode in opcodes {
        decoder.feed(&[opcode, 0, 0], &Mem::new(0), &mut log);
    }
    let reported: Vec<_> = log
        .events
        .iter()
        .map(|event| match event {
            Event::Draw(primitive, vertices, _) => {
                assert!(vertices.is_empty());
                *primitive
            }
            _ => panic!("unexpected event"),
        })
        .collect();
    assert_eq!(reported, primitives);
    assert_eq!(decoder.counts().draws, 8);
    assert_eq!(decoder.counts().vertices, 0);
}

#[test]
fn unknown_bytes_are_skipped_with_stream_positions() {
    let mut decoder = Decoder::new();
    let mut log = Log::default();
    decoder.feed(&[0x01, 0x00, 0xC0], &Mem::new(0), &mut log);
    assert_eq!(
        log.events,
        [
            Event::Problem(Problem::UnknownCommand {
                byte: 0x01,
                position: 0
            }),
            Event::Problem(Problem::UnknownCommand {
                byte: 0xC0,
                position: 2
            }),
        ]
    );
    assert_eq!(decoder.counts().nops, 1);
    assert_eq!(decoder.counts().errors, 2);
}
