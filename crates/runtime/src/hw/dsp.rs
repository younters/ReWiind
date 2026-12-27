use hle::Fallback;
mod history;
pub(super) mod hle;
mod play;
mod processor;
pub(crate) mod quantum;

use super::{AudioBlock, Context, micros, spans};
use alchemii_dsp::Core;
use processor::Registers;
pub(crate) use processor::{DspExecution, dry_statistics};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, VecDeque};

pub(super) const EVENTS: usize = 8;
pub(crate) const AUX_SIZE: usize = 16 * 1024 * 1024;
const RESET: u16 = 1 << 0;
const INTERRUPT_DSP: u16 = 1 << 1;
const HALT: u16 = 1 << 2;
const AUDIO_IRQ: u16 = 1 << 3;
const AUX_IRQ: u16 = 1 << 5;
const DSP_IRQ: u16 = 1 << 7;
const STATUSES: u16 = AUDIO_IRQ | AUX_IRQ | DSP_IRQ;
const MASKS: u16 = STATUSES << 1;
const AUX_BUSY: u16 = 1 << 9;
const LOADING: u16 = 1 << 10;
const SELECT: u16 = 1 << 11;
const PENDING: u16 = 0x8000;
const PLAY: u16 = 0x8000;
const DIR: u32 = 0x8000_0000;

#[derive(Serialize, Deserialize)]
pub(super) struct Dsp {
    control: u16,
    reset_until: Option<u64>,
    load_until: Option<u64>,
    greeting_at: Option<u64>,
    take_mail_at: Option<u64>,
    to_high: u16,
    to_low: u16,
    to_dsp: Option<u32>,
    from_dsp: VecDeque<u32>,
    last_mail: u32,
    program: Program,
    #[serde(default)]
    silent: bool,
    // Sync and the quantum worker move ownership without copying processor state.
    #[serde(default)]
    core: Option<Box<Core>>,
    #[serde(default)]
    registers: Registers,
    #[serde(default)]
    next_step: Option<u64>,
    #[serde(default)]
    wait_period: Option<u8>,
    // Newly recognised waits retain their original retired-instruction accounting.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    wait_counts_as_execution: bool,
    // The cycle of the first step whose effects the CPU could see (spec 05 section 4),
    // recomputed once the DSP reaches it or its state or inputs change from outside.
    #[serde(skip)]
    horizon: Option<u64>,
    // The step the dry run that found `horizon` started from (host statistics only).
    #[serde(skip)]
    horizon_from: Option<u64>,
    // What that dry run's steps did, for a sync from the same step to apply instead of
    // stepping again.
    #[serde(skip)]
    adoptable: Option<processor::Adoptable>,
    // Storage for the current trial and any prefix available for adoption.
    #[serde(skip)]
    dry_scratch: processor::DryScratch,
    // A proven period and the first cycle where it applies. The cache is derived from
    // the DSP state and its inputs, so saves only need the actual machine state.
    #[serde(skip)]
    recurrence: Option<processor::Recurrence>,
    // Tests compare batched steps with one step per service.
    #[serde(skip)]
    stepwise: bool,
    #[serde(default)]
    pub execution: DspExecution,
    loader: Loader,
    uploads: Vec<DspUpload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_hle: Option<hle::Playback>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    play_audio: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    play_program: Option<hle::PlayProgram>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    play_switch: Option<play::SwitchDescriptor>,
    #[serde(default, skip_serializing_if = "play::TaskImages::is_empty")]
    play_task_images: play::TaskImages,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    play_completion_start: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_list: Option<Box<hle::ax::list::List>>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    native_allowed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    delay_scratch: Option<hle::ax::DelayScratch>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_range: Option<(usize, usize)>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    external_rom: bool,
    #[serde(skip)]
    configured_rom: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    history: Option<Box<history::History>>,
    #[serde(skip)]
    replay_inputs: Option<VecDeque<history::Input>>,
    #[serde(skip)]
    sample_watch: Option<history::SampleWatch>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    uncovered_access: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    arriving_at_poll: Option<u64>,
    #[serde(skip)]
    inbox: Option<(hle::ax::inbox::Inbox, u64)>,
    #[serde(skip)]
    mail_high_stored: bool,
    unknown_commands: BTreeSet<u32>,
    #[serde(default)]
    invalid_uploads: u64,
    #[serde(default)]
    invalid_aux_transfers: u64,
    #[serde(default)]
    replies: Vec<(u64, u32)>,
    #[serde(default)]
    expects_value: bool,
    #[serde(default)]
    program_mails: Vec<u32>,
    aux_size: u16,
    aux_mode: u16,
    aux_refresh: u16,
    // Auxiliary RAM is stored alongside main memory in the snapshot's binary payload.
    #[serde(skip)]
    pub aux: Vec<u8>,
    aux_regs: AuxTransfer,
    aux_queue: VecDeque<AuxTransfer>,
    aux_until: Option<u64>,
    audio: AudioDma,
    #[serde(skip)]
    pub(super) fast: Option<quantum::FastDsp>,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
enum Program {
    #[default]
    AwaitingGreeting,
    Startup,
    Loader,
    Uploaded,
    Executing,
    Stopped,
}

#[derive(Default, Serialize, Deserialize)]
struct Loader {
    command: Option<u32>,
    address: u32,
    length: u32,
    destination: u32,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct DspUpload {
    length: u32,
    sha256: String,
    destination: u32,
    start: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    switch: Option<SwitchUpload>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio_hle: Option<hle::Selection>,
}

#[derive(Debug, Serialize, Deserialize)]
struct SwitchUpload {
    cycle: u64,
    instruction_bytes_copied: usize,
    data_length: u16,
    data_destination: u16,
    data_bytes_copied: usize,
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
struct AuxTransfer {
    main: u32,
    aux: u32,
    count: u32,
}

#[derive(Default, Serialize, Deserialize)]
struct AudioDma {
    address: u32,
    control: u16,
    cursor: u32,
    remaining: u16,
    boundary: Option<u64>,
    // Difference between the exact and rounded cycle boundaries, in 1/96000 cycles.
    rounding: u64,
}

impl Default for Dsp {
    fn default() -> Self {
        Self {
            control: HALT | SELECT,
            reset_until: None,
            load_until: None,
            greeting_at: None,
            take_mail_at: None,
            to_high: 0,
            to_low: 0,
            to_dsp: None,
            from_dsp: VecDeque::new(),
            last_mail: 0,
            program: Program::default(),
            silent: false,
            core: None,
            registers: Registers::default(),
            next_step: None,
            wait_period: None,
            wait_counts_as_execution: false,
            horizon: None,
            horizon_from: None,
            adoptable: None,
            dry_scratch: processor::DryScratch::default(),
            recurrence: None,
            stepwise: false,
            execution: DspExecution::default(),
            loader: Loader::default(),
            uploads: Vec::new(),
            audio_hle: None,
            play_audio: false,
            play_program: None,
            play_switch: None,
            play_task_images: Default::default(),
            play_completion_start: None,
            native_list: None,
            native_allowed: false,
            delay_scratch: None,
            source_range: None,
            external_rom: false,
            configured_rom: false,
            history: None,
            replay_inputs: None,
            sample_watch: None,
            uncovered_access: false,
            arriving_at_poll: None,
            inbox: None,
            mail_high_stored: false,
            unknown_commands: BTreeSet::new(),
            invalid_uploads: 0,
            invalid_aux_transfers: 0,
            replies: Vec::new(),
            expects_value: false,
            program_mails: Vec::new(),
            aux_size: 0,
            aux_mode: 0,
            aux_refresh: 0,
            aux: Vec::new(),
            aux_regs: AuxTransfer::default(),
            aux_queue: VecDeque::new(),
            aux_until: None,
            audio: AudioDma::default(),
            fast: None,
        }
    }
}

impl Dsp {
    pub fn new() -> Self {
        Self {
            aux: {
                // Never written on Wii; the browser pays only for pages a game writes.
                let _pages = crate::browser_heap::untouched();
                vec![0; AUX_SIZE]
            },
            ..Self::default()
        }
    }

    #[cfg(feature = "desktop")]
    pub fn uploads(&self) -> &[DspUpload] {
        &self.uploads
    }

    pub(super) fn restore_native_aux(&mut self) {
        if let Some(h) = &mut self.history {
            h.restore_aux(&self.aux);
        }
    }

    pub fn request_audio_hle(&mut self) {
        self.audio_hle.get_or_insert_with(hle::Playback::default);
        self.external_rom |= self.configured_rom
            || self.core.as_ref().is_some_and(|core| {
                core.has_irom() || core.coefficients() != Core::new().coefficients()
            });
    }

    #[cfg(feature = "desktop")]
    pub fn audio_hle_playback(&self) -> Option<&hle::Playback> {
        self.audio_hle.as_ref()
    }

    fn audio_selection(&mut self) -> Option<&mut hle::Selection> {
        self.uploads.last_mut()?.audio_hle.as_mut()
    }
    fn leave_native(&mut self) {
        self.native_allowed = false;
        self.native_list = None;
        self.inbox = None;
        self.source_range = None;
        self.mail_high_stored = false;
    }

    fn handoff(&mut self, reason: Fallback, cycle: u64, voices: u64) {
        self.leave_native();
        if let Some(selection) = self.audio_selection() {
            selection.fallback(reason, cycle, voices);
        }
    }

    fn record_upload(
        &mut self,
        mut upload: DspUpload,
        source: u32,
        data: (u32, usize),
        cx: &Context<'_>,
    ) {
        let mut retained = None;
        if self.play_program.take().is_some()
            && let Some(selection) = self.audio_selection()
        {
            if upload.length == 0 && upload.switch.is_some() {
                retained = selection.play_identity();
            }
            selection.end_play(cx.time, "upload");
        }
        self.play_completion_start = None;
        if self.audio_hle.is_some() {
            upload.audio_hle = Some(hle::Selection::at_upload(&upload, cx.profile, cx.time));
        }
        // The known early AX upload has a native path clocked by the DSP.
        // Its mailbox, DMA and IRQ timing can affect gameplay.
        let timed_ax = upload
            .audio_hle
            .as_ref()
            .is_some_and(hle::Selection::is_early_ax);
        self.native_allowed = timed_ax && !self.external_rom;
        if self.external_rom
            && let Some(selection) = upload.audio_hle.as_mut()
            && selection.is_early_ax()
        {
            selection.fallback(Fallback::UnsupportedRom, cx.time, 0);
        }
        self.inbox = None;
        self.mail_high_stored = false;
        self.native_list = None;
        self.uncovered_access = false;
        self.delay_scratch = None;
        let play = if self.play_audio && !self.silent && !timed_ax {
            let bytes = cx
                .read_ram(source & cx.main_address_mask(), upload.length as usize)
                .unwrap_or_default();
            if let Some(mut selection) = upload.audio_hle.take() {
                let program = selection
                    .enable_play_entry(&upload, cx.profile, bytes, data.1 != 0, retained, cx.time)
                    .map(|(mut program, resumed)| {
                        if resumed
                            && let Some(image) =
                                cx.read_ram(data.0 & cx.main_address_mask(), data.1)
                        {
                            match self.play_task_images.restore(image, &program) {
                                Ok(Some(saved)) => program = saved,
                                Ok(None) => {}
                                Err(reason) => selection.skip_play(reason.into(), cx.time),
                            }
                        }
                        (program, resumed)
                    });
                upload.audio_hle = Some(selection);
                program
            } else {
                None
            }
        } else {
            None
        };
        self.uploads.push(upload);
        if let Some((program, resumed)) = play {
            self.begin_play_program(program, resumed, cx);
        }
    }

    #[cfg(feature = "desktop")]
    pub fn program_mails(&self) -> &[u32] {
        &self.program_mails
    }

    #[cfg(feature = "desktop")]
    pub fn diagnostics(&self) -> (&BTreeSet<u32>, u64, u64) {
        (
            &self.unknown_commands,
            self.invalid_uploads,
            self.invalid_aux_transfers,
        )
    }

    pub fn configure(
        &mut self,
        silent: bool,
        irom: Option<&[u16]>,
        coef: Option<&[u16]>,
        time: u64,
        hz: u32,
    ) -> bool {
        self.invalidate_horizon();
        if irom.is_some_and(|words| words.len() != 4096)
            || coef.is_some_and(|words| words.len() != 2048)
        {
            return false;
        }
        if (silent || irom.is_some() || coef.is_some()) && self.native_allowed {
            self.reify_at(time, hz);
            self.handoff(
                if silent {
                    Fallback::SilentDsp
                } else {
                    Fallback::UnsupportedRom
                },
                time,
                0,
            );
        }
        self.configured_rom |= irom.is_some() || coef.is_some();
        self.external_rom |= self.audio_hle.is_some() && self.configured_rom;
        self.silent = silent;
        self.clear_wait();
        if irom.is_some() || coef.is_some() {
            let core = self.core.get_or_insert_with(|| Box::new(Core::new()));
            if let Some(words) = irom {
                core.load_irom(words);
            }
            if let Some(words) = coef {
                core.load_coefficients(words);
            }
        }
        true
    }

    pub fn set_stepwise(&mut self, stepwise: bool) {
        self.stepwise = stepwise;
        self.invalidate_horizon();
    }

    pub fn restore_legacy_program(&mut self) {
        self.silent = true;
    }

    fn send_mail(&mut self, mail: u32) {
        self.invalidate_horizon();
        self.execution.dsp_mail_sent += 1;
        self.from_dsp.push_back(mail);
    }

    fn enter_loader(&mut self) {
        self.program = Program::Loader;
        self.loader = Loader::default();
        self.send_mail(0x8071_feed);
    }

    fn signal_cpu(&mut self) {
        self.control |= DSP_IRQ;
        self.execution.dsp_interrupts_sent += 1;
    }

    pub fn interrupt(&self) -> bool {
        self.control & (self.control >> 1) & STATUSES != 0
    }

    pub fn device_deadlines(&self) -> [u64; EVENTS - 1] {
        [
            self.reset_until,
            self.load_until,
            self.greeting_at,
            self.take_mail_at,
            self.aux_until,
            self.audio.boundary,
            self.replies
                .first()
                .map(|&(at, _)| at)
                .filter(|_| self.control & HALT == 0),
        ]
        .map(|time| time.unwrap_or(u64::MAX))
    }

    pub fn valid_state(&self) -> bool {
        self.wait_period
            .is_none_or(|period| (1..=32).contains(&period) && self.next_step.is_some())
            && (!self.wait_counts_as_execution || self.wait_period.is_some())
            && self.core.as_deref().is_none_or(Core::valid_state)
            && self.next_step.is_none_or(|step| {
                step.is_multiple_of(6) && self.core.is_some() && self.running_program()
            })
            && self
                .play_switch
                .as_ref()
                .is_none_or(play::SwitchDescriptor::valid)
            && self.aux_until.is_some() == !self.aux_queue.is_empty()
            && self.audio.rounding < 96_000
            && self.program_mails.len() <= 64
            && self.replies.iter().map(|&(time, _)| time).is_sorted()
    }

    fn clear_wait(&mut self) {
        self.wait_period = None;
        self.wait_counts_as_execution = false;
    }

    pub fn service(&mut self, event: usize, cx: &mut Context<'_>, rate: u32) {
        // Audio DMA (5) leaves DSP inputs unchanged. Reply delivery invalidates in send_mail.
        if event < 5 {
            self.invalidate_horizon();
        }
        match event {
            0 => {
                self.reset_until = None;
                self.schedule_program(cx);
            }
            1 => self.load_until = None,
            2 => {
                self.greeting_at = None;
                if self.control & SELECT == 0 {
                    self.send_mail(0x8054_4348);
                    self.program = Program::Startup;
                } else {
                    self.enter_loader();
                }
                self.schedule_program(cx);
            }
            3 => self.take_mail(cx),
            4 => self.finish_aux(cx),
            5 => self.advance_audio(cx, rate),
            6 => {
                let (_, mail) = self.replies.remove(0);
                if self.play_program.is_some() && matches!(mail, 0xdcd1_0002 | 0xdcd1_0005) {
                    self.finish_play_request(cx.time, cx.hz, mail == 0xdcd1_0002);
                }
                self.send_mail(mail);
                self.signal_cpu();
            }
            _ => unreachable!("invalid DSP event"),
        }
    }

    fn schedule_program(&mut self, cx: &Context<'_>) {
        if self.reset_until.is_some() || self.control & HALT != 0 {
            self.greeting_at = None;
            self.take_mail_at = None;
            return;
        }
        match self.program {
            Program::AwaitingGreeting => {
                self.greeting_at
                    .get_or_insert_with(|| cx.time.saturating_add(micros(cx.hz, 20)));
            }
            Program::Loader | Program::Uploaded
                if self.to_dsp.is_some_and(|mail| self.accepts_play_mail(mail)) =>
            {
                self.take_mail_at
                    .get_or_insert_with(|| cx.time.saturating_add(micros(cx.hz, 5)));
            }
            _ => {}
        }
    }

    fn take_mail(&mut self, cx: &mut Context<'_>) {
        self.take_mail_at = None;
        let Some(mail) = self.to_dsp.take() else {
            return;
        };
        self.invalidate_horizon();
        self.execution.cpu_mail_taken += 1;
        if matches!(self.program, Program::Loader) {
            if let Some(command) = self.loader.command.take() {
                match command {
                    0x80f3_a001 => self.loader.address = mail & cx.main_address_mask(),
                    0x80f3_a002 => self.loader.length = mail,
                    0x80f3_c002 => self.loader.destination = mail,
                    0x80f3_d001 => self.start_upload(mail, cx),
                    _ => {}
                }
            } else {
                self.loader.command = Some(mail);
                if !matches!(
                    mail,
                    0x80f3_a001 | 0x80f3_a002 | 0x80f3_b002 | 0x80f3_c002 | 0x80f3_d001
                ) && self.unknown_commands.insert(mail)
                {
                    cx.host
                        .log(&format!("DSP unknown loader command {mail:#010x}"));
                }
            }
        } else if matches!(self.program, Program::Uploaded) {
            if self.play_program.is_some() {
                self.take_play_mail(mail, cx);
            } else {
                self.take_program_mail(mail, cx);
            }
        }
    }

    fn reply(&mut self, delay: u32, mail: u32, cx: &Context<'_>) {
        let at = cx.time.saturating_add(micros(cx.hz, delay));
        let index = self.replies.partition_point(|&(time, _)| time <= at);
        self.replies.insert(index, (at, mail));
    }

    fn take_program_mail(&mut self, mail: u32, cx: &mut Context<'_>) {
        if std::mem::take(&mut self.expects_value) {
            self.reply(2000, 0xdcd1_0002, cx);
            return;
        }
        match mail {
            _ if mail >> 16 == 0xbabe => self.expects_value = true,
            0xcdd1_0001 => self.reply(50, 0xdcd1_0001, cx),
            0xcdd1_0002 | 0xcdd1_0003 => {
                self.loader = Loader::default();
                self.replies.clear();
                if mail == 0xcdd1_0002 {
                    self.enter_loader();
                } else {
                    self.program = Program::AwaitingGreeting;
                    if let Some((state, anchor)) = self.inbox {
                        self.next_step = Some(state.take_at(anchor, cx.time));
                    }
                    self.schedule_program(cx);
                }
            }
            _ if self.program_mails.len() < 64 && !self.program_mails.contains(&mail) => {
                self.program_mails.push(mail);
                cx.host
                    .log(&format!("DSP unhandled program mail {mail:#010x}"));
            }
            _ => {}
        }
    }

    fn start_upload(&mut self, start: u32, cx: &mut Context<'_>) {
        if self.silent {
            self.program = Program::Uploaded;
            self.reply(50, 0xdcd1_0000, cx);
        } else {
            self.program = Program::Stopped;
        }
        let Loader {
            address,
            length,
            destination,
            ..
        } = self.loader;
        let bytes = if length == 0 {
            Some(&[][..])
        } else {
            cx.read_dma_ram(address, length as usize)
        };
        let Some(bytes) = bytes else {
            self.invalid_uploads += 1;
            cx.host.log(&format!(
                "DSP upload outside main memory at {address:#010x}, length {length}"
            ));
            return;
        };
        let sha256 = Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        if !self.silent {
            let core = self.core.get_or_insert_with(|| Box::new(Core::new()));
            let memory = core.instruction_memory_mut();
            let destination = usize::from(destination as u16);
            if let Some(target) = memory.get_mut(destination..) {
                for (word, pair) in target.iter_mut().zip(bytes.chunks(2)) {
                    *word = u16::from_be_bytes([pair[0], pair.get(1).copied().unwrap_or(0)]);
                }
            }
            core.start(start as u16);
            self.program = Program::Executing;
            self.next_step = processor::next_cycle(cx.time);
        }
        cx.host.log(&format!(
            "DSP upload length={length} sha256={sha256} destination={destination:#x} start={start:#x}"
        ));
        self.record_upload(
            DspUpload {
                length,
                sha256,
                destination,
                start,
                switch: None,
                audio_hle: None,
            },
            address,
            (0, 0),
            cx,
        );
    }

    fn write_control_bits(&mut self, mask: u16, bits: u16) {
        if self.control & bits & DSP_IRQ != 0 {
            self.execution.dsp_interrupts_cleared += 1;
        }
        let stored = mask & (HALT | SELECT | MASKS);
        self.control = ((self.control & !stored) | (bits & stored)) & !(bits & STATUSES);
    }

    fn write_control(&mut self, mask: u16, bits: u16, cx: &Context<'_>) {
        let old = self.control;
        self.write_control_bits(mask, bits);
        // Interrupting, halting or resetting the processor changes what a dry run would do;
        // acknowledging its interrupt or changing masks does not.
        if bits & (INTERRUPT_DSP | RESET) != 0 || (old ^ self.control) & HALT != 0 {
            self.invalidate_horizon();
        }
        if bits & INTERRUPT_DSP != 0 {
            self.execution.cpu_interrupts_sent += 1;
            if self.play_program.is_some() {
                self.execution.cpu_interrupts_taken += 1;
            } else if matches!(self.program, Program::Executing) {
                if let Some(core) = &mut self.core {
                    core.raise(7);
                }
            } else {
                self.signal_cpu();
            }
        }
        if old & SELECT != 0 && self.control & SELECT == 0 {
            self.load_until = Some(cx.time.saturating_add(micros(cx.hz, 10)));
        }
        if (old ^ self.control) & SELECT != 0 {
            self.greeting_at = None;
        }
        if old & HALT != 0 && self.control & HALT == 0 {
            for (at, _) in &mut self.replies {
                *at = (*at).max(cx.time);
            }
        }
        if bits & RESET != 0 {
            self.native_allowed = false;
            if self.play_program.take().is_some()
                && let Some(selection) = self.audio_selection()
            {
                selection.end_play(cx.time, "reset");
            }
            self.play_completion_start = None;
            self.play_switch = None;
            self.arriving_at_poll = None;
            self.source_range = None;
            self.reset_until = Some(cx.time.saturating_add(micros(cx.hz, 10)));
            self.to_dsp = None;
            self.next_step = None;
            self.registers = Registers::default();
            if let Some(core) = &mut self.core {
                core.start(0);
            }
            self.replies.clear();
            self.expects_value = false;
            self.from_dsp.clear();
            self.program = Program::AwaitingGreeting;
            self.loader = Loader::default();
        }
        if !self.running_program() {
            self.next_step = None;
        } else if self.next_step.is_none() {
            self.next_step = processor::next_cycle(cx.time);
        }
        if self.waiting_for_native_mail() && self.running_program() {
            self.next_step = processor::next_cycle(cx.time);
        }
        self.schedule_program(cx);
    }

    fn begin_aux(&mut self, cx: &Context<'_>) {
        let transfer = self
            .aux_queue
            .front()
            .expect("a queued auxiliary DMA starts");
        let blocks = u64::from((transfer.count & !DIR) / 32);
        self.aux_until = Some(
            cx.time
                .saturating_add((blocks * u64::from(cx.hz)).div_ceil(2_500_000)),
        );
    }

    fn finish_aux(&mut self, cx: &mut Context<'_>) {
        let transfer = self
            .aux_queue
            .pop_front()
            .expect("a scheduled auxiliary DMA is queued");
        let requested = (transfer.count & !DIR) as usize;
        let main = cx.ram_tail(transfer.main).map_or(0, <[u8]>::len);
        let copied = requested.min(main);
        let aux_start = transfer.aux as usize;
        let backed = copied.min(self.aux.len().saturating_sub(aux_start));
        if copied != 0 {
            if transfer.count & DIR != 0 {
                let target = cx
                    .dma_slice(transfer.main, copied)
                    .expect("copied size is within main memory");
                if backed != 0 {
                    target[..backed].copy_from_slice(&self.aux[aux_start..aux_start + backed]);
                }
                target[backed..].fill(0);
            } else if backed != 0 {
                cx.resolve_copies(transfer.main, backed);
                cx.memory_changes
                    .mark(quantum::Bank::Aux, aux_start, backed);
                if self.source_range.is_some_and(|(first, last)| {
                    let start = first.max(aux_start);
                    let end = (last + 1).min(aux_start + backed);
                    start < end
                        && self.aux[start..end]
                            != cx
                                .read_ram(transfer.main, backed)
                                .expect("DMA span was limited to backed RAM")
                                [start - aux_start..end - aux_start]
                }) {
                    let mut state = self
                        .history
                        .take()
                        .expect("native voice owns replay history")
                        .recover(cx.time, cx.hz);
                    let hit = history::pending_sample_read(
                        &mut state,
                        aux_start,
                        cx.read_ram(transfer.main, backed)
                            .expect("DMA span was limited to backed RAM"),
                        self.next_step.expect("native voice writeback"),
                        cx.hz,
                    );
                    self.history = Some(Box::new(history::History::from_state(state, cx.time)));
                    if hit {
                        self.reify_at(cx.time, cx.hz);
                        self.handoff(Fallback::AuxiliaryTransfer, cx.time, 0);
                    }
                }
                if let Some(h) = &mut self.history {
                    h.aux(
                        cx.time,
                        aux_start,
                        cx.read_ram(transfer.main, backed)
                            .expect("DMA span was limited to backed RAM"),
                    );
                }
                self.aux[aux_start..aux_start + backed].copy_from_slice(
                    cx.read_ram(transfer.main, backed)
                        .expect("backed size is within main memory"),
                );
            }
        }
        if copied < requested {
            self.invalid_aux_transfers += 1;
            let invalid = u64::from(transfer.main) + copied as u64;
            cx.host.log(&format!(
                "DSP auxiliary DMA stopped at unmapped main memory {invalid:#010x}"
            ));
        }
        self.control |= AUX_IRQ;
        self.aux_until = None;
        self.aux_regs = AuxTransfer {
            main: transfer.main.wrapping_add(copied as u32) & cx.main_address_mask(),
            aux: transfer.aux.wrapping_add(copied as u32),
            count: 0,
        };
        if let Some(next) = self.aux_queue.front() {
            self.aux_regs = *next;
            self.begin_aux(cx);
        }
    }

    fn start_aux(&mut self, cx: &mut Context<'_>) {
        self.invalidate_horizon();
        self.aux_queue.push_back(self.aux_regs);
        if self.aux_until.is_none() {
            self.begin_aux(cx);
            if self.aux_until == Some(cx.time) {
                self.finish_aux(cx);
            }
        }
    }

    fn begin_audio_block(&mut self, cx: &mut Context<'_>, rate: u32) {
        if let Some(playback) = &mut self.audio_hle {
            if self
                .uploads
                .last()
                .and_then(|u| u.audio_hle.as_ref())
                .is_some_and(hle::Selection::native)
                && (matches!(self.program, Program::Executing) || self.play_program.is_some())
            {
                playback.native_block()
            } else {
                playback.interpreted_block();
            }
        }
        self.audio.begin_block(cx, rate);
    }

    fn reload_audio(&mut self, cx: &mut Context<'_>, rate: u32) {
        self.audio.cursor = self.audio.address;
        self.audio.remaining = self.audio.control & !PLAY;
        // The end of a block that a stop left running does not count for this load.
        self.audio.boundary = None;
        self.control |= AUDIO_IRQ;
        if self.audio.remaining != 0 {
            self.begin_audio_block(cx, rate);
        }
    }

    fn advance_audio(&mut self, cx: &mut Context<'_>, rate: u32) {
        self.audio.boundary = None;
        self.audio.remaining -= 1;
        if self.audio.control & PLAY != 0 {
            if self.audio.remaining == 0 {
                self.reload_audio(cx, rate);
            } else {
                self.begin_audio_block(cx, rate);
            }
        } else {
            self.audio.remaining = 0;
        }
    }

    /// The time before which nothing but the CPU or a device event (`device_deadlines`) changes
    /// the mailboxes and the control register, or `None` when that time is not fixed.
    ///
    /// Without a running program, mail moves and the control bits change only in those events.
    /// While the worker runs a quantum, the registers are frozen until its end, whenever the
    /// worker finishes. A worker that has yet to start one, a program stepped with the CPU and
    /// a list or inbox that observes CPU accesses give no such time.
    pub(super) fn steady_until(&self) -> Option<u64> {
        if self.native_list.is_some() || self.inbox.is_some() || self.arriving_at_poll.is_some() {
            return None;
        }
        match self.fast.as_ref().and_then(quantum::FastDsp::deadline) {
            Some(end) => Some(end),
            None => self.next_step.is_none().then_some(u64::MAX),
        }
    }

    /// The states of `steady_until`: no program, a stepped one, a worker before and during a
    /// quantum, and one that observes CPU accesses.
    #[cfg(test)]
    pub(super) fn steady_states() -> [Option<u64>; 5] {
        struct Unused;
        impl quantum::Executor for Unused {
            fn submit(&mut self, _: Box<quantum::Quantum>) -> Result<(), String> {
                unreachable!("no quantum is run")
            }
            fn receive(&mut self) -> Result<Box<quantum::Quantum>, String> {
                unreachable!("no quantum is run")
            }
        }
        let mut dsp = Self::new();
        let idle = dsp.steady_until();
        dsp.next_step = Some(600);
        let stepped = dsp.steady_until();
        let mut fast = quantum::FastDsp::new(Box::new(Unused), 6_000, 6_000);
        dsp.fast = Some(fast);
        let ready = dsp.steady_until();
        fast = dsp.fast.take().expect("just set");
        fast.end_at(9_000);
        dsp.fast = Some(fast);
        let running = dsp.steady_until();
        dsp.arriving_at_poll = Some(700);
        [idle, stepped, ready, running, dsp.steady_until()]
    }

    /// The CPU has mailed a waiting loader, which takes the mail at `at`.
    #[cfg(test)]
    pub(super) fn mail_taken_at(&mut self, at: u64) {
        self.program = Program::Loader;
        self.greeting_at = None;
        self.to_high = 0x80f3;
        self.to_low = 0xa001;
        self.to_dsp = Some(0x80f3_a001);
        self.take_mail_at = Some(at);
    }

    /// Reads only the mailbox and control registers that are safe to sample in a compiled block.
    #[inline]
    pub(super) fn fast_pure_read(&self, offset: u32, width: u8) -> Option<u32> {
        if (offset, width) == (0, 4) {
            return Some(u32::from(self.read_half(0)?) << 16 | u32::from(self.read_half(2)?));
        }
        let half = offset & !1;
        if !matches!(half, 0 | 2 | 4 | 0x0a) {
            return None;
        }
        let value = u32::from(self.read_half(half as usize)?);
        match width {
            1 => Some(value >> (8 * (1 - (offset & 1))) & 0xff),
            2 if offset == half => Some(value),
            _ => None,
        }
    }

    /// Returns the value and whether the read consumed a pending DSP mail.
    pub fn read(&mut self, offset: u32, width: u8) -> (Option<u32>, bool) {
        let mut word = 0;
        let mut claimed = false;
        let mut consumed = false;
        for (reg, shift, len) in spans(offset, width, 2) {
            let value = if reg == 3
                && shift == 0
                && let Some(mail) = self.from_dsp.pop_front()
            {
                self.invalidate_horizon();
                self.acknowledge_fast_mail();
                self.last_mail = mail;
                self.execution.dsp_mail_taken += 1;
                self.clear_wait();
                consumed = true;
                Some(mail as u16)
            } else {
                self.read_half(reg * 2)
            };
            claimed |= value.is_some();
            let mask = u16::MAX >> (16 - len * 8);
            word = (word << (len * 8)) | u32::from((value.unwrap_or(0) >> shift) & mask);
        }
        (claimed.then_some(word), consumed)
    }

    #[inline]
    pub(super) fn dsp_mail_high(&self) -> u16 {
        match self.from_dsp.front() {
            Some(mail) => (*mail >> 16) as u16 | PENDING,
            None => (self.last_mail >> 16) as u16 & !PENDING,
        }
    }

    fn dsp_mail_low(&self) -> u16 {
        self.from_dsp.front().copied().unwrap_or(self.last_mail) as u16
    }

    #[inline]
    pub(super) fn cpu_visible_mail_high(&self) -> u16 {
        let high = self
            .fast
            .as_ref()
            .and_then(quantum::FastDsp::mailbox_latch)
            .map_or(self.to_high, |mail| mail[0]);
        (high & !PENDING) | if self.to_dsp.is_some() { PENDING } else { 0 }
    }

    #[inline]
    fn read_half(&self, offset: usize) -> Option<u16> {
        Some(match offset {
            0x00 => self.cpu_visible_mail_high(),
            0x02 => self
                .fast
                .as_ref()
                .and_then(quantum::FastDsp::mailbox_latch)
                .map_or(self.to_low, |mail| mail[1]),
            0x04 => self.dsp_mail_high(),
            0x06 if self.fast.is_some() && self.from_dsp.is_empty() => 0,
            0x06 => self.dsp_mail_low(),
            0x0a => {
                self.control
                    | if self.reset_until.is_some() { RESET } else { 0 }
                    | if self.aux_until.is_some() {
                        AUX_BUSY
                    } else {
                        0
                    }
                    | if self.load_until.is_some() {
                        LOADING
                    } else {
                        0
                    }
            }
            0x12 => self.aux_size,
            0x16 => self.aux_mode | 1,
            0x1a => self.aux_refresh,
            0x20 => (self.aux_regs.main >> 16) as u16,
            0x22 => self.aux_regs.main as u16,
            0x24 => (self.aux_regs.aux >> 16) as u16,
            0x26 => self.aux_regs.aux as u16,
            0x28 => (self.aux_regs.count >> 16) as u16,
            0x2a => self.aux_regs.count as u16,
            0x30 => (self.audio.address >> 16) as u16,
            0x32 => self.audio.address as u16,
            0x36 => self.audio.control,
            0x3a => self.audio.remaining,
            _ => return None,
        })
    }

    pub(super) fn observe_list_access(&mut self, offset: u32, width: u8, value: Option<u32>) {
        if self.native_list.is_some() {
            let end = offset + u32::from(width);
            let confirmed = width == 2 && matches!(offset, 0x30 | 0x32 | 0x36)
                || (0x20..=0x2b).contains(&offset) && end <= 0x2c
                || if offset >= 0x0a && end <= 0x0c {
                    match value {
                        None => true,
                        Some(data) => {
                            let shift = (0x0c - end) * 8;
                            let mask = (u16::MAX >> (16 - 8 * width)) << shift;
                            let bits = ((data as u16) << shift) & mask;
                            bits & (RESET | INTERRUPT_DSP | DSP_IRQ) == 0
                                && (self.control ^ bits) & mask & (HALT | SELECT) == 0
                        }
                    }
                } else {
                    false
                };
            self.uncovered_access |= !confirmed;
        }
    }
    pub fn write(
        &mut self,
        offset: u32,
        width: u8,
        word: u32,
        cx: &mut Context<'_>,
        rate: u32,
    ) -> bool {
        if let Some((phase, _)) = self.inbox
            && offset < 4
        {
            let ordered = match (offset, width) {
                (0, 2 | 4) => !self.mail_high_stored && self.to_dsp.is_none(),
                (2, 2) => self.mail_high_stored,
                _ => false,
            };
            let held = matches!(phase, hle::ax::inbox::Inbox::Task) && !self.from_dsp.is_empty();
            let dma_pending = matches!(phase, hle::ax::inbox::Inbox::Dma(..));
            if !ordered || held || dma_pending {
                self.reify_at(cx.time, cx.hz);
                self.handoff(
                    if dma_pending {
                        Fallback::MailDuringDma
                    } else if held {
                        Fallback::UndrainedCompletion
                    } else {
                        Fallback::MailHalfOrder
                    },
                    cx.time,
                    0,
                );
            }
            self.mail_high_stored = ordered && !held && !dma_pending && (offset, width) == (0, 2);
        }
        self.observe_list_access(offset, width, Some(word));
        if self.history.is_some() {
            let end = offset + u32::from(width);
            let control_change = if offset <= 0x0b && end > 0x0b {
                let low = (word >> (8 * (end - 0x0c))) as u16;
                low & (INTERRUPT_DSP | RESET) != 0 || (self.control ^ low) & HALT != 0
            } else {
                false
            };
            if control_change || self.native_list.is_some() && offset < 4 {
                self.reify_at(cx.time, cx.hz);
                self.handoff(Fallback::CpuInterface, cx.time, 0);
            }
        }
        if let Some(h) = &mut self.history {
            h.register(cx.time, offset, width, word);
        }
        let mut left = u32::from(width);
        let mut claimed = false;
        for (reg, shift, len) in spans(offset, width, 2) {
            left -= len;
            let mask = (u16::MAX >> (16 - len * 8)) << shift;
            let bits = (((word >> (left * 8)) as u16) << shift) & mask;
            if self.defer_write(reg * 2, mask, bits)
                || self.write_half(reg * 2, mask, bits, cx, rate)
            {
                self.clear_wait();
                claimed = true;
            }
        }
        claimed
    }

    fn write_half(
        &mut self,
        offset: usize,
        mask: u16,
        bits: u16,
        cx: &mut Context<'_>,
        rate: u32,
    ) -> bool {
        let update = |value: &mut u16| *value = (*value & !mask) | bits;
        let update_word = |value: &mut u32, shift| {
            super::merge(value, u32::from(mask) << shift, u32::from(bits) << shift);
        };
        match offset {
            0x00 => {
                self.invalidate_horizon();
                update(&mut self.to_high);
            }
            0x02 => {
                self.invalidate_horizon();
                update(&mut self.to_low);
                if mask & 0xff != 0 {
                    self.execution.cpu_mail_sent += 1;
                    self.to_dsp = Some((u32::from(self.to_high) << 16) | u32::from(self.to_low));
                    if self.history.is_some()
                        && self
                            .to_dsp
                            .is_some_and(|m| m >> 16 == 0xcdd1 && m != 0xcdd10003)
                    {
                        self.reify_at(cx.time, cx.hz);
                        self.handoff(Fallback::UnsupportedTask, cx.time, 0);
                    } else if let Some((state, anchor)) = self.inbox {
                        self.next_step = Some(state.take_at(anchor, cx.time));
                    }
                    self.schedule_program(cx);
                }
            }
            0x04 | 0x06 | 0x3a => {}
            0x0a => self.write_control(mask, bits, cx),
            0x12 => update(&mut self.aux_size),
            0x16 => update(&mut self.aux_mode),
            0x1a => update(&mut self.aux_refresh),
            0x20 => {
                update_word(&mut self.aux_regs.main, 16);
                self.aux_regs.main &= cx.main_address_mask();
            }
            0x22 => {
                update_word(&mut self.aux_regs.main, 0);
                self.aux_regs.main &= !31;
            }
            0x24 => update_word(&mut self.aux_regs.aux, 16),
            0x26 => {
                update_word(&mut self.aux_regs.aux, 0);
                self.aux_regs.aux &= !31;
            }
            0x28 => update_word(&mut self.aux_regs.count, 16),
            0x2a => {
                update_word(&mut self.aux_regs.count, 0);
                self.aux_regs.count &= !31;
                if mask & 0xff != 0 {
                    self.start_aux(cx);
                }
            }
            0x30 => {
                update_word(&mut self.audio.address, 16);
                self.audio.address &= cx.main_address_mask();
            }
            0x32 => {
                update_word(&mut self.audio.address, 0);
                self.audio.address &= !31;
            }
            0x36 => {
                let old = self.audio.control;
                update(&mut self.audio.control);
                if old & PLAY == 0 && self.audio.control & PLAY != 0 {
                    self.audio.rounding = 0;
                    self.reload_audio(cx, rate);
                }
            }
            _ => return false,
        }
        true
    }
}

impl AudioDma {
    fn begin_block(&mut self, cx: &mut Context<'_>, rate: u32) {
        let mut bytes = [0; 32];
        let len = cx
            .ram_tail(self.cursor)
            .map_or(0, <[u8]>::len)
            .min(bytes.len());
        if let Some(source) = cx.read_dma_ram(self.cursor, len) {
            bytes[..len].copy_from_slice(source);
        }
        let samples = std::array::from_fn(|pair| {
            std::array::from_fn(|channel| {
                let offset = pair * 4 + channel * 2;
                i16::from_be_bytes([bytes[offset], bytes[offset + 1]])
            })
        });
        cx.host.audio(AudioBlock {
            time: cx.time,
            rate,
            samples,
        });
        self.cursor = self.cursor.wrapping_add(32);
        let duration = (96_000 / u64::from(rate)) * 8 * u64::from(cx.hz);
        let rounded = duration + 95_999 - self.rounding;
        let cycles = rounded / 96_000;
        self.rounding = 95_999 - rounded % 96_000;
        self.boundary = Some(cx.time.saturating_add(cycles));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incoming_mailbox_preserves_order_without_consuming_on_high_reads() {
        let mut dsp = Dsp::default();
        dsp.from_dsp.extend([0x3456_789a, 0xfedc_ba98, 0x0123_4567]);
        assert_eq!(dsp.read(4, 2), (Some(0xb456), false));
        assert_eq!(dsp.read(4, 2), (Some(0xb456), false));
        assert_eq!(dsp.read(6, 1), (Some(0x78), false));
        assert_eq!(dsp.read(6, 2), (Some(0x789a), true));
        assert_eq!(dsp.read(4, 4), (Some(0xfedc_ba98), true));
        assert_eq!(dsp.read(4, 4), (Some(0x8123_4567), true));
        assert_eq!(dsp.read(4, 4), (Some(0x0123_4567), false));
    }
}
