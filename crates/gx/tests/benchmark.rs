mod common;

use common::{Mem, cp, setup};
use alchemii_gx::{Decoder, Primitive, Problem, Sink, State, Vertex};
use std::{hint::black_box, time::Instant};

struct DrawSink;

impl Sink for DrawSink {
    fn draw(&mut self, _: &State, _: Primitive, vertices: &[Vertex]) {
        assert_eq!(vertices.len(), 16_384);
        black_box(vertices);
    }

    fn bp_write(&mut self, _: &State, _: u8, _: u32) {}
    fn display_list(&mut self, _: u32, _: u32) {}
    fn problem(&mut self, issue: Problem) {
        panic!("{issue:?}");
    }
}

#[test]
#[ignore = "release vertex decoding measurement"]
fn vertex_decode() {
    for (name, format, position, texture) in [
        (
            "f32",
            4,
            [1.25_f32, -2.5, 3.75].map(f32::to_be_bytes).concat(),
            [0.75_f32, 0.25].map(f32::to_be_bytes).concat(),
        ),
        (
            "s16",
            3,
            [160_i16, -320, 480].map(i16::to_be_bytes).concat(),
            [96_i16, 32].map(i16::to_be_bytes).concat(),
        ),
    ] {
        let mut decoder = Decoder::new();
        let coordinate = 1 | format << 1 | 7 << 4;
        setup(
            &mut decoder,
            &[
                cp(0x50, 1 << 9 | 1 << 13),
                cp(0x60, 1),
                cp(0x70, coordinate | 5 << 14 | coordinate << 21),
            ],
        );
        let count = 16_384_u16;
        let mut command = vec![0xB8];
        command.extend(count.to_be_bytes());
        for _ in 0..count {
            command.extend(&position);
            command.extend([0xCC, 0xAA, 0x77, 0x55]);
            command.extend(&texture);
        }
        let memory = Mem::new(0);
        let mut sink = DrawSink;
        for _ in 0..10 {
            decoder.feed(black_box(&command), &memory, &mut sink);
        }
        let iterations = 500;
        let start = Instant::now();
        for _ in 0..iterations {
            decoder.feed(black_box(&command), &memory, &mut sink);
        }
        let ms = start.elapsed().as_secs_f64() * 1000.0 / f64::from(iterations);
        println!("{name}: {count} vertices/draw, {ms:.3} ms/draw");
    }
}

/// The worker's cached direct decode of small draws, the size most game draws have, where the
/// per-draw cost of finding the layout shows next to the per-vertex decoding.
#[test]
#[ignore = "release vertex decoding measurement"]
fn cached_direct_decode_of_small_draws() {
    let mut decoder = Decoder::new();
    // Position s16 x3, normal s16, colour RGBA8, texture s16 x2.
    let coordinate = 1 | 3 << 1 | 7 << 4;
    setup(
        &mut decoder,
        &[
            cp(0x50, 1 << 9 | 1 << 11 | 1 << 13),
            cp(0x60, 1),
            cp(0x70, coordinate | 3 << 10 | 5 << 14 | coordinate << 21),
        ],
    );
    let state = decoder.state().clone();
    let count = 9;
    let mut bytes = Vec::new();
    for i in 0..count as i16 {
        bytes.extend([160_i16 + i, -320, 480].map(i16::to_be_bytes).concat());
        bytes.extend([0_i16, 0, 16_384].map(i16::to_be_bytes).concat());
        bytes.extend([0xCC, 0xAA, 0x77, 0x55]);
        bytes.extend([96_i16, 32 + i].map(i16::to_be_bytes).concat());
    }
    let mut cache = alchemii_gx::DirectLayoutCache::default();
    let mut vertices = Vec::with_capacity(count);
    let draws = 4_000_000;
    let mut run = |draws: usize| {
        for _ in 0..draws {
            assert!(cache.decode_fifo(
                black_box(&state),
                0,
                count,
                black_box(&bytes),
                &mut vertices
            ));
            black_box(&vertices);
        }
    };
    run(draws / 10);
    let start = Instant::now();
    run(draws);
    let ns = start.elapsed().as_secs_f64() * 1e9 / draws as f64;
    println!("cached direct decode: {count} vertices/draw, {ns:.1} ns/draw");
}
