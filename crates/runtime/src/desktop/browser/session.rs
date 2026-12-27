//! The machine session of a game module (docs/wasm-host-abi.md): the host calls machine
//! operations as exports, and the machine calls the host's [`Host`] back through imports.
//! The native wasm host runs the desktop session over it; the browser uses the page session in
//! the parent module.

use super::super::machine_abi::{self as abi, Boot, Description, ReportRequest};
use super::super::{
    DiscIdentity, complete, complete_wii_reads, executable_hash, session::machine_report,
    worker_graphics,
};
use super::Source;
use crate::{AudioBlock, Config, Controller, Frame, Host, Machine, RuntimeTable, Stop, Switches};
use alchemii_card::Slot;
use alchemii_disc::Disc;
use alchemii_wii::{remote, storage::Change};
use std::cell::RefCell;

#[link(wasm_import_module = "alchemii")]
unsafe extern "C" {
    fn send(kind: u32, data: *const u8, length: usize) -> i32;
    fn render_submit(kind: u32, data: *const u8, length: usize) -> usize;
    fn render_receive(output: *mut u8, length: usize);
    fn host_controller(port: usize, field: u64, time: u64, output: *mut u8) -> i32;
    fn host_remote(index: usize, field: u64, time: u64) -> usize;
    fn host_remote_extension(index: usize, field: u64) -> i32;
    fn host_picture_settings(field: u64, bits: u32);
    fn host_mouse_remote_connection(connected: u32);
    fn host_remote_output(index: usize, leds: u32, rumble: u32);
    fn host_rumble(channel: usize, mode: u32);
    fn host_switches() -> u32;
    fn host_audio(time: u64, rate: u32, samples: *const i16);
    fn host_present(header: *const u64, rgb: *const u8, length: usize);
    fn host_window_aspect(wide: u32);
    fn host_yield_requested() -> i32;
    fn host_log(kind: u32, text: *const u8, length: usize);
    fn host_wii_storage() -> usize;
    fn host_reply(output: *mut u8, length: usize);
}

fn write(kind: u32, bytes: &[u8]) -> Result<(), String> {
    // SAFETY: The host copies the live byte slice synchronously.
    if unsafe { send(kind, bytes.as_ptr(), bytes.len()) } == 0 {
        Ok(())
    } else {
        Err(format!("host rejected output {kind}"))
    }
}

fn json(kind: u32, value: &impl serde::Serialize) -> Result<(), String> {
    write(
        kind,
        &serde_json::to_vec(value).map_err(|error| error.to_string())?,
    )
}

/// The last `host_*` reply.
fn reply(length: usize) -> Vec<u8> {
    let mut bytes = vec![0; length];
    // SAFETY: The host copies its reply into this exclusive buffer.
    unsafe { host_reply(bytes.as_mut_ptr(), bytes.len()) };
    bytes
}

/// The [`Host`] of the native session, one import per trait method.
struct ImportedHost;

impl Host for ImportedHost {
    fn wii_storage(&mut self) -> Vec<Change> {
        // SAFETY: A plain call; the reply is read with `host_reply`.
        let length = unsafe { host_wii_storage() };
        if length == 0 {
            return Vec::new();
        }
        serde_json::from_slice(&reply(length)).unwrap_or_default()
    }

    fn audio(&mut self, block: AudioBlock) {
        // SAFETY: The host copies the eight stereo pairs synchronously.
        unsafe { host_audio(block.time, block.rate, block.samples.as_ptr().cast()) };
    }

    fn present(&mut self, frame: Frame) {
        let header = abi::frame_header(&frame);
        // SAFETY: Both buffers are live for the call; the host copies them.
        unsafe { host_present(header.as_ptr(), frame.rgb.as_ptr(), frame.rgb.len()) };
    }

    fn window_aspect(&mut self, wide: bool) {
        // SAFETY: A plain call.
        unsafe { host_window_aspect(u32::from(wide)) };
    }

    fn controller(&mut self, channel: usize, frame: u64, time: u64) -> Option<Controller> {
        let mut bytes = [0; abi::CONTROLLER_BYTES];
        // SAFETY: The host writes exactly the buffer's length.
        let present = unsafe { host_controller(channel, frame, time, bytes.as_mut_ptr()) };
        (present != 0).then(|| abi::decode_controller(&bytes))
    }

    fn remote(&mut self, index: usize, field: u64, time: u64) -> Option<remote::Input> {
        // SAFETY: A plain call; the reply is read with `host_reply`.
        let length = unsafe { host_remote(index, field, time) };
        (length != 0)
            .then(|| serde_json::from_slice(&reply(length)).ok())
            .flatten()
    }

    fn remote_extension(&mut self, index: usize, field: u64) -> Option<remote::ExtensionKind> {
        // SAFETY: A plain call.
        let code = unsafe { host_remote_extension(index, field) };
        (code >= 0).then(|| abi::extension_kind(code as u32))
    }

    fn sample_picture_settings(
        &mut self,
        field: u64,
        view: &mut dyn FnMut() -> remote::PictureView,
    ) {
        // SAFETY: A plain call.
        unsafe { host_picture_settings(field, abi::picture_bits(view())) };
    }

    fn mouse_remote_connection(&mut self, connected: bool) {
        // SAFETY: A plain call.
        unsafe { host_mouse_remote_connection(u32::from(connected)) };
    }

    fn remote_output(&mut self, index: usize, leds: u8, rumble: bool) {
        // SAFETY: A plain call.
        unsafe { host_remote_output(index, u32::from(leds), u32::from(rumble)) };
    }

    fn rumble(&mut self, channel: usize, mode: u8) {
        // SAFETY: A plain call.
        unsafe { host_rumble(channel, u32::from(mode)) };
    }

    fn log(&mut self, line: &str) {
        // SAFETY: The host copies the text synchronously.
        unsafe { host_log(0, line.as_ptr(), line.len()) };
    }

    fn transport_log(&mut self, line: &str) {
        // SAFETY: The host copies the text synchronously.
        unsafe { host_log(1, line.as_ptr(), line.len()) };
    }

    fn yield_requested(&self) -> bool {
        // SAFETY: A plain call.
        unsafe { host_yield_requested() != 0 }
    }

    fn switches(&mut self) -> Switches {
        // SAFETY: A plain call.
        abi::switches(unsafe { host_switches() })
    }
}

/// The render stream to the host, through the same imports as the browser's worker ring.
struct Port;

impl worker_graphics::Port for Port {
    fn request(&mut self, kind: u32, bytes: &[u8]) -> usize {
        // SAFETY: The import borrows the packet for the call; replies complete before it
        // returns.
        unsafe { render_submit(kind, bytes.as_ptr(), bytes.len()) }
    }

    fn receive(&mut self, bytes: &mut [u8]) {
        // SAFETY: The import copies the completed reply into this exclusive buffer.
        unsafe { render_receive(bytes.as_mut_ptr(), bytes.len()) }
    }

    fn presented(&mut self, _frame: Frame, _captured: bool) {}
}

struct Session {
    machine: Machine,
    disc: Disc,
    stop: [u64; 3],
}

thread_local! {
    static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    static BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

fn status(result: Result<i32, String>) -> i32 {
    result.unwrap_or_else(|error| {
        let _ = write(abi::SEND_ERROR, error.as_bytes());
        -1
    })
}

fn with<T>(default: T, operation: impl FnOnce(&mut Session) -> T) -> T {
    SESSION.with_borrow_mut(|session| session.as_mut().map_or(default, operation))
}

fn buffered<T>(length: usize, operation: impl FnOnce(&[u8]) -> T) -> T {
    BUFFER.with_borrow(|buffer| operation(&buffer[..length.min(buffer.len())]))
}

/// `alchemii_buffer`: room for `length` bytes from the host, until the next export call.
pub fn buffer(length: usize) -> *mut u8 {
    BUFFER.with_borrow_mut(|buffer| {
        buffer.clear();
        buffer.resize(length, 0);
        buffer.as_mut_ptr()
    })
}

/// `alchemii_describe`.
pub fn describe(expected: &DiscIdentity, config: Config) -> i32 {
    status(
        json(
            abi::SEND_DESCRIPTION,
            &Description {
                abi: abi::VERSION,
                identifier: expected.identifier.into(),
                number: expected.number,
                revision: expected.revision,
                dol_hash: expected.dol_hash,
                profile: format!("{:?}", config.profile),
                pvr: config.pvr,
                core_hz: config.core_hz,
                bus_hz: config.bus_hz,
                cycles_per_instruction: config.cycles_per_instruction,
                pal: config.pal,
                fast_float: cfg!(feature = "fast-float"),
            },
        )
        .map(|()| 0),
    )
}

fn open_disc(boot: &Boot, expected: &DiscIdentity) -> Result<Disc, String> {
    let disc = super::open_disc(boot.directory, boot.channel)?;
    let actual = &disc.identity;
    if actual.identifier != expected.identifier
        || actual.disc_number != expected.number
        || actual.revision != expected.revision
        || executable_hash(&disc) != expected.dol_hash
    {
        return Err(format!(
            "Disc mismatch. This game was built for {} disc {} revision {}.",
            expected.identifier, expected.number, expected.revision
        ));
    }
    Ok(disc)
}

/// `alchemii_machine_boot`: boots from the request in the buffer.
pub fn boot(
    expected: &DiscIdentity,
    config: Config,
    table: &'static RuntimeTable,
    length: usize,
) -> i32 {
    let boot: Boot = match buffered(length, |bytes| serde_json::from_slice(bytes)) {
        Ok(boot) => boot,
        Err(error) => return status(Err(format!("boot request: {error}"))),
    };
    let mut disc = match open_disc(&boot, expected) {
        Ok(disc) => disc,
        Err(error) => {
            let _ = write(abi::SEND_ERROR, error.as_bytes());
            return -2;
        }
    };
    status((|| {
        let rom = if boot.rom {
            Source(abi::ROM_FILE).contents()?
        } else {
            Vec::new()
        };
        let mut machine = super::super::boot_with_settings(
            &mut disc,
            config,
            boot.hardware.clone(),
            rom,
            ImportedHost,
            &boot.settings,
        )?;
        if boot.launched {
            super::super::launched_boot(&mut machine)?;
        }
        machine.install(table)?;
        SESSION.with_borrow_mut(|session| {
            *session = Some(Session {
                machine,
                disc,
                stop: [0; 3],
            });
        });
        Ok(0)
    })())
}

/// `alchemii_machine_graphics`: the machine's display commands go out as the render stream.
pub fn graphics(render_scale: u32, flags: u32) -> i32 {
    with(-1, |session| {
        let fast = super::super::FastMode {
            depth: flags & abi::GRAPHICS_DEPTH != 0,
            transform: flags & abi::GRAPHICS_TRANSFORM != 0,
            ..Default::default()
        };
        session.machine.set_render_sink(
            crate::RenderMode::External,
            worker_graphics::Graphics::new(Port, false, render_scale.max(1), fast),
        );
        0
    })
}

/// `alchemii_machine_run`.
pub fn run(budget: u64) -> i32 {
    with(abi::RUN_FATAL, |session| {
        let stop = session.machine.run(budget);
        let completed =
            complete_wii_reads(&mut session.machine, &mut session.disc).and_then(|()| {
                // Spec 05d: the image reader's sector groups are released after unencrypted reads.
                session.disc.release_image_reader();
                match stop {
                    Stop::Budget => Ok(abi::RUN_BUDGET),
                    Stop::Waiting(request) => {
                        complete(&mut session.machine, &mut session.disc, request)
                            .map(|()| abi::RUN_BUDGET)
                    }
                    Stop::Halted(value) => {
                        session.stop = [0, 0, u64::from(value)];
                        Ok(abi::RUN_HALTED)
                    }
                    Stop::Stm(action, argument) => {
                        session.stop = [0, u64::from(abi::stm_code(action)), u64::from(argument)];
                        Ok(abi::RUN_STM)
                    }
                    Stop::Launch(title) => {
                        session.stop = [title, 0, 0];
                        Ok(abi::RUN_LAUNCH)
                    }
                    // The Wii Menu does not run in a game module.
                    Stop::LaunchDisc(_) => Err("the Wii Menu started a disc".into()),
                    Stop::FormatRefused(path) => Err(format!("format refused at {path}")),
                    Stop::Fatal(reason) => Err(reason),
                }
            });
        status(completed)
    })
}

/// `alchemii_machine_metric`.
pub fn metric(which: u32) -> u64 {
    with(0, |session| {
        let machine = &session.machine;
        match which {
            abi::METRIC_TIME => machine.time,
            abi::METRIC_TRANSLATED => machine.translated,
            abi::METRIC_FALLBACK => machine.fallback,
            abi::METRIC_IDLE => machine
                .idle_skipped()
                .wrapping_add(machine.fast_idle_stats().fast_idle_loops_skipped),
            abi::METRIC_LAUNCH => session.stop[0],
            abi::METRIC_STOP_ACTION => session.stop[1],
            abi::METRIC_STOP_ARGUMENT => session.stop[2],
            _ => 0,
        }
    })
}

/// `alchemii_machine_plug`.
pub fn plug(index: usize, kind: u32, motion_plus: bool) {
    with((), |session| {
        session
            .machine
            .plug_remote_extension(index, abi::extension_kind(kind), motion_plus);
    });
}

/// `alchemii_machine_aspect`.
pub fn aspect(enabled: bool) {
    with((), |session| {
        session.machine.set_display_aspect_detection(enabled)
    });
}

/// `alchemii_machine_fallback`.
pub fn fallback(force: bool) {
    with((), |session| session.machine.force_fallback(force));
}

/// `alchemii_machine_enable_report`.
pub fn enable_report(samples: bool) {
    with((), |session| session.machine.enable_report(samples));
}

/// `alchemii_machine_storage`.
pub fn storage(flush: bool) -> i32 {
    with(-1, |session| {
        let changes = session.machine.wii_storage_changes(flush);
        status(if changes.is_empty() {
            Ok(0)
        } else {
            json(abi::SEND_STORAGE, &changes).map(|()| 1)
        })
    })
}

/// `alchemii_machine_state`: op 0 sends the machine state (kind 15); op 1 loads the state
/// held in the buffer, op 2 as a resume (spec 06e section 7).
pub fn state(operation: u32, length: usize) -> i32 {
    match operation {
        abi::STATE_SAVE => with(-1, |session| {
            status(
                session
                    .machine
                    .save_state()
                    .and_then(|bytes| write(abi::SEND_STATE, &bytes))
                    .map(|()| 0),
            )
        }),
        abi::STATE_LOAD | abi::STATE_RESUME => {
            let bytes = buffered(length, <[u8]>::to_vec);
            with(-1, |session| {
                let machine = &mut session.machine;
                let restored = if operation == abi::STATE_RESUME {
                    machine.resume_state(&bytes)
                } else {
                    machine.restore_state(&bytes)
                };
                status(restored.map(|()| 0))
            })
        }
        _ => -1,
    }
}

/// `alchemii_machine_card`.
pub fn card(slot: usize, operation: u32) -> i32 {
    with(-1, |session| {
        let Some(card) = session
            .machine
            .memory_cards_mut()
            .and_then(|cards| cards.get_mut(slot))
            .and_then(Option::as_mut)
        else {
            return -1;
        };
        match operation {
            abi::CARD_CHANGED => i32::from(card.is_changed()),
            abi::CARD_SEND => {
                let mut bytes = Vec::with_capacity(1 + card.image().len());
                bytes.push(slot as u8);
                bytes.extend_from_slice(card.image());
                status(write(abi::SEND_CARD, &bytes).map(|()| 0))
            }
            abi::CARD_SAVED => {
                card.changed();
                0
            }
            _ => -1,
        }
    })
}

/// `alchemii_machine_insert_card`: inserts the image in the buffer.
pub fn insert_card(slot: usize, length: usize) -> i32 {
    let image = buffered(length, <[u8]>::to_vec);
    with(-1, |session| {
        let slot = if slot == 0 { Slot::A } else { Slot::B };
        status(session.machine.insert_memory_card(slot, image).map(|()| 0))
    })
}

/// `alchemii_machine_diagnostics`.
pub fn diagnostics() {
    with((), |session| {
        for line in std::mem::take(&mut session.machine.diagnostics) {
            let _ = write(abi::SEND_DIAGNOSTIC, line.as_bytes());
        }
    });
}

/// `alchemii_machine_report`: the run report for the request in the buffer.
pub fn report(length: usize) -> i32 {
    let request: ReportRequest = match buffered(length, |bytes| serde_json::from_slice(bytes)) {
        Ok(request) => request,
        Err(error) => return status(Err(format!("report request: {error}"))),
    };
    with(-1, |session| {
        session.machine.resolve_report_stack();
        status(
            machine_report(
                &session.machine,
                &request.transport,
                request.fields,
                request.error.as_deref(),
                request.fast.unwrap_or_default(),
                request.audio_underruns,
            )
            .and_then(|report| json(abi::SEND_REPORT, &report))
            .map(|()| 0),
        )
    })
}
