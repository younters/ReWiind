use crate::{ExceptionRecord, Machine, ppc::Fault};
use serde::Serialize;
use std::collections::{BTreeMap, VecDeque};

#[cfg(feature = "desktop")]
#[derive(Serialize)]
pub(crate) struct PlayDisplay {
    pub cable_type: u16,
    pub progressive: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ipl_pgs: Option<Option<u8>>,
}

/// Host report fields present only for opt-in fast runs (spec 05 section 9).
#[cfg(feature = "desktop")]
#[derive(Serialize)]
pub(crate) struct FastReport<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    library_shortcuts: Option<crate::library::StatisticsReport<'a>>,
    fast: FastOptionsReport,
    audio_underruns: u64,
    #[serde(flatten)]
    idle: Option<crate::FastIdleStats>,
}

#[cfg(feature = "desktop")]
#[derive(Serialize)]
struct FastOptionsReport {
    enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    float: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    options_selected: Option<Vec<&'static str>>,
    #[serde(flatten)]
    options: crate::desktop::FastMode,
}

#[cfg(feature = "desktop")]
impl<'a> FastReport<'a> {
    pub(crate) fn new(
        options: crate::desktop::FastMode,
        audio_underruns: u64,
        idle: crate::FastIdleStats,
        library_shortcuts: Option<crate::library::StatisticsReport<'a>>,
    ) -> Option<Self> {
        (options.any() || cfg!(feature = "fast-float")).then_some(Self {
            fast: FastOptionsReport {
                enabled: true,
                float: (options.play || cfg!(feature = "fast-float"))
                    .then_some(cfg!(feature = "fast-float")),
                options_selected: options.play.then(|| options.resolved_names()),
                options,
            },
            library_shortcuts,
            audio_underruns,
            idle: options.idle.then_some(idle),
        })
    }
}

const SAMPLE_CYCLES: u64 = 65_536;

/// What a `--report` run collects. Everything here is read from state that execution
/// produces anyway, except the two sample sets (`sampling`): PCs sampled at fixed cycle
/// marks and the recent device-register reads. Those need execution to stop at every mark
/// and every hardware-register load to take the slow path, so they are collected only when
/// asked for (`--report-samples`, or `--learn-entries`). A plain report executes exactly
/// as a run without one.
#[derive(Default)]
pub(crate) struct Observations {
    sampling: bool,
    exception_counts: BTreeMap<u32, u64>,
    exceptions: Vec<ExceptionSample>,
    first_exceptions: BTreeMap<u32, ExceptionSample>,
    pcs: BTreeMap<u32, u64>,
    unclaimed: BTreeMap<u32, AccessCount>,
    device_reads: BTreeMap<u32, RegisterReads>,
    before_first_dsi: VecDeque<DeviceRead>,
    saw_dsi: bool,
    transport_summary: BTreeMap<TransportKey, TransportCount>,
    fs_failures: Vec<TransportFailure>,
    es_failures: Vec<TransportFailure>,
    network_requests: Vec<NetworkRequest>,
    unbound_sections: Vec<UnboundSection>,
}

const TRANSPORT_FAILURE_LIMIT: usize = 64;
const UNBOUND_SECTION_LIMIT: usize = 64;

/// A translated section that lost its binding because an `icbi` near it found that memory no
/// longer holds its code (spec 01 section 7), with some of the words that changed.
#[derive(Serialize)]
pub(crate) struct UnboundSection {
    pub cycle: u64,
    pub pc: u32,
    pub module: u32,
    pub section: u8,
    pub start: u32,
    pub words: Vec<ChangedWord>,
}

#[derive(Serialize)]
pub(crate) struct ChangedWord {
    pub address: u32,
    pub old: u32,
    pub new: u32,
}

pub(crate) struct TransportRequest {
    pub path: Option<String>,
    pub command: Option<u32>,
    pub request: Option<u32>,
    pub details: Option<TransportDetails>,
}

#[derive(Serialize)]
pub(crate) struct TransportDetails {
    pub request_cycle: u64,
    pub mode: Option<u32>,
    pub paths: Vec<String>,
    pub input_sizes: Vec<u32>,
    pub output_sizes: Vec<u32>,
    pub seek: Option<(i32, u32)>,
    pub fd: i32,
    pub back_chain: Vec<u32>,
    pub kind: ServiceKind,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ServiceKind {
    FileSystem,
    Es,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Serialize)]
struct TransportKey {
    path: Option<String>,
    command: Option<u32>,
    request: Option<u32>,
    result: i32,
}

#[derive(Serialize)]
struct NetworkRequest {
    #[serde(flatten)]
    key: TransportKey,
    cycle: u64,
    message: String,
}

#[derive(Serialize)]
struct TransportCount {
    count: u64,
    first_cycle: u64,
}

#[derive(Serialize)]
struct TransportFailure {
    #[serde(flatten)]
    key: TransportKey,
    #[serde(flatten)]
    details: TransportDetails,
    cycle: u64,
    message: String,
}

#[derive(Serialize)]
struct DeviceRead {
    address: u32,
    cycle: u64,
    pc: u32,
    value: u32,
}

struct RegisterReads {
    cycles: VecDeque<u64>,
    last_value: u32,
    last_pc: u32,
}

#[cfg(feature = "desktop")]
#[derive(Serialize)]
struct RegisterReadCount {
    address: u32,
    count: usize,
    last_value: u32,
    last_pc: u32,
}

#[derive(Clone, Serialize)]
struct ExceptionSample {
    cycle: u64,
    vector: u32,
    srr0: u32,
    srr1: u32,
    dar: u32,
    dsisr: u32,
    back_chain: Vec<u32>,
}

#[cfg(feature = "desktop")]
#[derive(Serialize)]
struct PcCount {
    pc: u32,
    count: u64,
}

#[derive(Serialize)]
struct AccessCount {
    count: u64,
    first_pc: u32,
}

impl Observations {
    #[cfg(test)]
    pub(crate) fn with_samples() -> Self {
        Self {
            sampling: true,
            ..Self::default()
        }
    }

    pub(crate) fn sampling(&self) -> bool {
        self.sampling
    }

    fn failures(&mut self, kind: ServiceKind) -> &mut Vec<TransportFailure> {
        match kind {
            ServiceKind::FileSystem => &mut self.fs_failures,
            ServiceKind::Es => &mut self.es_failures,
        }
    }

    pub fn wants_failure_details(&self, kind: ServiceKind) -> bool {
        (match kind {
            ServiceKind::FileSystem => self.fs_failures.len(),
            ServiceKind::Es => self.es_failures.len(),
        }) < TRANSPORT_FAILURE_LIMIT
    }

    pub fn record_transport(
        &mut self,
        call: TransportRequest,
        result: i32,
        cycle: u64,
        message: &str,
    ) {
        let key = TransportKey {
            path: call.path,
            command: call.command,
            request: call.request,
            result,
        };
        if key
            .path
            .as_deref()
            .is_some_and(|path| path.starts_with("/dev/net/"))
        {
            self.network_requests.push(NetworkRequest {
                key: key.clone(),
                cycle,
                message: message.to_owned(),
            });
        }
        if result < 0
            && let Some(details) = call.details
        {
            let failures = self.failures(details.kind);
            if failures.len() < TRANSPORT_FAILURE_LIMIT {
                failures.push(TransportFailure {
                    key: TransportKey {
                        path: key.path.clone(),
                        ..key
                    },
                    details,
                    cycle,
                    message: message.to_owned(),
                });
            }
        }
        let count = self.transport_summary.entry(key).or_insert(TransportCount {
            count: 0,
            first_cycle: cycle,
        });
        count.count += 1;
        count.first_cycle = count.first_cycle.min(cycle);
    }

    /// Every sampled PC with its count.
    pub(crate) fn sampled_pcs(&self) -> &BTreeMap<u32, u64> {
        &self.pcs
    }

    #[inline(always)]
    pub fn sample_pc(&mut self, pc: u32, before: u64, after: u64, core_hz: u32) {
        // Sample the instruction attempt spanning each multiple of SAMPLE_CYCLES.
        let samples = after.div_ceil(SAMPLE_CYCLES) - before.div_ceil(SAMPLE_CYCLES);
        if samples != 0 {
            self.sample_pc_slow(pc, before, samples, core_hz);
        }
    }

    #[cold]
    #[inline(never)]
    fn sample_pc_slow(&mut self, pc: u32, before: u64, samples: u64, core_hz: u32) {
        if !self.sampling {
            return;
        }
        *self.pcs.entry(pc).or_default() += samples;
        let cutoff = before.saturating_sub(u64::from(core_hz / 10));
        self.device_reads.retain(|_, reads| {
            reads
                .cycles
                .drain(..reads.cycles.partition_point(|&cycle| cycle < cutoff));
            !reads.cycles.is_empty()
        });
    }

    #[inline(always)]
    pub fn sample_segment(
        &mut self,
        pc: u32,
        before: u64,
        after: u64,
        cost: u32,
        core_hz: u32,
        instructions: u16,
    ) {
        if before.div_ceil(SAMPLE_CYCLES) == after.div_ceil(SAMPLE_CYCLES) {
            return;
        }
        self.sample_segment_slow(pc, before, after, cost, core_hz, instructions);
    }

    #[cold]
    #[inline(never)]
    fn sample_segment_slow(
        &mut self,
        pc: u32,
        before: u64,
        after: u64,
        cost: u32,
        core_hz: u32,
        instructions: u16,
    ) {
        if !self.sampling {
            return;
        }
        let mut sample = before.div_ceil(SAMPLE_CYCLES) * SAMPLE_CYCLES;
        let cost = u64::from(cost);
        while sample < after {
            let slot = (sample - before) / cost;
            let start = before + slot * cost;
            let end = start + cost;
            self.sample_pc(
                pc.wrapping_add((slot % u64::from(instructions)) as u32 * 4),
                start,
                end,
                core_hz,
            );
            let Some(next) = end.div_ceil(SAMPLE_CYCLES).checked_mul(SAMPLE_CYCLES) else {
                break;
            };
            sample = next;
        }
    }

    pub fn record_device_read(&mut self, address: u32, cycle: u64, pc: u32, value: u32) {
        if !self.sampling {
            return;
        }
        if !self.saw_dsi {
            if self.before_first_dsi.len() == 32 {
                self.before_first_dsi.pop_front();
            }
            self.before_first_dsi.push_back(DeviceRead {
                address,
                cycle,
                pc,
                value,
            });
        }
        let reads = self.device_reads.entry(address).or_insert(RegisterReads {
            cycles: VecDeque::new(),
            last_value: 0,
            last_pc: 0,
        });
        reads.cycles.push_back(cycle);
        reads.last_value = value;
        reads.last_pc = pc;
    }

    #[cfg(feature = "desktop")]
    fn recent_device_reads(&self, cycle: u64, core_hz: u32) -> Vec<RegisterReadCount> {
        let cutoff = cycle.saturating_sub(u64::from(core_hz / 10));
        let mut reads: Vec<_> = self
            .device_reads
            .iter()
            .filter_map(|(&address, reads)| {
                let count =
                    reads.cycles.len() - reads.cycles.partition_point(|&cycle| cycle < cutoff);
                (count != 0).then_some(RegisterReadCount {
                    address,
                    count,
                    last_value: reads.last_value,
                    last_pc: reads.last_pc,
                })
            })
            .collect();
        reads.sort_unstable_by_key(|entry| (std::cmp::Reverse(entry.count), entry.address));
        reads.truncate(32);
        reads
    }

    pub fn record_unbound(&mut self, section: UnboundSection) {
        if self.unbound_sections.len() < UNBOUND_SECTION_LIMIT {
            self.unbound_sections.push(section);
        }
    }

    pub fn record_unclaimed(&mut self, address: u32, pc: u32) {
        self.unclaimed
            .entry(address)
            .or_insert(AccessCount {
                count: 0,
                first_pc: pc,
            })
            .count += 1;
    }
}

impl Machine {
    pub(crate) fn observe_exception(&mut self, vector: u32, record: ExceptionRecord) {
        let Some(report) = &mut self.report else {
            return;
        };
        report.saw_dsi |= matches!(
            record.kind,
            Fault::Storage {
                instruction: false,
                ..
            }
        );
        let count = report.exception_counts.entry(vector).or_default();
        *count += 1;
        let first = *count == 1;
        let in_order = report.exceptions.len() < 16
            && !matches!(
                record.kind,
                Fault::External | Fault::Decrementer | Fault::SystemCall
            );
        if !first && !in_order {
            return;
        }
        let sample = ExceptionSample {
            cycle: record.time,
            vector,
            srr0: record.srr0,
            srr1: record.srr1,
            dar: self.cpu.spr[19],
            dsisr: self.cpu.spr[18],
            back_chain: self.stack_back_chain(16),
        };
        let report = self.report.as_mut().expect("report collection enabled");
        if in_order {
            report.exceptions.push(sample.clone());
        }
        if first {
            report.first_exceptions.insert(vector, sample);
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn enable_report(&mut self, samples: bool) {
        let report = self.report.get_or_insert_with(Observations::default);
        report.sampling |= samples;
    }

    /// Whether the run collects sampled PCs and recent device reads. This is the only report
    /// setting that changes how the machine executes.
    #[inline]
    pub(crate) fn report_samples(&self) -> bool {
        self.report.as_ref().is_some_and(Observations::sampling)
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn run_report<'a>(
        &'a self,
        transport: &'a std::collections::VecDeque<String>,
        frames: u64,
        termination_error: Option<&'a str>,
    ) -> impl Serialize + 'a {
        #[derive(Serialize)]
        struct TransportSummary<'a> {
            #[serde(flatten)]
            key: &'a TransportKey,
            #[serde(flatten)]
            count: &'a TransportCount,
        }

        type CardCommands<'a> = [Option<&'a [(u8, u64)]>; 2];

        #[derive(Serialize)]
        struct FloatReport<'a> {
            fast: u64,
            fast_ni: u64,
            #[serde(flatten)]
            exact: &'a crate::FloatCounts,
        }

        #[derive(Serialize)]
        struct Report<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            play_display: Option<&'a PlayDisplay>,
            #[serde(skip_serializing_if = "Option::is_none")]
            vi_non_interlaced_written: Option<bool>,
            #[serde(skip_serializing_if = "Option::is_none")]
            float_counts: Option<FloatReport<'a>>,
            #[serde(skip_serializing_if = "std::ops::Not::not")]
            fast_state: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            play_tiers: Option<&'static str>,
            cycles: u64,
            translated: u64,
            fallback: u64,
            fallback_by_reason: crate::FallbackCounts,
            pc: u32,
            lr: u32,
            sp: u32,
            msr: u32,
            back_chain: Vec<u32>,
            exception_counts: &'a BTreeMap<u32, u64>,
            exceptions: &'a [ExceptionSample],
            first_exceptions: &'a BTreeMap<u32, ExceptionSample>,
            samples_collected: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            pc_sample_interval: Option<u64>,
            #[serde(skip_serializing_if = "Option::is_none")]
            sampled_pcs: Option<Vec<PcCount>>,
            transport: &'a std::collections::VecDeque<String>,
            transport_summary: Vec<TransportSummary<'a>>,
            fs_failures: &'a [TransportFailure],
            es_failures: &'a [TransportFailure],
            #[serde(skip_serializing_if = "<[NetworkRequest]>::is_empty")]
            network_requests: &'a [NetworkRequest],
            #[serde(skip_serializing_if = "Option::is_none")]
            device_reads: Option<Vec<RegisterReadCount>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            device_reads_before_first_dsi: Option<Option<&'a VecDeque<DeviceRead>>>,
            dsp_program_mails: &'a [u32],
            unknown_extension_keys: [u64; 4],
            hci_commands: &'a [(u16, u64)],
            bluetooth: Option<&'a alchemii_wii::bluetooth::Traffic>,
            dsp_unknown_loader_commands: Option<&'a std::collections::BTreeSet<u32>>,
            dsp_unmapped_uploads: u64,
            dsp_unmapped_aux_transfers: u64,
            dsp_uploads: &'a [crate::hw::DspUpload],
            #[serde(skip_serializing_if = "Option::is_none")]
            dsp_audio_hle: Option<&'a crate::hw::DspAudioHlePlayback>,
            dsp_execution: Option<std::borrow::Cow<'a, crate::hw::DspExecution>>,
            unclaimed: &'a BTreeMap<u32, AccessCount>,
            unbound_sections: &'a [UnboundSection],
            fifo_bytes: u64,
            graphics: Option<crate::hw::GraphicsCounts>,
            #[serde(skip_serializing_if = "Option::is_none")]
            gx_coverage: Option<crate::hw::GxCoverageReport>,
            frames: u64,
            #[serde(skip_serializing_if = "Option::is_none")]
            card_commands: Option<CardCommands<'a>>,
            #[serde(skip_serializing_if = "Option::is_none")]
            termination_error: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            stm_stop: Option<(crate::wii::StmAction, u32)>,
            #[serde(skip_serializing_if = "Option::is_none")]
            launch_title: Option<String>,
        }

        let observations = self.report.as_ref().expect("report collection enabled");
        let mut sampled_pcs: Vec<_> = observations
            .pcs
            .iter()
            .map(|(&pc, &count)| PcCount { pc, count })
            .collect();
        sampled_pcs.sort_unstable_by_key(|entry| (std::cmp::Reverse(entry.count), entry.pc));
        sampled_pcs.truncate(32);
        let (loader_commands, invalid_uploads, invalid_transfers) =
            self.hardware.as_ref().map_or((None, 0, 0), |hw| {
                let (commands, uploads, aux) = hw.dsp_diagnostics();
                (Some(commands), uploads, aux)
            });
        Report {
            play_display: self.play_display.as_ref(),
            vi_non_interlaced_written: self.play_display.as_ref().map(|_| {
                self.hardware
                    .as_ref()
                    .is_some_and(|hw| hw.vi_non_interlaced_written())
            }),
            float_counts: cfg!(feature = "fast-float").then_some(FloatReport {
                fast: self.float_counts.fast.iter().sum(),
                fast_ni: self.float_counts.fast[1],
                exact: &self.float_counts,
            }),
            fast_state: self.fast_state,
            // Spec 05c §4: the tier policy of a Play v2 build.
            play_tiers: cfg!(feature = "play-v2").then(|| self.play_tiers.unwrap_or("full")),
            cycles: self.time,
            translated: self.translated,
            fallback: self.fallback,
            fallback_by_reason: self.fallback_counts(),
            pc: self.cpu.pc,
            lr: self.cpu.lr,
            sp: self.cpu.gpr[1],
            msr: self.cpu.msr,
            back_chain: self.report_back_chain(32),
            exception_counts: &observations.exception_counts,
            exceptions: &observations.exceptions,
            first_exceptions: &observations.first_exceptions,
            samples_collected: observations.sampling,
            pc_sample_interval: observations.sampling.then_some(SAMPLE_CYCLES),
            sampled_pcs: observations.sampling.then_some(sampled_pcs),
            transport,
            transport_summary: observations
                .transport_summary
                .iter()
                .map(|(key, count)| TransportSummary { key, count })
                .collect(),
            fs_failures: &observations.fs_failures,
            es_failures: &observations.es_failures,
            network_requests: &observations.network_requests,
            device_reads: observations
                .sampling
                .then(|| observations.recent_device_reads(self.time, self.config.core_hz)),
            device_reads_before_first_dsi: observations.sampling.then_some(
                observations
                    .saw_dsi
                    .then_some(&observations.before_first_dsi),
            ),
            dsp_program_mails: self
                .hardware
                .as_ref()
                .map_or(&[], |hw| hw.dsp_program_mails()),
            unknown_extension_keys: self.unknown_extension_keys(),
            hci_commands: self.hardware.as_ref().map_or(&[], |hw| hw.hci_commands()),
            bluetooth: self.hardware.as_ref().and_then(|hw| hw.bluetooth_traffic()),
            dsp_unknown_loader_commands: loader_commands,
            dsp_unmapped_uploads: invalid_uploads,
            dsp_unmapped_aux_transfers: invalid_transfers,
            dsp_uploads: self.hardware.as_ref().map_or(&[], |hw| hw.dsp_uploads()),
            dsp_audio_hle: self
                .hardware
                .as_ref()
                .and_then(|hw| hw.audio_hle_playback()),
            dsp_execution: self.hardware.as_ref().map(|hw| hw.dsp_execution(self.time)),
            unclaimed: &observations.unclaimed,
            unbound_sections: &observations.unbound_sections,
            fifo_bytes: self.fifo_bytes(),
            graphics: self.hardware.as_ref().map(|hw| {
                let mut graphics = hw.graphics_counts();
                graphics.gx_copy_resolves = self
                    .render_output
                    .as_ref()
                    .map_or(0, |out| out.gx_copy_resolves);
                graphics
            }),
            gx_coverage: self.hardware.as_ref().and_then(|hw| hw.gx_coverage()),
            frames,
            card_commands: self.memory_cards().and_then(|cards| {
                let counts =
                    std::array::from_fn(|i| cards[i].as_ref().map(alchemii_card::Card::counts));
                counts.iter().any(Option::is_some).then_some(counts)
            }),
            termination_error,
            launch_title: match self.stop {
                Some(crate::Stop::Launch(title)) => Some(format!("{title:016x}")),
                _ => None,
            },
            stm_stop: match self.stop {
                Some(crate::Stop::Stm(action, argument)) => Some((action, argument)),
                _ => None,
            },
        }
    }

    #[cfg(feature = "desktop")]
    pub(crate) fn resolve_report_stack(&mut self) {
        if self
            .render_output
            .as_ref()
            .is_some_and(|out| out.has_pending_copies())
        {
            // The borrowed report only inspects RAM to walk these stack frames.
            self.stack_back_chain(32);
        }
    }

    #[cfg(feature = "desktop")]
    fn report_back_chain(&self, limit: usize) -> Vec<u32> {
        stack_back_chain(self.cpu.gpr[1], limit, |address| {
            let physical = self.translate(address, false, false).ok()?.0;
            let bytes = self.ram_backing(physical, 4)?;
            Some(u32::from_be_bytes(
                bytes.try_into().expect("fixed-width slice"),
            ))
        })
    }

    fn stack_back_chain(&mut self, limit: usize) -> Vec<u32> {
        let sp = self.cpu.gpr[1];
        let read_word = |address: u32| {
            let (physical, _) = self.translate(address, false, false).ok()?;
            let bytes = self.ram(physical, 4)?;
            Some(u32::from_be_bytes(
                bytes.try_into().expect("fixed-width slice"),
            ))
        };
        stack_back_chain(sp, limit, read_word)
    }
}

pub(crate) fn stack_back_chain(
    mut frame: u32,
    limit: usize,
    mut read_word: impl FnMut(u32) -> Option<u32>,
) -> Vec<u32> {
    let mut chain = Vec::new();
    for _ in 0..limit {
        if frame == 0 || !frame.is_multiple_of(4) {
            break;
        }
        // SP+0 points to the caller's frame. The callee saves LR at caller SP+4.
        let Some(caller) = read_word(frame).filter(|&sp| sp > frame && sp.is_multiple_of(4)) else {
            break;
        };
        let Some(address) = caller.checked_add(4).and_then(&mut read_word) else {
            break;
        };
        chain.push(address);
        frame = caller;
    }
    chain
}

#[cfg(all(test, feature = "desktop"))]
mod tests {
    use super::*;

    /// A plain report must not change how the machine executes: the same guest cycles,
    /// final state, execution limits and region-load outcomes as a run without one. Only
    /// `--report-samples` changes them (hardware-register loads leave the inline path and
    /// slices end at each 65,536-cycle mark).
    #[test]
    fn a_plain_report_executes_like_a_run_without_one() {
        use crate::{
            Config, HardwareConfig, NullBus, Profile,
            hw::SilentHost,
            ppc::{MSR_DR, State},
        };

        struct Outcome {
            time: u64,
            translated: u64,
            fallback: u64,
            counter: u32,
            state: Vec<u8>,
            fast_limit: u64,
            back_limit: u64,
            region_aborts: u32,
        }
        // Loop forever: read a hardware register, count, branch back.
        const PROGRAM: [u32; 4] = [0x3cc0_cc00, 0xa0e6_100e, 0x3908_0001, 0x4bff_fff8];
        let run = |report: Option<bool>| {
            let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
            machine.attach_gamecube(HardwareConfig::default(), Vec::new(), None, SilentHost);
            if let Some(samples) = report {
                machine.enable_report(samples);
            }
            machine.write_spr(540, 0xcc00_0003).unwrap();
            machine.write_spr(541, 0x0c00_002a).unwrap();
            let bytes: Vec<u8> = PROGRAM.iter().flat_map(|word| word.to_be_bytes()).collect();
            machine.write_physical(0x3000, &bytes).unwrap();
            machine.cpu.pc = 0x3000;
            machine.cpu.msr = MSR_DR;
            // Run across several sample marks.
            machine.run(3 * SAMPLE_CYCLES + 1000);
            machine.refresh_limits(machine.time + 10 * SAMPLE_CYCLES);
            // The loads a compiled region would perform inline; None means the region aborts.
            let mut region_aborts = 0;
            for address in [0xcc00_0000, 0xcc00_100e] {
                for _ in 0..100 {
                    let inline = machine.fast_load::<2>(0, address);
                    let slow = machine.region_mmio_load(address, 2, machine.time);
                    region_aborts += u32::from(inline.is_none() && slow.is_none());
                }
            }
            Outcome {
                time: machine.time,
                translated: machine.translated,
                fallback: machine.fallback,
                counter: machine.cpu.gpr[8],
                state: machine.save_state().unwrap(),
                fast_limit: machine.fast_limit,
                back_limit: machine.back_limit,
                region_aborts,
            }
        };
        let without = run(None);
        let plain = run(Some(false));
        assert!(without.counter > 100 && without.time > 3 * SAMPLE_CYCLES);
        assert_eq!(without.region_aborts, 0);
        assert_eq!(plain.region_aborts, without.region_aborts);
        assert_eq!(plain.time, without.time);
        assert_eq!(plain.translated, without.translated);
        assert_eq!(plain.fallback, without.fallback);
        assert_eq!(plain.counter, without.counter);
        assert_eq!(plain.fast_limit, without.fast_limit);
        assert_eq!(plain.back_limit, without.back_limit);
        assert!(plain.state == without.state, "final machine state differs");

        // The opt-in is what changes execution, and still leaves the guest unchanged.
        let sampled = run(Some(true));
        assert_eq!(sampled.region_aborts, 200);
        assert!(sampled.back_limit <= (sampled.time.div_ceil(SAMPLE_CYCLES)) * SAMPLE_CYCLES);
        assert_eq!(sampled.time, without.time);
        assert_eq!(sampled.counter, without.counter);
        assert!(
            sampled.state == without.state,
            "sampling changed guest state"
        );
    }

    #[test]
    fn compiled_segment_matches_single_steps_and_respects_observation_boundaries() {
        use crate::{Config, Event, HardwareConfig, NullBus, Profile, hw::SilentHost};

        let config = Config {
            cycles_per_instruction: 7,
            ..Config::new(Profile::GameCube)
        };
        let new = || {
            let mut machine = Machine::new(config, NullBus);
            machine.attach_gamecube(HardwareConfig::default(), Vec::new(), None, SilentHost);
            machine.enable_report(true);
            machine.cpu.pc = 0x3000;
            machine.cpu.spr[22] = 1;
            machine.time = 65_531;
            machine.fraction = u128::from(config.bus_hz) * 2;
            machine
        };
        let mut reference = new();
        let mut bulk = new();
        let deadline = reference.time + 20 * 7;
        assert!(bulk.begin_compiled_segment(deadline, 3));
        bulk.cpu.gpr[3] += 6;
        assert!(bulk.end_compiled_segment(deadline, 3));
        for increment in [1, 2, 3] {
            assert!(reference.compiled_instruction(deadline, 0, |machine| {
                machine.cpu.gpr[3] += increment;
                machine.cpu.pc += 4;
                Ok(())
            }));
        }
        assert_eq!(bulk.save_state().unwrap(), reference.save_state().unwrap());
        let transport = VecDeque::new();
        assert_eq!(
            serde_json::to_value(bulk.run_report(&transport, 0, None)).unwrap(),
            serde_json::to_value(reference.run_report(&transport, 0, None)).unwrap(),
        );
        assert!(!bulk.begin_compiled_segment(bulk.time + 18, 3));
        bulk.stop_pc = Some(bulk.cpu.pc + 4);
        assert!(!bulk.begin_compiled_segment(deadline, 3));
        bulk.stop_pc = None;
        bulk.interval = 2047;
        assert!(!bulk.begin_compiled_segment(deadline, 3));
        bulk.interval = 0;
        bulk.hardware_due = bulk.time + 11;
        assert!(!bulk.begin_compiled_segment(deadline, 3));
        bulk.schedule(bulk.time + 12, Event::External(true));
        bulk.skip_idle(deadline, 1);
        assert_eq!(bulk.time, reference.time + 7);
    }

    #[test]
    fn failing_ram_access_commits_only_the_completed_segment_prefix() {
        use crate::{
            Config, NullBus, Profile,
            ppc::{Access, MSR_DR, State},
        };

        let new = || {
            let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
            machine.cpu.pc = 0x8000_3000;
            machine.cpu.msr = MSR_DR;
            machine.cpu.gpr[4] = 0x4000_0000;
            machine.map_boot_memory();
            machine
        };
        let mut batch = new();
        assert!(batch.begin_compiled_segment(100, 3));
        batch.cpu.gpr[3] = 42;
        let address = batch.cpu.gpr[4] + 4;
        assert!(batch.compiled_ram_load::<4>(address).is_none());
        assert!(batch.end_compiled_segment(100, 1));
        let load_update = 0x84a4_0004;
        assert!(!batch.compiled_instruction(100, load_update, |machine| {
            machine.cpu.gpr[5] = machine.compiled_load::<4>(address)? as u32;
            machine.cpu.gpr[4] = address;
            machine.cpu.pc += 4;
            Ok(())
        }));

        let mut reference = new();
        assert!(reference.compiled_instruction(100, 0x3860_002a, |machine| {
            machine.cpu.gpr[3] = 42;
            machine.cpu.pc += 4;
            Ok(())
        }));
        assert!(
            !reference.compiled_instruction(100, load_update, |machine| {
                machine.load(Access { address, width: 4 })?;
                unreachable!()
            })
        );
        assert_eq!(batch.cpu, reference.cpu);
        assert_eq!(batch.last_exception, reference.last_exception);
        assert_eq!(batch.last_exception.unwrap().srr0, 0x8000_3004);
        assert_eq!(batch.cpu.gpr[4], 0x4000_0000);
        assert_eq!(batch.time, 2);
    }

    #[test]
    fn exact_idle_skip_preserves_guest_registers_clock_and_samples() {
        use crate::{Config, Event, HardwareConfig, NullBus, Profile, hw::SilentHost};

        let new = || {
            let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
            machine.attach_gamecube(HardwareConfig::default(), Vec::new(), None, SilentHost);
            machine.enable_report(true);
            machine.cpu.pc = 0x1000;
            machine.schedule(70_001, Event::External(true));
            machine
        };
        let mut reference = new();
        let deadline = 90_000;
        for _ in 0..70_000 {
            assert!(reference.compiled_jump(deadline, 0x4800_0000, 0x1000, |_| Ok(())));
        }
        let mut idle = new();
        idle.skip_idle(deadline, 1);
        assert_eq!(idle.idle_skipped(), 70_000);
        assert_eq!(idle.time, 70_000);
        assert_eq!(idle.save_state().unwrap(), reference.save_state().unwrap());
        let transport = VecDeque::new();
        assert_eq!(
            serde_json::to_value(idle.run_report(&transport, 0, None)).unwrap(),
            serde_json::to_value(reference.run_report(&transport, 0, None)).unwrap(),
        );
        assert!(idle.compiled_jump(deadline, 0x4800_0000, 0x1000, |_| Ok(())));
        assert!(idle.external);
    }

    #[test]
    fn exact_leaf_skips_leave_report_samples_to_ordinary_execution() {
        use crate::{Config, NullBus, Profile};

        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.enable_report(true);
        machine.time = 65_500;
        machine.refresh_execution_limits(70_000);
        assert_eq!(machine.back_limit, 65_536);
        assert!(machine.skip_idle_leaf(70_000, 4, 7, 0x8000_3000));
        assert_eq!(machine.time, 65_532);
        assert_eq!(machine.cpu.pc, 0x8000_3000);
        assert_eq!(machine.idle_skipped(), 28);
        assert!(!machine.skip_idle_leaf(70_000, 0, 7, 0x8000_3000));
        machine.measure_fallback(true, false, false);
        assert!(!machine.skip_idle_leaf(70_000, 0, 2, 0x8000_3000));
    }

    #[test]
    fn first_sample_includes_each_interrupt_and_limits_the_back_chain() {
        let mut machine = Machine::new(crate::Config::new(crate::Profile::Wii), crate::NullBus);
        machine.enable_report(true);
        let base = 0x1000;
        machine.cpu.gpr[1] = base;
        for index in 0..20u32 {
            let sp = base + index * 16;
            machine
                .write_physical(sp, &(sp + 16).to_be_bytes())
                .unwrap();
            machine
                .write_physical(sp + 20, &index.to_be_bytes())
                .unwrap();
        }
        for (vector, kind) in [
            (0x500, Fault::External),
            (0x900, Fault::Decrementer),
            (0xc00, Fault::SystemCall),
        ] {
            for time in [10, 20] {
                machine.observe_exception(
                    vector,
                    ExceptionRecord {
                        kind,
                        time,
                        srr0: 0x100,
                        srr1: 0,
                    },
                );
            }
        }
        let report = machine.report.as_ref().unwrap();
        assert!(report.exceptions.is_empty());
        assert_eq!(report.first_exceptions.len(), 3);
        for (&vector, sample) in &report.first_exceptions {
            assert_eq!(report.exception_counts[&vector], 2);
            assert_eq!(sample.cycle, 10);
            assert_eq!(sample.back_chain, (0..16).collect::<Vec<_>>());
        }
    }

    #[test]
    fn first_data_storage_exception_freezes_last_32_device_reads() {
        let mut machine = Machine::new(crate::Config::new(crate::Profile::Wii), crate::NullBus);
        machine.enable_report(true);
        for cycle in 0..40 {
            machine.report.as_mut().unwrap().record_device_read(
                0x0c00_5000,
                cycle,
                0x100,
                cycle as u32,
            );
        }
        for (vector, time) in [(0xfff0_0300, 40), (0x300, 42)] {
            machine.observe_exception(
                vector,
                ExceptionRecord {
                    kind: Fault::Storage {
                        address: 0,
                        cause: 0,
                        instruction: false,
                    },
                    time,
                    srr0: 0x100,
                    srr1: 0,
                },
            );
            machine
                .report
                .as_mut()
                .unwrap()
                .record_device_read(0x0c00_5004, time + 1, 0x104, 99);
        }
        let report = machine.report.as_ref().unwrap();
        assert_eq!(
            report
                .before_first_dsi
                .iter()
                .map(|read| read.value)
                .collect::<Vec<_>>(),
            (8..40).collect::<Vec<_>>()
        );
    }

    #[test]
    fn recent_device_reads_expire_at_the_cycle_boundary_and_keep_top_32() {
        let mut report = Observations::with_samples();
        let base = 0x0c00_5000;
        report.record_device_read(base, 99, 0x100, 0x1000);
        report.record_device_read(base, 100, 0x104, 0x1001);
        report.record_device_read(base, 101, 0x108, 0x1002);
        report.record_device_read(base + 1, 99, 0x100, 0x1000);
        for offset in (2..40).rev() {
            report.record_device_read(base + offset, 150, 0x110, offset);
        }
        let reads = report.recent_device_reads(200, 1000);
        assert_eq!(reads.len(), 32);
        assert_eq!((reads[0].address, reads[0].count), (base, 2));
        assert_eq!((reads[0].last_pc, reads[0].last_value), (0x108, 0x1002));
        assert_eq!(reads[1].address, base + 2);
        assert_eq!(reads[31].address, base + 32);
        assert!(report.recent_device_reads(251, 1000).is_empty());
    }
}
