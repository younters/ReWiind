//! Selection and playback accounting for the qualified early AX list renderer.

pub(super) mod ax;
mod jaudio;
mod recognize;
pub(super) use jaudio::Action as JAudioAction;

use super::DspUpload;
use crate::Profile;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AudioProgram {
    MarioKartDoubleDash,
    LuigisMansion,
    EarlyAx,
    LaterAx,
    WiiAx(ax::wii::Abi),
}

impl AudioProgram {
    fn identify(
        console: Profile,
        length: u32,
        sha256: &str,
        destination: u32,
        start: u32,
    ) -> Option<Self> {
        if console != Profile::GameCube || destination != 0 {
            return None;
        }
        match (length, sha256, start) {
            (7456, "4d929790d1dc04648bdfb1848876e515dd2cbe6921ee48c34298f1021629935b", 0) => {
                Some(Self::MarioKartDoubleDash)
            }
            (6112, "822241f28924bad24005761c652f4f26496cb45e151c5f9d675c9d218fbbcc34", 0) => {
                Some(Self::LuigisMansion)
            }
            (6624, "be04d4ee80c858c79a5a140379095f13e86ae3a3a575a0a08683b1dcda4d1c77", 0x10) => {
                Some(Self::EarlyAx)
            }
            (7872, "ccfb81d9afa40688deff1a70e5da4bba1038a23713b4813a22ad900689a79e22", 0x10) => {
                Some(Self::LaterAx)
            }
            _ => None,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Interpreted,
    Native,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fallback {
    DelayBeforeList,
    DelayDuringList,
    UnsupportedRom,
    SilentDsp,
    AuxiliaryTransfer,
    MailDuringDma,
    UndrainedCompletion,
    MailHalfOrder,
    CpuInterface,
    UnsupportedTask,
    DspInterface,
    UncoveredTiming,
    CommandLayout,
    UnknownMail,
    UnsupportedTransfer,
    BadPointer,
    SeedCount,
    CyclicVoiceChain,
    MeleeVoiceOperands,
    AliasedDelayBuffer,
    VoiceOperands,
    VoiceTiming,
    ListLength,
}

impl Fallback {
    fn report(self) -> (&'static str, Option<&'static str>) {
        match self {
            Self::DelayBeforeList => ("initial time delay", Some("before_list")),
            Self::DelayDuringList => ("initial time delay", Some("during_list")),
            Self::UnsupportedRom => ("unsupported_rom", None),
            Self::SilentDsp => ("silent DSP", None),
            Self::AuxiliaryTransfer => ("auxiliary transfer during list", None),
            Self::MailDuringDma => ("mail during list DMA", None),
            Self::UndrainedCompletion => ("undrained completion", None),
            Self::MailHalfOrder => ("mail half order", None),
            Self::CpuInterface => ("CPU interface during native work", None),
            Self::UnsupportedTask => ("unsupported task", None),
            Self::DspInterface => ("DSP interface during list", None),
            Self::UncoveredTiming => ("uncovered timing during list", None),
            Self::CommandLayout => ("command layout", None),
            Self::UnknownMail => ("unknown mail", None),
            Self::UnsupportedTransfer => ("unsupported transfer", None),
            Self::BadPointer => ("bad pointer", None),
            Self::SeedCount => ("seed count", None),
            Self::CyclicVoiceChain => ("cyclic voice chain", None),
            Self::MeleeVoiceOperands => ("Melee voice operands", None),
            Self::AliasedDelayBuffer => ("aliased delay buffer", None),
            Self::VoiceOperands => ("voice operands", None),
            Self::VoiceTiming => ("voice timing", None),
            Self::ListLength => ("list length", None),
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
pub(super) struct Selection {
    profile: Option<AudioProgram>,
    mode: Mode,
    fallback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fallback_phase: Option<String>,
    fallback_cycle: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    native_blocks: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    voices_rendered_without_delay: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    play: Option<PlayReport>,
}

impl Selection {
    #[cfg(test)]
    pub(super) fn enable_play(
        &mut self,
        upload: &DspUpload,
        console: Profile,
        bytes: &[u8],
        cycle: u64,
    ) -> Option<PlayProgram> {
        self.enable_play_entry(upload, console, bytes, false, None, cycle)
            .map(|entry| entry.0)
    }

    pub(super) fn enable_play_entry(
        &mut self,
        upload: &DspUpload,
        console: Profile,
        bytes: &[u8],
        has_data: bool,
        retained: Option<(AudioProgram, u32)>,
        cycle: u64,
    ) -> Option<(PlayProgram, bool)> {
        let mut report = PlayReport::default();
        let mut wii_rejection = None;
        let mut observe = |start| match console {
            Profile::GameCube => recognize::ax(bytes, upload.destination, start)
                .or_else(|| recognize::jaudio(bytes, upload.destination, start)),
            Profile::Wii => match recognize::wii_ax(bytes, upload.destination, start) {
                Ok(abi) => Some(AudioProgram::WiiAx(abi)),
                Err(reason) => {
                    wii_rejection.get_or_insert(reason);
                    None
                }
            },
        };
        let identified = retained
            .map(|(family, entry)| (family, "retained_instruction_image", entry))
            .or_else(|| {
                self.profile
                    .map(|family| (family, "known_hash", upload.start))
            })
            .or_else(|| {
                if has_data {
                    for entry in [0, 0x10] {
                        if entry != upload.start
                            && let Some(family) = AudioProgram::identify(
                                console,
                                upload.length,
                                &upload.sha256,
                                upload.destination,
                                entry,
                            )
                        {
                            return Some((family, "known_hash", entry));
                        }
                    }
                }
                if let Some(family) = observe(upload.start) {
                    return Some((family, "observation", upload.start));
                }
                if has_data {
                    for entry in [upload.destination, upload.destination.saturating_add(0x10)] {
                        if entry != upload.start
                            && let Some(family) = observe(entry)
                        {
                            return Some((family, "observation", entry));
                        }
                    }
                }
                None
            });
        let program = identified.map(|(family, method, entry)| {
            self.profile = Some(family);
            report.family = Some(
                match family {
                    AudioProgram::EarlyAx => "early_ax",
                    AudioProgram::LaterAx => "later_ax",
                    AudioProgram::WiiAx(_) => "wii_ax",
                    AudioProgram::LuigisMansion => "jac",
                    AudioProgram::MarioKartDoubleDash => "later_jaudio",
                }
                .into(),
            );
            report.recognition = Some(method.into());
            report.native_since_cycle = Some(cycle);
            report.ordinary_entry = Some(entry);
            self.activate();
            (PlayProgram::new(family), has_data && entry != upload.start)
        });
        if program.is_none()
            && let Some(reason) = wii_rejection
        {
            self.fallback_reason = Some("unrecognized_upload".into());
            report
                .mismatches
                .insert(format!("Wii AX shadow: {reason}"), cycle);
        }
        self.play = Some(report);
        program
    }

    pub(super) fn play_identity(&self) -> Option<(AudioProgram, u32)> {
        Some((self.profile?, self.play.as_ref()?.ordinary_entry?))
    }

    pub(super) fn skip_play(&mut self, reason: String, cycle: u64) {
        if let Some(report) = &mut self.play {
            let mismatch = [
                "unmapped",
                "unaligned",
                "unexpected",
                "invalid",
                "outside",
                "cyclic",
                "truncated",
                "missing",
                "unknown layout",
                "voice source or converter",
            ]
            .into_iter()
            .any(|marker| reason.contains(marker));
            if mismatch {
                report.mismatches.entry(reason).or_insert(cycle);
            } else {
                report.skipped.entry(reason).or_insert(cycle);
            }
        }
    }

    pub(super) fn end_play(&mut self, cycle: u64, reason: &str) {
        if let Some(report) = &mut self.play
            && report.native_since_cycle.is_some()
        {
            report.ended = Some((cycle, reason.into()));
        }
    }

    pub(super) fn complete_play(&mut self, latency: u64, hz: u32, frame: bool) {
        if frame {
            self.complete_block();
        }
        if let Some(report) = &mut self.play {
            report.max_completion_cycles = report.max_completion_cycles.max(latency);
            report.max_completion_us = report
                .max_completion_us
                .max(latency.saturating_mul(1_000_000).div_ceil(u64::from(hz)));
        }
    }

    pub(super) fn is_early_ax(&self) -> bool {
        self.profile == Some(AudioProgram::EarlyAx)
    }

    pub(super) fn activate(&mut self) {
        self.mode = Mode::Native;
        self.fallback_reason = None;
        self.fallback_cycle = None;
        self.fallback_phase = None;
    }
    pub(super) fn pause_native(&mut self) {
        self.mode = Mode::Interpreted;
    }

    pub(super) fn native(&self) -> bool {
        matches!(self.mode, Mode::Native)
    }
    pub(super) fn fallback(&mut self, reason: Fallback, cycle: u64, voices: u64) {
        self.mode = Mode::Interpreted;
        let (reason, phase) = reason.report();
        self.fallback_reason = Some(reason.into());
        self.fallback_phase = phase.map(String::from);
        self.fallback_cycle = Some(cycle);
        if self.is_early_ax() {
            *self.voices_rendered_without_delay.get_or_insert(0) += voices;
        }
    }
    pub(super) fn complete_block(&mut self) {
        *self.native_blocks.get_or_insert(0) += 1;
    }
    pub(super) fn at_upload(upload: &DspUpload, console: Profile, cycle: u64) -> Self {
        let profile = AudioProgram::identify(
            console,
            upload.length,
            &upload.sha256,
            upload.destination,
            upload.start,
        );
        let fallback_reason = match (console, profile) {
            (Profile::GameCube, Some(AudioProgram::EarlyAx)) => None,
            (Profile::GameCube, Some(_)) => Some("profile_unverified"),
            (Profile::GameCube, None) => Some("unrecognized_upload"),
            _ => Some("unsupported_console"),
        };
        Self {
            profile,
            mode: Mode::Interpreted,
            fallback_reason: fallback_reason.map(String::from),
            fallback_phase: None,
            fallback_cycle: fallback_reason.map(|_| cycle),
            native_blocks: profile.map(|_| 0),
            voices_rendered_without_delay: (profile == Some(AudioProgram::EarlyAx)).then_some(0),
            play: None,
        }
    }
}

#[derive(Debug, Default, Deserialize, Serialize)]
struct PlayReport {
    family: Option<String>,
    recognition: Option<String>,
    native_since_cycle: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ordinary_entry: Option<u32>,
    ended: Option<(u64, String)>,
    skipped: std::collections::BTreeMap<String, u64>,
    mismatches: std::collections::BTreeMap<String, u64>,
    max_completion_cycles: u64,
    max_completion_us: u64,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) enum PlayProgram {
    Ax {
        later: bool,
        state: ax::play::Ax,
    },
    WiiAx {
        abi: ax::wii::Abi,
        state: ax::wii::WiiAx,
    },
    JAudio {
        counted: bool,
        state: Box<jaudio::JAudio>,
    },
}

impl PlayProgram {
    pub(super) fn marker(&self) -> [u8; 4] {
        *match self {
            Self::Ax { later: false, .. } => b"AXE1",
            Self::Ax { later: true, .. } => b"AXL1",
            Self::WiiAx { .. } => b"AXW1",
            Self::JAudio { counted: false, .. } => b"JAC1",
            Self::JAudio { counted: true, .. } => b"JAL1",
        }
    }

    pub(super) fn valid_image(&self) -> bool {
        match self {
            Self::Ax { state, .. } => state.size.is_none(),
            Self::WiiAx { abi, state } => abi.valid() && state.size.is_none(),
            Self::JAudio { counted, state } => state.valid_image(*counted),
        }
    }

    pub(super) fn accepts_task_mail(&self) -> bool {
        !matches!(self, Self::JAudio { counted: false, .. })
    }

    pub(super) fn at_request_boundary(&self) -> bool {
        match self {
            Self::Ax { state, .. } => state.size.is_none(),
            Self::WiiAx { state, .. } => state.size.is_none(),
            Self::JAudio { state, .. } => state.at_request_boundary(),
        }
    }

    pub(super) fn new(program: AudioProgram) -> Self {
        match program {
            AudioProgram::EarlyAx | AudioProgram::LaterAx => Self::Ax {
                later: program == AudioProgram::LaterAx,
                state: Default::default(),
            },
            AudioProgram::WiiAx(abi) => Self::WiiAx {
                abi,
                state: Default::default(),
            },
            AudioProgram::LuigisMansion | AudioProgram::MarioKartDoubleDash => {
                let counted = program == AudioProgram::MarioKartDoubleDash;
                Self::JAudio {
                    counted,
                    state: Box::new(jaudio::JAudio::new(counted)),
                }
            }
        }
    }
}

/// Playback counts at the AI DMA boundary, in stereo pairs at the guest rate.
#[derive(Default, Deserialize, Serialize)]
pub(crate) struct Playback {
    native_frames: u64,
    interpreted_frames: u64,
}

impl Playback {
    pub(super) fn native_block(&mut self) {
        self.native_frames += 8;
    }
    pub(super) fn interpreted_block(&mut self) {
        self.interpreted_frames += 8;
    }
}

#[cfg(test)]
mod tests;
