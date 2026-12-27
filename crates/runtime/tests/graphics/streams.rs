//! Records the graphics worker packets of the synthetic programs for the pixel comparison
//! harness (docs/zig-webgpu.md, scripts/zig-gpu-compare.mjs). Runs only when
//! ALCHEMII_RECORD_STREAMS names an output directory; a relative one is taken from the
//! workspace root. Each file is a list of packets: kind and length (u32 little endian), the
//! bytes, zeros to a multiple of 8.
//!
//! The sink is the browser's, writing to a file. The machine's own reads cannot have real
//! replies here: the 02b fixtures run in mirror mode, where the software renderer answers the
//! guest and its assertions hold; the other programs run in external mode as in the browser,
//! and the recorder answers their peeks and copy reads with zeros of the right size. Either
//! way the stream is fixed once recorded. After every field the recorder adds a CAPTURE,
//! after every copy with a range a COPY, and after chosen draws PEEKs of colour and depth.

use super::*;
use super::{aspect, guest};
use alchemii_gx::{Primitive, State as GxState, VertexBatch};
use alchemii_runtime::{
    Frame, RenderMode,
    desktop::{
        FastMode,
        worker_graphics::{self as worker, Graphics, Port},
    },
    hw::VI,
    rendering::{Command, CopyPixels, Image, Range, Sink, WindowField},
};
use std::{cell::RefCell, collections::HashMap, path::Path, rc::Rc, sync::Arc};

const PREPARE_DISPLAY: u32 = 5;
const APPLY_DISPLAY: u32 = 6;
const PREPARE_START: u32 = 8;
/// Draws after which the recorder peeks: the first ones, then every sixteenth.
const PEEK_DRAWS: usize = 48;
const PEEK_X: [u32; 4] = [0, 2, 5, 9];
const PEEK_Y: [u32; 3] = [0, 1, 3];
/// Alpha read mode 2 returns the stored alpha.
const PEEK_PE: [u16; 5] = [0, 0, 0, 0, 2];

#[derive(Clone, Copy)]
struct Settings {
    scale: u32,
    msaa: u32,
    anisotropy: u32,
    auto: bool,
    configure: u8,
}

impl Settings {
    fn name(self) -> String {
        format!(
            "s{}-m{}-a{}-{}-c{}",
            self.scale,
            self.msaa,
            self.anisotropy,
            if self.auto { "auto" } else { "off" },
            self.configure
        )
    }

    fn json(self, scale: u32) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "scale": scale,
            "msaa": self.msaa,
            "anisotropy": self.anisotropy,
            "display_widescreen": if self.auto { "auto" } else { "off" },
            "widescreen_hud": "center",
            "frame_pacing": "default",
            "hz": Config::new(Profile::GameCube).core_hz,
        }))
        .unwrap()
    }
}

/// A two-level design over the five settings: every value of each appears four times.
fn settings() -> Vec<Settings> {
    let all = std::env::var_os("ALCHEMII_RECORD_ALL").is_some();
    (0..if all { 32 } else { 8 })
        .map(|i: u32| {
            let [a, b, c] = [i & 1, i >> 1 & 1, i >> 2 & 1];
            let [d, e] = if all {
                [i >> 3 & 1, i >> 4 & 1]
            } else {
                [a ^ b, a ^ c]
            };
            Settings {
                scale: 1 + a,
                msaa: 1 + 3 * b,
                anisotropy: 1 + 3 * c,
                auto: d == 1,
                configure: 3 * e as u8,
            }
        })
        .collect()
}

#[derive(Default)]
struct Stream {
    bytes: Vec<u8>,
    packets: usize,
    fields: usize,
    copies: HashMap<Range, [u32; 2]>,
    reply: Vec<u8>,
}

impl Stream {
    fn packet(&mut self, kind: u32, bytes: &[u8]) {
        self.bytes.extend(kind.to_le_bytes());
        self.bytes.extend((bytes.len() as u32).to_le_bytes());
        self.bytes.extend(bytes);
        self.bytes.resize(self.bytes.len().next_multiple_of(8), 0);
        self.packets += 1;
    }
}

type Shared = Rc<RefCell<Stream>>;

struct File(Shared);

impl Port for File {
    fn request(&mut self, kind: u32, bytes: &[u8]) -> usize {
        let mut stream = self.0.borrow_mut();
        stream.packet(kind, bytes);
        stream.reply.clear();
        match kind {
            worker::FIELD => stream.fields += 1,
            worker::PEEK => stream.reply.resize(4, 0),
            worker::COPY => {
                let range: Range = serde_json::from_slice(bytes).unwrap();
                let [width, height] = stream.copies[&range];
                stream.reply.extend(width.to_le_bytes());
                stream.reply.extend(height.to_le_bytes());
                stream.reply.resize(8 + 4 * (width * height) as usize, 0);
            }
            _ => {}
        }
        stream.reply.len()
    }

    fn receive(&mut self, bytes: &mut [u8]) {
        bytes.copy_from_slice(&self.0.borrow().reply);
    }

    fn presented(&mut self, _: Frame, _: bool) {}
}

/// The browser sink, adding the harness's read requests.
struct Recorder {
    graphics: Graphics<File>,
    stream: Shared,
    draws: usize,
}

impl Recorder {
    fn drew(&mut self, state: &GxState) {
        self.draws += 1;
        if self.draws <= PEEK_DRAWS || self.draws.is_multiple_of(16) {
            for depth in [0, 1] {
                for y in PEEK_Y {
                    for x in PEEK_X {
                        let address = 0x0800_0000 | depth << 22 | y << 12 | x << 2;
                        self.graphics.read_efb(state, &PEEK_PE, address);
                    }
                }
            }
        }
    }
}

impl Sink for Recorder {
    fn submit(&mut self, command: Command) {
        let copy = match &command {
            Command::Copy(copy) => copy.range.map(|range| (range, copy.retained_size())),
            _ => None,
        };
        let state = match &command {
            Command::Draw(draw) => Some(draw.state.clone()),
            _ => None,
        };
        let present = matches!(command, Command::Present(_));
        if let Some((range, size)) = copy {
            self.stream.borrow_mut().copies.insert(range, size);
        }
        self.graphics.submit(command);
        if let Some((range, _)) = copy {
            self.graphics.read_copy(range);
        }
        if present {
            self.stream.borrow_mut().packet(worker::CAPTURE, &[]);
        }
        if let Some(state) = state {
            self.drew(&state);
        }
    }

    fn window_field(&mut self, field: WindowField) {
        self.graphics.window_field(field);
    }

    fn tracks_copy_dependencies(&self) -> bool {
        self.graphics.tracks_copy_dependencies()
    }

    fn submit_batch(&mut self, command: Command<VertexBatch>) {
        if let Command::Draw(draw) = &command {
            let state = draw.state.clone();
            self.graphics.submit_batch(command);
            self.drew(&state);
        } else {
            self.submit(command.map_vertices(VertexBatch::decode));
        }
    }

    fn submit_draw(
        &mut self,
        state: &GxState,
        primitive: Primitive,
        vertices: VertexBatch,
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: [Option<Arc<Image>>; 8],
        copy_dependencies: Vec<u64>,
    ) {
        self.graphics.submit_draw(
            state,
            primitive,
            vertices,
            colours,
            constants,
            images,
            copy_dependencies,
        );
        self.drew(state);
    }

    fn borrows_direct_vertices(&self) -> bool {
        self.graphics.borrows_direct_vertices()
    }

    fn submit_direct_draw(
        &mut self,
        state: &GxState,
        primitive: Primitive,
        format: u8,
        count: usize,
        bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) {
        self.graphics.submit_direct_draw(
            state,
            primitive,
            format,
            count,
            bytes,
            colours,
            constants,
            images,
            copy_dependencies,
        );
        self.drew(state);
    }

    fn submit_direct_run(
        &mut self,
        state: &GxState,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) {
        self.graphics.submit_direct_run(
            state,
            primitive,
            format,
            counts,
            bytes,
            colours,
            constants,
            images,
            copy_dependencies,
        );
        self.drew(state);
    }

    fn keeps_runs(&self) -> bool {
        self.graphics.keeps_runs()
    }

    fn submit_new_run(
        &mut self,
        state: &GxState,
        primitive: Primitive,
        format: u8,
        counts: &[u16],
        bytes: &[u8],
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) -> Option<u64> {
        let run = self.graphics.submit_new_run(
            state,
            primitive,
            format,
            counts,
            bytes,
            colours,
            constants,
            images,
            copy_dependencies,
        );
        self.drew(state);
        run
    }

    fn submit_kept_run(
        &mut self,
        state: &GxState,
        primitive: Primitive,
        format: u8,
        vertices: usize,
        run: u64,
        colours: [[i32; 4]; 4],
        constants: [[u8; 4]; 4],
        images: &[Option<Arc<Image>>; 8],
        copy_dependencies: &[u64],
    ) -> bool {
        let kept = self.graphics.submit_kept_run(
            state,
            primitive,
            format,
            vertices,
            run,
            colours,
            constants,
            images,
            copy_dependencies,
        );
        if kept {
            self.drew(state);
        }
        kept
    }

    fn samples_retained_textures(&self) -> bool {
        self.graphics.samples_retained_textures()
    }

    fn samples_retained_mips(&self) -> bool {
        self.graphics.samples_retained_mips()
    }

    fn samples_cropped_retained_textures(&self, size: [u32; 2]) -> bool {
        self.graphics.samples_cropped_retained_textures(size)
    }

    fn reads_frame_copies(&self) -> bool {
        self.graphics.reads_frame_copies()
    }

    fn retains_overlapping_copies(&self, size: [u32; 2]) -> bool {
        self.graphics.retains_overlapping_copies(size)
    }

    fn presents_retained_frames(&self) -> bool {
        self.graphics.presents_retained_frames()
    }

    fn pending_copy_pixel_budget(&self) -> Option<usize> {
        self.graphics.pending_copy_pixel_budget()
    }

    fn release_copy(&mut self, range: Range) {
        self.graphics.release_copy(range);
    }

    fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
        self.graphics.read_copy(range)
    }

    fn read_efb(&mut self, state: &GxState, pe: &[u16; 5], address: u32) -> u32 {
        self.graphics.read_efb(state, pe, address)
    }
}

/// Installs the recorder as the browser does: start settings, then the sink's RESET and
/// CONFIGURE, then aspect detection with automatic widescreen.
fn attach(m: &mut Machine, mode: RenderMode, settings: Settings, stream: &Shared) {
    stream
        .borrow_mut()
        .packet(PREPARE_START, &settings.json(settings.scale));
    let fast = FastMode {
        depth: settings.configure & 1 != 0,
        transform: settings.configure & 2 != 0,
        ..FastMode::default()
    };
    let graphics = Graphics::new(File(Rc::clone(stream)), false, settings.scale, fast);
    m.set_render_sink(
        mode,
        Recorder {
            graphics,
            stream: Rc::clone(stream),
            draws: 0,
        },
    );
    if settings.auto {
        m.detect_display_aspect();
    }
}

struct Run<'a> {
    settings: Settings,
    stream: &'a Shared,
}

impl Run<'_> {
    fn attach(&self, m: &mut Machine, mode: RenderMode) {
        attach(m, mode, self.settings, self.stream);
    }

    /// Runs the machine until the worker has `count` more fields.
    fn fields(&self, m: &mut Machine, count: usize) {
        let until = self.stream.borrow().fields + count;
        let limit = m.time + 40_000;
        while self.stream.borrow().fields < until {
            assert!(m.time < limit, "no field");
            assert_eq!(m.run(200), Stop::Budget);
        }
    }

    fn packet(&self, kind: u32, bytes: &[u8]) {
        self.stream.borrow_mut().packet(kind, bytes);
    }
}

fn guest_machine() -> Machine {
    let (words, _) = guest::program();
    let mut m = machine(Profile::GameCube);
    let program: Vec<_> = words.into_iter().flat_map(u32::to_be_bytes).collect();
    m.write_physical(0x3100, &program).unwrap();
    m.map_boot_memory();
    m.cpu.msr = alchemii_runtime::ppc::MSR_IR | alchemii_runtime::ppc::MSR_DR;
    m.cpu.pc = 0x8000_3100;
    m.force_fallback(true);
    m
}

fn physical(m: &mut Machine) {
    m.cpu.msr &= !(alchemii_runtime::ppc::MSR_IR | alchemii_runtime::ppc::MSR_DR);
    m.cpu.pc &= 0x1fff_ffff;
}

fn perspective(commands: &mut Vec<u8>, ratio: f32, near: f32) {
    guest::xf(
        commands,
        0x1020,
        &[1.0f32, 0., ratio, 0., 0., near, 0.].map(f32::to_bits),
    );
}

/// The guest picture program, then a CPU write to its XFB.
fn guest_picture(run: &Run) {
    let mut m = guest_machine();
    run.attach(&mut m, RenderMode::External);
    run.fields(&mut m, 3);
    m.write_physical(COPY_OUT, &[235, 128, 235, 128].repeat(8))
        .unwrap();
    run.fields(&mut m, 2);
}

/// From the display options fixture: EFB pokes and peeks, colour and depth copies read by
/// the guest and drawn in perspective, a display copy, and a draw only a widened image shows.
fn display(run: &Run) {
    let mut m = guest_machine();
    run.attach(&mut m, RenderMode::External);
    run.fields(&mut m, 1);
    physical(&mut m);
    put(&mut m, PE, 2, 0x1f);
    put(&mut m, PE + 2, 2, 24);
    put(&mut m, EFB, 4, 0xff33_5599);
    put(&mut m, DEPTH, 4, 0x12_3456);
    get(&mut m, EFB, 4);
    get(&mut m, DEPTH, 4);
    for (format, address) in [(0, 0x9000u32), (3, 0x9100)] {
        registers(
            &mut m,
            &[
                (0x43, format),
                (0x4a, 3 | 3 << 10),
                (0x4b, address >> 5),
                (0x4d, 2),
                (0x52, 6 << 4),
            ],
        );
    }
    for address in [0x9000, 0x9100] {
        for word in 0..16 {
            get(&mut m, address + word * 4, 4);
        }
    }
    let mut commands = projection(16, 8);
    texture_coordinates(&mut commands);
    perspective(&mut commands, 1., -0.1);
    bp_commands(
        &mut commands,
        &[
            (0x43, 0),
            (0x40, 0x13),
            (0x80, 4 << 5),
            (0x88, 6 << 20 | 3 << 10 | 3),
            (0x94, 0x9000 >> 5),
            (0x30, 3),
            (0x31, 3),
        ],
    );
    let uv = [[0., 0.], [1., 0.], [0.5, 1.]];
    draw_command(
        &mut commands,
        0x90,
        &[[-0.5, -0.5, -1.0], [0.75, -0.5, -1.0], [0., 0.75, -1.0]],
        Some(&uv),
    );
    bp_commands(&mut commands, &[(0x94, 0x9100 >> 5)]);
    draw_command(
        &mut commands,
        0x90,
        &[[-0.5, 0.5, -0.75], [0.5, 0.5, -0.75], [0., -0.5, -0.75]],
        Some(&uv),
    );
    bp_commands(
        &mut commands,
        &[
            (0x4a, 15),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 1),
            (0x41, 24),
            (0x52, (1 << 14) | (1 << 11)),
        ],
    );
    stream(&mut m, &commands);
    run.fields(&mut m, 1);
    get(&mut m, COPY_OUT, 4);
    put(&mut m, VI + 0x1c, 4, COPY_OUT.into());
    m.write_physical(COPY_OUT, &[235, 128, 235, 128].repeat(8))
        .unwrap();
    run.fields(&mut m, 1);
    let mut commands = projection(16, 1);
    perspective(&mut commands, 4. / 3., -0.5);
    draw_command(
        &mut commands,
        0x90,
        &[[1.02, -0.4, -1.0], [1.25, -0.4, -1.0], [1.15, 0.4, -1.0]],
        None,
    );
    bp_commands(&mut commands, &[(0x52, 1 << 14)]);
    stream(&mut m, &commands);
    run.fields(&mut m, 1);
}

/// From the live presentation scale fixture: a display edit prepared after the first field,
/// applied at the next boundary, then copies that keep and clear the displayed footprint.
fn live_scale(run: &Run) {
    let mut m = guest_machine();
    run.attach(&mut m, RenderMode::External);
    run.fields(&mut m, 2);
    let edit = Settings {
        auto: !run.settings.auto,
        ..run.settings
    };
    run.packet(PREPARE_DISPLAY, &edit.json(3 - run.settings.scale));
    run.packet(APPLY_DISPLAY, &[]);
    physical(&mut m);
    registers(&mut m, &[(0x52, 1 << 14)]);
    run.fields(&mut m, 1);
    registers(
        &mut m,
        &[
            (0x41, 24),
            (0x40, 0x13),
            (0x53, FILTER_CENTER),
            (0x4a, 15),
            (0x52, (1 << 14) | (1 << 11)),
            (0x52, 1 << 14),
        ],
    );
    run.fields(&mut m, 3);
}

fn vi_field(m: &mut Machine, xfb: u32) {
    put(m, VI + 4, 4, 10);
    put(m, VI + 0x1c, 4, xfb.into());
    put(m, VI + 0x48, 4, 0x0102_0000);
    put(m, VI, 4, 0x0011_0005);
}

/// From the clear and copy fixture: a clearing display copy shown by VI.
fn clear_copy(run: &Run) {
    let mut m = machine(Profile::GameCube);
    run.attach(&mut m, RenderMode::External);
    fifo_setup(&mut m);
    registers(
        &mut m,
        &[
            (0x41, 8),
            (0x4a, 15),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 1),
            (0x4f, 255),
            (0x53, FILTER_CENTER),
            (0x52, (1 << 11) | (1 << 14)),
            (0x52, (1 << 11) | (1 << 14)),
        ],
    );
    vi_field(&mut m, COPY_OUT);
    run.fields(&mut m, 2);
}

/// From the copied texture fixture: a texture copy drawn into the XFB, then overwritten.
fn copied_texture(run: &Run) {
    const XFB: u32 = 0xb000;
    let mut m = machine(Profile::GameCube);
    run.attach(&mut m, RenderMode::External);
    fifo_setup(&mut m);
    m.write_physical(COPY_OUT, &[11; 32]).unwrap();
    let mut setup = projection(16, 2);
    texture_coordinates(&mut setup);
    bp_commands(
        &mut setup,
        &[
            (0x88, (1 << 20) | (3 << 10) | 7),
            (0x94, COPY_OUT >> 5),
            (0x4a, (3 << 10) | 7),
            (0x4b, COPY_OUT >> 5),
            (0x4d, 1),
            (0x4f, 111),
            (0x53, FILTER_CENTER),
            (0x52, (1 << 11) | copy_format(1)),
            (0x52, copy_format(1)),
        ],
    );
    stream(&mut m, &setup);
    vi_field(&mut m, XFB);
    let mut draw = Vec::new();
    draw_command(
        &mut draw,
        0x80,
        &rectangle(16., 2., -0.5),
        Some(&[[0.; 2]; 4]),
    );
    bp_commands(&mut draw, &[(0x4a, 15), (0x4b, XFB >> 5), (0x52, 1 << 14)]);
    stream(&mut m, &draw);
    run.fields(&mut m, 1);
    for offset in (0..32).step_by(4) {
        put(&mut m, COPY_OUT + offset, 4, 0xc6c6_c6c6);
    }
    stream(&mut m, &draw);
    run.fields(&mut m, 1);
}

/// From the v2 copy boundary fixture: a producer copies an I8 tile after its main draw, and a
/// consumer samples it after one of eight guest treatments of its bytes.
fn copy_boundary(run: &Run, consumer: usize) {
    const TILE: u32 = 0x9200;
    const INDEX_IMAGE: u32 = 0x9400;
    const TMEM: u32 = 0x100;
    let [
        independent,
        no_sample,
        replacement,
        one_left,
        identical,
        preload,
        palette,
    ] = std::array::from_fn(|i| consumer == i + 1);
    let mut m = guest_machine();
    run.attach(&mut m, RenderMode::External);
    run.fields(&mut m, 1);
    m.cpu.msr = 0;
    m.cpu.pc &= 0x1fff_ffff;
    let height = if independent { 2 } else { 1 };
    let display = [
        (0x49, 0),
        (0x4a, 15 | ((height - 1) << 10)),
        (0x4b, COPY_OUT >> 5),
        (0x4d, 1),
        (0x43, 1),
        (0x41, 24),
        (0x40, 31),
        (0x51, 0xff_ffff),
        (0x4e, 511),
        (0x52, (1 << 14) | (1 << 11) | (1 << 10) | 3),
    ];
    registers(&mut m, &display);
    let triangle = [[-0.9, -0.7, -1.], [0.7, -0.7, -1.], [0., 0.7, -1.]];
    let mut commands = if independent {
        let mut pass = projection(8, 1);
        bp_commands(&mut pass, &[(0x40, 0), (0x41, 8)]);
        draw_command(
            &mut pass,
            0x90,
            &[[0., 0., -0.5], [8., 0., -0.5], [0., 1., -0.5]],
            None,
        );
        pass
    } else {
        let mut main = projection(16, height);
        perspective(&mut main, 4. / 3., -0.5);
        draw_command(&mut main, 0x90, &triangle, None);
        main
    };
    bp_commands(
        &mut commands,
        &[
            (0x43, 1),
            (0x49, 0),
            (0x4a, 7),
            (0x4b, TILE >> 5),
            (0x4d, 1),
            (0x41, if independent { 8 } else { 24 }),
            (0x40, if independent { 0 } else { 31 }),
            (0x52, (1 << 4) | (1 << 11) | 3),
        ],
    );
    if independent {
        commands.extend(projection(16, height));
        perspective(&mut commands, 4. / 3., -0.5);
        draw_command(&mut commands, 0x90, &triangle, None);
    }
    bp_commands(&mut commands, &display);
    stream(&mut m, &commands);
    run.fields(&mut m, 1);
    let copy_bytes: Vec<_> = (0..32)
        .map(|byte| get(&mut m, TILE + byte, 1) as u8)
        .collect();
    get(&mut m, EFB, 4);
    get(&mut m, DEPTH, 4);
    get(&mut m, COPY_OUT, 4);
    if replacement {
        m.write_physical(TILE, &[0x80; 32]).unwrap();
    } else if one_left || identical {
        let count = if one_left { 31 } else { 32 };
        m.cpu.msr = alchemii_runtime::ppc::MSR_DR;
        for (i, &byte) in copy_bytes[..count].iter().enumerate() {
            let alias = if i % 2 == 0 { 0x8000_0000 } else { 0xc000_0000 };
            put(&mut m, alias + TILE + i as u32, 1, byte.into());
        }
        m.cpu.msr = 0;
    } else if preload {
        registers(&mut m, &[(0x60, TILE >> 5), (0x61, TMEM), (0x63, 1)]);
        m.write_physical(TILE, &[0xee; 32]).unwrap();
    } else if palette {
        m.write_physical(INDEX_IMAGE, &[0; 32]).unwrap();
        registers(&mut m, &[(0x64, TILE >> 5), (0x65, 1 << 10)]);
        m.write_physical(TILE, &[0xee; 32]).unwrap();
    }
    let mut commands = projection(16, height);
    perspective(&mut commands, 4. / 3., -0.5);
    if no_sample {
        draw_command(&mut commands, 0x90, &triangle, None);
    } else {
        texture_coordinates(&mut commands);
        bp_commands(
            &mut commands,
            &[
                (0x30, 7),
                (0x31, 0),
                (0x80, 0),
                (0x88, if palette { 8 << 20 | 7 } else { 1 << 20 | 7 }),
                (0x8c, if preload { 1 << 21 | TMEM } else { 0 }),
                (0x94, if palette { INDEX_IMAGE >> 5 } else { TILE >> 5 }),
                (0x98, 0),
            ],
        );
        draw_command(
            &mut commands,
            0x90,
            &triangle,
            Some(&[[0., 0.], [1., 0.], [0.5, 1.]]),
        );
    }
    bp_commands(&mut commands, &display);
    stream(&mut m, &commands);
    run.fields(&mut m, 1);
    get(&mut m, COPY_OUT, 4);
}

fn widescreen(run: &Run, interlaced: bool, wii: Option<bool>) {
    let (settings, stream) = (run.settings, run.stream);
    aspect::run(settings.auto, interlaced, wii, |m| {
        attach(m, RenderMode::External, settings, stream);
    });
}

/// Runs a fixture of graphics.rs with the recorder in place of its renderer.
fn fixture(run: &Run, mode: RenderMode, body: fn()) {
    let (settings, stream) = (run.settings, Rc::clone(run.stream));
    RECORDER.set(Some(Box::new(move |m| attach(m, mode, settings, &stream))));
    body();
    RECORDER.set(None);
}

#[test]
fn record_graphics_worker_streams() {
    let Some(directory) = std::env::var_os("ALCHEMII_RECORD_STREAMS") else {
        return;
    };
    let directory = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap()
        .join(directory);
    std::fs::create_dir_all(&directory).unwrap();
    for entry in std::fs::read_dir(&directory).unwrap() {
        let path = entry.unwrap().path();
        if path
            .extension()
            .is_some_and(|extension| extension == "stream")
        {
            std::fs::remove_file(path).unwrap();
        }
    }
    let consumers = [
        "direct",
        "independent",
        "no-sample",
        "replacement",
        "one-byte-left",
        "identical-stores",
        "preload",
        "palette",
    ];
    type Scenario = Box<dyn Fn(&Run)>;
    let mut scenarios: Vec<(String, Scenario)> = vec![
        ("guest".into(), Box::new(guest_picture)),
        ("display".into(), Box::new(display)),
        ("live-scale".into(), Box::new(live_scale)),
        ("clear-copy".into(), Box::new(clear_copy)),
        ("copied-texture".into(), Box::new(copied_texture)),
        (
            "widescreen".into(),
            Box::new(|run| widescreen(run, false, None)),
        ),
        (
            "widescreen-interlaced".into(),
            Box::new(|run| widescreen(run, true, None)),
        ),
        (
            "widescreen-wii".into(),
            Box::new(|run| widescreen(run, false, Some(true))),
        ),
    ];
    for (i, consumer) in consumers.into_iter().enumerate() {
        scenarios.push((
            format!("copy-{consumer}"),
            Box::new(move |run| copy_boundary(run, i)),
        ));
    }
    let fixtures: [(&str, RenderMode, fn()); 6] = [
        (
            "02b-fan",
            RenderMode::Mirror,
            fan_shared_edges_scissor_cull_lines_and_points,
        ),
        (
            "02b-depth",
            RenderMode::Mirror,
            drawing_uses_all_depth_functions_and_alpha_z_order,
        ),
        (
            "02b-copy-sample",
            RenderMode::Mirror,
            draw_samples_a_copy_and_observes_ram_and_palette_changes,
        ),
        (
            "02b-filters",
            RenderMode::Mirror,
            texture_wrap_linear_and_mipmap_filters,
        ),
        (
            "02b-indirect",
            RenderMode::Mirror,
            indirect_map_offsets_a_texture_and_feeds_bump_colour,
        ),
        (
            "random-registers",
            RenderMode::External,
            random_pixel_and_texture_registers_drive_visible_primitives_to_completion,
        ),
    ];
    for (name, mode, body) in fixtures {
        scenarios.push((name.into(), Box::new(move |run| fixture(run, mode, body))));
    }
    let (mut files, mut packets, mut bytes) = (0, 0, 0);
    let mip_lod: (String, Scenario) = (
        "02b-mip-lod".into(),
        Box::new(|run| fixture(run, RenderMode::Mirror, mip_linear_lod_sixteenths)),
    );
    for (index, settings) in settings().into_iter().enumerate() {
        for (name, scenario) in scenarios.iter().chain((index == 0).then_some(&mip_lod)) {
            let stream = Shared::default();
            scenario(&Run {
                settings,
                stream: &stream,
            });
            let stream = stream.take();
            let path = directory.join(format!("{name}-{}.stream", settings.name()));
            std::fs::write(&path, &stream.bytes).unwrap();
            files += 1;
            packets += stream.packets;
            bytes += stream.bytes.len();
        }
    }
    println!(
        "recorded {files} streams, {packets} packets, {bytes} bytes in {}",
        directory.display()
    );
}
