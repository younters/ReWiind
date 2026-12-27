use super::input_record::{CLASSIC_BUTTONS, InputRecorder};
use super::pointer_calibration::Identity;
use super::script_mouse::ScriptMouse;
use super::storage::{StorageArea, persist};
use super::{
    Arguments, Config, Disc, HardwareConfig, Host, RuntimeTable, Stop, boot_with_settings, complete,
};
use crate::{AudioBlock, Controller, Frame};
use alchemii_wii::{remote, storage::Change};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

const BUTTONS: [&str; 12] = [
    "A", "B", "X", "Y", "Start", "Left", "Right", "Down", "Up", "Z", "R", "L",
];
#[derive(Default)]
pub(super) struct Script {
    controllers: [BTreeMap<u64, Option<Controller>>; 4],
    remotes: [BTreeMap<u64, Option<remote::Input>>; 4],
    extensions: [Option<remote::ExtensionKind>; 4],
    /// `<field> remote-extension N kind`: plugged at that field's input boundary.
    extension_changes: [BTreeMap<u64, remote::ExtensionKind>; 4],
    /// `<field> remote-motion-plus N on|off`, plugged the same way.
    motion_plus_changes: [BTreeMap<u64, bool>; 4],
}

impl Script {
    pub(super) fn apply_extensions(&self, args: &mut Arguments) {
        for (slot, kind) in args.remote_extensions.iter_mut().zip(self.extensions) {
            if let Some(kind) = kind {
                slot.kind = kind;
            }
        }
    }

    pub(super) fn controller(&self, channel: usize, frame: u64) -> Option<Controller> {
        self.controllers[channel]
            .range(..=frame)
            .next_back()
            .map_or_else(
                || (channel == 0).then(Controller::default),
                |(_, state)| *state,
            )
    }

    pub(super) fn remote_motion_plus(&self, index: usize, field: u64) -> Option<bool> {
        self.motion_plus_changes[index]
            .range(..=field)
            .next_back()
            .map(|(_, on)| *on)
    }

    /// The extension the script wants on a Remote at a field, once a numbered line has set one.
    pub(super) fn remote_extension(
        &self,
        index: usize,
        field: u64,
    ) -> Option<remote::ExtensionKind> {
        self.extension_changes[index]
            .range(..=field)
            .next_back()
            .map(|(_, kind)| *kind)
    }

    pub(super) fn remote(&self, index: usize, field: u64) -> Option<remote::Input> {
        self.remotes[index]
            .range(..=field)
            .next_back()
            .and_then(|(_, input)| *input)
    }
}

const REMOTE_BUTTONS: [(&str, u16); 11] = [
    ("A", remote::Buttons::A),
    ("B", remote::Buttons::B),
    ("One", remote::Buttons::ONE),
    ("Two", remote::Buttons::TWO),
    ("Plus", remote::Buttons::PLUS),
    ("Minus", remote::Buttons::MINUS),
    ("Home", remote::Buttons::HOME),
    ("Left", remote::Buttons::LEFT),
    ("Right", remote::Buttons::RIGHT),
    ("Up", remote::Buttons::UP),
    ("Down", remote::Buttons::DOWN),
];

#[derive(Serialize)]
struct CaptureReport<'a, T> {
    #[serde(flatten)]
    report: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_capture: Option<AudioSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    audio_wav: Option<super::audio::WavReport>,
    #[serde(flatten)]
    timing: Option<Timing>,
    #[serde(flatten)]
    fast: Option<crate::report::FastReport<'a>>,
}
#[derive(Serialize)]
struct Timing {
    run_host_seconds: f64,
    dsp_host_seconds: f64,
    dsp_host_share: f64,
}

#[derive(Serialize)]
pub(super) struct FrameResult {
    number: u64,
    time: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame_sha256: Option<String>,
}

impl FrameResult {
    pub(super) fn new(frame: &Frame, whole: Option<&[u8]>) -> Self {
        Self {
            number: frame.number,
            time: frame.time,
            sha256: Some(rgb_hash(&frame.rgb)),
            frame_sha256: whole.map(rgb_hash),
        }
    }

    /// A field nobody asked pixels for: its number and time only.
    fn unread(frame: &Frame) -> Self {
        Self {
            number: frame.number,
            time: frame.time,
            sha256: None,
            frame_sha256: None,
        }
    }
}

#[derive(Default)]
struct DspTiming {
    started: Option<Instant>,
    total: Duration,
}

#[derive(Serialize)]
pub(super) struct AudioSummary {
    blocks: usize,
    nonzero_blocks: usize,
    peak: u16,
    sha256: String,
}

impl AudioSummary {
    pub(super) fn from_blocks(blocks: &[AudioBlock]) -> Self {
        let mut summary = Self {
            blocks: blocks.len(),
            nonzero_blocks: 0,
            peak: 0,
            sha256: String::new(),
        };
        let mut hash = Sha256::new();
        for block in blocks {
            hash.update(block.time.to_be_bytes());
            hash.update(block.rate.to_be_bytes());
            let peak = block
                .samples
                .into_iter()
                .flatten()
                .map(|sample| {
                    hash.update(sample.to_be_bytes());
                    sample.unsigned_abs()
                })
                .max()
                .unwrap_or(0);
            summary.nonzero_blocks += usize::from(peak != 0);
            summary.peak = summary.peak.max(peak);
        }
        summary.sha256 = super::digest_hex(hash.finalize());
        summary
    }
}

#[derive(Clone)]
struct Capture {
    script: Rc<Script>,
    /// With `--script-mouse`, the pointer mapping of a live mouse (spec 03c §1).
    mouse: Option<Rc<RefCell<ScriptMouse>>>,
    input_recorder: Option<Rc<RefCell<InputRecorder>>>,
    initial_storage: Rc<RefCell<Vec<Change>>>,
    /// The storage area, for copies of saves.
    storage: Option<std::path::PathBuf>,
    frame: Rc<RefCell<Option<Frame>>>,
    log: Rc<RefCell<Vec<String>>>,
    transport: Option<Rc<RefCell<VecDeque<String>>>>,
    frames: Rc<Cell<u64>>,
    audio: Option<Rc<RefCell<Vec<AudioBlock>>>>,
    dsp_timing: Option<Rc<RefCell<DspTiming>>>,
    /// Whether the last field was wide, with `--script-mouse`.
    wide: Rc<Cell<Option<bool>>>,
}

impl Host for Capture {
    /// The shape a window would give the picture, printed when it changes.
    fn window_aspect(&mut self, wide: bool) {
        if self.mouse.is_some() && self.wide.replace(Some(wide)) != Some(wide) {
            eprintln!(
                "picture shape: {} from field {}",
                if wide { "16:9" } else { "4:3" },
                self.frames.get()
            );
        }
    }

    fn keep_save(&mut self, title: u64, save: Vec<Change>) -> Result<(), String> {
        super::save_data::keep_for_menu(self.storage.as_deref(), title, save)
    }

    fn wii_storage(&mut self) -> Vec<Change> {
        std::mem::take(&mut *self.initial_storage.borrow_mut())
    }

    fn audio(&mut self, block: AudioBlock) {
        if let Some(recorder) = &self.input_recorder {
            recorder.borrow_mut().audio(&block);
        }
        if let Some(audio) = &self.audio {
            audio.borrow_mut().push(block);
        }
    }

    fn dsp_work(&mut self, running: bool) {
        if let Some(timing) = &self.dsp_timing {
            let mut timing = timing.borrow_mut();
            if running {
                timing.started = Some(Instant::now());
            } else if let Some(started) = timing.started.take() {
                timing.total += started.elapsed();
            }
        }
    }

    fn present(&mut self, frame: Frame) {
        self.frames.set(self.frames.get() + 1);
        *self.frame.borrow_mut() = Some(frame);
    }

    fn yield_requested(&self) -> bool {
        self.frame.borrow().is_some()
    }

    fn controller(&mut self, channel: usize, frame: u64, time: u64) -> Option<Controller> {
        let state = self.script.controller(channel, frame);
        if let Some(recorder) = &self.input_recorder {
            let mut recorder = recorder.borrow_mut();
            recorder.field(frame, time);
            recorder.record_controller(channel, frame, state);
        }
        state
    }

    fn sample_picture_settings(
        &mut self,
        field: u64,
        view: &mut dyn FnMut() -> remote::PictureView,
    ) {
        if let Some(mouse) = &self.mouse {
            mouse.borrow_mut().settings(field, view());
        }
    }

    fn remote(&mut self, index: usize, field: u64, time: u64) -> Option<remote::Input> {
        let mut state = self.script.remote(index, field);
        if let (Some(mouse), Some(input)) = (&self.mouse, &mut state) {
            mouse.borrow_mut().input(index, time, input);
        }
        if let Some(recorder) = &self.input_recorder {
            let mut recorder = recorder.borrow_mut();
            recorder.field(field, time);
            recorder.record_remote(index, field, state);
        }
        state
    }

    fn remote_extension(&mut self, index: usize, field: u64) -> Option<remote::ExtensionKind> {
        let kind = self.script.remote_extension(index, field);
        if let (Some(recorder), Some(kind)) = (&self.input_recorder, kind) {
            recorder.borrow_mut().record_extension(index, field, kind);
        }
        kind
    }

    fn remote_motion_plus(&mut self, index: usize, field: u64) -> Option<bool> {
        let on = self.script.remote_motion_plus(index, field);
        if let (Some(recorder), Some(on)) = (&self.input_recorder, on) {
            recorder.borrow_mut().record_motion_plus(index, field, on);
        }
        on
    }

    fn log(&mut self, line: &str) {
        self.log.borrow_mut().push(line.to_owned());
    }

    fn transport_log(&mut self, line: &str) {
        if let Some(transport) = &self.transport {
            let mut transport = transport.borrow_mut();
            if transport.len() == 256 {
                transport.pop_front();
            }
            transport.push_back(line.to_owned());
        }
        self.log(line);
    }
}

fn read_script(path: &Path) -> Result<Script, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    parse_script(&text).map_err(|(line, reason)| format!("{}:{line}: {reason}", path.display()))
}

pub(super) fn parse_script(text: &str) -> Result<Script, (usize, &'static str)> {
    let mut script = Script::default();
    for (index, line) in text.lines().enumerate() {
        let mut words = line
            .split_once('#')
            .map_or(line, |(code, _)| code)
            .split_ascii_whitespace();
        if let Some(field) = words.next() {
            read_line(&mut script, field, &mut words).map_err(|reason| (index + 1, reason))?;
        }
    }
    Ok(script)
}

fn remote_index(words: &mut std::str::SplitAsciiWhitespace<'_>) -> Result<usize, &'static str> {
    words
        .next()
        .and_then(|word| word.parse::<usize>().ok())
        .filter(|number| (1..=4).contains(number))
        .map(|number| number - 1)
        .ok_or("remote number must be between 1 and 4")
}

fn read_line(
    script: &mut Script,
    field: &str,
    words: &mut std::str::SplitAsciiWhitespace<'_>,
) -> Result<(), &'static str> {
    if field == "remote-extension" {
        let index = remote_index(words)?;
        let kind = super::parse_extension(words.next())?;
        if script.extensions[index].replace(kind).is_some() {
            return Err("duplicate remote-extension for this Remote");
        }
        if words.next().is_some() {
            return Err("unexpected trailing input after remote-extension");
        }
        return Ok(());
    }
    let field = field.parse().map_err(|_| "invalid field number")?;
    let port = words.next().ok_or("expected controller port or remote")?;
    if port == "remote-extension" {
        let index = remote_index(words)?;
        let kind = super::parse_extension(words.next())?;
        script.extension_changes[index].insert(field, kind);
    } else if port == "remote-motion-plus" {
        let index = remote_index(words)?;
        let on = match words.next() {
            Some("on") => true,
            Some("off") => false,
            _ => return Err("remote-motion-plus expects on or off"),
        };
        script.motion_plus_changes[index].insert(field, on);
    } else if port == "remote" {
        let index = remote_index(words)?;
        let state = read_remote(words)?;
        script.remotes[index].insert(field, state);
    } else {
        let index: usize = port
            .parse()
            .ok()
            .filter(|&index| index < 4)
            .ok_or("invalid port")?;
        let state = read_controller(words)?;
        script.controllers[index].insert(field, state);
    }
    if words.next().is_some() {
        return Err("unexpected trailing input");
    }
    Ok(())
}

fn read_remote(
    words: &mut std::str::SplitAsciiWhitespace<'_>,
) -> Result<Option<remote::Input>, &'static str> {
    let buttons = words
        .next()
        .ok_or("expected remote buttons, '-' or 'none'")?;
    let present = buttons != "none";
    if !present && words.clone().next().is_none() {
        return Ok(None);
    }
    let mut state = remote::Input::default();
    if present && buttons != "-" {
        for button in buttons.split('+') {
            let (_, bit) = REMOTE_BUTTONS
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(button))
                .ok_or("unknown remote button")?;
            state.buttons.0 |= bit;
        }
    }
    let x = words.next().ok_or("expected pointer coordinates or '-'")?;
    let coordinates = if x == "-" {
        None
    } else {
        Some((x, words.next().ok_or("missing pointer y")?))
    };
    if words.clone().next().is_some_and(|word| {
        !matches!(
            word,
            "picture" | "picture-extended" | "nunchuk" | "nunchuk-accel" | "classic" | "rates"
        )
    }) {
        for value in &mut state.acceleration {
            *value = read_finite(words, "invalid acceleration")?;
        }
    }
    let mut nunchuk_seen = false;
    let mut nunchuk_accel_seen = false;
    let mut classic_seen = false;
    let mut rates_seen = false;
    let mut picture = None;
    while let Some(field) = words.next() {
        match field {
            "picture" | "picture-extended" if picture.is_none() => picture = Some(field),
            "nunchuk" if !nunchuk_seen => {
                nunchuk_seen = true;
                for axis in &mut state.extension.stick {
                    *axis = read_finite(words, "invalid Nunchuk stick coordinate")?;
                    if !(-1.0..=1.0).contains(axis) {
                        return Err("Nunchuk stick coordinates must be between -1 and 1");
                    }
                }
                let labels = words.next().ok_or("missing Nunchuk buttons")?;
                if labels != "-" {
                    for label in labels.split('+') {
                        state.extension.nunchuk_buttons |=
                            nunchuk_button(label).ok_or("expected Nunchuk buttons C, Z, or '-'")?;
                    }
                    while let Some(button) = words.clone().next().and_then(nunchuk_button) {
                        state.extension.nunchuk_buttons |= button;
                        words.next();
                    }
                }
            }
            "nunchuk-accel" if !nunchuk_accel_seen => {
                nunchuk_accel_seen = true;
                for value in &mut state.extension.acceleration {
                    *value = read_finite(words, "invalid Nunchuk acceleration")?;
                }
            }
            "classic" if !classic_seen => {
                classic_seen = true;
                for axis in state
                    .extension
                    .left
                    .iter_mut()
                    .chain(state.extension.right.iter_mut())
                {
                    *axis = read_finite(words, "invalid Classic stick coordinate")?;
                    if !(-1.0..=1.0).contains(axis) {
                        return Err("Classic stick coordinates must be between -1 and 1");
                    }
                }
                for trigger in &mut state.extension.triggers {
                    *trigger = read_finite(words, "invalid Classic trigger value")?;
                    if !(0.0..=1.0).contains(trigger) {
                        return Err("Classic trigger values must be between 0 and 1");
                    }
                }
                let labels = words.next().ok_or("missing Classic buttons")?;
                if labels != "-" {
                    for label in labels.split('+') {
                        let (_, bit) = CLASSIC_BUTTONS
                            .iter()
                            .find(|(name, _)| name.eq_ignore_ascii_case(label))
                            .ok_or("unknown Classic button")?;
                        state.extension.classic_buttons |= bit;
                    }
                }
            }
            "rates" if !rates_seen => {
                rates_seen = true;
                for value in &mut state.extension.rates {
                    *value = read_finite(words, "invalid MotionPlus rate")?;
                }
            }
            _ => {
                return Err(
                    "expected one picture marker, nunchuk, nunchuk-accel, classic or rates",
                );
            }
        }
    }
    if let Some((x, y)) = coordinates {
        const INVALID: &str = "invalid pointer coordinate";
        state.pointer = if let Some(marker) = picture {
            let extended = marker == "picture-extended";
            let range = if extended { -1.0..=2.0 } else { 0.0..=1.0 };
            let point = [x, y].map(|axis| axis.parse::<f64>().ok());
            match point {
                [Some(x), Some(y)] if range.contains(&x) && range.contains(&y) => {
                    let coordinates = [x as f32, y as f32];
                    if extended {
                        remote::Pointer::extended_picture(coordinates)
                    } else {
                        remote::Pointer::picture(coordinates)
                    }
                }
                _ => None,
            }
        } else {
            let point = [
                x.parse::<f32>().map_err(|_| INVALID)?,
                y.parse::<f32>().map_err(|_| INVALID)?,
            ];
            if !point.iter().all(|value| (0.0..=1.0).contains(value)) {
                return Err(INVALID);
            }
            Some(remote::Pointer::Plain(point))
        };
    }
    Ok(present.then_some(state))
}

fn read_finite(
    words: &mut std::str::SplitAsciiWhitespace<'_>,
    error: &'static str,
) -> Result<f32, &'static str> {
    words
        .next()
        .and_then(|word| word.parse::<f32>().ok())
        .filter(|value| value.is_finite())
        .ok_or(error)
}

fn nunchuk_button(button: &str) -> Option<u8> {
    match button {
        "Z" | "z" => Some(1),
        "C" | "c" => Some(2),
        _ => None,
    }
}

fn read_controller(
    words: &mut std::str::SplitAsciiWhitespace<'_>,
) -> Result<Option<Controller>, &'static str> {
    let buttons = words.next().ok_or("expected buttons, '-' or 'none'")?;
    if buttons == "none" {
        return Ok(None);
    }
    let mut state = Controller::default();
    if buttons != "-" {
        for button in buttons.split('+') {
            let bit = BUTTONS
                .iter()
                .position(|name| name.eq_ignore_ascii_case(button))
                .ok_or("unknown button")?;
            state.buttons |= 1 << bit;
        }
    }
    let mut axis = [0; 8];
    for value in &mut axis[..6] {
        *value = words
            .next()
            .and_then(|value| value.parse().ok())
            .ok_or("expected six unsigned bytes for sticks and triggers")?;
    }
    if let Some(value) = words.next() {
        axis[6] = value.parse().map_err(|_| "invalid analogue A")?;
        axis[7] = words
            .next()
            .and_then(|word| word.parse().ok())
            .ok_or("invalid analogue B")?;
    }
    state.stick.copy_from_slice(&axis[..2]);
    state.c_stick.copy_from_slice(&axis[2..4]);
    state.triggers.copy_from_slice(&axis[4..6]);
    state.analog_buttons.copy_from_slice(&axis[6..8]);
    Ok(Some(state))
}

pub(super) fn run(
    disc: &mut Disc,
    config: Config,
    table: &'static RuntimeTable,
    hardware: HardwareConfig,
    rom: Vec<u8>,
    mut args: Arguments,
) -> Result<Option<u64>, String> {
    let _storage_lock = args
        .storage
        .as_deref()
        .map(StorageArea::lock_session)
        .transpose()?;
    let mut area = None;
    let initial_storage = if let Some(root) = &args.storage {
        let (backend, entries) = StorageArea::load_for(root, super::disc_title(disc))?;
        area = Some(backend);
        entries
    } else {
        Vec::new()
    };
    let (mut play_record, recorder) = match &args.play_record {
        Some(request) => {
            let run = super::play_record::Run {
                config: &config,
                hardware: &hardware,
                storage: args.storage.as_deref(),
                default_card: None,
                gpu: args.gpu == Some(true),
            };
            let (record, input) = super::play_record::PlayRecord::start(request, &args, &run)?;
            (Some(record), Some(input))
        }
        None => (None, args.record_input.clone().map(InputRecorder::new)),
    };
    let input_recorder = recorder.map(|recorder| Rc::new(RefCell::new(recorder)));
    let host = Capture {
        initial_storage: Rc::new(RefCell::new(initial_storage)),
        storage: args.storage.clone(),
        input_recorder: input_recorder.clone(),
        mouse: args.script_mouse.then(|| {
            Rc::new(RefCell::new(ScriptMouse::new(
                Identity::from_disc(disc),
                args.auto_calibrate,
                config.core_hz,
            )))
        }),
        script: Rc::new(
            args.script
                .as_deref()
                .map(read_script)
                .transpose()?
                .unwrap_or_default(),
        ),
        frame: Default::default(),
        log: Default::default(),
        transport: args.report.as_ref().map(|_| Default::default()),
        frames: Default::default(),
        audio: (args.audio.is_some() || (args.audio_wav.is_some() && !args.audio_output.disabled))
            .then(Default::default),
        dsp_timing: (args.stats && args.report.is_some()).then(Default::default),
        wide: Default::default(),
    };
    let mut machine = boot_with_settings(
        disc,
        config,
        hardware,
        rom,
        host.clone(),
        &args.settings.machine()?,
    )?;
    if args.launched {
        super::launched_boot(&mut machine)?;
    }
    host.script.apply_extensions(&mut args);
    super::configure_remotes(&mut machine, &args);
    if let Some(recorder) = &input_recorder {
        recorder.borrow_mut().boot_remotes(args.remote_extensions);
    }
    let mut cards = super::cards::Cards::new(&args, None);
    cards.attach(&mut machine, None::<&mut crate::Machine>)?;
    persist(&mut area, &mut machine, false)?;
    machine.install(table)?;
    machine.count_jit_eval_ops(args.stats || args.report.is_some());
    if args.stats && args.report.is_some() {
        machine.enable_gx_coverage();
    }
    #[cfg(not(target_arch = "wasm32"))]
    if args.fast.dsp {
        super::attach_fast_dsp(&mut machine, args.fast.dsp_quantum_ms)?;
    }
    if args.report_fallback_entries || args.learn_entries {
        machine.measure_fallback(
            args.report_fallback_entries,
            args.learn_entries,
            args.report_fallback_entries,
        );
    }
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    let mut gpu = if args.gpu == Some(true) {
        let worker = super::gpu::Worker::headless(&args)?;
        worker.attach(&mut machine);
        Some(worker)
    } else {
        None
    };
    let recorder = if args.gpu != Some(true) {
        args.record
            .as_deref()
            .map(super::recording::Recorder::new)
            .transpose()?
    } else {
        None
    };
    if let Some(recorder) = &recorder {
        machine.set_render_sink(crate::RenderMode::Mirror, recorder.clone());
    }
    if args.script_mouse {
        machine.set_display_aspect_detection(false);
    }
    if args.report.is_some() {
        machine.enable_report(args.collect_report_samples());
    }

    if let Some(path) = &args.load_state {
        let game = args
            .game
            .as_ref()
            .ok_or("no game identity for a save state")?;
        let header = super::states::load_file(path, game, &mut machine)?;
        cards.loaded_state(&mut machine)?;
        eprintln!("state loaded: field {}", header.field);
    }
    // A snapshot restores its execution mode. Apply an explicit --fallback last.
    if args.fallback {
        machine.force_fallback(true);
    }
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    if args.save_state_at.is_some() && gpu.is_some() && !args.exact_copies {
        return Err("--save-state-at needs synchronous fields (no --gpu pipelining)".into());
    }

    let max_cycles = args.max_cycles.unwrap_or(60 * u64::from(config.core_hz));
    let cycle_capture = args.max_cycles.is_some() && !args.guest_result;
    let frame_limit = args
        .frames
        .unwrap_or(if args.guest_result || cycle_capture {
            usize::MAX
        } else {
            60
        });
    let mut results = Vec::new();
    let mut previous = None;
    // Presenting a field yields the guest regardless of worker progress. Stop on
    // submissions so an asynchronous capture ends at the same guest cycle.
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    let pipelined = gpu.is_some() && !args.exact_copies && !args.guest_result;
    #[cfg(not(target_arch = "wasm32"))]
    let waits = crate::waits::Statistics::start(args.stats);
    // Every stdout line of the run, in order, off the emulation thread.
    let mut lines = super::lines::Lines::stdout();
    let started = Instant::now();
    let mut next_progress = Duration::ZERO;
    let jit_startup_cutoff =
        (args.stats && machine.jit_enabled() && (10..usize::MAX).contains(&frame_limit))
            .then_some((frame_limit as u64) / 10);
    let mut jit_startup_stats: Option<(u64, crate::JitStats)> = None;
    let progress = |machine: &crate::Machine, fields| {
        eprintln!(
            "capture_progress fields={fields} pc={:#010x} cycles={}",
            machine.cpu.pc, machine.time
        );
    };
    // `ALCHEMII_HEADLESS_PACE=1` runs at the console's speed, to measure power and late fields
    // without a window.
    let mut pace = std::env::var_os("ALCHEMII_HEADLESS_PACE")
        .is_some_and(|value| value != "0")
        .then(|| (Instant::now(), machine.time));
    let outcome = (|| loop {
        if let Some((wall, cycle)) = &mut pace {
            let due = *wall
                + Duration::from_secs_f64(
                    (machine.time - *cycle) as f64 / f64::from(config.core_hz),
                );
            let now = Instant::now();
            if due > now + Duration::from_millis(1) {
                std::thread::sleep(due - now);
            } else if now > due + Duration::from_millis(100) {
                (*wall, *cycle) = (now, machine.time);
            }
        }
        if args.report_progress && started.elapsed() >= next_progress {
            progress(&machine, host.frames.get());
            next_progress = started.elapsed() + Duration::from_secs(1);
        }
        if let Some(cutoff) = jit_startup_cutoff
            && jit_startup_stats.is_none()
        {
            #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
            let fields_now = if pipelined {
                gpu.as_ref()
                    .map_or(results.len() as u64, |gpu| gpu.submitted_frames())
            } else {
                results.len() as u64
            };
            #[cfg(not(all(feature = "gpu", not(target_arch = "wasm32"))))]
            let fields_now = results.len() as u64;
            if fields_now >= cutoff {
                jit_startup_stats = Some((fields_now, machine.jit_stats()));
            }
        }
        if results.len() >= frame_limit {
            break Ok(None);
        }
        #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
        if pipelined
            && let Some(gpu) = &gpu
            && gpu.submitted_frames() >= frame_limit as u64
        {
            break Ok(None);
        }
        if let Some(seconds) = args.max_host_seconds
            && started.elapsed() >= Duration::from_secs(seconds)
        {
            break Err(format!(
                "guest reached the host time limit ({seconds} seconds)"
            ));
        }
        let budget = max_cycles.saturating_sub(machine.time).min(200_000);
        if budget == 0 {
            break if cycle_capture && args.frames.is_none() {
                Ok(None)
            } else {
                Err(format!("guest reached the cycle limit ({max_cycles})"))
            };
        }
        let stop = if args.guest_result {
            machine.run_to_pc(budget, 0xc00)
        } else {
            machine.run(budget)
        };
        persist(&mut area, &mut machine, false)?;
        cards.persist(&mut machine, false)?;
        lines.send(std::mem::take(&mut *host.log.borrow_mut()));
        for diagnostic in machine.diagnostics.drain(..) {
            eprintln!("{diagnostic}");
        }
        super::complete_wii_reads(&mut machine, disc)?;
        match stop {
            Stop::Budget => {
                if args.guest_result && machine.cpu.pc == 0xc00 {
                    lines.line(format!(
                        "result={} cycles={} translated={} fallback={} guest_seconds={:.6}",
                        machine.cpu.gpr[3],
                        machine.time,
                        machine.translated,
                        machine.fallback,
                        started.elapsed().as_secs_f64()
                    ));
                    break Ok(None);
                }
            }
            Stop::Halted(value) => {
                break Err(format!("guest halted before capture completed ({value})"));
            }
            Stop::Stm(action, argument) => {
                lines.line(format!("stm action={action:?} argument={argument:#010x}"));
                break Ok(None);
            }
            Stop::Launch(title) => break Ok(Some(title)),
            Stop::LaunchDisc(code) => {
                lines.line(format!("launch disc code={}", code.escape_ascii()));
                break Ok(Some(super::started_disc(disc, code)));
            }
            Stop::FormatRefused(path) => {
                lines.line(format!("format refused path={path}"));
                break Ok(None);
            }
            Stop::Fatal(reason) => break Err(reason),
            Stop::Waiting(request) => complete(&mut machine, disc, request)?,
        }
        #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
        if let Some(gpu) = &gpu {
            if pipelined {
                let frames = gpu.finished_frames(super::gpu::OUTSTANDING_FIELDS)?;
                for frame in frames {
                    host.frames.set(host.frames.get() + 1);
                    record_frame(&args, frame, &mut results, &mut previous)?;
                }
            } else if let Some(frame) = gpu.frame()? {
                if !args.exact_copies {
                    host.frames.set(host.frames.get() + 1);
                }
                *host.frame.borrow_mut() = Some(frame);
            }
        }
        if let Some(frame) = host.frame.borrow_mut().take() {
            if let Some(mouse) = &host.mouse {
                mouse.borrow_mut().watch(&frame, previous.as_ref());
            }
            record_frame(&args, frame, &mut results, &mut previous)?;
            // Presenting a field yields the machine, so this is a field boundary.
            if let Some((field, path)) = &args.save_state_at
                && results.len() == *field
            {
                let game = args
                    .game
                    .as_ref()
                    .ok_or("no game identity for a save state")?;
                super::states::save_file(path, game, "native", *field as u64, &[], &mut machine)?;
                eprintln!("state saved: field {field}");
            }
        }
    })();
    if args.report_progress {
        progress(&machine, host.frames.get());
    }
    // Frames still being captured when the run stopped, in order.
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    let outcome = match &gpu {
        Some(gpu) if pipelined => {
            let frames = gpu.finished_frames(0);
            let drained = frames.and_then(|frames| {
                for frame in frames {
                    host.frames.set(host.frames.get() + 1);
                    record_frame(&args, frame, &mut results, &mut previous)?;
                }
                Ok(())
            });
            outcome.and_then(|title| drained.map(|()| title))
        }
        _ => outcome,
    };
    // The run's stdout is complete before anything else is reported. Returns before this
    // point flush it when `lines` drops.
    let outcome = match (outcome, lines.finish()) {
        (outcome, Ok(())) => outcome,
        (Ok(_), Err(error)) => Err(format!("stdout: {error}")),
        (Err(reason), Err(error)) => {
            eprintln!("stdout: {error}");
            Err(reason)
        }
    };
    #[cfg(not(target_arch = "wasm32"))]
    {
        super::finish_fast_dsp(&mut machine)?;
        waits.print();
    }
    let storage_outcome = persist(&mut area, &mut machine, true);
    let card_outcome = cards.persist(&mut machine, true);
    for region in machine.uncovered_regions() {
        eprintln!(
            "uncovered_code address={:#010x} size={:#x} first_64_sha256={}",
            region.address, region.size, region.first_64_sha256
        );
    }
    if args.learn_entries {
        learn("learned-entries.json", &machine.learned_entries())?;
        learn("sampled-offsets.json", &machine.sampled_offsets())?;
    }
    if args.stats {
        let [runs, steps, syncs, reached, covered] = crate::hw::dsp_dry_statistics();
        eprintln!(
            "dsp_dry_runs={runs} dsp_dry_steps={steps} dsp_syncs={syncs} dsp_syncs_reaching_horizon={reached} dsp_steps_covered_by_those={covered}"
        );
        eprintln!(
            "cycles={} translated={} fallback={} fifo_bytes={}",
            machine.time,
            machine.translated,
            machine.fallback,
            machine.fifo_bytes()
        );
        let (fifo_blocks, written_blocks) = machine.fifo_blocks();
        eprintln!("gx_fifo_blocks={fifo_blocks} gx_fifo_written_blocks={written_blocks}");
        // Register loads (and NOP runs) run inline in the decoder's loop; the rest go through
        // one call.
        let gx = machine.gx_counts();
        eprintln!(
            "gx_inline_commands={} gx_other_commands={}",
            gx.cp_loads + gx.xf_loads + gx.bp_loads,
            gx.indexed_xf_loads
                + gx.display_lists
                + gx.ignored_44
                + gx.cache_invalidates
                + gx.draws
        );
        eprintln!("idle_instructions_skipped={}", machine.idle_skipped());
        let jit_phase = jit_startup_stats
            .as_ref()
            .map(|(startup_fields, stats)| (*startup_fields, results.len() as u64, stats));
        super::print_fast_idle_stats_with_jit_phase(&machine, jit_phase);
        eprintln!(
            "fallback_by_reason={}",
            serde_json::to_string(&machine.fallback_counts()).map_err(|error| error.to_string())?
        );
        eprintln!(
            "not_open_coded_by_kind={}",
            machine.unopened_kinds().summary()
        );
        #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
        if let Some(gpu) = &gpu {
            use std::sync::atomic::Ordering::Relaxed;
            eprintln!(
                "gpu_efb_snapshots={} gpu_copy_reads={}",
                gpu.statistics.efb_snapshots.load(Relaxed),
                gpu.statistics.copy_reads.load(Relaxed)
            );
            gpu.statistics
                .fields
                .lock()
                .expect("GPU statistics lock")
                .print();
            gpu.submit_statistics().print();
            gpu.statistics.print_draws();
            let banks = alchemii_gx::BankStatistics::current();
            eprintln!(
                "gx_bank_copies={} gx_bank_reuses={} gx_bank_recycled={} gx_bank_returned={} gx_bank_released={}",
                banks.copies, banks.reuses, banks.recycled, banks.returned, banks.released
            );
            let lists = alchemii_gx::ListStatistics::current();
            eprintln!(
                "gx_list_found={} gx_list_promoted={} gx_list_inserted={}",
                lists.found, lists.promoted, lists.inserted
            );
            let gather = alchemii_gx::GatherStatistics::current();
            eprintln!(
                "gx_gather_planned_draws={} gx_gather_unrolled_draws={} gx_gather_planned_vertices={}",
                gather.planned_draws, gather.unrolled_draws, gather.planned_vertices
            );
        }
    }
    let wav_report = args
        .audio_wav
        .as_ref()
        .map(|path| {
            let blocks = host.audio.as_ref().map(|blocks| blocks.borrow());
            super::audio::write_wav(
                path,
                args.audio_output,
                config.core_hz,
                machine.time,
                blocks.as_deref().map_or(&[], Vec::as_slice),
            )
        })
        .transpose()?;
    if let (Some(path), Some(transport)) = (&args.report, &host.transport) {
        let transport = transport.borrow();
        machine.resolve_report_stack();
        let report = machine.run_report(
            &transport,
            host.frames.get(),
            outcome.as_ref().err().map(String::as_str),
        );
        let timing = host.dsp_timing.as_ref().map(|timing| {
            let run_host_seconds = started.elapsed().as_secs_f64();
            let dsp_host_seconds = timing.borrow().total.as_secs_f64();
            Timing {
                run_host_seconds,
                dsp_host_seconds,
                dsp_host_share: dsp_host_seconds / run_host_seconds,
            }
        });
        let audio_capture = host
            .audio
            .as_ref()
            .map(|blocks| AudioSummary::from_blocks(&blocks.borrow()));
        write_json(
            path,
            &CaptureReport {
                report,
                audio_capture,
                audio_wav: wav_report,
                timing,
                // Headless audio captures have no live playback stream.
                fast: crate::report::FastReport::new(
                    args.fast,
                    0,
                    machine.fast_idle_stats(),
                    machine.library_report(),
                ),
            },
        )?;
    }
    if let (Some(path), Some(audio)) = (&args.audio, &host.audio) {
        write_json(path, &*audio.borrow())?;
    }
    let path = args
        .result
        .as_deref()
        .or_else(|| (outcome.is_ok() && !args.guest_result).then_some(Path::new("frames.json")));
    if let Some(path) = path {
        write_json(path, &results)?;
    }
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    if let Some(gpu) = &mut gpu {
        gpu.finish()?;
    }
    if let Some(recorder) = &recorder {
        recorder.finish()?;
    }
    let input_record_outcome = match (&input_recorder, play_record.take()) {
        (Some(input), Some(record)) => record.end(input, "The run ended"),
        (Some(input), None) => input.borrow_mut().finish(),
        (None, _) => Ok(()),
    };
    let launch = outcome?;
    storage_outcome
        .and(card_outcome)
        .and(input_record_outcome)?;
    Ok(launch)
}

/// Adds this run's entries to a list in the game's local build cache (`.cache` beside the
/// executable or library), which the next `alchemii build` into the same directory reads: the
/// `not_discovered` entries as discovery roots (spec 05 section 3.1 item 4), the sampled
/// offsets to choose which code to optimise (spec 05 section 6).
fn learn(name: &str, entries: &[crate::LearnedEntry]) -> Result<(), String> {
    let artifact = super::artifact().map_err(|error| error.to_string())?;
    let directory = artifact
        .parent()
        .ok_or("the game's build has no directory")?
        .join(".cache");
    std::fs::create_dir_all(&directory).map_err(|e| format!("{}: {e}", directory.display()))?;
    let path = directory.join(name);
    let mut all: Vec<crate::LearnedEntry> = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let mut index: std::collections::HashMap<_, _> = all
        .iter()
        .enumerate()
        .map(|(i, old)| {
            (
                (
                    old.module,
                    old.section,
                    old.section_sha256.clone(),
                    old.offset,
                ),
                i,
            )
        })
        .collect();
    for entry in entries {
        let key = (
            entry.module,
            entry.section,
            entry.section_sha256.clone(),
            entry.offset,
        );
        match index.get(&key) {
            Some(&i) => all[i].count += entry.count,
            None => {
                index.insert(key, all.len());
                all.push(entry.clone());
            }
        }
    }
    all.sort_by_key(|entry| (entry.module, entry.section, entry.offset));
    eprintln!(
        "learned {} entries ({} in the list) at {}",
        entries.len(),
        all.len(),
        path.display()
    );
    write_json(&path, &all)
}

// Hashes a frame, writes its picture if asked, and keeps it to pair with the next field.
fn record_frame(
    args: &Arguments,
    frame: Frame,
    results: &mut Vec<FrameResult>,
    previous: &mut Option<Frame>,
) -> Result<(), String> {
    if args.no_frame_pixels {
        results.push(FrameResult::unread(&frame));
        return Ok(());
    }
    let whole = args.frame_hashes
        || args
            .png
            .as_ref()
            .is_some_and(|capture| capture.whole_frames && capture.fields.contains(&frame.number));
    let rgb = whole
        .then(|| whole_frame(&frame, previous.as_ref()))
        .flatten();
    if let Some(capture) = &args.png
        && capture.fields.contains(&frame.number)
    {
        let write = |prefix, height, rgb: &[u8]| {
            std::fs::create_dir_all(&capture.directory)?;
            std::fs::write(
                capture
                    .directory
                    .join(format!("{prefix}-{:06}.png", frame.number)),
                png(frame.width, height, rgb),
            )
        };
        if capture.whole_frames {
            if let Some(rgb) = &rgb {
                write("frame", frame.height * 2, rgb).map_err(|error| error.to_string())?;
            }
        } else {
            write("field", frame.height, &frame.rgb).map_err(|error| error.to_string())?;
        }
    }
    results.push(FrameResult::new(&frame, rgb.as_deref()));
    if args.frame_hashes
        || args
            .png
            .as_ref()
            .is_some_and(|capture| capture.whole_frames)
    {
        *previous = Some(frame);
    }
    Ok(())
}

pub(super) fn write_json(path: &Path, value: &impl Serialize) -> Result<(), String> {
    let mut json = serde_json::to_vec_pretty(value).map_err(|error| error.to_string())?;
    json.push(b'\n');
    std::fs::write(path, json).map_err(|e| format!("{}: {e}", path.display()))
}

fn rgb_hash(rgb: &[u8]) -> String {
    super::digest_hex(Sha256::digest(rgb))
}

/// The size of the picture `observed_picture` gives.
pub(super) fn observed_size(field: &Frame) -> [usize; 2] {
    [
        field.width,
        field.height * if field.interlaced { 2 } else { 1 },
    ]
}

/// The guest picture for the pointer calibration: two woven fields, or one progressive frame as
/// it is.
pub(super) fn observed_picture(field: &Frame, previous: Option<&Frame>) -> Option<Vec<u8>> {
    if field.interlaced {
        whole_frame(field, previous)
    } else {
        Some(field.rgb.clone())
    }
}

pub(super) fn whole_frame(field: &Frame, previous: Option<&Frame>) -> Option<Vec<u8>> {
    let (top, bottom) = if field.interlaced {
        let previous = previous.filter(|previous| {
            previous.interlaced
                && previous.even != field.even
                && (previous.width, previous.height) == (field.width, field.height)
        })?;
        if field.even {
            (previous, field)
        } else {
            (field, previous)
        }
    } else {
        (field, field)
    };
    let mut rgb = Vec::with_capacity(field.rgb.len() * 2);
    let stride = field.width * 3;
    for (top, bottom) in top
        .rgb
        .chunks_exact(stride)
        .zip(bottom.rgb.chunks_exact(stride))
    {
        rgb.extend_from_slice(top);
        rgb.extend_from_slice(bottom);
    }
    Some(rgb)
}

pub(super) fn png(width: usize, height: usize, rgb: &[u8]) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let mut crc = u32::MAX;
        for &byte in kind.iter().chain(data) {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
            }
        }
        out.extend_from_slice(&(!crc).to_be_bytes());
    }
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut header = Vec::new();
    header.extend_from_slice(&(width as u32).to_be_bytes());
    header.extend_from_slice(&(height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]); // RGB8, standard filters, no interlace
    chunk(&mut out, b"IHDR", &header);
    let mut scanlines = Vec::with_capacity((width * 3 + 1) * height);
    for line in rgb.chunks_exact(width * 3) {
        scanlines.push(0); // No filter
        scanlines.extend_from_slice(line);
    }
    let mut data = vec![0x78, 0x01]; // zlib, stored DEFLATE blocks
    let mut blocks = scanlines.chunks(65_535).peekable();
    while let Some(block) = blocks.next() {
        let len = block.len() as u16;
        data.push(u8::from(blocks.peek().is_none()));
        data.extend_from_slice(&len.to_le_bytes());
        data.extend_from_slice(&(!len).to_le_bytes());
        data.extend_from_slice(block);
    }
    let (a, b) = scanlines.iter().fold((1u32, 0u32), |(a, b), &byte| {
        let a = (a + u32::from(byte)) % 65521;
        (a, (b + a) % 65521)
    });
    data.extend_from_slice(&(b << 16 | a).to_be_bytes());
    chunk(&mut out, b"IDAT", &data);
    chunk(&mut out, b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_nobody_asked_pixels_for_record_numbers_and_times_only() {
        let field = Frame {
            number: 7,
            time: 99,
            field_cycles: 1,
            width: 2,
            height: 1,
            even: false,
            interlaced: false,
            rgb: vec![1, 2, 3, 4, 5, 6],
        };
        let record = |args: &Arguments| {
            let (mut results, mut previous) = (Vec::new(), None);
            record_frame(args, field.clone(), &mut results, &mut previous).unwrap();
            serde_json::to_string(&results).unwrap()
        };
        let unread = Arguments {
            no_frame_pixels: true,
            ..Arguments::default()
        };
        assert_eq!(record(&unread), r#"[{"number":7,"time":99}]"#);
        let default = record(&Arguments::default());
        assert!(default.contains(r#""sha256":""#), "{default}");
    }

    #[test]
    fn unread_fields_conflict_with_options_that_need_pixels() {
        let parse = |options: &[&str]| super::super::parse(options.iter().map(Into::into));
        assert!(parse(&["--no-frame-pixels"]).unwrap().no_frame_pixels);
        assert!(parse(&["--no-frame-pixels", "--frame-hashes"]).is_err());
        assert!(parse(&["--no-frame-pixels", "--png", "out", "1"]).is_err());
    }

    #[test]
    fn capture_report_only_adds_fast_fields_for_fast_runs() {
        use super::super::FastMode;
        use crate::report::FastReport;

        let encode = |mode| {
            serde_json::to_vec_pretty(&CaptureReport {
                report: serde_json::json!({"cycles": 120, "frames": 1}),
                audio_capture: None,
                audio_wav: None,
                timing: Some(Timing {
                    run_host_seconds: 2.0,
                    dsp_host_seconds: 0.0,
                    dsp_host_share: 0.0,
                }),
                fast: FastReport::new(
                    mode,
                    3,
                    crate::FastIdleStats {
                        fast_idle_loops_skipped: 2,
                        fast_idle_instructions_skipped: 24,
                    },
                    None,
                ),
            })
            .unwrap()
        };

        let default = encode(FastMode::default());
        let plain = br#"{
  "cycles": 120,
  "frames": 1,
  "run_host_seconds": 2.0,
  "dsp_host_seconds": 0.0,
  "dsp_host_share": 0.0
}"#;
        let expected_options = |depth, quantum| {
            let mut options = serde_json::json!({
                "enabled": true,
                "depth": depth,
                "idle": false,
                "dsp": false,
                "dsp_quantum_ms": quantum
            });
            // Play v2 enables fast-float at build time, even without runtime flags.
            if cfg!(feature = "fast-float") {
                options["float"] = true.into();
            }
            options
        };
        if cfg!(feature = "fast-float") {
            let mut expected: serde_json::Value = serde_json::from_slice(plain).unwrap();
            expected["fast"] = expected_options(false, 0.5);
            expected["audio_underruns"] = 3.into();
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&default).unwrap(),
                expected
            );
        } else {
            assert_eq!(default, plain);
        }
        let on: serde_json::Value = serde_json::from_slice(&encode(FastMode {
            depth: true,
            dsp_quantum_ms: 0.25,
            ..FastMode::default()
        }))
        .unwrap();
        assert_eq!(on["fast"], expected_options(true, 0.25));
        assert_eq!(on["audio_underruns"], 3);
        assert!(on.get("fast_idle_loops_skipped").is_none());
        let idle: serde_json::Value = serde_json::from_slice(&encode(FastMode {
            idle: true,
            ..FastMode::default()
        }))
        .unwrap();
        assert_eq!(idle["fast_idle_loops_skipped"], 2);
        assert_eq!(idle["fast_idle_instructions_skipped"], 24);
    }

    #[test]
    fn script_and_arguments_configure_remote_extensions() {
        use alchemii_wii::remote::ExtensionKind;

        let script = parse_script(
            "3 remote 2 - - 0 1 0 nunchuk -0.5 1 C Z rates -720 1 10\n5 remote 2 - - nunchuk 0 0 -",
        )
        .unwrap();
        let first = script.remotes[1][&3].unwrap();
        assert_eq!(first.acceleration, [0.0, 1.0, 0.0]);
        assert_eq!(first.extension.stick, [-0.5, 1.0]);
        assert_eq!(first.extension.nunchuk_buttons, 3);
        assert_eq!(first.extension.rates, [-720.0, 1.0, 10.0]);
        assert_eq!(
            script.remotes[1][&5].unwrap().extension,
            remote::ExtensionInput::default()
        );
        assert!(parse_script("0 remote 1 - - nunchuk 2 0 -").is_err());

        let args = super::super::parse(
            [
                "--remote-1-extension",
                "classic",
                "--remote-3-motion-plus",
                "--remote-4-extension",
                "none",
            ]
            .map(std::ffi::OsString::from),
        )
        .unwrap();
        assert_eq!(args.remote_extensions[0].kind, ExtensionKind::Classic);
        assert_eq!(args.remote_extensions[1].kind, ExtensionKind::Nunchuk);
        assert!(args.remote_extensions[2].motion_plus);
        assert_eq!(args.remote_extensions[3].kind, ExtensionKind::None);
    }

    #[test]
    fn script_selects_starting_extensions_independently_of_remote_input() {
        use remote::ExtensionKind::{Classic, None as Empty, Nunchuk};

        let script = parse_script(
            "remote-extension 1 none # empty port
             0 remote 1 B 0.25 0.75 -1 2 0
             5 remote 1 none
             remote-extension 4 classic",
        )
        .unwrap();
        let mut args = Arguments::default();
        script.apply_extensions(&mut args);
        assert_eq!(
            args.remote_extensions.map(|slot| slot.kind),
            [Empty, Nunchuk, Nunchuk, Classic]
        );
        let input = script.remote(0, 0).unwrap();
        assert_eq!(input.buttons.0, remote::Buttons::B);
        assert_eq!(input.pointer, Some(remote::Pointer::Plain([0.25, 0.75])));
        assert_eq!(input.acceleration, [-1., 2., 0.]);
        assert!(script.remote(0, 5).is_none());
        assert!(script.remote(3, 0).is_none());

        // A script only overrides the named slots, leaving MotionPlus independent.
        let mut native = super::super::parse(
            [
                "--remote-1-extension",
                "nunchuk",
                "--remote-2-extension",
                "classic",
                "--remote-2-motion-plus",
            ]
            .map(std::ffi::OsString::from),
        )
        .unwrap();
        script.apply_extensions(&mut native);
        assert_eq!(
            native.remote_extensions.map(|slot| slot.kind),
            [Empty, Classic, Nunchuk, Classic]
        );
        assert!(native.remote_extensions[1].motion_plus);
    }

    #[test]
    fn script_extension_affects_the_first_remote_status() {
        for (setting, expected) in [("", 2), ("remote-extension 1 none", 0)] {
            let script = parse_script(&format!("{setting}\n0 remote 1 B -")).unwrap();
            let mut args = Arguments::default();
            script.apply_extensions(&mut args);
            let slot = args.remote_extensions[0];
            let mut remote = remote::Remote::new();
            remote.plug_extension(slot.kind, slot.motion_plus);
            remote.set_input(script.remote(0, 0).unwrap());
            remote.output(&[0x15, 0]);
            let status = remote.poll().unwrap();
            assert_eq!(status[0], 0x20);
            assert_eq!(
                u16::from_be_bytes([status[1], status[2]]),
                remote::Buttons::B
            );
            assert_eq!(status[3] & 2, expected);
        }
    }

    #[test]
    fn script_tracks_remote_presence_pointer_buttons_and_acceleration_by_field() {
        let script = parse_script(
            "# Mixed controller and Remote input
             0 0 A 128 128 128 128 0 0
             0 remote 1 - 0.5 0.5
             480 remote 1 A+Two 0.1 0.9 -1 2 0
             482 remote 4 Home -
             486 remote 1 none - 0 0 1
",
        )
        .unwrap();
        let mut host = Capture {
            script: Rc::new(script),
            input_recorder: None,
            mouse: None,
            initial_storage: Default::default(),
            storage: None,
            frame: Default::default(),
            log: Default::default(),
            transport: None,
            frames: Default::default(),
            audio: None,
            dsp_timing: None,
            wide: Default::default(),
        };
        assert_eq!(host.controller(0, 0, 0).unwrap().buttons, 1);
        let neutral = host.remote(0, 479, 0).unwrap();
        assert_eq!(neutral.buttons.0, 0);
        assert_eq!(neutral.acceleration, [0.0, 0.0, 1.0]);
        assert_eq!(neutral.pointer, Some(remote::Pointer::Plain([0.5, 0.5])));
        let pressed = host.remote(0, 485, 0).unwrap();
        assert_eq!(pressed.buttons.0, remote::Buttons::A | remote::Buttons::TWO);
        assert_eq!(pressed.acceleration, [-1.0, 2.0, 0.0]);
        assert_eq!(pressed.pointer, Some(remote::Pointer::Plain([0.1, 0.9])));
        assert!(host.remote(0, 486, 0).is_none());
        assert!(host.remote(3, 481, 0).is_none());
        assert_eq!(
            host.remote(3, 482, 0).unwrap().buttons.0,
            remote::Buttons::HOME
        );
        assert_eq!(host.remote(3, 482, 0).unwrap().pointer, None);
    }

    #[test]
    fn script_picture_accepts_edges_and_treats_invalid_coordinates_as_absent() {
        let script = parse_script(
            "0 remote 1 - 0 1 nunchuk 0 0 - picture\n\
             1 remote 1 - 1 0 0 0 1 picture rates 0 0 60\n\
             2 remote 1 - -0.01 0.5 picture\n\
             3 remote 1 - 1.01 0.5 picture\n\
             4 remote 1 - 0.5 -0.01 picture\n\
             5 remote 1 - 0.5 1.01 picture\n\
             6 remote 1 - NaN inf picture\n\
             7 remote 1 - - picture\n\
             8 remote 1 - 0.5 0.5 picture\n",
        )
        .unwrap();
        for (field, coordinates) in [(0, [0., 1.]), (1, [1., 0.]), (8, [0.5, 0.5])] {
            assert_eq!(
                script.remote(0, field).unwrap().pointer,
                remote::Pointer::picture(coordinates)
            );
        }
        for field in 2..8 {
            assert_eq!(script.remote(0, field).unwrap().pointer, None);
        }
        assert!(parse_script("0 remote 1 - -0.01 0.5").is_err());
    }

    #[test]
    fn script_rejects_invalid_remotes_and_reports_the_line() {
        for line in [
            "remote-extension 0 none",
            "remote-extension 5 none",
            "remote-extension 1",
            "remote-extension 1 unknown",
            "remote-extension 1 none extra",
            "0 remote 0 - -",
            "0 remote 5 - -",
            "0 remote 1 X 0.5 0.5",
            "0 remote 1 A 1.1 0.5",
            "0 remote 1 - NaN 0.5",
            "0 remote 1 - - 0 1",
            "0 remote 1 - - 0 1 inf",
            "0 remote 1 none - 0",
            "0 remote 1 - - 0 0 1 extra",
        ] {
            assert!(
                matches!(parse_script(&format!("# comment\n{line}")), Err((2, _))),
                "{line}"
            );
        }
        assert!(matches!(
            parse_script("remote-extension 1 nunchuk\nremote-extension 1 none"),
            Err((2, "duplicate remote-extension for this Remote"))
        ));
    }

    #[test]
    fn the_calibration_sees_a_progressive_picture_at_its_own_size() {
        let mut field = Frame {
            number: 0,
            time: 0,
            field_cycles: 1,
            width: 2,
            height: 2,
            even: false,
            interlaced: false,
            rgb: (0..12).collect(),
        };
        assert_eq!(observed_size(&field), [2, 2]);
        assert_eq!(observed_picture(&field, None).unwrap(), field.rgb);
        field.interlaced = true;
        let next = Frame {
            even: true,
            ..field.clone()
        };
        assert_eq!(observed_size(&next), [2, 4]);
        assert_eq!(observed_picture(&next, Some(&field)).unwrap().len(), 24);
    }

    #[test]
    fn whole_frame_doubles_each_non_interlaced_line() {
        let field = Frame {
            number: 0,
            time: 0,
            field_cycles: 1,
            width: 2,
            height: 2,
            even: false,
            interlaced: false,
            rgb: (0..12).collect(),
        };
        assert_eq!(
            whole_frame(&field, None).unwrap(),
            [
                0, 1, 2, 3, 4, 5, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 6, 7, 8, 9, 10, 11
            ]
        );
    }

    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    #[test]
    fn exact_gpu_fixed_fields_match_synchronous_capture() {
        use super::super::gpu::{OUTSTANDING_FIELDS, Worker};
        use crate::{
            Machine, NullBus, Profile,
            hw::VI,
            ppc::{Access, State as _, Store},
        };

        let args = Arguments {
            frame_hashes: true,
            ..Arguments::default()
        };
        let mut sync = match Worker::headless(&args) {
            Ok(worker) => worker,
            Err(error) if error == "no compatible GPU adapter" => {
                eprintln!("exact GPU capture test skipped: {error}");
                return;
            }
            Err(error) => panic!("{error}"),
        };
        let run = |worker: &mut Worker, pipelined: bool, limit: u64, max_cycles: u64| {
            let mut machine = Machine::new(
                Config {
                    core_hz: 1_000_000,
                    ..Config::new(Profile::GameCube)
                },
                NullBus,
            );
            let host = Capture {
                script: Rc::new(Script::default()),
                input_recorder: None,
                mouse: None,
                initial_storage: Default::default(),
                storage: None,
                frame: Default::default(),
                log: Default::default(),
                transport: Some(Rc::default()),
                frames: Default::default(),
                audio: Some(Rc::default()),
                dsp_timing: None,
                wide: Default::default(),
            };
            machine.attach_gamecube(
                HardwareConfig::default(),
                vec![],
                Some(0x1000),
                host.clone(),
            );
            worker.attach(&mut machine);
            machine.enable_report(false);
            machine
                .write_physical(0x4000, &0x4800_0000u32.to_be_bytes())
                .unwrap();
            machine.cpu.pc = 0x4000;

            // Use distinct 16x4 XFBs for the two fields of an interlaced frame.
            machine
                .write_physical(0x0010_0000, &[64, 128, 64, 128].repeat(32))
                .unwrap();
            machine
                .write_physical(0x0010_1000, &[192, 128, 192, 128].repeat(32))
                .unwrap();
            for (offset, value) in [
                (0x1c, 0x0010_0000),
                (0x24, 0x0010_1000),
                (0x48, 0x0101_0000),
                (0x04, 16),
                (0x0c, (2 << 16) | 2),
                (0x10, (2 << 16) | 2),
                (0, (((4 << 4) | 2) << 16) | 1),
            ] {
                machine
                    .store(Store {
                        access: Access {
                            address: VI + offset,
                            width: 4,
                        },
                        value,
                    })
                    .unwrap();
            }

            let mut results = Vec::new();
            let mut previous = None;
            let mut record = |frame| {
                host.frames.set(host.frames.get() + 1);
                record_frame(&args, frame, &mut results, &mut previous).unwrap();
            };
            loop {
                let fields = if pipelined {
                    worker.submitted_frames()
                } else {
                    host.frames.get()
                };
                if fields >= limit || machine.time >= max_cycles {
                    break;
                }
                let budget = (max_cycles - machine.time).min(200_000);
                assert_eq!(machine.run(budget), Stop::Budget);
                if pipelined {
                    for frame in worker.finished_frames(OUTSTANDING_FIELDS).unwrap() {
                        record(frame);
                    }
                } else if let Some(frame) = worker.frame().unwrap() {
                    record(frame);
                }
            }
            for frame in worker.finished_frames(0).unwrap() {
                record(frame);
            }
            worker.finish().unwrap();
            let transport = host.transport.as_ref().unwrap().borrow();
            let report = machine.run_report(&transport, host.frames.get(), None);
            let audio = host.audio.as_ref().unwrap().borrow();
            (
                machine.time,
                serde_json::to_value(results).unwrap(),
                serde_json::to_value(report).unwrap(),
                serde_json::to_value(AudioSummary::from_blocks(&audio)).unwrap(),
            )
        };

        // Stop once at the field limit and once at a cycle limit between fields.
        let baseline = run(&mut sync, false, 5, u64::MAX);
        assert_eq!(baseline.1.as_array().unwrap().len(), 5);
        assert_ne!(baseline.1[0]["sha256"], baseline.1[1]["sha256"]);
        assert!(baseline.1[1]["frame_sha256"].is_string());
        let mut pipelined = Worker::headless(&args).unwrap();
        assert_eq!(run(&mut pipelined, true, 5, u64::MAX), baseline);

        let cycles = baseline.1[2]["time"].as_u64().unwrap() + 1;
        let mut sync = Worker::headless(&args).unwrap();
        let baseline = run(&mut sync, false, u64::MAX, cycles);
        assert_eq!(baseline.0, cycles);
        assert_eq!(baseline.1.as_array().unwrap().len(), 3);
        let mut pipelined = Worker::headless(&args).unwrap();
        assert_eq!(run(&mut pipelined, true, u64::MAX, cycles), baseline);
    }

    #[test]
    fn record_input_from_all_sources_replays_headless_to_identical_frames() {
        use super::super::motion::{GamepadMotion, MotionProcessor, RemoteOrientation};
        use crate::{
            Machine, NullBus, Profile,
            hw::{SI, VI},
            ppc::{Access, State, Store},
        };
        use alchemii_real_remote::{
            FakeDevice, IrPoint, RealRemote, framing::Bluetooth, output, test_reports::*,
        };

        // Drive a real fake Wii Remote through setup and several raw 0x37 reports.
        let mut real = RealRemote::new(
            0,
            "Nintendo RVL-CNT-01".into(),
            "00:17:AB:00:00:01".into(),
            FakeDevice::<Bluetooth>::new(),
        );
        let cal = sample_accel_cal([512, 512, 512], [616, 616, 616]);
        let mut now = 0u64;
        real.poll(now);
        real.transport_mut()
            .push_report(read_reply(0x0016, 0, &cal[..16]));
        real.transport_mut()
            .push_report(read_reply(0x0026, 0, &cal[16..20]));
        real.poll(now);
        for _ in 0..2 {
            now += 50;
            real.poll(now);
        }
        for _ in 0..5 {
            real.transport_mut().push_report(ack(0x16, 0));
            now += 50;
            real.poll(now);
        }
        real.transport_mut()
            .push_report(status(remote::Buttons::default(), 0x12, 200));
        real.poll(now);
        real.transport_mut().push_report(ack(0x16, 0));
        real.poll(now);
        real.transport_mut().push_report(ack(0x16, 0));
        real.poll(now);
        real.transport_mut().push_report(read_reply(
            0x00FA,
            0,
            &[0x00, 0x00, 0xA4, 0x20, 0x00, 0x00],
        ));
        real.poll(now);
        real.transport_mut().push_report(read_reply(0x0020, 7, &[]));
        real.poll(now);
        real.transport_mut().push_report(read_reply(0x00FA, 7, &[]));
        real.poll(now);
        assert!(real.is_ready());

        // Prepare 5 fields of diverse inputs from:
        // - port 0: GameCube controller
        // - remote 1: fake real remote (buttons, accel, IR pointer, Nunchuk)
        // - remote 2: MotionProcessor (gamepad motion + shake + sideways tilt + gyro)
        let mut motion = MotionProcessor::new(RemoteOrientation::Upright);
        let mut field_controllers = Vec::new();
        let mut field_remotes1 = Vec::new();
        let mut field_remotes2 = Vec::new();
        for field in 0..5u64 {
            let gc = Controller {
                buttons: (1u16 << (field as u16 % 8)) | (if field == 3 { 0x010 } else { 0 }),
                stick: [
                    128u8.wrapping_add(field as u8 * 15),
                    128u8.wrapping_sub(field as u8 * 10),
                ],
                c_stick: [128, 128],
                triggers: [field as u8 * 40, 255 - field as u8 * 40],
                analog_buttons: [0, 0],
            };
            field_controllers.push(Some(gc));

            let pts = if field % 2 == 0 {
                vec![
                    IrPoint {
                        x: 384 + (field as u16 * 12),
                        y: 384,
                        size: 6,
                    },
                    IrPoint {
                        x: 640 + (field as u16 * 12),
                        y: 384,
                        size: 6,
                    },
                ]
            } else {
                vec![IrPoint {
                    x: 384 + (field as u16 * 12),
                    y: 384,
                    size: 6,
                }]
            };
            let nunchuk = [
                128u8.wrapping_add(field as u8 * 20),
                128u8.wrapping_sub(field as u8 * 15),
                128,
                128,
                178,
                if field % 2 == 0 { 0x02 } else { 0x01 },
            ];
            real.transport_mut().push_report(data_0x37(
                remote::Buttons(if field % 2 == 0 {
                    remote::Buttons::A
                } else {
                    remote::Buttons::B | remote::Buttons::ONE
                }),
                [512 + field as u16 * 10, 512, 616],
                &pts,
                nunchuk,
            ));
            now += 16;
            real.poll(now);
            field_remotes1.push(Some(real.input()));

            let (accel, rates) = motion.step(
                0.050,
                GamepadMotion {
                    has_acceleration: field >= 2,
                    acceleration: [0.1 * field as f32, 0.0, -1.0],
                    has_rotation_rate: field >= 2,
                    rotation_rate_rad: [0.5, -0.25, 0.75],
                },
                field == 1 || field == 2,
                field == 3,
                field == 4,
                [0.0; 3],
            );
            field_remotes2.push(Some(remote::Input {
                acceleration: accel,
                pointer: (field % 2 == 0)
                    .then(|| remote::Pointer::picture([0.5, 0.5]))
                    .flatten(),
                extension: remote::ExtensionInput {
                    rates,
                    ..Default::default()
                },
                ..Default::default()
            }));
        }

        // Tiny guest program (real mode, physical addresses): copies SI channel 0 poll words
        // into XFB at 0x0010_0000 and spins, so every VI field's RGB pixels directly reflect
        // the live controller state for that field.
        //   lis   r3, 0x0C00        (0x3C60_0C00)
        //   ori   r3, r3, 0x6404    (0x6063_6404)  SI channel 0 button/stick word 0
        //   lis   r4, 0x0010        (0x3C80_0010)  XFB physical address
        // loop:
        //   lwz   r5, 0(r3)         (0x80A3_0000)
        //   lwz   r6, 4(r3)         (0x80C3_0004)
        //   stw   r5, 0(r4)         (0x90A4_0000)
        //   stw   r6, 4(r4)         (0x90C4_0004)
        //   b     -16               (0x4BFF_FFF0)
        let program: [u32; 8] = [
            0x3C60_0C00,
            0x6063_6404,
            0x3C80_0010,
            0x80A3_0000,
            0x80C3_0004,
            0x90A4_0000,
            0x90C4_0004,
            0x4BFF_FFF0,
        ];

        type FieldInputs = ([Option<Controller>; 4], [Option<remote::Input>; 4]);
        type InputProvider = dyn Fn(u64) -> FieldInputs;

        let run_session = |host: Box<InputProvider>,
                           recorder: Option<Rc<RefCell<InputRecorder>>>|
         -> (Vec<String>, Vec<Vec<u8>>) {
            #[derive(Clone)]
            struct ReplayHost {
                provider: Rc<InputProvider>,
                recorder: Option<Rc<RefCell<InputRecorder>>>,
                frames: Rc<RefCell<Vec<String>>>,
                observed_remotes: Rc<RefCell<Vec<Vec<u8>>>>,
                emu_r1: Rc<RefCell<remote::Remote>>,
                emu_r2: Rc<RefCell<remote::Remote>>,
            }
            impl Host for ReplayHost {
                fn present(&mut self, frame: Frame) {
                    let hash = rgb_hash(&frame.rgb);
                    self.frames.borrow_mut().push(hash);
                    // Also verify emulated Wii Remote bytes produced from the remote host state!
                    let mut r1 = self.emu_r1.borrow_mut();
                    let mut r2 = self.emu_r2.borrow_mut();
                    if let Some(pkt) = r1.poll() {
                        self.observed_remotes.borrow_mut().push(pkt);
                    }
                    if let Some(pkt) = r2.poll() {
                        self.observed_remotes.borrow_mut().push(pkt);
                    }
                }
                fn yield_requested(&self) -> bool {
                    self.frames.borrow().len() >= 5
                }
                fn controller(&mut self, port: usize, frame: u64, _: u64) -> Option<Controller> {
                    let state = (self.provider)(frame).0[port];
                    if let Some(rec) = &self.recorder {
                        rec.borrow_mut().record_controller(port, frame, state);
                    }
                    state
                }
                fn remote(&mut self, index: usize, field: u64, _: u64) -> Option<remote::Input> {
                    let state = (self.provider)(field).1[index];
                    if let Some(rec) = &self.recorder {
                        rec.borrow_mut().record_remote(index, field, state);
                    }
                    if let Some(input) = state {
                        if index == 0 {
                            self.emu_r1.borrow_mut().set_input(input);
                        } else if index == 1 {
                            self.emu_r2.borrow_mut().set_input(input);
                        }
                    }
                    state
                }
            }

            let mut r1 = remote::Remote::new();
            r1.plug_extension(remote::ExtensionKind::Nunchuk, false);
            r1.output(&output::write_register([0xA4, 0x00, 0xF0], &[0x55], false));
            let mut r2 = remote::Remote::new();
            r2.plug_extension(remote::ExtensionKind::None, true);
            r2.output(&output::write_register([0xA6, 0x00, 0xF0], &[0x55], false));
            r2.output(&output::write_register([0xA6, 0x00, 0xFE], &[0x04], false));
            r2.advance_time(20_000);
            for remote in [&mut r1, &mut r2] {
                remote.output(&output::ir_enable_1(true, false));
                remote.output(&output::ir_enable_2(true, false));
                remote.output(&output::write_register([0xB0, 0, 0x33], &[1], false));
                remote.output(&output::mode_report(true, 0x37, false));
                while remote.poll().is_some_and(|p| p[0] != 0x37) {}
            }

            let frames = Rc::new(RefCell::new(Vec::new()));
            let observed_remotes = Rc::new(RefCell::new(Vec::new()));
            let h = ReplayHost {
                provider: Rc::from(host),
                recorder,
                frames: frames.clone(),
                observed_remotes: observed_remotes.clone(),
                emu_r1: Rc::new(RefCell::new(r1)),
                emu_r2: Rc::new(RefCell::new(r2)),
            };
            let mut m = Machine::new(
                Config {
                    core_hz: 1_000_000,
                    cycles_per_instruction: 1,
                    ..Config::new(Profile::Wii)
                },
                NullBus,
            );
            m.attach_gamecube(HardwareConfig::default(), vec![], Some(0x1000), h);
            let bytes: Vec<u8> = program.iter().flat_map(|w| w.to_be_bytes()).collect();
            m.write_physical(0x4000, &bytes).unwrap();
            m.cpu.pc = 0x4000;

            let set = |m: &mut Machine, addr: u32, val: u32| {
                m.store(Store {
                    access: Access {
                        address: addr,
                        width: 4,
                    },
                    value: val.into(),
                })
                .unwrap();
            };
            // Enable SI automatic polling on channel 0.
            set(&mut m, SI, 0x0040_0300);
            set(&mut m, SI + 0x30, 1 << 16 | 1 << 8 | 0x80);
            // Configure small 16x4 VI framebuffer at 0x0010_0000.
            set(&mut m, VI + 0x1c, 0x0010_0000); // top XFB = 0x0010_0000
            set(&mut m, VI + 0x24, 0x0010_0000); // bottom XFB
            set(&mut m, VI + 0x48, 0x0101_0000); // width = 16 px, stride = 32 B
            set(&mut m, VI + 0x04, 16); // half-line width
            set(&mut m, VI + 0x0c, (2 << 16) | 2);
            set(&mut m, VI + 0x10, (2 << 16) | 2);
            set(&mut m, VI, ((4 << 4) | 2) << 16 | 3);

            while frames.borrow().len() < 5 {
                assert_eq!(m.run(20_000), Stop::Budget);
            }
            let out_frames = frames.borrow().clone();
            let out_remotes = observed_remotes.borrow().clone();
            (out_frames, out_remotes)
        };

        // 1. Live session with recording enabled.
        let recorder = Rc::new(RefCell::new(InputRecorder::in_memory()));
        let (live_frames, live_remotes) = run_session(
            Box::new(move |field| {
                let i = (field as usize).min(4);
                (
                    [field_controllers[i], None, None, None],
                    [field_remotes1[i], field_remotes2[i], None, None],
                )
            }),
            Some(recorder.clone()),
        );
        let script_text = recorder.borrow().to_script();
        assert!(
            script_text
                .lines()
                .any(|line| line.contains(" remote 2 ") && line.contains(" picture"))
        );
        assert!(
            !script_text
                .lines()
                .any(|line| line.contains(" remote 1 ") && line.contains(" picture"))
        );
        assert!(
            live_remotes
                .iter()
                .any(|report| report[6..11] == [0x80, 210, 0x12, 0x80, 210])
        );

        // 2. Headless replay using only the recorded script parsed by capture::parse_script.
        let parsed = Rc::new(parse_script(&script_text).expect("recorded script parses"));
        let (replay_frames, replay_remotes) = run_session(
            Box::new(move |field| {
                (
                    std::array::from_fn(|p| parsed.controller(p, field)),
                    std::array::from_fn(|r| parsed.remote(r, field)),
                )
            }),
            None,
        );

        assert_eq!(live_frames.len(), 5);
        assert_eq!(
            live_frames, replay_frames,
            "replayed frame hashes must match live run"
        );
        assert_eq!(
            live_remotes, replay_remotes,
            "replayed Wii Remote packets must match live run"
        );
        // Verify frames actually changed across inputs (not all identical blank frames).
        assert!(
            live_frames.windows(2).any(|pair| pair[0] != pair[1]),
            "expected distinct frames reflecting changing input"
        );
    }
}
