use std::sync::Arc;

use alchemii_gx::{Decoder, Memory, Primitive, Sink, State, Vertex};
use alchemii_render::{Clear, Copy, Image, Rect};

use super::*;

struct Null;

impl Memory for Null {
    fn read(&self, _: u32, out: &mut [u8]) -> bool {
        out.fill(0);
        false
    }
}

impl Sink for Null {
    fn draw(&mut self, _: &State, _: Primitive, _: &[Vertex]) {}
    fn bp_write(&mut self, _: &State, _: u8, _: u32) {}
    fn display_list(&mut self, _: u32, _: u32) {}
    fn problem(&mut self, problem: alchemii_gx::Problem) {
        panic!("{problem:?}");
    }
}

fn feed_bp(decoder: &mut Decoder, register: u8, word: u32) {
    let [_, a, b, c] = word.to_be_bytes();
    decoder.feed(&[0x61, register, a, b, c], &Null, &mut Null);
}

fn feed_xf(decoder: &mut Decoder, address: u16, word: u32) {
    let [hi, lo] = address.to_be_bytes();
    let [a, b, c, d] = word.to_be_bytes();
    decoder.feed(&[0x10, 0, 0, hi, lo, a, b, c, d], &Null, &mut Null);
}

#[test]
fn reuses_resolved_state_and_retires_batch_slots() {
    let Some(gfx) = gpu_test::gfx() else {
        println!("GPU draw state test skipped: no GPU device");
        return;
    };
    let mut gpu = Renderer::new(gfx.clone(), Options::default()).expect("test renderer");

    let mut decoder = Decoder::new();
    for (address, value) in [(0x101d, 4.0f32), (0x101e, 4.0)] {
        feed_xf(&mut decoder, address, value.to_bits());
    }
    feed_xf(&mut decoder, 0x1026, 1);
    feed_bp(&mut decoder, 0x21, 7 << 12 | 7);
    feed_bp(&mut decoder, 0x22, 24 << 8);
    feed_bp(&mut decoder, 0x41, 24);
    feed_bp(&mut decoder, 0xf3, 0x3f0000);
    let image = |id, size| {
        Some(Arc::new(Image {
            key_mip: None,
            key_unavailable: false,
            retained_mips: None,
            id,
            size,
            format: 1,
            source: None,
            levels: vec![vec![223; 32]].into(),
            palette: None,
        }))
    };
    let mut draw = Draw {
        state: decoder.state().clone(),
        primitive: Primitive::Points,
        vertices: vec![Vertex::default()],
        colours: [[0; 4]; 4],
        constants: [[0; 4]; 4],
        copy_dependencies: Vec::new(),
        images: std::array::from_fn(|map| (map == 0).then(|| image(1, [4, 4])).flatten()),
    };

    gpu.draw(&draw);
    gpu.draw(&draw);
    assert_eq!(gpu.uniforms.len(), gpu.uniform_stride);
    assert_eq!(gpu.draws.len(), 1, "single-pass ranges merge");
    assert_eq!(gpu.draws[0].elements, 0..12);
    assert!(gpu.draws[0].indexed);
    assert_eq!(gpu.batch_states.len(), 1);

    // A geometry-only XF write does not invalidate shading state.
    feed_xf(&mut decoder, 0x101d, 5.0f32.to_bits());
    draw.state = decoder.state().clone();
    gpu.draw(&draw);
    assert_eq!(gpu.uniforms.len(), gpu.uniform_stride);

    feed_bp(&mut decoder, 0xf2, 0x12_34_56);
    draw.state = decoder.state().clone();
    gpu.draw(&draw);
    assert_eq!(gpu.batch_states.len(), 2);
    feed_xf(&mut decoder, 0x103f, 1);
    draw.state = decoder.state().clone();
    gpu.draw(&draw);
    assert_eq!(gpu.batch_states.len(), 3);
    assert_eq!(
        gpu.batch_states[1].uniform_offset,
        gpu.batch_states[2].uniform_offset
    );
    draw.colours[0][0] = -1;
    gpu.draw(&draw);
    assert_eq!(gpu.batch_states.len(), 4);
    draw.constants[0][0] = 99;
    gpu.draw(&draw);
    assert_eq!(gpu.batch_states.len(), 5);
    draw.images[0] = image(2, [4, 4]);
    gpu.draw(&draw);
    assert_eq!(gpu.batch_states.len(), 6);
    assert_eq!(
        gpu.batch_states[4].uniform_offset,
        gpu.batch_states[5].uniform_offset
    );
    assert_eq!(
        gpu.images[&1].view, gpu.images[&2].view,
        "new packet ID reuses the uploaded view"
    );
    draw.images[0] = image(2, [8, 4]);
    assert!(
        !gpu.last_state
            .as_ref()
            .expect("active state")
            .matches(&draw)
    );
    draw.images[0] = image(3, [8, 4]);
    gpu.draw(&draw);
    assert_eq!(gpu.batch_states.len(), 7);
    assert_ne!(gpu.images[&2].view, gpu.images[&3].view);
    assert_eq!(
        gpu.batch_states[6].uniform_offset as usize,
        gpu.uniform_stride * 4
    );

    gpu.flush();
    let rect = Rect {
        x: 0,
        y: 0,
        width: 8,
        height: 8,
    };
    // A clear stays in the batch after the draws before it. The draws after it keep their
    // state but start a draw record of their own, so the pass draws the clear between them.
    gpu.draw(&draw);
    gpu.push(Command::Clear(Clear {
        rect,
        colour: [0; 4],
        colour_mask: true,
        alpha_mask: true,
        depth: None,
        format: 0,
    }));
    gpu.draw(&draw);
    assert_eq!(gpu.batch_states.len(), 1);
    assert_eq!(gpu.draws.len(), 2);
    assert_eq!(gpu.fills.len(), 1);
    assert_eq!(gpu.fills[0].0, 1);
    gpu.flush();
    assert!(gpu.fills.is_empty());
    for command in [
        Command::Copy(Box::new(Copy {
            pending_ram: false,
            state: draw.state.clone(),
            control: 0,
            rect,
            destination: 0,
            stride: 0,
            range: None,
        })),
        Command::Reset,
    ] {
        assert!(gpu.last_state.is_none());
        assert!(gpu.batch_states.is_empty());
        assert!(gpu.uniforms.is_empty());
        gpu.draw(&draw);
        assert_eq!(gpu.batch_states[0].uniform_offset, 0);
        assert_eq!(gpu.uniforms.len(), gpu.uniform_stride);
        gpu.push(command);
    }
    assert!(gpu.last_state.is_none());

    // Per-triangle destination-alpha and early-depth work keeps each draw's range.
    feed_bp(&mut decoder, 0x40, 0x13);
    feed_bp(&mut decoder, 0x41, 0x139);
    feed_bp(&mut decoder, 0x42, 0x180);
    feed_bp(&mut decoder, 0x43, 65);
    feed_bp(&mut decoder, 0xf3, 0x0800ff);
    draw.state = decoder.state().clone();
    gpu.draw(&draw);
    gpu.draw(&draw);
    assert_eq!(gpu.batch_states.len(), 1);
    assert!(gpu.batch_states[0].pipelines.alpha.is_some());
    assert!(gpu.batch_states[0].pipelines.early.is_some());
    assert_eq!(gpu.draws[0].elements, 0..6);
    assert_eq!(gpu.draws[1].elements, 6..12);
    gpu.flush();
}

#[test]
fn draw_uploads_grow_and_reuse_across_immediate_and_deferred_flushes() {
    let Some(gfx) = gpu_test::gfx() else {
        println!("GPU draw upload test skipped: no GPU device");
        return;
    };
    let mut decoder = Decoder::new();
    feed_xf(&mut decoder, 0x101e, 4.0f32.to_bits());
    feed_xf(&mut decoder, 0x1026, 1);
    feed_bp(&mut decoder, 0x21, 15 << 12 | 7);
    feed_bp(&mut decoder, 0x22, 12 << 8);
    feed_bp(&mut decoder, 0x41, 8);
    feed_bp(&mut decoder, 0xf3, 0x3f0000);
    feed_bp(&mut decoder, 0xc0, 0x8_fff0);
    let mut point = |x: f32, red| {
        feed_xf(&mut decoder, 0x101d, x.to_bits());
        Draw {
            state: decoder.state().clone(),
            primitive: Primitive::Points,
            vertices: vec![Vertex::default()],
            colours: [[red, 0, 0, 255], [0; 4], [0; 4], [0; 4]],
            constants: [[0; 4]; 4],
            copy_dependencies: Vec::new(),
            images: [const { None }; 8],
        }
    };

    for defer in [false, true] {
        let mut gpu = Renderer::new(gfx.clone(), Options::default()).expect("test renderer");
        gpu.push(Command::Reset);
        if defer {
            gpu.submission.defer();
        }

        gpu.draw(&point(2.0, 23));
        gpu.flush();

        for _ in 0..4 {
            gpu.draw(&point(6.0, 47));
            gpu.draw(&point(10.0, 83));
        }
        gpu.flush();

        gpu.draw(&point(14.0, 111));
        gpu.flush();
        let snapshot = gpu.read_efb_wait().expect("draw uploads reached the EFB");
        let state = point(2.0, 23).state;
        for (x, red) in [(2, 23), (6, 47), (10, 83), (14, 111)] {
            let address = (4 << 12) | (x << 2);
            assert_eq!(
                snapshot.read(&state, &[0; 5], address) & 0xff_ffff,
                red << 16
            );
        }
    }

    // Alone in its batch, a renderer submits all its passes as one list.
    let mut alone = Renderer::new(gfx.clone(), Options::default()).expect("test renderer");
    alone.batch_field_submissions();
    alone.push(Command::Reset);
    for (x, red) in [(2.0, 23), (6.0, 47), (10.0, 83)] {
        alone.draw(&point(x, red));
        alone.flush();
    }
    assert_eq!(alone.submission.counts(), (0, 0));
    alone.submission.finish();
    assert_eq!(alone.submission.counts(), (1, 1));

    // A window image sharing another renderer's batch keeps its uploads apart until the
    // batch is submitted, whichever renderer submits it.
    let mut owner = Renderer::new(gfx.clone(), Options::default()).expect("test renderer");
    let mut image = Renderer::new(gfx.clone(), Options::default()).expect("test renderer");
    // Grow the image's rings while it submits immediately, so two slices fit.
    for _ in 0..4 {
        image.draw(&point(6.0, 47));
        image.draw(&point(10.0, 83));
    }
    image.flush();
    owner.batch_field_submissions();
    image.join_batch(&owner.submission);
    owner.push(Command::Reset);
    image.push(Command::Reset);
    image.draw(&point(2.0, 23));
    image.flush();
    image.draw(&point(6.0, 47));
    image.flush();
    assert_eq!(owner.submission.counts(), (0, 0));
    assert!(owner.read_efb_wait().is_some());
    let (submits, command_buffers) = owner.submission.counts();
    assert_eq!(submits, 1);
    // Two resets of clears and the image's two draw passes, in one list.
    assert_eq!(command_buffers, 1);
    // The image also counts its one immediate submission from before it joined.
    assert_eq!(
        image.submission.counts(),
        (submits + 1, command_buffers + 1)
    );
    image.draw(&point(10.0, 83));
    image.flush();
    let snapshot = image
        .read_efb_wait()
        .expect("shared batch reached the image EFB");
    let state = point(2.0, 23).state;
    for (x, red) in [(2, 23), (6, 47), (10, 83)] {
        let address = (4 << 12) | (x << 2);
        assert_eq!(
            snapshot.read(&state, &[0; 5], address) & 0xff_ffff,
            red << 16
        );
    }
}

/// Points and lines become quads before the pass area is worked out, so an area of a few
/// elements holds their full width, and keeps what an earlier pass drew around them.
#[test]
fn small_pass_areas_hold_wide_points_and_lines() {
    let Some(gfx) = gpu_test::gfx() else {
        println!("GPU pass area test skipped: no GPU device");
        return;
    };
    let mut decoder = Decoder::new();
    let ones = [0x000, 0x005, 0x1020, 0x1022].map(|address| (address, 1.0f32));
    let viewport = [
        (0x101a, 50.0),
        (0x101b, 50.0),
        (0x101d, 100.0),
        (0x101e, 100.0),
    ];
    for (address, value) in ones.into_iter().chain(viewport) {
        feed_xf(&mut decoder, address, value.to_bits());
    }
    feed_xf(&mut decoder, 0x1026, 1);
    feed_bp(&mut decoder, 0x21, 639 << 12 | 479);
    // Points and lines reach 20 pixels to each side.
    feed_bp(&mut decoder, 0x22, 240 << 8 | 240);
    feed_bp(&mut decoder, 0x41, 8);
    feed_bp(&mut decoder, 0xf3, 0x3f0000);
    feed_bp(&mut decoder, 0xc0, 0x8_fff0);
    let state = decoder.state().clone();
    let draw = |primitive, positions: &[[f32; 2]], colour: [i32; 4]| Draw {
        state: state.clone(),
        primitive,
        vertices: positions
            .iter()
            .map(|&[x, y]| Vertex {
                position: [x, y, 0.0],
                ..Vertex::default()
            })
            .collect(),
        colours: [colour, [0; 4], [0; 4], [0; 4]],
        constants: [[0; 4]; 4],
        copy_dependencies: Vec::new(),
        images: [const { None }; 8],
    };
    let square = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
    for (primitive, positions, [x, y, width, height]) in [
        (Primitive::Points, &[[0.0, 0.0]][..], [80, 80, 40, 40]),
        (
            Primitive::Lines,
            &[[0.0, -0.5], [0.0, 0.5]],
            [80, 75, 40, 50],
        ),
        (
            Primitive::Lines,
            &[[-0.5, 0.0], [0.5, 0.0]],
            [75, 80, 50, 40],
        ),
    ] {
        let mut gpu = Renderer::new(gfx.clone(), Options::default()).expect("test renderer");
        gpu.submission.defer();
        gpu.push(Command::Reset);
        gpu.draw(&draw(Primitive::Quads, &square, [0, 255, 0, 255]));
        gpu.flush();
        gpu.draw(&draw(primitive, positions, [255, 0, 0, 255]));
        gpu.flush();
        let pass = gpu
            .submission
            .list()
            .reader()
            .filter_map(|record| match record {
                gfx::Record::Pass(pass) => Some(pass),
                _ => None,
            })
            .last()
            .expect("the draw's pass");
        gpu.submission.push();
        assert_eq!(pass.colour_start, gfx::Start::Load);
        // All of the shape, and no more than the margin and rounding around it.
        let around = |margin| gfx::Rect {
            x: x - margin,
            y: y - margin,
            width: width + 2 * margin,
            height: height + 2 * margin,
        };
        assert_eq!(pass.area.union(around(0)), pass.area);
        assert_eq!(pass.area.union(around(2)), around(2));
        let snapshot = gpu.read_efb_wait().expect("the EFB");
        for (row, column) in (40..160).flat_map(|row| (40..160).map(move |x| (row, x))) {
            let inside = |[x, y, width, height]: [u32; 4]| {
                (x..x + width).contains(&column) && (y..y + height).contains(&row)
            };
            let expected = if inside([x, y, width, height]) {
                0xff_0000
            } else if inside([50, 50, 100, 100]) {
                0x00_ff00
            } else {
                0
            };
            assert_eq!(
                snapshot.read(&state, &[0; 5], row << 12 | column << 2) & 0xff_ffff,
                expected,
                "{primitive:?} at {column}, {row}"
            );
        }
    }
}
