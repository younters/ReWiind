//! The machine a desktop session runs (docs/wasm-host-abi.md, "Machine session"): a native
//! [`Machine`] built into the game executable, or a game module the wasm host runs. The
//! session (window, HOME, pacing, input, saves) is the same for both.

use super::{Config, Disc, FastMode, HardwareConfig, Host, MachineSettings, RuntimeTable, Stop};
use crate::{Machine, ReadRequest};
use alchemii_card::Slot;
use alchemii_wii::{remote::ExtensionKind, storage::Change};
use std::collections::VecDeque;

/// What booting a session's machine takes, besides the disc and the host.
pub struct BootRequest<'a> {
    pub config: Config,
    pub hardware: HardwareConfig,
    pub rom: &'a [u8],
    pub settings: &'a MachineSettings,
    /// Started by the launcher: Wii hand-over fields cleared (spec 07 section 2).
    pub launched: bool,
}

/// Builds the session's machine, again on every reset.
pub trait Guest: Sync {
    type Machine: SessionMachine;

    /// Boots a machine whose devices call `host`, with its code installed.
    fn boot(
        &self,
        disc: &mut Disc,
        host: Box<dyn Host>,
        request: &BootRequest<'_>,
    ) -> Result<Self::Machine, String>;

    /// The translated code, for runs without a window (capture, scripts).
    fn table(&self) -> Option<&'static RuntimeTable> {
        None
    }

    /// The machine reads the whole disc image itself (`Disc::read_image`), through the cache
    /// of the disc given to `boot`.
    fn reads_disc_image(&self) -> bool {
        false
    }
}

/// The machine operations the desktop session uses.
pub trait SessionMachine {
    /// Guest time in core cycles.
    fn time(&mut self) -> u64;
    /// Instructions run by translated code and by the fallback executor.
    fn executed(&mut self) -> [u64; 2];
    /// Changes whenever an idle skip happened.
    fn idle_signature(&mut self) -> u64;
    /// Runs up to `budget` cycles.
    fn run(&mut self, budget: u64) -> Stop;
    /// Completes the Wii disc reads the last slice queued.
    fn complete_wii_reads(&mut self, disc: &mut Disc) -> Result<(), String>;
    /// Completes the disc read a slice stopped for.
    fn complete(&mut self, disc: &mut Disc, request: ReadRequest) -> Result<(), String>;
    fn wii_storage_changes(&mut self, flush: bool) -> Vec<Change>;
    /// Whether the card in `slot` (0 A, 1 B) changed since [`Self::card_saved`]; none without
    /// a card.
    fn card_changed(&mut self, slot: usize) -> Option<bool>;
    fn card_image(&mut self, slot: usize) -> Option<Vec<u8>>;
    fn card_saved(&mut self, slot: usize);
    fn insert_memory_card(&mut self, slot: Slot, image: Vec<u8>) -> Result<(), String>;
    fn plug_remote_extension(&mut self, index: usize, kind: ExtensionKind, motion_plus: bool);
    fn set_display_aspect_detection(&mut self, enabled: bool);
    fn force_fallback(&mut self, force: bool);
    fn attach_fast_dsp(&mut self, quantum_ms: f64) -> Result<(), String>;
    fn enable_report(&mut self, samples: bool);
    /// Sends the machine's display commands to the desktop GPU worker.
    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    fn attach_gpu(&mut self, gpu: &super::GpuWorker) -> Result<(), String>;
    fn take_diagnostics(&mut self) -> Vec<String>;
    fn resolve_report_stack(&mut self);
    /// The run report, as JSON, without the host's calibration diagnostics.
    fn report(
        &mut self,
        transport: &VecDeque<String>,
        fields: u64,
        error: Option<&str>,
        fast: FastMode,
        audio_underruns: u64,
    ) -> Result<serde_json::Value, String>;
    /// Whether [`Self::save_state`] and [`Self::restore_state`] work here.
    fn has_save_states(&mut self) -> bool {
        true
    }
    /// The machine state of spec 06e section 1, taken at the current point (the session
    /// calls it at a field boundary).
    fn save_state(&mut self) -> Result<Vec<u8>, String>;
    /// Restores a machine state; derived caches (translated bindings, JIT, TLB) are rebuilt. The
    /// game's own files in the Wii storage area go back with it, or for a resume stay as they
    /// are now; those of others always stay (spec 06e section 6).
    fn restore_state(&mut self, state: &[u8], resume: bool) -> Result<(), String>;
    /// `--stats` lines at the end of a run.
    fn print_stats(&self);
    fn finish(&mut self) -> Result<(), String>;
    /// The native machine, for what only it supports (software stream recordings).
    fn native(&mut self) -> Option<&mut Machine> {
        None
    }
}

/// The game executable's own translated code.
pub struct NativeGuest(pub &'static RuntimeTable);

impl Guest for NativeGuest {
    type Machine = Machine;

    fn boot(
        &self,
        disc: &mut Disc,
        host: Box<dyn Host>,
        request: &BootRequest<'_>,
    ) -> Result<Machine, String> {
        let mut machine = super::boot_with_settings(
            disc,
            request.config,
            request.hardware.clone(),
            request.rom.to_vec(),
            host,
            request.settings,
        )?;
        if request.launched {
            super::launched_boot(&mut machine)?;
        }
        machine.install(self.0)?;
        Ok(machine)
    }

    fn table(&self) -> Option<&'static RuntimeTable> {
        Some(self.0)
    }
}

impl SessionMachine for Machine {
    fn time(&mut self) -> u64 {
        self.time
    }

    fn save_state(&mut self) -> Result<Vec<u8>, String> {
        Machine::save_state(self)
    }

    fn restore_state(&mut self, state: &[u8], resume: bool) -> Result<(), String> {
        if resume {
            self.resume_state(state)
        } else {
            Machine::restore_state(self, state)
        }
    }

    fn executed(&mut self) -> [u64; 2] {
        [self.translated, self.fallback]
    }

    fn idle_signature(&mut self) -> u64 {
        self.idle_skipped()
            .wrapping_add(self.fast_idle_stats().fast_idle_loops_skipped)
    }

    fn run(&mut self, budget: u64) -> Stop {
        Machine::run(self, budget)
    }

    fn complete_wii_reads(&mut self, disc: &mut Disc) -> Result<(), String> {
        super::complete_wii_reads(self, disc)
    }

    fn complete(&mut self, disc: &mut Disc, request: ReadRequest) -> Result<(), String> {
        super::complete(self, disc, request)
    }

    fn wii_storage_changes(&mut self, flush: bool) -> Vec<Change> {
        Machine::wii_storage_changes(self, flush)
    }

    fn card_changed(&mut self, slot: usize) -> Option<bool> {
        let card = self.memory_cards_mut()?[slot].as_ref()?;
        Some(card.is_changed())
    }

    fn card_image(&mut self, slot: usize) -> Option<Vec<u8>> {
        let card = self.memory_cards()?[slot].as_ref()?;
        Some(card.image().to_vec())
    }

    fn card_saved(&mut self, slot: usize) {
        if let Some(card) = self
            .memory_cards_mut()
            .and_then(|cards| cards[slot].as_mut())
        {
            card.changed();
        }
    }

    fn insert_memory_card(&mut self, slot: Slot, image: Vec<u8>) -> Result<(), String> {
        Machine::insert_memory_card(self, slot, image)
    }

    fn plug_remote_extension(&mut self, index: usize, kind: ExtensionKind, motion_plus: bool) {
        Machine::plug_remote_extension(self, index, kind, motion_plus);
    }

    fn set_display_aspect_detection(&mut self, enabled: bool) {
        Machine::set_display_aspect_detection(self, enabled);
    }

    fn force_fallback(&mut self, force: bool) {
        Machine::force_fallback(self, force);
    }

    fn attach_fast_dsp(&mut self, quantum_ms: f64) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        return super::attach_fast_dsp(self, quantum_ms);
        #[cfg(target_arch = "wasm32")]
        return Err(format!("no DSP thread for a {quantum_ms} ms quantum here"));
    }

    fn enable_report(&mut self, samples: bool) {
        Machine::enable_report(self, samples);
    }

    #[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
    fn attach_gpu(&mut self, gpu: &super::GpuWorker) -> Result<(), String> {
        gpu.attach(self);
        Ok(())
    }

    fn take_diagnostics(&mut self) -> Vec<String> {
        std::mem::take(&mut self.diagnostics)
    }

    fn resolve_report_stack(&mut self) {
        Machine::resolve_report_stack(self);
    }

    fn report(
        &mut self,
        transport: &VecDeque<String>,
        fields: u64,
        error: Option<&str>,
        fast: FastMode,
        audio_underruns: u64,
    ) -> Result<serde_json::Value, String> {
        machine_report(self, transport, fields, error, fast, audio_underruns)
    }

    fn print_stats(&self) {
        #[cfg(feature = "window-shell")]
        super::print_fast_idle_stats(self);
    }

    fn finish(&mut self) -> Result<(), String> {
        #[cfg(not(target_arch = "wasm32"))]
        return super::finish_fast_dsp(self);
        #[cfg(target_arch = "wasm32")]
        return Ok(());
    }

    fn native(&mut self) -> Option<&mut Machine> {
        Some(self)
    }
}

/// A machine's run report with its fast-mode figures (the browser's and the desktop's).
pub(crate) fn machine_report(
    machine: &Machine,
    transport: &VecDeque<String>,
    fields: u64,
    error: Option<&str>,
    fast: FastMode,
    audio_underruns: u64,
) -> Result<serde_json::Value, String> {
    #[derive(serde::Serialize)]
    struct Report<'a, T> {
        #[serde(flatten)]
        report: T,
        #[serde(flatten)]
        fast: Option<crate::report::FastReport<'a>>,
    }
    serde_json::to_value(Report {
        report: machine.run_report(transport, fields, error),
        fast: crate::report::FastReport::new(
            fast,
            audio_underruns,
            machine.fast_idle_stats(),
            machine.library_report(),
        ),
    })
    .map_err(|error| error.to_string())
}
