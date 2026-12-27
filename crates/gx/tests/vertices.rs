mod common;

use common::{Event, Log, Mem, cp, one_vertex, points, setup};
use alchemii_gx::{Decoder, Problem, Vertex};

fn float_bytes(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect()
}

fn assert_floats(actual: &[f32], expected: &[f32]) {
    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.iter().zip(expected) {
        assert_eq!(actual.to_bits(), expected.to_bits());
    }
}

fn coordinate_case(format: u32, count: usize) -> (Vec<u8>, [f32; 3]) {
    let (mut data, mut expected) = match format {
        0 => (vec![200, 100, 50], [200.0, 100.0, 50.0]),
        1 => (vec![0xFE, 0x80, 0x7F], [-2.0, -128.0, 127.0]),
        2 => (
            [0x0100u16, 0x8000, 0xFFFF]
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect(),
            [256.0, 32768.0, 65535.0],
        ),
        3 => (
            [-2i16, -32768, 32767]
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect(),
            [-2.0, -32768.0, 32767.0],
        ),
        _ => (
            float_bytes(&[0x3FC0_0000, 0xC010_0000, 0x7FC1_2345]),
            [1.5, -2.25, f32::from_bits(0x7FC1_2345)],
        ),
    };
    let size = match format {
        0 | 1 => 1,
        2 | 3 => 2,
        _ => 4,
    };
    data.truncate(count * size);
    expected[count..].fill(0.0);
    (data, expected)
}

fn indexed_coordinate(texture: Option<usize>, mode: u32, format: u32) -> ([f32; 3], [f32; 2]) {
    let array = texture.map_or(0, |index| 4 + index as u8);
    let (data, _) = coordinate_case(format, 3);
    let mut memory = Mem::new(0x200);
    memory.put(0x120, &data);
    let mut decoder = Decoder::new();
    let mut commands = vec![cp(0xA0 + array, 0x100), cp(0xB0 + array, 0x10)];
    let mut a = 0x4000_0000;
    let mut b = 0;
    let mut c = 0;
    let lo;
    let hi;
    if let Some(texture) = texture {
        hi = mode << (texture * 2);
        lo = 0;
        a |= 1 << 21;
        match texture {
            0 => set_texture(&mut a, texture, 1, format, 0),
            1..=4 => set_texture(&mut b, texture, 1, format, 0),
            _ => set_texture(&mut c, texture, 1, format, 0),
        }
    } else {
        lo = mode << 9;
        hi = 0;
        a |= 1 | (format << 1);
    }
    commands.extend_from_slice(&[
        cp(0x50, lo),
        cp(0x60, hi),
        cp(0x70, a),
        cp(0x80, b),
        cp(0x90, c),
    ]);
    setup(&mut decoder, &commands);
    let index = if mode == 2 { vec![2] } else { vec![0, 2] };
    let mut log = Log::default();
    decoder.feed(&points(&index), &memory, &mut log);
    let Event::Draw(_, vertices, _) = &log.events[0] else {
        panic!("missing draw")
    };
    (
        vertices[0].position,
        vertices[0].textures[texture.unwrap_or(0)],
    )
}

#[test]
fn matrix_index_bytes_and_register_defaults() {
    let a = 1 | (2 << 6) | (3 << 12) | (4 << 18) | (5 << 24);
    let b = 6 | (7 << 6) | (8 << 12) | (9 << 18);
    let indices = [0xC1, 0xC2, 0xC3, 0xC4, 0xC5, 0xC6, 0xC7, 0xC8, 0xC9];
    let mut decoder = Decoder::new();
    setup(&mut decoder, &[cp(0x30, a), cp(0x40, b), cp(0x50, 0x1FF)]);
    let mut log = Log::default();
    decoder.feed(&points(&indices), &Mem::new(0), &mut log);
    let vertex = log.draws()[0][0];
    assert_eq!(vertex.position_matrix, 1);
    assert_eq!(vertex.texture_matrices, [2, 3, 4, 5, 6, 7, 8, 9]);

    let mut decoder = Decoder::new();
    setup(&mut decoder, &[cp(0x30, a), cp(0x40, b)]);
    let mut log = Log::default();
    decoder.feed(&[0xB8, 0, 3], &Mem::new(0), &mut log);
    let vertices = log.draws()[0];
    assert_eq!(vertices.len(), 3);
    for vertex in vertices {
        assert_eq!(vertex.position_matrix, 1);
        assert_eq!(vertex.texture_matrices, [2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(
            *vertex,
            Vertex {
                position_matrix: 1,
                texture_matrices: [2, 3, 4, 5, 6, 7, 8, 9],
                ..Vertex::default()
            }
        );
    }
    assert_eq!(decoder.counts().vertices, 3);
}

#[test]
fn every_position_format_direct_and_indexed() {
    for format in 0..8 {
        let (data, expected) = coordinate_case(format, 3);
        let vertex = one_vertex(1 << 9, 0, 1 | (format << 1), &data, &Mem::new(0));
        assert_floats(&vertex.position, &expected);
        for mode in [2, 3] {
            let (position, _) = indexed_coordinate(None, mode, format);
            assert_floats(&position, &expected);
        }
    }
    let vertex = one_vertex(0, 0, 0, &[], &Mem::new(0));
    assert_eq!(vertex.position, [0.0; 3]);
}

#[test]
fn two_component_positions_and_one_component_textures_zero_the_rest() {
    let position = one_vertex(1 << 9, 0, 0, &[12, 34], &Mem::new(0));
    assert_eq!(position.position, [12.0, 34.0, 0.0]);
    let texture = one_vertex(0, 1, 0, &[56], &Mem::new(0));
    assert_eq!(texture.textures[0], [56.0, 0.0]);
}

#[test]
fn coordinate_shifts_and_byte_dequant_are_exact() {
    let without = one_vertex(1 << 9, 0, 1 << 4, &[3, 6], &Mem::new(0));
    assert_eq!(without.position, [3.0, 6.0, 0.0]);
    let with = one_vertex(1 << 9, 0, 0x4000_0000 | (1 << 4), &[3, 6], &Mem::new(0));
    assert_eq!(with.position, [1.5, 3.0, 0.0]);
    let short = one_vertex(1 << 9, 0, (2 << 1) | (2 << 4), &[0, 3, 0, 6], &Mem::new(0));
    assert_eq!(short.position, [0.75, 1.5, 0.0]);
    let signed = one_vertex(
        1 << 9,
        0,
        0x4000_0000 | (1 << 1) | (3 << 4),
        &[0xF8, 8],
        &Mem::new(0),
    );
    assert_eq!(signed.position, [-1.0, 1.0, 0.0]);
}

fn colour_case(format: u32) -> (Vec<u8>, [u8; 4]) {
    match format {
        0 => (vec![0xF8, 0x1F], [255, 0, 255, 255]),
        1 => (vec![12, 34, 56], [12, 34, 56, 255]),
        2 => (vec![12, 34, 56, 99], [12, 34, 56, 255]),
        3 => (vec![0x12, 0x34], [17, 34, 51, 68]),
        4 => (vec![0x04, 0x20, 0xC4], [4, 8, 12, 16]),
        _ => (vec![1, 2, 3, 4], [1, 2, 3, 4]),
    }
}

#[test]
fn every_colour_format_both_channels_all_modes() {
    for channel in 0..2 {
        for format in 0..8 {
            let (data, expected) = colour_case(format);
            let mode_shift = 13 + channel * 2;
            let format_shift = 14 + channel * 4;
            let count_shift = 13 + channel * 4;
            let vat = (1 << count_shift) | (format << format_shift);
            let vertex = one_vertex(1 << mode_shift, 0, vat, &data, &Mem::new(0));
            assert_eq!(vertex.colours[channel], expected);

            for mode in [2, 3] {
                let array = 2 + channel as u8;
                let mut memory = Mem::new(0x200);
                memory.put(0x120, &data);
                let mut decoder = Decoder::new();
                setup(
                    &mut decoder,
                    &[
                        cp(0x50, mode << mode_shift),
                        cp(0x70, format << format_shift),
                        cp(0xA0 + array, 0x100),
                        cp(0xB0 + array, 0x10),
                    ],
                );
                let index = if mode == 2 { vec![2] } else { vec![0, 2] };
                let mut log = Log::default();
                decoder.feed(&points(&index), &memory, &mut log);
                assert_eq!(log.draws()[0][0].colours[channel], expected);
            }
        }
    }
    let absent = one_vertex(0, 0, 0, &[], &Mem::new(0));
    assert_eq!(absent.colours, [[0; 4]; 2]);
}

fn normal_case(format: u32) -> (Vec<u8>, [f32; 3]) {
    match format {
        1 => (vec![64, 0xC0, 32], [1.0, -1.0, 0.5]),
        3 => (
            [16384i16, -16384, 8192]
                .iter()
                .flat_map(|v| v.to_be_bytes())
                .collect(),
            [1.0, -1.0, 0.5],
        ),
        _ => (
            float_bytes(&[0x3F80_0000, 0xBF80_0000, 0x3F00_0000]),
            [1.0, -1.0, 0.5],
        ),
    }
}

#[test]
fn every_normal_format_direct_three_components() {
    for format in 0..8 {
        let (data, expected) = normal_case(format);
        let vertex = one_vertex(1 << 11, 0, format << 10, &data, &Mem::new(0));
        assert_floats(&vertex.normals[0], &expected);
        assert_eq!(vertex.normals[1], [0.0; 3]);
        assert_eq!(vertex.normals[2], [0.0; 3]);
    }
}

#[test]
fn every_normal_format_is_also_indexed() {
    for format in 0..8 {
        let (data, expected) = normal_case(format);
        for mode in [2, 3] {
            let mut memory = Mem::new(0x200);
            memory.put(0x120, &data);
            let mut decoder = Decoder::new();
            setup(
                &mut decoder,
                &[
                    cp(0x50, mode << 11),
                    cp(0x70, format << 10),
                    cp(0xA1, 0x100),
                    cp(0xB1, 0x10),
                ],
            );
            let index = if mode == 2 { vec![2] } else { vec![0, 2] };
            let mut log = Log::default();
            decoder.feed(&points(&index), &memory, &mut log);
            assert_floats(&log.draws()[0][0].normals[0], &expected);
        }
    }
}

#[test]
fn nine_component_normals_direct_and_one_index() {
    let direct: Vec<u8> = (1..=9).collect();
    let vertex = one_vertex(1 << 11, 0, 0x200 | (1 << 10), &direct, &Mem::new(0));
    for (i, normal) in vertex.normals.iter().enumerate() {
        let base = i as f32 * 3.0;
        assert_eq!(
            *normal,
            [
                (base + 1.0) / 64.0,
                (base + 2.0) / 64.0,
                (base + 3.0) / 64.0
            ]
        );
    }

    for mode in [2, 3] {
        let data: Vec<u8> = (1..=9i16).flat_map(|v| (v * 1024).to_be_bytes()).collect();
        let mut memory = Mem::new(0x200);
        memory.put(0x120, &data);
        let mut decoder = Decoder::new();
        setup(
            &mut decoder,
            &[
                cp(0x50, mode << 11),
                cp(0x70, 0x200 | (3 << 10)),
                cp(0xA1, 0x100),
                cp(0xB1, 0x10),
            ],
        );
        let index = if mode == 2 { vec![2] } else { vec![0, 2] };
        let mut log = Log::default();
        decoder.feed(&points(&index), &memory, &mut log);
        let vertex = log.draws()[0][0];
        for (i, normal) in vertex.normals.iter().enumerate() {
            let base = (i * 3 + 1) as f32 / 16.0;
            assert_eq!(*normal, [base, base + 1.0 / 16.0, base + 2.0 / 16.0]);
        }
    }
}

#[test]
fn nine_component_normals_three_indices_use_staggered_addresses() {
    for mode in [2, 3] {
        let mut memory = Mem::new(0x400);
        for triple in 0..3u32 {
            let address = 0x100 + (triple + 1) * 0x40 + triple * 12;
            let values = {
                let base = (triple + 1) as f32;
                [
                    base.to_bits(),
                    (base + 0.5).to_bits(),
                    (base + 1.0).to_bits(),
                ]
            };
            memory.put(address, &float_bytes(&values));
        }
        let mut decoder = Decoder::new();
        setup(
            &mut decoder,
            &[
                cp(0x50, mode << 11),
                cp(0x70, 0x8000_0000 | 0x200 | (4 << 10)),
                cp(0xA1, 0x100),
                cp(0xB1, 0x40),
            ],
        );
        let data = if mode == 2 {
            vec![1, 2, 3]
        } else {
            vec![0, 1, 0, 2, 0, 3]
        };
        let mut log = Log::default();
        decoder.feed(&points(&data), &memory, &mut log);
        let vertex = log.draws()[0][0];
        for (triple, normal) in vertex.normals.iter().enumerate() {
            let base = (triple + 1) as f32;
            assert_eq!(*normal, [base, base + 0.5, base + 1.0]);
        }
    }
}

fn set_texture(register: &mut u32, index: usize, count: u32, format: u32, shift: u32) {
    match index {
        0 => *register |= (count << 21) | (format << 22) | (shift << 25),
        1 => *register |= count | (format << 1) | (shift << 4),
        2 => *register |= (count << 9) | (format << 10) | (shift << 13),
        3 => *register |= (count << 18) | (format << 19) | (shift << 22),
        4 => *register |= (count << 27) | (format << 28),
        5 => *register |= (count << 5) | (format << 6) | (shift << 9),
        6 => *register |= (count << 14) | (format << 15) | (shift << 18),
        _ => *register |= (count << 23) | (format << 24) | (shift << 27),
    }
}

#[test]
fn every_texture_all_modes_and_vat_register_fields() {
    for texture in 0..8 {
        for mode in 0..4 {
            let mut a = 0;
            let mut b = 0;
            let mut c = 0;
            match texture {
                0 => set_texture(&mut a, texture, 0, 0, 0),
                1..=4 => set_texture(&mut b, texture, 0, 0, 0),
                _ => set_texture(&mut c, texture, 0, 0, 0),
            }
            let mut commands = vec![
                cp(0x50, 0),
                cp(0x60, mode << (texture * 2)),
                cp(0x70, a),
                cp(0x80, b),
                cp(0x90, c),
            ];
            let mut memory = Mem::new(0x200);
            let data = if mode == 1 {
                vec![7]
            } else if mode >= 2 {
                commands.push(cp(0xA4 + texture as u8, 0x100));
                commands.push(cp(0xB4 + texture as u8, 0x10));
                memory.put(0x120, &[7]);
                if mode == 2 { vec![2] } else { vec![0, 2] }
            } else {
                vec![]
            };
            let mut decoder = Decoder::new();
            setup(&mut decoder, &commands);
            let mut log = Log::default();
            decoder.feed(&points(&data), &memory, &mut log);
            let expected = if mode == 0 { 0.0 } else { 7.0 };
            assert_eq!(log.draws()[0][0].textures[texture], [expected, 0.0]);
        }
    }
}

#[test]
fn every_texture_format_and_tex4_split_shift() {
    for texture in 0..8 {
        let format = if texture == 4 { 0 } else { texture as u32 };
        let (data, expected) = coordinate_case(format, 2);
        let mut a = 0x4000_0000;
        let mut b = 0;
        let mut c = 0;
        match texture {
            0 => set_texture(&mut a, texture, 1, format, 0),
            1..=4 => set_texture(&mut b, texture, 1, format, 0),
            _ => set_texture(&mut c, texture, 1, format, 0),
        }
        if texture == 4 {
            c |= 2;
        }
        let mut decoder = Decoder::new();
        setup(
            &mut decoder,
            &[
                cp(0x60, 1 << (texture * 2)),
                cp(0x70, a),
                cp(0x80, b),
                cp(0x90, c),
            ],
        );
        let mut log = Log::default();
        decoder.feed(&points(&data), &Mem::new(0), &mut log);
        if texture == 4 {
            assert_eq!(log.draws()[0][0].textures[4], [50.0, 25.0]);
        } else {
            assert_floats(&log.draws()[0][0].textures[texture], &expected[..2]);
        }
    }
}

#[test]
fn every_texture_format_is_also_indexed() {
    for texture in 0..8 {
        for format in 0..8 {
            let (_, expected) = coordinate_case(format, 2);
            for mode in [2, 3] {
                let (_, coordinates) = indexed_coordinate(Some(texture), mode, format);
                assert_floats(&coordinates, &expected[..2]);
            }
        }
    }
}

#[test]
fn draw_selects_its_own_vat() {
    let mut decoder = Decoder::new();
    let mut commands = vec![cp(0x50, 1 << 9)];
    for vat in 0..8u32 {
        commands.push(cp(0x70 + vat as u8, 0x4000_0000 | (vat << 4)));
    }
    setup(&mut decoder, &commands);
    for vat in 0..8u8 {
        let mut log = Log::default();
        decoder.feed(&[0xB8 | vat, 0, 1, 8, 0], &Mem::new(0), &mut log);
        assert_eq!(log.draws()[0][0].position[0], 8.0 / (1u32 << vat) as f32);
    }
}

#[test]
fn all_ones_position_indices_drop_vertices() {
    for mode in [2, 3] {
        let mut memory = Mem::new(0x200);
        memory.put(0x102, &[10, 20]);
        memory.put(0x104, &[30, 40]);
        let mut decoder = Decoder::new();
        setup(
            &mut decoder,
            &[cp(0x50, mode << 9), cp(0xA0, 0x100), cp(0xB0, 2)],
        );
        let mut command = vec![0xB8, 0, 3];
        if mode == 2 {
            command.extend_from_slice(&[1, 0xFF, 2]);
        } else {
            command.extend_from_slice(&[0, 1, 0xFF, 0xFF, 0, 2]);
        }
        let mut log = Log::default();
        decoder.feed(&command, &memory, &mut log);
        let vertices = log.draws()[0];
        assert_eq!(vertices.len(), 2);
        assert_eq!(vertices[0].position, [10.0, 20.0, 0.0]);
        assert_eq!(vertices[1].position, [30.0, 40.0, 0.0]);
        assert_eq!(decoder.counts().vertices, 2);
    }
}

#[test]
fn unreadable_vertex_data_reports_only_first_failure_per_draw() {
    let mut decoder = Decoder::new();
    setup(&mut decoder, &[cp(0x50, (2 << 9) | (2 << 13))]);
    let mut log = Log::default();
    decoder.feed(&[0xB8, 0, 2, 0, 0, 0, 0], &Mem::new(0), &mut log);
    assert_eq!(log.draws()[0].len(), 2);
    assert_eq!(decoder.counts().vertices, 2);
    assert_eq!(decoder.counts().errors, 1);
    assert_eq!(
        log.events[0],
        Event::Problem(Problem::UnreadableMemory {
            address: 0,
            length: 2
        })
    );
}

#[test]
fn queued_vertices_keep_the_state_and_bytes_at_issue() {
    use alchemii_gx::{Primitive, Sink, State, VertexBatch};

    #[derive(Default)]
    struct Queue(Vec<(State, VertexBatch)>);

    impl Sink for Queue {
        fn defer_direct_vertices(&self) -> bool {
            true
        }

        fn draw(&mut self, _: &State, _: Primitive, _: &[Vertex]) {
            unreachable!("draws are queued")
        }

        fn draw_batch(&mut self, state: &State, _: Primitive, vertices: VertexBatch) {
            self.0.push((state.clone(), vertices));
        }

        fn bp_write(&mut self, _: &State, _: u8, _: u32) {}
        fn display_list(&mut self, _: u32, _: u32) {}
        fn problem(&mut self, problem: Problem) {
            panic!("{problem:?}");
        }
    }

    let mut decoder = Decoder::new();
    let mut queue = Queue::default();
    let mut ram = Mem::new(2);
    setup(&mut decoder, &[cp(0x30, 5), cp(0x50, 1 << 9)]);
    let mut direct = points(&[12, 34]);
    decoder.feed(&direct[..2], &ram, &mut queue);
    decoder.feed(&direct[2..], &ram, &mut queue);
    direct.fill(0);

    setup(&mut decoder, &[cp(0x30, 7), cp(0x50, 2 << 9)]);
    ram.put(0, &[56, 78]);
    decoder.feed(&[0xB8, 0, 2, 0xff, 0], &ram, &mut queue);
    ram.put(0, &[0, 0]);

    assert_eq!(decoder.counts().vertices, 2);
    assert!(matches!(queue.0[0].1, VertexBatch::Direct(_)));
    assert!(matches!(queue.0[1].1, VertexBatch::Direct(_)));
    for ((state, batch), (matrix, position)) in queue
        .0
        .into_iter()
        .zip([(5, [12.0, 34.0, 0.0]), (7, [56.0, 78.0, 0.0])])
    {
        let vertices = batch.decode(&state);
        assert_eq!(vertices.len(), 1);
        assert_eq!(vertices[0].position_matrix, matrix);
        assert_eq!(vertices[0].position, position);
    }
}

#[test]
fn borrowed_vertex_arrays_match_reads_in_both_ram_regions() {
    use alchemii_gx::{Memory, VertexMemory};
    use std::cell::Cell;

    struct Ram {
        mem1: Mem,
        mem2: Mem,
        lend: bool,
        reads: Cell<usize>,
    }

    impl Memory for Ram {
        fn read(&self, address: u32, out: &mut [u8]) -> bool {
            self.reads.set(self.reads.get() + 1);
            if address >= 0x1000_0000 {
                self.mem2.read(address - 0x1000_0000, out)
            } else {
                self.mem1.read(address, out)
            }
        }

        fn with_vertex_memory(
            &self,
            _arrays: alchemii_gx::VertexArrays<'_>,
            decode: &mut dyn FnMut(VertexMemory<'_>),
        ) {
            if self.lend {
                decode(VertexMemory::new(&self.mem1.bytes, &self.mem2.bytes));
            }
        }
    }

    let mut memory = Ram {
        mem1: Mem::new(4),
        mem2: Mem::new(4),
        lend: false,
        reads: Cell::new(0),
    };
    memory.mem1.put(0, &[1, 2, 3, 4]);
    memory.mem2.put(0, &[10, 20, 30, 40]);
    let mut decoder = Decoder::new();
    setup(
        &mut decoder,
        &[
            cp(0x50, 2 << 9),  // Indexed position.
            cp(0x60, 2),       // Indexed texture coordinate.
            cp(0x70, 1 << 21), // Two texture components.
            cp(0xA4, 0x1000_0000),
            cp(0xB0, 2),
            cp(0xB4, 2),
        ],
    );
    for (command, copied_reads) in [
        ([0xB8, 0, 2, 0, 1, 0xFF, 2], 0),
        ([0xB8, 0, 2, 0, 1, 1, 2], 4),
    ] {
        let mut copied = Log::default();
        let mut borrowed = Log::default();
        memory.lend = false;
        decoder.clone().feed(&command, &memory, &mut copied);
        memory.lend = true;
        memory.reads.set(0);
        decoder.clone().feed(&command, &memory, &mut borrowed);
        assert_eq!(copied.events, borrowed.events);
        assert_eq!(memory.reads.get(), copied_reads);
    }
}
