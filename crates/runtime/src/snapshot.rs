use crate::{
    Config, Event, ExceptionRecord, HandlerEntry, Machine, Stop,
    hw::{self, Chipset, DEADLINES},
    ppc::Cpu,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The machine-state version, raised only when the layout changes incompatibly.
pub(crate) const VERSION: u8 = 8;
const MAGIC: &[u8; 8] = &[b'P', b'P', b'S', b'T', b'A', b'T', b'E', VERSION];

fn default_true() -> bool {
    true
}

#[derive(Deserialize, Serialize)]
pub(crate) struct CodeVisibility {
    /// Bound sections by table index, valid for a build with the same `table`.
    pub bindings: Vec<(u32, usize)>,
    pub misses: Vec<(u32, u32)>,
    #[serde(default = "default_true")]
    pub code_invalidated: bool,
    /// Fingerprint of the saving build's translated table; none in older states, which
    /// are taken as the same table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<u64>,
    /// The same bindings by section identity, for another build (spec 06e section 2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<BoundSection>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct BoundSection {
    pub start: u32,
    pub module: u32,
    pub section: u8,
    pub address: Option<u32>,
    pub original: u64,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct PlayRun {
    pub play: bool,
    pub options: Vec<String>,
}

#[derive(Deserialize, Serialize)]
struct State<H> {
    config: Config,
    cpu: Cpu,
    time: u64,
    translated: u64,
    fallback: u64,
    diagnostics: Vec<String>,
    unclaimed: Vec<u32>,
    last_exception: Option<ExceptionRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handler_entry: Option<HandlerEntry>,
    reservation: Option<u32>,
    #[serde(default, skip_serializing)]
    instructions: BTreeMap<u32, [u8; 32]>,
    code: CodeVisibility,
    started: bool,
    visibility: u64,
    fraction: u128,
    tb: u64,
    decrementer_pending: bool,
    external: bool,
    resets: bool,
    events: Vec<((u64, u64), Event)>,
    next_event_id: u64,
    hardware_events: Vec<Option<(u64, u64)>>,
    interval: u16,
    hardware: H,
    force_fallback: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fast_dsp_boundary: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    fast_state: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    fast_float: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    play_run: Option<PlayRun>,
    stop: Option<Stop>,
    #[serde(default)]
    apart: Apart,
}

/// What follows the memory as plain bytes, in this order (spec 06e section 2).
#[derive(Default, Deserialize, Serialize)]
struct Apart {
    /// Instruction-cache lines.
    lines: usize,
    /// Bytes of each memory card image.
    cards: [usize; 2],
    /// The storage area's files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage: Option<hw::Saved>,
}

/// An instruction-cache line: its address and its bytes.
const LINE: usize = 4 + 32;
const PAGE: usize = 4096;

/// How many bytes the map of `regions` takes: a bit for each page, set for one that is not all
/// zeros. The map comes first, then those pages.
fn map_size(regions: impl IntoIterator<Item = usize>) -> usize {
    regions
        .into_iter()
        .map(|size| size.div_ceil(PAGE))
        .sum::<usize>()
        .div_ceil(8)
}

fn is_zero(page: &[u8]) -> bool {
    let (words, rest) = page.as_chunks::<16>();
    words.iter().all(|word| u128::from_ne_bytes(*word) == 0) && rest.iter().all(|byte| *byte == 0)
}

fn pack_memory(regions: &[&[u8]], bytes: &mut Vec<u8>) {
    let map = bytes.len();
    bytes.resize(map + map_size(regions.iter().map(|region| region.len())), 0);
    let pages = regions.iter().flat_map(|region| region.chunks(PAGE));
    for (index, page) in pages.enumerate() {
        if !is_zero(page) {
            bytes[map + index / 8] |= 1 << (index % 8);
            bytes.extend_from_slice(page);
        }
    }
}

/// One region of a state's memory: whole in old ones, else as [`pack_memory`] has it.
#[derive(Clone, Copy, Default)]
struct Memory<'a> {
    map: Option<&'a [u8]>,
    /// The region's first page in the map.
    first: usize,
    bytes: &'a [u8],
}

impl<'a> Memory<'a> {
    /// Splits the regions of `sizes` from what follows them.
    fn split(bytes: &'a [u8], sizes: [usize; 4], whole: bool) -> Option<([Self; 4], &'a [u8])> {
        let (map, mut rest) = if whole {
            (None, bytes)
        } else {
            let (map, rest) = bytes.split_at_checked(map_size(sizes))?;
            (Some(map), rest)
        };
        let mut regions = [Self::default(); 4];
        let mut first = 0;
        for (region, size) in regions.iter_mut().zip(sizes) {
            region.map = map;
            region.first = first;
            let stored = (0..size)
                .step_by(PAGE)
                .enumerate()
                .filter(|(page, _)| region.has(*page))
                .map(|(_, start)| (size - start).min(PAGE))
                .sum();
            (region.bytes, rest) = rest.split_at_checked(stored)?;
            first += size.div_ceil(PAGE);
        }
        Some((regions, rest))
    }

    fn has(&self, page: usize) -> bool {
        let index = self.first + page;
        self.map
            .is_none_or(|map| map[index / 8] & (1 << (index % 8)) != 0)
    }

    fn read(&self, region: &mut [u8]) {
        let mut bytes = self.bytes;
        for (index, page) in region.chunks_mut(PAGE).enumerate() {
            if self.has(index) {
                let (stored, rest) = bytes.split_at(page.len());
                page.copy_from_slice(stored);
                bytes = rest;
            } else {
                page.fill(0);
            }
        }
    }
}

fn take<'a>(bytes: &mut &'a [u8], size: usize) -> Result<&'a [u8], String> {
    let (head, rest) = bytes
        .split_at_checked(size)
        .ok_or("invalid save state length")?;
    *bytes = rest;
    Ok(head)
}

impl Machine {
    /// Saves guest state, including pending hardware events and instruction-cache visibility.
    /// The shell retains its input source, disc and output history. Custom phase-1 buses
    /// are outside this format. In fast DSP mode, an in-flight quantum is published
    /// before serialization. Subsequent execution starts a fresh quantum.
    ///
    /// Of the Wii storage area it has only the running title's own data and what is open
    /// (spec 06e section 6); what the guest wrote but did not store yet goes to the host with the
    /// next [`Self::wii_storage_changes`].
    pub fn save_state(&mut self) -> Result<Vec<u8>, String> {
        self.drain_fast_dsp(false)?;
        self.resolve_all_copies();
        if self
            .render_output
            .as_ref()
            .is_some_and(|out| out.has_pending_copies())
        {
            return Err("could not read back pending EFB copies while saving".into());
        }
        self.disarm_inline_gather();
        let hardware = self
            .hardware
            .as_mut()
            .ok_or("no console hardware to save")?;
        hardware.rollback_dsp_trial();
        hardware.reify_snapshot(self.time, self.config.core_hz);
        let (storage, cards) = hardware.save_apart(&self.ipc_services);
        let cards = cards.map(<[u8]>::to_vec);
        let hardware = &*hardware;
        let mut unclaimed: Vec<_> = self.unclaimed.iter().copied().collect();
        unclaimed.sort_unstable();
        let state = State {
            config: self.config,
            cpu: self.cpu.clone(),
            time: self.time,
            translated: self.translated,
            fallback: self.fallback,
            diagnostics: self.diagnostics.clone(),
            unclaimed,
            last_exception: self.last_exception,
            handler_entry: self.handler_entry,
            reservation: self.reservation,
            instructions: BTreeMap::new(),
            code: self.code.visibility(),
            started: self.started,
            visibility: self.visibility,
            fraction: self.fraction,
            tb: self.tb,
            decrementer_pending: self.decrementer_pending,
            external: self.external,
            resets: self.resets,
            events: self
                .events
                .iter()
                .map(|(&key, &event)| (key, event))
                .collect(),
            next_event_id: self.next_event_id,
            hardware_events: self.hardware_events.to_vec(),
            interval: self.interval,
            hardware,
            force_fallback: self.force_fallback,
            fast_state: self.fast_state
                || self.fast_options
                || self.fast_idle
                || self.dsp_dirty.is_some(),
            fast_float: cfg!(feature = "fast-float"),
            fast_dsp_boundary: hardware.last_fast_dsp_boundary(),
            play_run: self.play_run.clone(),
            stop: self.stop.clone(),
            apart: Apart {
                lines: self.instructions.len(),
                cards: [cards[0].len(), cards[1].len()],
                storage,
            },
        };
        let metadata = serde_json::to_vec(&state).map_err(|error| error.to_string())?;
        let size = u32::try_from(metadata.len()).map_err(|_| "save metadata too large")?;
        let mut bytes = Vec::with_capacity(12 + metadata.len() + self.mem1.len() + self.mem2.len());
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(&size.to_be_bytes());
        bytes.extend_from_slice(&metadata);
        pack_memory(
            &[
                &self.mem1,
                &self.mem2,
                self.locked.as_slice(),
                hardware.auxiliary_ram(),
            ],
            &mut bytes,
        );
        let mut lines: Vec<_> = self.instructions.iter().collect();
        lines.sort_unstable();
        for (address, line) in lines {
            bytes.extend_from_slice(&address.to_be_bytes());
            bytes.extend_from_slice(line);
        }
        for card in &cards {
            bytes.extend_from_slice(card);
        }
        if let Some(storage) = &state.apart.storage {
            bytes.extend_from_slice(&storage.bytes);
        }
        Ok(bytes)
    }

    /// Restores into a machine configured with the same CPU, translated table, disc and host.
    /// The running title's own data in the Wii storage area goes back to what it was; all other
    /// files stay as this machine has them (spec 06e section 6).
    pub fn restore_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.restore(bytes, true)
    }

    /// As [`Self::restore_state`], with the title's own data as it is now too.
    pub fn resume_state(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.restore(bytes, false)
    }

    fn restore(&mut self, bytes: &[u8], own_too: bool) -> Result<(), String> {
        let (event_count, aux_size) = match bytes.get(..8) {
            Some(b"PPSTATE\x01") => (5, 0),
            Some(b"PPSTATE\x02") => (8, 0),
            Some(b"PPSTATE\x03") => (hw::LEGACY_DEADLINES, hw::AUX_SIZE),
            Some(b"PPSTATE\x04") => (hw::GRAPHICS_EVENT + 1, hw::AUX_SIZE),
            Some(b"PPSTATE\x05") => (hw::DSP_REPLY_EVENT + 1, hw::AUX_SIZE),
            Some(b"PPSTATE\x06") => (hw::CARD_EVENT, hw::AUX_SIZE),
            Some(b"PPSTATE\x07") => (DEADLINES, hw::AUX_SIZE),
            Some(magic) if magic == MAGIC => (DEADLINES, hw::AUX_SIZE),
            _ => return Err("invalid console save state".into()),
        };
        if bytes.len() < 12 || self.hardware.is_none() {
            return Err("invalid console save state".into());
        }
        let metadata =
            u32::from_be_bytes(bytes[8..12].try_into().expect("fixed-width slice")) as usize;
        let end = 12usize
            .checked_add(metadata)
            .ok_or("invalid save metadata size")?;
        let whole = &bytes[..8] != MAGIC;
        let sizes = [
            self.mem1.len(),
            self.mem2.len(),
            self.locked.len(),
            aux_size,
        ];
        let ([mem1, mem2, locked, aux], mut rest) = bytes
            .get(end..)
            .and_then(|bytes| Memory::split(bytes, sizes, whole))
            .ok_or("invalid save state length")?;
        if whole && !rest.is_empty() {
            return Err("invalid save state length".into());
        }
        let mut state: State<Chipset> =
            serde_json::from_slice(&bytes[12..end]).map_err(|error| error.to_string())?;
        if event_count <= hw::LEGACY_DEADLINES {
            state.hardware.migrate_fifo_registers();
        }
        if event_count < hw::CARD_EVENT {
            state.hardware.restore_legacy_dsp();
        }
        state.hardware.restore_legacy_services(&self.ipc_services);
        let storage = if whole {
            state.hardware.legacy_storage(&self.ipc_services)
        } else {
            let lines = state
                .apart
                .lines
                .checked_mul(LINE)
                .ok_or("invalid save state length")?;
            for line in take(&mut rest, lines)?.as_chunks::<LINE>().0 {
                let (address, line) = line.split_at(4);
                state.instructions.insert(
                    u32::from_be_bytes(address.try_into().expect("four bytes")),
                    line.try_into().expect("32 bytes"),
                );
            }
            for (slot, size) in state.apart.cards.into_iter().enumerate() {
                let image = take(&mut rest, size)?.to_vec();
                state.hardware.restore_card_image(slot, image);
            }
            let storage = state.apart.storage.take().map(|mut storage| {
                storage.bytes = rest.to_vec();
                storage
            });
            if storage.is_none() && !rest.is_empty() {
                return Err("invalid save state length".into());
            }
            storage
        };
        if let Some(storage) = &storage {
            self.hardware
                .as_ref()
                .expect("restore checked that hardware is attached")
                .accepts_storage(storage, own_too)?;
        }
        if self.config != state.config
            || !state.hardware.valid_state(
                state.time,
                self.config.core_hz,
                self.config.profile == crate::Profile::Wii,
                &self.ipc_services,
            )
        {
            return Err("incompatible console save state".into());
        }
        let mut deadlines = [None; DEADLINES];
        if state.hardware_events.len() != event_count {
            return Err("incompatible hardware event state".into());
        }
        deadlines[..event_count].copy_from_slice(&state.hardware_events);
        if storage.is_none() && self.ipc_services.wii.is_some() {
            return Err("incompatible console save state".into());
        }
        let mut auxiliary = vec![0; aux_size];
        aux.read(&mut auxiliary);
        state
            .hardware
            .restore_auxiliary_ram((aux_size != 0).then_some(auxiliary));
        let reschedule_dsp = state.hardware.restore_dsp_run_options(
            self.hardware
                .as_ref()
                .expect("restore checked that hardware is attached"),
            state.time,
            self.config.core_hz,
        )?;
        self.code.restore_visibility(state.code)?;
        if let Some(library) = &mut self.library {
            library.invalidate(None);
        }
        self.jit_invalidate_all();
        *self.tlb = Default::default();
        self.ibat_generation = self.ibat_generation.wrapping_add(1);
        // The build always records its own float mode. Preserve a fast-float
        // snapshot's provenance when loading it into an exact binary, where
        // the next save would otherwise lose that information (05 §9).
        self.fast_state |= state.fast_state
            || (state.fast_float && !cfg!(feature = "fast-float"))
            || state.fast_dsp_boundary.is_some()
            || state.play_run.is_some();
        self.bump_call_epoch();
        self.sync_call_table();
        self.drain_fast_dsp(false)?;
        let fast = self.hardware.as_mut().and_then(hw::Chipset::take_fast_dsp);
        mem1.read(&mut self.mem1);
        mem2.read(&mut self.mem2);
        if let Some(output) = &mut self.render_output {
            output.restore();
        }
        locked.read(self.locked.as_mut_slice());
        self.cpu = state.cpu;
        self.time = state.time;
        self.period_idle.reset();
        #[cfg(all(
            feature = "play-v2",
            target_arch = "aarch64",
            any(target_os = "linux", target_os = "macos")
        ))]
        self.step_idle.reset();
        self.idle_leaf_start = u64::MAX;
        self.pending_clock_cycles = 0;
        self.fast_limit = 0;
        self.back_limit = 0;
        self.set_fast_mem_mask(0);
        self.limits_dirty = true;
        self.translated = state.translated;
        self.fallback = state.fallback;
        self.diagnostics = state.diagnostics;
        self.unclaimed = state.unclaimed.into_iter().collect();
        self.last_exception = state.last_exception;
        self.handler_entry = state.handler_entry;
        self.disarm_locked_stores();
        self.reservation = state.reservation;
        self.instructions = state.instructions.into_iter().collect();
        self.line_cache.fill(None);
        self.fallback_line = None;
        #[cfg(feature = "play-v2")]
        self.unbound_lines.fill_with(|| None);
        self.started = state.started;
        self.visibility = state.visibility;
        self.fraction = state.fraction;
        self.tb = state.tb;
        self.decrementer_pending = state.decrementer_pending;
        self.decrementer_deadline = 0;
        self.external = state.external;
        self.resets = state.resets;
        self.play_forget_quiet();
        self.play_forget_time_base();
        self.events = state.events.into_iter().collect();
        self.next_event_id = state.next_event_id;
        self.hardware_events = deadlines;
        self.interval = state.interval;
        if let (Some(storage), Some(running)) = (storage, &mut self.hardware) {
            state.hardware.take_storage(running, storage, own_too)?;
        }
        self.hardware = Some(state.hardware);
        if let Some(hardware) = &mut self.hardware {
            if let Some(fast) = fast {
                hardware.set_fast_dsp(fast, state.fast_dsp_boundary.unwrap_or(0));
            }
            hardware.refresh_interrupt();
        }
        self.disarm_inline_gather();
        self.hardware_schedule_dirty = true;
        self.restore_hardware_schedule();
        self.force_fallback = state.force_fallback;
        self.stop = state.stop;
        self.dbat_valid = false;
        self.ibat_valid = false;
        self.refresh_entry_check();
        if reschedule_dsp || state.fast_dsp_boundary.is_some() && self.dsp_dirty.is_none() {
            self.refresh_hardware_schedule();
        }
        Ok(())
    }
}

/// The state of `machine` as version 7 had it: the whole storage area, the cards and the
/// instruction lines as JSON, and all memory.
#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub(crate) fn version_7(machine: &mut Machine) -> Vec<u8> {
    use serde_json::{Value, json};
    let state = machine.save_state().unwrap();
    let end = 12 + u32::from_be_bytes(state[8..12].try_into().unwrap()) as usize;
    let mut metadata: Value = serde_json::from_slice(&state[12..end]).unwrap();
    metadata.as_object_mut().unwrap().remove("apart");
    metadata["instructions"] = json!(
        machine
            .instructions
            .iter()
            .map(|(address, line)| (address.to_string(), line.to_vec()))
            .collect::<BTreeMap<_, _>>()
    );
    let hardware = machine.hardware.as_mut().unwrap();
    for (slot, card) in hardware.cards().iter().enumerate() {
        if let Some(card) = card {
            metadata["hardware"]["external"]["cards"][slot]["image"] = json!(card.image());
        }
    }
    if machine.config.profile == crate::Profile::Wii {
        metadata["hardware"]["ipc"]["wii"]["storage"] =
            serde_json::to_value(hardware.storage()).unwrap();
    }
    let metadata = serde_json::to_vec(&metadata).unwrap();
    let mut bytes = b"PPSTATE\x07".to_vec();
    bytes.extend_from_slice(&(metadata.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&metadata);
    bytes.extend_from_slice(&machine.mem1);
    bytes.extend_from_slice(&machine.mem2);
    bytes.extend_from_slice(machine.locked.as_slice());
    bytes.extend_from_slice(machine.hardware.as_ref().unwrap().auxiliary_ram());
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HardwareConfig, NullBus, Profile};
    use serde_json::{Value, json};

    fn machine() -> Machine {
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, hw::SilentHost);
        machine
    }

    #[test]
    fn float_provenance_survives_a_change_of_build() {
        let mut machine = machine();
        let mut snapshot = machine.save_state().unwrap();
        machine.restore_state(&snapshot).unwrap();
        assert!(machine.save_state().unwrap() == snapshot);
        assert!(!machine.fast_state);

        // Model the same state from a fast-float executable. Leave RAM and
        // hardware unchanged and alter only the build marker.
        let size = u32::from_be_bytes(snapshot[8..12].try_into().unwrap()) as usize;
        let mut metadata: Value = serde_json::from_slice(&snapshot[12..12 + size]).unwrap();
        metadata["fast_float"] = json!(true);
        let bytes = serde_json::to_vec(&metadata).unwrap();
        snapshot[8..12].copy_from_slice(&(bytes.len() as u32).to_be_bytes());
        snapshot.splice(12..12 + size, bytes);
        machine.restore_state(&snapshot).unwrap();
        assert_eq!(machine.fast_state, !cfg!(feature = "fast-float"));
        let saved = machine.save_state().unwrap();
        let size = u32::from_be_bytes(saved[8..12].try_into().unwrap()) as usize;
        let metadata: Value = serde_json::from_slice(&saved[12..12 + size]).unwrap();
        assert!(metadata["fast_state"] == true || metadata["fast_float"] == true);
    }

    #[test]
    fn play_snapshot_records_selected_options_and_taints_exact_load() {
        let mut play = machine();
        play.play_run = Some(PlayRun {
            play: true,
            options: vec!["depth".to_owned(), "play-mem".to_owned()],
        });
        play.fast_options = true;
        let snapshot = play.save_state().unwrap();
        let len = u32::from_be_bytes(snapshot[8..12].try_into().unwrap()) as usize;
        let metadata: Value = serde_json::from_slice(&snapshot[12..12 + len]).unwrap();
        assert_eq!(
            metadata["play_run"],
            json!({"play": true, "options": ["depth", "play-mem"]})
        );
        assert_eq!(metadata["fast_state"], true);

        let mut exact = machine();
        exact.restore_state(&snapshot).unwrap();
        assert!(exact.fast_state);
        assert!(exact.play_run.is_none());
    }

    #[test]
    fn memory_lines_and_cards_come_back_from_both_formats() {
        let mut played = machine();
        let card = alchemii_card::format(
            &alchemii_card::flash_identifier(alchemii_card::Slot::A, 4),
            4,
        )
        .unwrap();
        played
            .insert_memory_card(alchemii_card::Slot::A, card.clone())
            .unwrap();
        let last = played.mem1.len() - 1;
        played.mem1[last] = 7;
        played.locked[5000] = 9;
        played.instructions.insert(0x8000_3100, [3; 32]);
        let states = [played.save_state().unwrap(), version_7(&mut played)];
        // A megabyte for the card and lines; the zeros take no room.
        assert!(states[0].len() < 1 << 20, "{}", states[0].len());
        for state in &states {
            let mut fresh = machine();
            fresh.mem1[4096] = 1;
            fresh.restore_state(state).unwrap();
            assert!(fresh.mem1 == played.mem1 && fresh.locked == played.locked);
            assert_eq!(fresh.instructions.get(&0x8000_3100), Some(&[3; 32]));
            assert!(fresh.memory_cards().unwrap()[0].as_ref().unwrap().image() == card);
            assert!(fresh.save_state().unwrap() == states[0]);
        }
        // Cut short or with something behind it, at any place: refused.
        let state = &states[0];
        let end = 12 + u32::from_be_bytes(state[8..12].try_into().unwrap()) as usize;
        for length in [
            0,
            8,
            11,
            12,
            end - 1,
            end,
            end + 5,
            end + 9000,
            state.len() - 1,
        ] {
            assert!(machine().restore_state(&state[..length]).is_err());
        }
        let mut longer = state.clone();
        longer.push(0);
        assert!(machine().restore_state(&longer).is_err());
    }
}
