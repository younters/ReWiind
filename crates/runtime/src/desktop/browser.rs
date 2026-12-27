//! Platform boundary for the machine worker. The machine and its disc source are
//! local to one wasm instance. Imports synchronously borrow buffers for the call.
pub mod session;
mod webhid;

use super::input_entry as entry;
use super::input_record::InputRecorder;
use super::pointer_calibration::{self as calibration, Calibration};
use super::{
    Arguments, DiscIdentity, Settings, boot_with_settings,
    capture::{AudioSummary, FrameResult, Script, parse_script, whole_frame},
    complete, complete_wii_reads, configure_remotes, executable_hash, worker_graphics,
};
use crate::{AudioBlock, Config, Controller, Frame, Host, Machine, RuntimeTable, Stop, Switches};
pub use alchemii_audio as audio_stream;
use alchemii_card::{Diverged, Merged, Slot, flash_identifier, format as format_card};
use alchemii_disc::{ByteSource, Disc};
use alchemii_wii::{remote, storage::Change};
use serde::{Deserialize, Serialize};
use std::{cell::RefCell, collections::VecDeque, io, rc::Rc};

#[link(wasm_import_module = "alchemii")]
unsafe extern "C" {
    fn open_file(name: *const u8, length: usize) -> i32;
    fn file_size(file: i32) -> i64;
    fn read_file(file: i32, offset: u64, output: *mut u8, length: usize) -> i32;
    fn send(kind: u32, data: *const u8, length: usize) -> i32;
    fn input(index: usize, output: *mut u8) -> i32;
    fn frame(width: usize, height: usize, flags: u32, rgb: *const u8, length: usize, cycle: f64);
    fn audio(rate: u32, samples: *const i16);
    fn rumble(mask: u32);
    fn wall_seconds() -> f64;
    fn observed_pixels(output: *mut u8, length: usize) -> i32;
    fn render_submit(kind: u32, data: *const u8, length: usize) -> usize;
    fn render_receive(output: *mut u8, length: usize);
}

/// The graphics worker's ring, through the page's imports.
struct GraphicsPort {
    output: Rc<RefCell<Output>>,
    track_picture_size: bool,
}

impl worker_graphics::Port for GraphicsPort {
    fn request(&mut self, kind: u32, bytes: &[u8]) -> usize {
        // SAFETY: The import borrows the packet for the duration of the call. Requests
        // which have a reply complete before the import returns.
        unsafe { render_submit(kind, bytes.as_ptr(), bytes.len()) }
    }

    fn receive(&mut self, bytes: &mut [u8]) {
        // SAFETY: The import copies the completed reply into this exclusive buffer.
        unsafe { render_receive(bytes.as_mut_ptr(), bytes.len()) }
    }

    fn presented(&mut self, frame: Frame, captured: bool) {
        let mut output = self.output.borrow_mut();
        output.frames += 1;
        if self.track_picture_size {
            output.gpu_size = Some([
                frame.width,
                frame.height * if frame.interlaced { 2 } else { 1 },
            ]);
        }
        if captured {
            output.field = Some(frame);
        }
    }
}

const OPTIONS: i32 = -1;
const WII_STORAGE: i32 = -2;
const CARD_A: i32 = -3;
/// A slot file the page gives `alchemii_command(5)` (spec 06e section 7).
const STATE: i32 = -5;
/// Send kind of a slot file.
const SEND_STATE: u32 = 15;
/// Send kind of a sentence for the player.
const SEND_NOTICE: u32 = 16;
/// What a [`Change::Keep`] calls the memory card (spec 06e section 7).
const CARD_FILE: &str = "memory-card";

struct Source(i32);

impl Source {
    fn open(name: &str) -> io::Result<Self> {
        // SAFETY: The host reads only length bytes from the live string.
        let id = unsafe { open_file(name.as_ptr(), name.len()) };
        if id < 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("disc file {name:?}"),
            ));
        }
        Ok(Self(id))
    }

    fn contents(mut self) -> Result<Vec<u8>, String> {
        let size = self.len().map_err(|e| e.to_string())?;
        let size = usize::try_from(size).map_err(|_| "host file is too large")?;
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(size)
            .map_err(|error| error.to_string())?;
        bytes.resize(size, 0);
        self.read_exact_at(0, &mut bytes)
            .map_err(|e| e.to_string())?;
        Ok(bytes)
    }
}

impl ByteSource for Source {
    fn len(&mut self) -> io::Result<u64> {
        // SAFETY: The host takes an integer file handle and checks it.
        u64::try_from(unsafe { file_size(self.0) })
            .map_err(|_| io::Error::other("host file unavailable"))
    }

    fn read_exact_at(&mut self, offset: u64, output: &mut [u8]) -> io::Result<()> {
        // SAFETY: The host fills this exclusive slice and does not retain the pointer.
        if unsafe { read_file(self.0, offset, output.as_mut_ptr(), output.len()) } != 0 {
            return Err(io::Error::other("host file read failed"));
        }
        Ok(())
    }
}

fn clock_seconds() -> f64 {
    // SAFETY: The clock import takes no arguments and returns a scalar.
    unsafe { wall_seconds() }
}

fn write(kind: u32, bytes: &[u8]) -> Result<(), String> {
    // SAFETY: The host copies the live byte slice synchronously.
    if unsafe { send(kind, bytes.as_ptr(), bytes.len()) } == 0 {
        Ok(())
    } else {
        Err(format!("host rejected output {kind}"))
    }
}

fn json(kind: u32, value: &impl Serialize) -> Result<(), String> {
    let mut bytes = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    bytes.push(b'\n');
    write(kind, &bytes)
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Options {
    script: Option<String>,
    directory: bool,
    channel: bool,
    site: bool,
    launched: bool,
    max_cycles: Option<u64>,
    frames: Option<usize>,
    frame_hashes: bool,
    capture: bool,
    live: bool,
    card: bool,
    gpu: bool,
    render_scale: u32,
    display_aspect: bool,
    settings: Settings,
    pointer_calibrations: serde_json::Value,
    /// The per-disc extension setting for Remotes 1-4 (spec 06 section 7.3).
    remote_extensions: Vec<String>,
}

#[derive(Default)]
struct Output {
    field: Option<Frame>,
    gpu_size: Option<[usize; 2]>,
    wide: bool,
    frames: u64,
    audio: Vec<AudioBlock>,
    transport: VecDeque<String>,
}

/// Live input as the guest sees it during one field (spec 09 section 4): read from the shared
/// input block and the real remotes once per field, recorded, and kept for the whole field.
#[derive(Default)]
struct Live {
    field: Option<u64>,
    remote_field: Option<u64>,
    calibration: Calibration,
    reported_view: Option<calibration::View>,
    core_hz: u32,
    controllers: [Option<Controller>; 4],
    remotes: [Option<remote::Input>; 4],
    real: webhid::WebRemotes,
    /// The extension the page wants on each Remote, starting from the boot setting.
    extensions: [Option<remote::ExtensionKind>; 4],
    recorder: InputRecorder,
    rumble: u32,
    sent_rumble: Option<u32>,
}

struct BrowserHost {
    output: Rc<RefCell<Output>>,
    script: Option<Script>,
    storage: Vec<Change>,
    live: bool,
    capture: bool,
    wii: bool,
    state: Rc<RefCell<Live>>,
}

fn live_input(index: usize) -> Option<[u8; entry::BYTES]> {
    let mut bytes = [0; entry::BYTES];
    // SAFETY: `bytes` is a live, exclusive buffer; the host writes exactly its length into it
    // during the call and keeps no pointer.
    (unsafe { input(index, bytes.as_mut_ptr()) } != 0).then_some(bytes)
}

impl BrowserHost {
    fn latch(&mut self, field: u64) -> std::cell::RefMut<'_, Live> {
        let mut live = self.state.borrow_mut();
        if live.field != Some(field) {
            live.field = Some(field);
            live.controllers =
                std::array::from_fn(|port| live_input(port).as_ref().map(entry::controller));
            let Live {
                controllers,
                recorder,
                ..
            } = &mut *live;
            for (port, state) in controllers.iter().enumerate() {
                recorder.record_controller(port, field, *state);
            }
        }
        live
    }

    fn latch_remotes(&mut self, field: u64, time: u64) -> std::cell::RefMut<'_, Live> {
        let mut live = self.state.borrow_mut();
        if live.remote_field != Some(field) {
            live.remote_field = Some(field);
            let real = live.real.inputs();
            let guest = time as f64 / f64::from(live.core_hz);
            live.remotes = std::array::from_fn(|index| {
                real[index].or_else(|| {
                    live_input(index + 4).map(|bytes| {
                        let entry::RemoteEntry {
                            mut input,
                            extension,
                            ..
                        } = entry::remote(&bytes);
                        // A real Remote on the slot ignores the request (spec 06 section 7.1).
                        if let Some(kind) = extension
                            && live.extensions[index] != Some(kind)
                        {
                            live.extensions[index] = Some(kind);
                            live.recorder.record_extension(index, field, kind);
                        }
                        if index == 0 {
                            let point = match input.pointer {
                                Some(remote::Pointer::Picture { coordinates }) => Some(coordinates),
                                _ => None,
                            };
                            live.calibration.sample(point, guest, &mut input);
                        }
                        input
                    })
                })
            });
            let Live {
                remotes, recorder, ..
            } = &mut *live;
            for (index, input) in remotes.iter().enumerate() {
                recorder.record_remote(index, field, *input);
            }
        }
        live
    }

    fn set_rumble(&mut self, bit: u32, on: bool) {
        let mut live = self.state.borrow_mut();
        live.rumble = (live.rumble & !(1 << bit)) | (u32::from(on) << bit);
    }
}

impl Host for BrowserHost {
    fn controller(&mut self, index: usize, field: u64, time: u64) -> Option<Controller> {
        if let Some(script) = &self.script {
            return script.controller(index, field);
        }
        if !self.live {
            return (index == 0).then(Controller::default);
        }
        let controller = *self.latch(field).controllers.get(index)?;
        if !self.wii {
            // Keep the recording's complete live input sample on GameCube, where IPC never polls.
            self.latch_remotes(field, time);
        }
        controller
    }

    fn sample_picture_settings(
        &mut self,
        field: u64,
        view: &mut dyn FnMut() -> remote::PictureView,
    ) {
        if !self.live || self.capture || self.script.is_some() {
            return;
        }
        let mut live = self.state.borrow_mut();
        if live.remote_field != Some(field) {
            let mouse_source = live.real.inputs()[0].is_none();
            if live.calibration.is_disc() {
                live.calibration.update(view(), mouse_source);
            }
        }
    }

    fn remote(&mut self, index: usize, field: u64, time: u64) -> Option<remote::Input> {
        if let Some(script) = &self.script {
            return script.remote(index, field);
        }
        if !self.live {
            return None;
        }
        *self.latch_remotes(field, time).remotes.get(index)?
    }

    fn remote_extension(&mut self, index: usize, field: u64) -> Option<remote::ExtensionKind> {
        if let Some(script) = &self.script {
            return script.remote_extension(index, field);
        }
        let live = self.state.borrow();
        if !self.live || live.real.inputs()[index].is_some() {
            return None;
        }
        live.extensions[index]
    }

    fn mouse_remote_connection(&mut self, connected: bool) {
        if self.live && self.script.is_none() && !self.capture {
            self.state.borrow_mut().calibration.connection(connected);
        }
    }

    fn remote_output(&mut self, index: usize, leds: u8, rumble: bool) {
        if index < 4 && self.live {
            let real = {
                let mut live = self.state.borrow_mut();
                live.real.set_guest_output(index, leds, rumble)
            };
            if !real {
                self.set_rumble(4 + index as u32, rumble);
            }
        }
    }

    fn rumble(&mut self, channel: usize, mode: u8) {
        if channel < 4 && self.live {
            self.set_rumble(channel as u32, mode == 1);
        }
    }

    fn switches(&mut self) -> Switches {
        Switches {
            reset_pressed: self.script.is_none()
                && self.live
                && live_input(4).is_some_and(|b| entry::remote(&b).reset),
            ..Switches::default()
        }
    }

    fn audio(&mut self, block: AudioBlock) {
        if self.live {
            // SAFETY: The host copies the eight stereo pairs synchronously.
            unsafe { audio(block.rate, block.samples.as_ptr().cast()) };
        }
        if self.capture {
            self.output.borrow_mut().audio.push(block);
        }
    }

    fn present(&mut self, frame: Frame) {
        let mut output = self.output.borrow_mut();
        output.field = Some(frame);
        output.frames += 1;
    }

    fn window_aspect(&mut self, wide: bool) {
        self.output.borrow_mut().wide = wide;
    }

    fn yield_requested(&self) -> bool {
        self.output.borrow().field.is_some()
    }

    fn wii_storage(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.storage)
    }

    fn transport_log(&mut self, line: &str) {
        let mut output = self.output.borrow_mut();
        if output.transport.len() == 256 {
            output.transport.pop_front();
        }
        output.transport.push_back(line.into());
    }
}

struct Run {
    machine: Machine,
    disc: Disc,
    output: Rc<RefCell<Output>>,
    live: Rc<RefCell<Live>>,
    options: Options,
    results: Vec<FrameResult>,
    previous: Option<Frame>,
    first_card_write: bool,
    /// A state was loaded whose card is not what the page has (spec 06e section 6).
    diverged: Option<Diverged>,
    saved_at: u64,
    error: Option<String>,
    /// The game a save state belongs to.
    game: crate::states::GameIdentity,
    /// A slot save waiting for the end of the field, and the steps run since.
    pending_state: Option<u32>,
    fields: u64,
}

thread_local! {
    static RUN: RefCell<Option<Run>> = const { RefCell::new(None) };
}

impl Options {
    fn read() -> Result<Self, String> {
        let mut options: Self = serde_json::from_slice(&Source(OPTIONS).contents()?)
            .map_err(|e| format!("run options: {e}"))?;
        options.settings.fast = options.settings.fast_selection();
        if options.settings.fast.play_audio && options.settings.dsp_silent {
            return Err("play-audio conflicts with dsp_silent".into());
        }
        Ok(options)
    }
}

/// The disc through the host's files: an extracted folder, a channel WAD or a disc image.
fn open_disc(directory: bool, channel: bool) -> Result<Disc, String> {
    if directory {
        Disc::from_directory_source(|name| Ok(Box::new(Source::open(name)?)))
    } else if channel {
        Source::open("")
            .and_then(|source| source.contents().map_err(io::Error::other))
            .and_then(|bytes| alchemii_disc::Wad::from_bytes(&bytes))
            .and_then(Disc::from_wad)
    } else {
        Source::open("").and_then(|source| Disc::from_source(Box::new(source)))
    }
    .map_err(|e| e.to_string())
}

fn verified_disc(options: &Options, expected: &DiscIdentity) -> Result<Disc, String> {
    let disc = open_disc(options.directory, options.channel)?;
    let actual = &disc.identity;
    if actual.identifier != expected.identifier
        || actual.disc_number != expected.number
        || actual.revision != expected.revision
    {
        return Err(format!(
            "Disc mismatch. Expected {} disc {} revision {}, received {} disc {} revision {}.",
            expected.identifier,
            expected.number,
            expected.revision,
            actual.identifier,
            actual.disc_number,
            actual.revision
        ));
    }
    if executable_hash(&disc) != expected.dol_hash {
        return Err(format!(
            "Disc mismatch. The main executable in {} differs from the one used for this build.",
            expected.identifier
        ));
    }
    Ok(disc)
}

impl Run {
    fn new(
        options: Options,
        mut disc: Disc,
        config: Config,
        table: &'static RuntimeTable,
        game: crate::states::GameIdentity,
    ) -> Result<Self, String> {
        if options.site
            && !options.capture
            && let Some(banner) =
                alchemii_disc::banner::read(&mut disc, options.settings.language())
        {
            json(8, &banner)?;
        }
        let script = options
            .script
            .as_deref()
            .map(parse_script)
            .transpose()
            .map_err(|(line, reason)| format!("Input script line {line}: {reason}"))?;
        let output = Rc::new(RefCell::new(Output::default()));
        let storage = Source(WII_STORAGE).contents()?;
        let storage = if storage.is_empty() {
            Vec::new()
        } else {
            serde_json::from_slice(&storage).map_err(|e| format!("Wii storage: {e}"))?
        };
        if options.settings.boot_rom.is_some()
            || options.settings.dsp_irom.is_some()
            || options.settings.dsp_coefficients.is_some()
        {
            return Err("Browser settings cannot refer to local ROM paths".into());
        }
        let hardware = options.settings.resolved_hardware(config.pal);
        let identity = (options.live && !options.capture && script.is_none())
            .then(|| calibration::Identity::from_disc(&disc))
            .flatten();
        let auto_enabled = identity.is_some() && options.settings.fast.play;
        let mut calibration = Calibration::new(identity, options.pointer_calibrations.clone());
        if auto_enabled {
            calibration.enable_auto(true);
        }
        let mut args = Arguments::default();
        for (slot, name) in args
            .remote_extensions
            .iter_mut()
            .zip(&options.remote_extensions)
        {
            slot.kind = super::parse_extension(Some(name))?;
        }
        if let Some(script) = &script {
            script.apply_extensions(&mut args);
        }
        let boot_extensions = args.remote_extensions.map(|slot| slot.kind);
        let mut recorder = InputRecorder::in_memory();
        recorder.boot_extensions(boot_extensions);
        let live = Rc::new(RefCell::new(Live {
            calibration,
            core_hz: config.core_hz,
            extensions: boot_extensions.map(Some),
            recorder,
            ..Live::default()
        }));
        let host = BrowserHost {
            output: output.clone(),
            script,
            storage,
            live: options.live,
            capture: options.capture,
            wii: disc.identity.console == alchemii_disc::Console::Wii,
            state: Rc::clone(&live),
        };
        let mut machine = boot_with_settings(
            &mut disc,
            config,
            hardware,
            Vec::new(),
            host,
            &options.settings.machine()?,
        )?;
        if options.launched {
            super::launched_boot(&mut machine)?;
        }
        configure_remotes(&mut machine, &args);
        let mut first_card_write = false;
        if options.card {
            let mut card = Source(CARD_A).contents()?;
            if card.is_empty() {
                first_card_write = true;
                card = format_card(&flash_identifier(Slot::A, 16), 16)
                    .ok_or("invalid memory card size")?;
            }
            machine.insert_memory_card(Slot::A, card)?;
        }
        {
            machine.install(table)?;
        }
        if options.gpu {
            machine.set_render_sink(
                crate::RenderMode::External,
                worker_graphics::Graphics::new(
                    GraphicsPort {
                        output: output.clone(),
                        track_picture_size: auto_enabled,
                    },
                    options.capture,
                    options.render_scale.max(1),
                    options.settings.fast,
                ),
            );
        }
        if !options.capture {
            machine.set_display_aspect_detection(options.display_aspect);
        }
        // Commit room for the renderer, decoded disc data and captures at boot.
        // The wasm allocator retains freed pages and uses them for later allocations.
        let mut reserve = Vec::<u8>::new();
        reserve
            .try_reserve_exact(96 * 1024 * 1024)
            .map_err(|error| format!("Cannot reserve browser working memory: {error}"))?;
        std::hint::black_box(&reserve);
        drop(reserve);
        machine.enable_report(false);
        Ok(Self {
            machine,
            disc,
            output,
            live,
            options,
            results: Vec::new(),
            previous: None,
            first_card_write,
            diverged: None,
            saved_at: 0,
            error: None,
            game,
            pending_state: None,
            fields: 0,
        })
    }

    /// Sends the machine state as a slot file (send kind 15).
    fn send_state(&mut self) -> Result<(), String> {
        let state = self.machine.save_state()?;
        // The module has no wall clock; the page dates a slot by its file.
        let header = crate::states::Header::new(self.game.clone(), "web", 0, self.fields);
        write(SEND_STATE, &crate::states::encode(&header, &[], &state)?)
    }

    /// Loads the slot file the page holds as side file −5, `resume` with the game's own files as
    /// they are now.
    fn load_state(&mut self, resume: bool) -> Result<(), String> {
        let bytes = Source(STATE).contents()?;
        let slot = crate::states::decode(&bytes, &self.game)?;
        // The page has what this machine still held, and the card file is what it was given last.
        self.save(true)?;
        let card = |machine: &mut Machine| {
            let card = machine.memory_cards_mut()?[0].as_ref()?;
            Some(card.image().to_vec())
        };
        let file = match self.diverged.take() {
            Some(diverged) => Some(diverged.file().to_vec()),
            None => card(&mut self.machine),
        };
        if resume {
            self.machine.resume_state(slot.state)?;
        } else {
            self.machine.restore_state(slot.state)?;
        }
        self.diverged = card(&mut self.machine)
            .zip(file)
            .and_then(|(guest, file)| Diverged::new(&guest, &file));
        self.fields = slot.header.field;
        self.previous = None;
        self.pending_state = None;
        Ok(())
    }

    fn publish_calibration(&self) -> Result<(), String> {
        let mut live = self.live.borrow_mut();
        let view = live.calibration.view();
        if live.reported_view != Some(view) {
            live.reported_view = Some(view);
            let menu = alchemii_gui::MenuItems {
                home: self.options.site,
                mouse_picture_pointer: view.available,
                auto_pointer_calibration: view.auto_available,
                automatic_mapping: view.run_fit,
                dsu_pointer: false,
            };
            json(9, &(view, menu.items()))?;
            if let Some(([width, height], rgb)) = live.calibration.mark_picture() {
                let mut bytes = Vec::with_capacity(8 + rgb.len());
                bytes.extend((width as u32).to_le_bytes());
                bytes.extend((height as u32).to_le_bytes());
                bytes.extend(rgb);
                write(11, &bytes)?;
            }
        }
        Ok(())
    }

    fn calibrate(&self, action: u32, point: [f64; 2]) -> Result<(), String> {
        let mut live = self.live.borrow_mut();
        if action == calibration::MARK_START {
            live.calibration.start_mark(clock_seconds())?;
        } else if action == calibration::AUTO_START {
            live.calibration.announce_auto(clock_seconds())?;
        } else if action == calibration::RETRY && live.calibration.view().automatic {
            live.calibration.start_auto(clock_seconds())?;
        } else {
            live.calibration.action(action, point, save_entries)?;
        }
        drop(live);
        self.publish_calibration()
    }

    fn step(&mut self) -> Result<bool, String> {
        let max_cycles = self.options.max_cycles.unwrap_or(u64::MAX);
        let budget = max_cycles.saturating_sub(self.machine.time).min(200_000);
        if self
            .options
            .frames
            .is_some_and(|n| n as u64 <= self.output.borrow().frames)
        {
            return Ok(false);
        }
        if budget == 0 {
            return if self.options.frames.is_some() {
                Err(format!("guest reached the cycle limit ({max_cycles})"))
            } else {
                Ok(false)
            };
        }
        if self.options.live && self.options.script.is_none() {
            let output = &self.output;
            let changes = {
                let mut live = self.live.borrow_mut();
                live.real.poll(&mut |line| {
                    let mut output = output.borrow_mut();
                    if output.transport.len() == 256 {
                        output.transport.pop_front();
                    }
                    output.transport.push_back(line);
                });
                live.real.topology_changes()
            };
            for (slot, kind, motion_plus) in changes {
                self.machine.plug_remote_extension(slot, kind, motion_plus);
            }
        }
        let stop = self.machine.run(budget);
        if self.options.live {
            let mut live = self.live.borrow_mut();
            if live.sent_rumble != Some(live.rumble) {
                live.sent_rumble = Some(live.rumble);
                // SAFETY: the import takes a plain integer.
                unsafe { rumble(live.rumble) };
            }
        }
        complete_wii_reads(&mut self.machine, &mut self.disc)?;
        // Spec 05d: the image reader's sector groups are released after unencrypted reads.
        self.disc.release_image_reader();
        match stop {
            Stop::Waiting(request) => complete(&mut self.machine, &mut self.disc, request)?,
            Stop::Budget => {}
            Stop::Halted(value) => {
                return Err(format!("guest halted before capture completed ({value})"));
            }
            Stop::Fatal(reason) => return Err(reason),
            Stop::Stm(..) | Stop::FormatRefused(_) | Stop::LaunchDisc(_) => return Ok(false),
            Stop::Launch(title) => {
                write(7, format!("{title:016x}").as_bytes())?;
                return Ok(false);
            }
        }
        self.machine.diagnostics.clear();

        {
            let mut live = self.live.borrow_mut();
            if live.calibration.attempting() {
                if let Some(size) = self.output.borrow().gpu_size {
                    live.calibration.picture_size(size);
                }
                let game_time = self.machine.time as f64 / f64::from(live.core_hz);
                live.calibration.tick(game_time, clock_seconds());
                live.calibration.save_fit(save_entries);
            }
        }
        if let Some(steps) = &mut self.pending_state {
            *steps += 1;
        }
        let field_ended = self.output.borrow().field.is_some();
        if let Some(field) = self.output.borrow_mut().field.take() {
            self.fields += 1;
            if self.options.capture {
                let whole = self
                    .options
                    .frame_hashes
                    .then(|| whole_frame(&field, self.previous.as_ref()))
                    .flatten();
                self.results
                    .push(FrameResult::new(&field, whole.as_deref()));
            }
            if self.options.live && !self.options.gpu {
                let wide = self.output.borrow().wide;
                let flags = u32::from(field.even)
                    | (u32::from(field.interlaced) << 1)
                    | (u32::from(wide) << 2);
                // SAFETY: The live RGB slice holds the indicated field and the host copies it before returning.
                unsafe {
                    frame(
                        field.width,
                        field.height,
                        flags,
                        field.rgb.as_ptr(),
                        field.rgb.len(),
                        field.time as f64,
                    )
                };
            }
            let mut live = self.live.borrow_mut();
            let observing = live.calibration.attempting();
            if observing {
                let size = super::capture::observed_size(&field);
                live.calibration.picture_size(size);
                let guest = field.time as f64 / f64::from(live.core_hz);
                if live.calibration.wants_frame(guest)
                    && let Some(rgb) =
                        super::capture::observed_picture(&field, self.previous.as_ref())
                {
                    live.calibration.observe(guest, size, rgb);
                }
            }
            self.previous = (observing || self.options.frame_hashes).then_some(field);
        }
        // A slot save waits for the end of a field, or about ten fields without one.
        if self
            .pending_state
            .is_some_and(|steps| field_ended || steps > 400)
        {
            self.pending_state = None;
            self.send_state()?;
        }
        if self.options.live
            && !self.options.capture
            && self.machine.time.saturating_sub(self.saved_at)
                >= u64::from(self.machine.config().core_hz)
        {
            self.save(false)?;
        }
        Ok(true)
    }

    fn save(&mut self, flush: bool) -> Result<(), String> {
        if self.options.capture {
            return Ok(());
        }
        let changes = self.machine.wii_storage_changes(flush);
        if !changes.is_empty() {
            json(5, &changes)?;
        }
        if let Some(card) = self
            .machine
            .memory_cards_mut()
            .and_then(|cards| cards[0].as_mut())
            && (self.first_card_write || card.is_changed())
        {
            let merged = match &mut self.diverged {
                None => write(6, card.image()).map(|()| true),
                Some(diverged) => match diverged.update(card.image()) {
                    Merged::File { image, replaced } => {
                        if replaced {
                            json(
                                5,
                                &[Change::Keep {
                                    path: CARD_FILE.into(),
                                }],
                            )?;
                        }
                        write(6, &image).map(|()| true)
                    }
                    Merged::Unfinished => Ok(false),
                    Merged::Impossible(reason) => {
                        let text = format!("This save isn't on the memory card. {reason}");
                        write(SEND_NOTICE, text.as_bytes()).map(|()| true)
                    }
                },
            }?;
            if merged {
                card.changed();
                self.first_card_write = false;
            }
        }
        self.saved_at = self.machine.time;
        Ok(())
    }

    fn report(&mut self) -> Result<(), String> {
        #[derive(Serialize)]
        struct Report<'a, T> {
            #[serde(flatten)]
            machine: T,
            #[serde(skip_serializing_if = "Option::is_none")]
            audio_capture: Option<AudioSummary>,
            #[serde(flatten)]
            fast: Option<crate::report::FastReport<'a>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            automatic_pointer_calibration: Option<&'a super::pointer_auto::Diagnostics>,
        }
        self.machine.resolve_report_stack();
        let output = self.output.borrow();
        let machine =
            self.machine
                .run_report(&output.transport, output.frames, self.error.as_deref());
        let live = self.live.borrow();
        json(
            4,
            &Report {
                automatic_pointer_calibration: live.calibration.diagnostics(),
                machine,
                audio_capture: self
                    .options
                    .capture
                    .then(|| AudioSummary::from_blocks(&output.audio)),
                fast: crate::report::FastReport::new(
                    self.options.settings.fast,
                    0,
                    self.machine.fast_idle_stats(),
                    self.machine.library_report(),
                ),
            },
        )
    }

    /// Sends the input fed to the guest so far as an input script (`--record-input`).
    fn record(&self) -> Result<(), String> {
        write(7, self.live.borrow().recorder.to_script().as_bytes())
    }

    fn finish(&mut self) -> Result<(), String> {
        if self.options.live && !self.options.capture {
            self.save(true)?;
        }
        self.report()?;
        if self.options.capture {
            json(2, &self.results)?;
            json(3, &self.output.borrow().audio)?;
        }
        Ok(())
    }
}

fn status(result: Result<i32, String>) -> i32 {
    result.unwrap_or_else(|error| {
        let _ = write(1, error.as_bytes());
        -1
    })
}

pub fn init(expected: &DiscIdentity, config: Config, table: &'static RuntimeTable) -> i32 {
    let options = match Options::read() {
        Ok(options) => options,
        Err(error) => return status(Err(error)),
    };
    let disc = verified_disc(&options, expected);
    let disc = match disc {
        Ok(disc) => disc,
        Err(error) => {
            let _ = write(1, error.as_bytes());
            return -2; // Disc open or identity failure, distinct from other start errors.
        }
    };
    let game = crate::states::GameIdentity::new(
        expected.identifier,
        expected.number,
        expected.revision,
        &expected.dol_hash,
    );
    status(Run::new(options, disc, config, table, game).map(|run| {
        RUN.with_borrow_mut(|state| *state = Some(run));
        0
    }))
}

pub fn step() -> i32 {
    RUN.with_borrow_mut(|state| {
        let Some(run) = state else { return -1 };
        status(match run.step() {
            Ok(running) => run.publish_calibration().map(|()| i32::from(running)),
            Err(error) => {
                run.error = Some(error.clone());
                Err(error)
            }
        })
    })
}

pub fn command(action: u32) -> i32 {
    RUN.with_borrow_mut(|state| {
        let Some(run) = state else { return -1 };
        status(
            match action {
                0 => run.finish(),
                1 => run.save(true),
                2 => run.report(),
                3 => run.record(),
                // Save states (spec 06e section 7): at the end of the field, now, or load.
                4 => {
                    run.pending_state = Some(0);
                    Ok(())
                }
                5 => run.load_state(false),
                7 => run.load_state(true),
                // Leaving: the state relies on what was stored before it.
                6 => run.save(true).and_then(|()| run.send_state()),
                _ => Err("unknown machine command".into()),
            }
            .map(|()| 0),
        )
    })
}

pub fn display_aspect(enabled: bool) -> i32 {
    RUN.with_borrow_mut(|state| {
        let Some(run) = state else { return -1 };
        if !run.options.capture {
            run.options.display_aspect = enabled;
            run.machine.set_display_aspect_detection(enabled);
        }
        0
    })
}

/// Keeps the saved pointer calibrations in the page's settings.
fn save_entries(
    old: &serde_json::Value,
    update: &dyn Fn(&serde_json::Value) -> serde_json::Value,
) -> Result<serde_json::Value, String> {
    let entries = update(old);
    json(10, &entries).map_err(|_| "Could not save pointer calibration.".to_string())?;
    Ok(entries)
}

pub fn calibrate(action: u32, x: f64, y: f64) -> i32 {
    RUN.with_borrow(|state| {
        let Some(run) = state else { return -1 };
        status(run.calibrate(action, [x, y]).map(|()| 0))
    })
}

pub fn observe(cycle: u64, size: [usize; 2]) -> i32 {
    RUN.with_borrow(|state| {
        let Some(run) = state else { return -1 };
        let Some(pixels) = size[0].checked_mul(size[1]) else {
            return 0;
        };
        if pixels == 0 || pixels > super::pointer_auto::MAX_PIXELS {
            return 0;
        }
        let mut live = run.live.borrow_mut();
        let guest = cycle as f64 / f64::from(live.core_hz);
        if live.calibration.wants_frame(guest) {
            let mut rgb = vec![0; pixels * 3];
            // SAFETY: The worker copies a completed transfer into this exclusive slice.
            if unsafe { observed_pixels(rgb.as_mut_ptr(), rgb.len()) } != 0 {
                live.calibration.observe(guest, size, rgb);
            }
        }
        drop(live);
        status(run.publish_calibration().map(|()| 0))
    })
}

/// A real Remote in the player slot the driver gave it, for the page's menus (the Rune
/// shell's pointer): `which` 0 connected, 1 the page's WebHID device number (whose reports
/// carry the buttons), 2 pointer seen, 3 and 4 the pointer's x and y (0 to 1 across the
/// picture).
pub fn real_remote(slot: u32, which: u32) -> f64 {
    RUN.with_borrow(|state| {
        let Some(run) = state else { return 0.0 };
        let live = run.live.borrow();
        let Some(device) = live.real.device(slot as usize) else {
            return 0.0;
        };
        let input = live.real.inputs().get(slot as usize).copied().flatten();
        let point = match input.and_then(|input| input.pointer) {
            Some(
                remote::Pointer::Plain(point)
                | remote::Pointer::Picture { coordinates: point }
                | remote::Pointer::ExtendedPicture {
                    extended_coordinates: point,
                },
            ) => Some(point),
            None => None,
        };
        match which {
            0 => 1.0,
            1 => f64::from(device),
            2 => f64::from(u8::from(point.is_some())),
            3 => point.map_or(0.0, |point| f64::from(point[0])),
            4 => point.map_or(0.0, |point| f64::from(point[1])),
            _ => 0.0,
        }
    })
}

/// Advances the real Remotes' links while the guest is paused, so the HOME screen's pointer
/// and buttons keep moving (the guest's own extension changes wait for the next step).
pub fn real_poll() {
    RUN.with_borrow(|state| {
        let Some(run) = state else { return };
        if !run.options.live {
            return;
        }
        let output = &run.output;
        run.live.borrow_mut().real.poll(&mut |line| {
            let mut output = output.borrow_mut();
            if output.transport.len() == 256 {
                output.transport.pop_front();
            }
            output.transport.push_back(line);
        });
    });
}

pub fn metric(which: u32) -> u64 {
    RUN.with_borrow(|state| {
        state.as_ref().map_or(0, |run| match which {
            0 => run.machine.time,
            1 => run.machine.translated,
            2 => run.machine.fallback,
            3 => run.output.borrow().frames,
            4 => u64::from(run.machine.config().core_hz),
            // Execution mode for the page, after Rust has resolved the fast options.
            5 if run.options.settings.fast.play => 1,
            5 if run.options.settings.fast.any() || cfg!(feature = "fast-float") => 2,
            6 => run.machine.idle_skipped(),
            _ => 0,
        })
    })
}
