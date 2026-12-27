//! Play-mode DSP request dispatch. The device owns the mailboxes and IRQ bits.

use super::{
    Context, Dsp, Program,
    hle::{JAudioAction, PlayProgram},
};
use alchemii_accelerator::Memory;
use alchemii_dsp::{Core, ProgramSwitch};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Deserialize, Serialize)]
pub(super) struct SwitchDescriptor {
    words: [u32; 10],
    received: usize,
}

impl SwitchDescriptor {
    pub(super) fn valid(&self) -> bool {
        self.received < self.words.len()
    }
}

const TASK_IMAGE_LIMIT: usize = 32;

#[derive(Default, Deserialize, Serialize)]
#[serde(from = "SavedTaskImages")]
pub(super) struct TaskImages {
    // A short DSP save region can carry the family marker and a reference to
    // the rest of the image. References and their backing are snapshot state.
    next: u64,
    images: BTreeMap<u64, PlayProgram>,
}

#[derive(Deserialize)]
struct SavedTaskImages {
    next: u64,
    #[serde(default)]
    images: BTreeMap<u64, PlayProgram>,
    // Older snapshots keyed the backing by guest address.
    #[serde(default)]
    backing: BTreeMap<u32, (u64, PlayProgram)>,
}

impl From<SavedTaskImages> for TaskImages {
    fn from(saved: SavedTaskImages) -> Self {
        let mut images = saved.images;
        images.extend(saved.backing.into_values());
        while images.len() > TASK_IMAGE_LIMIT {
            images.pop_first();
        }
        let next = saved
            .next
            .max(images.last_key_value().map_or(0, |(&id, _)| id));
        Self { next, images }
    }
}

impl TaskImages {
    pub(super) fn is_empty(&self) -> bool {
        self.images.is_empty() && self.next == 0
    }

    fn write(&mut self, output: &mut [u8], program: &PlayProgram) -> Result<(), &'static str> {
        output.fill(0);
        let marker = program.marker();
        let count = marker.len().min(output.len());
        output[..count].copy_from_slice(&marker[..count]);
        let data = serde_json::to_vec(program).expect("native DSP state serializes");
        if output.len() >= 8 + data.len() {
            output[4..8].copy_from_slice(&(data.len() as u32).to_be_bytes());
            output[8..8 + data.len()].copy_from_slice(&data);
        } else {
            let reference = output
                .get_mut(8..16)
                .ok_or("native task save too short for token")?;
            self.next = self
                .next
                .checked_add(1)
                .ok_or("native task save tokens exhausted")?;
            if self.images.len() == TASK_IMAGE_LIMIT {
                self.images.pop_first();
            }
            self.images.insert(self.next, program.clone());
            reference.copy_from_slice(&self.next.to_be_bytes());
        }
        Ok(())
    }

    pub(super) fn restore(
        &self,
        image: &[u8],
        program: &PlayProgram,
    ) -> Result<Option<PlayProgram>, &'static str> {
        let marker = program.marker();
        let Some(payload) = image.strip_prefix(&marker) else {
            return Ok(None);
        };
        let size = payload.get(..4).map_or(0, |bytes| {
            u32::from_be_bytes(bytes.try_into().expect("fixed-width slice")) as usize
        });
        let saved: PlayProgram = if size != 0 {
            let bytes = payload
                .get(4..)
                .and_then(|data| data.get(..size))
                .ok_or("truncated native task image")?;
            serde_json::from_slice(bytes).map_err(|_| "invalid native task image")?
        } else {
            let reference = payload.get(4..12).ok_or("truncated native task token")?;
            let token = u64::from_be_bytes(reference.try_into().expect("fixed-width slice"));
            self.images
                .get(&token)
                .ok_or("expired or unavailable native task token")?
                .clone()
        };
        let incompatible_wii_abi = matches!(
            (&saved, program),
            (PlayProgram::WiiAx { abi: old, .. }, PlayProgram::WiiAx { abi: new, .. })
                if old != new
        );
        if saved.marker() != marker || !saved.valid_image() || incompatible_wii_abi {
            return Err("invalid native task state");
        }
        Ok(Some(saved))
    }
}

struct Aram<'a>(&'a [u8]);

impl Memory for Aram<'_> {
    fn read(&self, address: u32) -> u8 {
        self.0.get(address as usize).copied().unwrap_or(0)
    }

    fn write(&mut self, _: u32, _: u8) {
        unreachable!("native AX voice decoding only reads ARAM");
    }
}

impl Dsp {
    #[cfg(feature = "desktop")]
    pub(in crate::hw) fn request_play_audio(&mut self) {
        self.play_audio = true;
        self.audio_hle.get_or_insert_with(Default::default);
    }

    pub(super) fn begin_play_program(
        &mut self,
        mut program: PlayProgram,
        resumed: bool,
        cx: &Context<'_>,
    ) {
        self.next_step = None;
        self.clear_wait();
        self.program = Program::Uploaded;
        if resumed {
            match &mut program {
                PlayProgram::Ax { .. } | PlayProgram::WiiAx { .. } => {
                    self.reply(5, 0xdcd1_0001, cx)
                }
                PlayProgram::JAudio { state, .. } => {
                    state.prepare_resume();
                    self.send_mail(0xdcd1_0001);
                }
            }
        } else {
            match &program {
                PlayProgram::Ax { .. } | PlayProgram::WiiAx { .. } => {
                    self.reply(5, 0xdcd1_0000, cx)
                }
                PlayProgram::JAudio { counted: false, .. } => self.send_mail(0x8888_1111),
                PlayProgram::JAudio { counted: true, .. } => {
                    self.send_mail(0xdcd1_0000);
                    self.signal_cpu();
                    self.send_mail(0xf355_1111);
                }
            }
        }
        self.play_program = Some(program);
        self.schedule_program(cx);
    }

    pub(super) fn finish_play_request(&mut self, cycle: u64, hz: u32, frame: bool) {
        if let Some(start) = self.play_completion_start.take()
            && let Some(selection) = self.audio_selection()
        {
            selection.complete_play(cycle.saturating_sub(start), hz, frame);
        }
    }

    pub(super) fn accepts_play_mail(&self, mail: u32) -> bool {
        if let Some(PlayProgram::JAudio {
            counted: true,
            state,
        }) = &self.play_program
        {
            !state.render_suspended()
                || self.play_switch.is_some()
                || matches!(mail, 0xcdd1_0001 | 0xcdd1_0002)
        } else {
            true
        }
    }

    fn switch_play_task(&mut self, words: [u32; 10], cx: &mut Context<'_>) {
        let [
            save,
            length,
            _save_from,
            instruction_source,
            instruction_bytes,
            instruction_destination,
            start,
            data_source,
            data_bytes,
            data_destination,
        ] = words;
        // The save region carries the native task state rather than a slice
        // of the interpreter's inactive DSP RAM.
        let save = save & cx.main_address_mask();
        let length = usize::from(length as u16);
        if length != 0 {
            if let Some(bytes) = cx.dma_slice(save, length) {
                if let Some(program) = &self.play_program
                    && let Err(reason) = self.play_task_images.write(bytes, program)
                    && let Some(selection) = self.audio_selection()
                {
                    selection.skip_play(reason.into(), cx.time);
                }
            } else if let Some(selection) = self.audio_selection() {
                selection.skip_play("unmapped native task save".into(), cx.time);
            }
        }
        let mut core = self.core.take().unwrap_or_else(|| Box::new(Core::new()));
        self.replies.clear();
        self.program = Program::Executing;
        self.next_step = super::processor::next_cycle(cx.time);
        self.load_switched_program(
            &mut core,
            ProgramSwitch {
                instruction_source,
                instruction_bytes: instruction_bytes as u16,
                instruction_destination: instruction_destination as u16,
                start: start as u16,
                data_source,
                data_bytes: data_bytes as u16,
                data_destination: data_destination as u16,
            },
            cx,
        );
        self.core = Some(core);
    }

    fn play_task_mail(&mut self, mail: u32, cx: &Context<'_>) -> bool {
        let Some(program) = self.play_program.as_mut() else {
            return false;
        };
        if !program.accepts_task_mail() || !program.at_request_boundary() {
            return false;
        }
        match mail {
            0xcdd1_0000 => match program {
                PlayProgram::Ax { .. } | PlayProgram::WiiAx { .. } => {
                    self.reply(5, 0xdcd1_0001, cx)
                }
                PlayProgram::JAudio { state, .. } => state.suspend_render(),
            },
            0xcdd1_0001 => {
                self.play_switch = Some(SwitchDescriptor {
                    words: [0; 10],
                    received: 0,
                });
            }
            0xcdd1_0002 => {
                if let Some(selection) = self.audio_selection() {
                    selection.end_play(cx.time, "loader");
                }
                self.play_program = None;
                self.play_completion_start = None;
                self.replies.clear();
                self.enter_loader();
            }
            0xcdd1_0003 => {}
            _ => return false,
        }
        true
    }

    pub(super) fn take_play_mail(&mut self, mail: u32, cx: &mut Context<'_>) {
        if let Some(descriptor) = &mut self.play_switch {
            descriptor.words[descriptor.received] = mail;
            descriptor.received += 1;
            if descriptor.received == descriptor.words.len() {
                let words = descriptor.words;
                self.play_switch = None;
                self.switch_play_task(words, cx);
            }
            return;
        }
        if self.play_task_mail(mail, cx) {
            return;
        }
        let Some(mut program) = self.play_program.take() else {
            return;
        };
        let mut skipped = Vec::new();
        match &mut program {
            PlayProgram::Ax { later, state } => {
                if let Some(size) = state.size.take() {
                    self.play_completion_start = Some(cx.time);
                    cx.host.dsp_work(true);
                    state.render(*later, cx, &mut Aram(&self.aux), mail, size, |reason| {
                        skipped.push(reason)
                    });
                    cx.host.dsp_work(false);
                    // Give the CPU a nonzero interval to observe an in-flight list.
                    self.reply(250, 0xdcd1_0002, cx);
                } else {
                    match mail {
                        _ if mail >> 16 == 0xbabe => state.size = Some(mail as u16),
                        _ => skipped.push(format!("AX unexpected mail {mail:#010x}")),
                    }
                }
            }
            PlayProgram::WiiAx { abi, state } => {
                if let Some(size) = state.size.take() {
                    self.play_completion_start = Some(cx.time);
                    cx.host.dsp_work(true);
                    let syncs = state.render(*abi, cx, mail, size, |reason| skipped.push(reason));
                    cx.host.dsp_work(false);
                    for index in 0..syncs as u32 {
                        self.reply(50 + index * 5, 0xdcd1_0004, cx);
                    }
                    self.reply(250.max(50 + syncs as u32 * 5), 0xdcd1_0002, cx);
                } else {
                    match mail {
                        _ if mail >> 16 == 0xbabe => state.size = Some(mail as u16),
                        _ => skipped.push(format!("Wii AX unexpected mail {mail:#010x}")),
                    }
                }
            }
            PlayProgram::JAudio { state, .. } => {
                cx.host.dsp_work(true);
                let result = state.take(mail, cx, &self.aux, |reason| skipped.push(reason));
                cx.host.dsp_work(false);
                match result {
                    JAudioAction::Nothing => {}
                    JAudioAction::Mail(value) => self.send_mail(value),
                    JAudioAction::Reply {
                        second,
                        final_block,
                    } => {
                        if second & 0xff00 == 0xff00 {
                            self.play_completion_start = Some(cx.time);
                            self.finish_play_request(cx.time, cx.hz, true);
                        }
                        self.send_mail(0xdcd1_0004);
                        self.signal_cpu();
                        self.send_mail(second);
                        if final_block {
                            self.play_completion_start = Some(cx.time);
                            self.reply(50, 0xdcd1_0005, cx);
                        }
                    }
                    JAudioAction::Interrupt => {
                        self.play_completion_start = Some(cx.time);
                        self.finish_play_request(cx.time, cx.hz, true);
                        self.signal_cpu();
                    }
                }
            }
        }
        if let Some(selection) = self.audio_selection() {
            for reason in skipped {
                selection.skip_play(reason, cx.time);
            }
        }
        self.play_program = Some(program);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::SilentHost;
    use crate::{Config, HardwareConfig, Machine, NullBus, Profile};

    fn submit(dsp: &mut Dsp, cx: &mut Context<'_>, mail: u32) {
        assert!(dsp.write(0, 4, mail, cx, 32_000));
        cx.time = dsp.take_mail_at.expect("task accepts mail");
        dsp.service(3, cx, 32_000);
        assert!(dsp.to_dsp.is_none());
    }

    #[test]
    fn ax_mail_resolves_only_the_copy_read_by_the_audio_list() {
        use super::super::hle::{
            AudioProgram,
            ax::wii::{Abi, Numbering},
        };
        use crate::gfx::copy::CopyRows;
        use crate::rendering::{Command, Copy, CopyPixels, Range, Rect, Sink};
        use std::{cell::RefCell, rc::Rc};

        struct Readback(Rc<RefCell<Vec<u32>>>, u8);
        impl Sink for Readback {
            fn submit(&mut self, _: Command) {}
            fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
                self.0.borrow_mut().push(range.address);
                let mut rgba = vec![0; 8 * 4 * 4];
                rgba[4..8].fill(self.1); // AX end-of-list command, big endian.
                Some(CopyPixels { size: [8, 4], rgba })
            }
        }

        let wii = PlayProgram::new(AudioProgram::WiiAx(Abi {
            numbering: Numbering::New,
            voice_bytes: 320,
            updates: false,
            biquad: true,
            seed_bytes: 120,
            sync: true,
        }));
        let gamecube = PlayProgram::Ax {
            later: false,
            state: Default::default(),
        };
        for (profile, end, program) in [(Profile::GameCube, 15, gamecube), (Profile::Wii, 14, wii)]
        {
            let mut machine = Machine::new(Config::new(profile), NullBus);
            machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
            let reads = Rc::new(RefCell::new(Vec::new()));
            machine.set_render_sink(
                crate::RenderMode::External,
                Readback(Rc::clone(&reads), end),
            );
            machine.hardware_operation(0, |_, cx| {
                let mut output = cx.render_output.take().unwrap();
                for destination in [0x1000, 0x2000] {
                    let copy = Copy {
                        pending_ram: true,
                        state: alchemii_gx::State::from_register_words(
                            &[0; alchemii_gx::State::REGISTER_SNAPSHOT_WORDS],
                        )
                        .unwrap(),
                        control: 1 << 4,
                        rect: Rect {
                            x: 0,
                            y: 0,
                            width: 8,
                            height: 4,
                        },
                        destination,
                        stride: 32,
                        range: Some(Range {
                            address: destination,
                            bytes: 32,
                            generation: 1,
                        }),
                    };
                    output.track_copy(&copy, CopyRows { last: 0, bytes: 32 }, cx);
                }
                *cx.render_output = Some(output);

                let mut dsp = Dsp {
                    control: 0,
                    play_program: Some(program),
                    ..Dsp::default()
                };
                dsp.take_play_mail(0xbabe_0004, cx);
                assert!(reads.borrow().is_empty());
                dsp.take_play_mail(0x8000_1000, cx);
                assert_eq!(*reads.borrow(), [0x1000]);
                let output = cx.render_output.as_ref().unwrap();
                assert!(output.may_have_copy_line(0x2000, 4));
                assert_eq!(cx.read_ram(0x1000, 4), Some(&[0, end, 0, 0][..]));
                assert_eq!(dsp.replies[0].1, 0xdcd1_0002);
            });
        }
    }

    #[test]
    fn wii_ax_drains_optional_sync_and_completes_at_the_request_boundary() {
        use super::super::{
            DSP_IRQ,
            hle::{
                AudioProgram,
                ax::wii::{Abi, Numbering},
            },
        };

        let mut machine = Machine::new(Config::new(Profile::Wii), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        machine.hardware_operation(0, |_, cx| {
            for sync in [false, true] {
                let mut dsp = Dsp {
                    control: 0,
                    ..Dsp::default()
                };
                let abi = Abi {
                    numbering: Numbering::New,
                    voice_bytes: 320,
                    updates: false,
                    biquad: true,
                    seed_bytes: 120,
                    sync,
                };
                dsp.begin_play_program(PlayProgram::new(AudioProgram::WiiAx(abi)), false, cx);
                let drain = |dsp: &mut Dsp, cx: &mut Context<'_>, mail| {
                    cx.time = dsp.replies[0].0;
                    dsp.service(6, cx, 32_000);
                    assert_eq!(dsp.read(4, 4), (Some(mail), true));
                    assert_ne!(dsp.control & DSP_IRQ, 0);
                    dsp.control &= !DSP_IRQ;
                };
                drain(&mut dsp, cx, 0xdcd1_0000);
                let list = [0x000b_u16, 0x8000, 0, 0x3000, 0, 0x4000, 0x000e, 0];
                let bytes = list.map(u16::to_be_bytes);
                assert!(cx.write_ram(0x1000, bytes.as_flattened()));
                assert!(cx.write_ram(0x4000, &[0xa5; 384]));
                submit(&mut dsp, cx, 0xbabe_0010);
                submit(&mut dsp, cx, 0x1000);
                let taken = cx.time;
                if sync {
                    drain(&mut dsp, cx, 0xdcd1_0004);
                }
                drain(&mut dsp, cx, 0xdcd1_0002);
                assert!(cx.time - taken <= u64::from(cx.hz) / 500);
                assert_eq!(cx.read_ram(0x4000, 384), Some(&[0; 384][..]));

                submit(&mut dsp, cx, 0xcdd1_0000);
                drain(&mut dsp, cx, 0xdcd1_0001);
                submit(&mut dsp, cx, 0xcdd1_0002);
                assert_eq!(dsp.read(4, 4), (Some(0x8071_feed), true));
                assert!(dsp.play_program.is_none());
            }
        });
    }

    #[cfg(feature = "desktop")]
    #[test]
    fn audio_opt_ins_from_a_pre_upload_save_do_not_enable_native_dsp() {
        fn machine() -> Machine {
            let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
            machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
            machine
        }

        for play in [true, false] {
            let mut source = machine();
            let hardware = source.hardware.as_mut().unwrap();
            if play {
                hardware.request_play_audio();
            } else {
                hardware.request_audio_hle();
            }
            let snapshot = source.save_state().unwrap();
            let mut exact = machine();
            exact.restore_state(&snapshot).unwrap();
            exact.hardware_operation(0, |hardware, cx| {
                let dsp = &mut hardware.dsp_interface;
                // LRI AX0L, 0x1234; HALT.
                assert!(cx.write_ram(0x4000, &[0, 0x98, 0x12, 0x34, 0, 0x21]));
                dsp.loader.address = 0x4000;
                dsp.loader.length = 6;
                dsp.loader.destination = 0x10;
                dsp.control = 0;
                dsp.start_upload(0x10, cx);
                assert!(dsp.uploads.last().unwrap().audio_hle.is_none());
                assert!(dsp.play_program.is_none());
                assert!(!dsp.native_allowed);
                cx.time = 30;
                dsp.sync(cx);
                assert_eq!(dsp.core.as_ref().unwrap().register(24), 0x1234);
            });
        }
    }

    #[test]
    fn task_descriptor_saves_native_state_then_loads_both_images() {
        use super::super::hle::AudioProgram;

        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        for family in [
            AudioProgram::EarlyAx,
            AudioProgram::LaterAx,
            AudioProgram::MarioKartDoubleDash,
        ] {
            let mut dsp = Dsp {
                control: 0,
                play_audio: true,
                audio_hle: Some(Default::default()),
                ..Dsp::default()
            };
            machine.hardware_operation(0, |_, cx| {
                let native = PlayProgram::new(family);
                let marker = native.marker();
                dsp.begin_play_program(native, true, cx);
                if !dsp.replies.is_empty() {
                    cx.time = dsp.replies[0].0;
                    dsp.service(6, cx, 32_000);
                }
                assert_eq!(dsp.read(4, 4), (Some(0xdcd1_0001), true));
                assert_eq!(
                    dsp.control & super::super::DSP_IRQ != 0,
                    family != AudioProgram::MarioKartDoubleDash
                );
                assert!(cx.write_ram(0x1000, &[0xa5; 18]));
                assert!(cx.write_ram(0x2000, &[0x00, 0x21, 0x00, 0x00]));
                assert!(cx.write_ram(0x3000, &[0x12, 0x34, 0x56, 0x78]));
                submit(&mut dsp, cx, 0xcdd1_0001);
                for word in [0x1001, 16, 7, 0x2000, 4, 3, 3, 0x3000, 4] {
                    submit(&mut dsp, cx, word);
                    assert!(dsp.play_program.is_some());
                    assert_eq!(cx.read_ram(0x1000, 18), Some(&[0xa5; 18][..]));
                }
                submit(&mut dsp, cx, 8);
                assert!(dsp.play_program.is_none());
                let core = dsp.core.as_ref().unwrap();
                assert_eq!(core.pc(), 3);
                assert_eq!(&core.instruction_memory()[3..5], &[0x21, 0]);
                assert_eq!(&core.data_memory()[8..10], &[0x1234, 0x5678]);
                let image = cx.read_ram(0x1000, 18).unwrap();
                assert_eq!((image[0], image[17]), (0xa5, 0xa5));
                assert_eq!(image[1..5], marker);
                let model = PlayProgram::new(family);
                assert!(
                    dsp.play_task_images
                        .restore(&image[1..17], &model)
                        .unwrap()
                        .is_some()
                );
            });
        }
    }

    #[test]
    fn resumed_family_restores_its_image_and_replies_before_new_requests() {
        use super::super::{DspUpload, hle::AudioProgram};

        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        for (family, length, hash) in [
            (
                AudioProgram::EarlyAx,
                6624,
                "be04d4ee80c858c79a5a140379095f13e86ae3a3a575a0a08683b1dcda4d1c77",
            ),
            (
                AudioProgram::LaterAx,
                7872,
                "ccfb81d9afa40688deff1a70e5da4bba1038a23713b4813a22ad900689a79e22",
            ),
            (
                AudioProgram::LuigisMansion,
                6112,
                "822241f28924bad24005761c652f4f26496cb45e151c5f9d675c9d218fbbcc34",
            ),
            (
                AudioProgram::MarioKartDoubleDash,
                7456,
                "4d929790d1dc04648bdfb1848876e515dd2cbe6921ee48c34298f1021629935b",
            ),
        ] {
            let mut dsp = Dsp {
                control: 0,
                play_audio: true,
                audio_hle: Some(Default::default()),
                ..Dsp::default()
            };
            machine.hardware_operation(0, |_, cx| {
                let mut saved = PlayProgram::new(family);
                if let PlayProgram::JAudio { counted, state } = &mut saved {
                    if *counted {
                        assert!(cx.write_ram(0x2000, &[0xa5, 0x5a]));
                        for mail in [3, 0x8400_0001, 0x2000, 4] {
                            let _ = state.take(mail, cx, &[], |reason| panic!("{reason}"));
                        }
                    }
                    state.suspend_render();
                }
                let mut image = [0; 16];
                dsp.play_task_images.write(&mut image, &saved).unwrap();
                assert!(cx.write_ram(0x1000, &image));
                // The descriptor test exercises real DMA. This fixture
                // supplies the known-upload identity at the selection boundary.
                dsp.record_upload(
                    DspUpload {
                        length,
                        sha256: hash.into(),
                        destination: 0,
                        start: 0x24,
                        switch: None,
                        audio_hle: None,
                    },
                    0x4000,
                    (0x1000, image.len()),
                    cx,
                );
                assert_eq!(dsp.play_program.as_ref().unwrap().marker(), saved.marker());
                if !dsp.replies.is_empty() {
                    cx.time = dsp.replies[0].0;
                    dsp.service(6, cx, 32_000);
                }
                assert_eq!(dsp.read(4, 4), (Some(0xdcd1_0001), true));
                match family {
                    AudioProgram::EarlyAx | AudioProgram::LaterAx | AudioProgram::WiiAx(_) => {
                        submit(&mut dsp, cx, 0xcdd1_0000);
                        cx.time = dsp.replies[0].0;
                        dsp.service(6, cx, 32_000);
                        assert_eq!(dsp.read(4, 4), (Some(0xdcd1_0001), true));
                        submit(&mut dsp, cx, 0xcdd1_0001);
                        for word in [0x1100, 16, 0, 0, 0, 0, 0x26, 0x1100, 16, 0] {
                            submit(&mut dsp, cx, word);
                        }
                        assert_eq!(dsp.play_program.as_ref().unwrap().marker(), saved.marker());
                        assert!(dsp.next_step.is_none());
                        cx.time = dsp.replies[0].0;
                        dsp.service(6, cx, 32_000);
                        assert_eq!(dsp.read(4, 4), (Some(0xdcd1_0001), true));
                    }
                    AudioProgram::LuigisMansion => {
                        submit(&mut dsp, cx, 0x8f00_0000);
                        assert_eq!(dsp.read(4, 4), (Some(0x8000_0080), true));
                    }
                    AudioProgram::MarioKartDoubleDash => {
                        for mail in [3, 0x8500_0001, 0x2100, 4] {
                            submit(&mut dsp, cx, mail);
                        }
                        assert_eq!(dsp.read(4, 4), (Some(0xdcd1_0004), true));
                        assert_eq!(dsp.read(4, 4), (Some(0xf355_8500), true));
                        assert_eq!(cx.read_ram(0x2100, 2), Some(&[0xa5, 0x5a][..]));
                        submit(&mut dsp, cx, 1);
                        submit(&mut dsp, cx, 0x8f00_0000);
                        assert_eq!(dsp.read(4, 4), (Some(0xdcd1_0004), true));
                        assert_eq!(dsp.read(4, 4), (Some(0xf355_8f00), true));
                        submit(&mut dsp, cx, 0xcdd1_0000);
                        assert!(dsp.write(0, 4, 3, cx, 32_000));
                        assert!(dsp.take_mail_at.is_none());
                        assert_eq!(dsp.to_dsp, Some(3));
                    }
                }
            });
        }
    }

    #[test]
    fn short_task_image_survives_copy_until_eviction_and_reports_fallback() {
        use super::super::{
            DspUpload,
            hle::{AudioProgram, Selection},
        };

        let program = PlayProgram::new(AudioProgram::EarlyAx);
        let mut images = TaskImages::default();
        let mut region = [0; 16];
        images.write(&mut region, &program).unwrap();
        let copied = region;
        images.write(&mut region, &program).unwrap();
        assert_ne!(region, copied);
        let mut images: TaskImages =
            serde_json::from_slice(&serde_json::to_vec(&images).unwrap()).unwrap();
        assert!(images.restore(&copied, &program).unwrap().is_some());
        for _ in 2..=TASK_IMAGE_LIMIT {
            images.write(&mut region, &program).unwrap();
        }
        assert_eq!(images.images.len(), TASK_IMAGE_LIMIT);
        assert!(images.restore(&region, &program).unwrap().is_some());

        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        let mut dsp = Dsp {
            control: 0,
            play_audio: true,
            audio_hle: Some(Default::default()),
            play_task_images: images,
            ..Dsp::default()
        };
        machine.hardware_operation(0, |_, cx| {
            assert!(cx.write_ram(0x2000, &copied));
            // Seed a recognised task to exercise a data-only switch with
            // retained IRAM and the copied token.
            let mut upload = DspUpload {
                length: 0,
                sha256: String::new(),
                destination: 0,
                start: 0x10,
                switch: None,
                audio_hle: None,
            };
            let mut selection = Selection::at_upload(&upload, cx.profile, cx.time);
            let (native, _) = selection
                .enable_play_entry(
                    &upload,
                    cx.profile,
                    &[],
                    false,
                    Some((AudioProgram::EarlyAx, 0x10)),
                    cx.time,
                )
                .unwrap();
            upload.audio_hle = Some(selection);
            dsp.uploads.push(upload);
            dsp.play_program = Some(native);
            dsp.load_switched_program(
                &mut Core::new(),
                ProgramSwitch {
                    instruction_source: 0,
                    instruction_bytes: 0,
                    instruction_destination: 0,
                    start: 0x24,
                    data_source: 0x2000,
                    data_bytes: copied.len() as u16,
                    data_destination: 0,
                },
                cx,
            );
            assert!(dsp.play_program.is_some());
            let upload = serde_json::to_value(dsp.uploads.last().unwrap()).unwrap();
            assert_eq!(
                upload["audio_hle"]["play"]["skipped"]["expired or unavailable native task token"],
                0
            );
        });
    }

    #[test]
    fn ax_mailboxes_publish_writebacks_before_masked_completion() {
        let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
        machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
        for later in [false, true] {
            let mut dsp = Dsp::new();
            machine.hardware_operation(0, |_, cx| {
                dsp.begin_play_program(
                    PlayProgram::Ax {
                        later,
                        state: Default::default(),
                    },
                    false,
                    cx,
                );
                cx.time = dsp.replies[0].0;
                dsp.service(6, cx, 32_000);
                assert_eq!(dsp.read(4, 4), (Some(0xdcd1_0000), true));
                assert!(!dsp.interrupt());
                dsp.write(0x0a, 2, 0x0180, cx, 32_000);

                let list: [u16; 13] = [
                    0, 0, 0x1000, 2, 0, 0x2000, 3, 0x0e, 0, 0x3000, 0, 0x4000, 0x0f,
                ];
                let mut command: Vec<_> = list.into_iter().flat_map(u16::to_be_bytes).collect();
                command.resize(32, 0);
                assert!(cx.write_ram(0x5000, &command));
                let mut words = [0_u16; 98];
                words[4] = 2;
                words[6] = u16::from(later);
                words[7] = 1;
                words[9] = 0x8000;
                words[0x32] = 0x7fff;
                words[0x38] = 0x0a;
                words[0x3a] = 1;
                words[0x3c] = 4;
                words[0x3e] = 1;
                words[0x4f] = 0x0800;
                let bytes: Vec<_> = words.iter().flat_map(|&word| word.to_be_bytes()).collect();
                assert!(cx.write_ram(0x2000, &bytes));
                dsp.aux[2..10].copy_from_slice(&[0x40, 0, 0, 2, 0, 3, 0, 4]);
                for mail in [0xbabe_0020, 0x5000] {
                    assert!(dsp.write(0, 4, mail, cx, 32_000));
                    assert_eq!(dsp.cpu_visible_mail_high() & 0x8000, 0x8000);
                    cx.time = dsp.take_mail_at.unwrap();
                    dsp.service(3, cx, 32_000);
                    assert_eq!(dsp.cpu_visible_mail_high() & 0x8000, 0);
                }
                assert!(dsp.from_dsp.is_empty());
                assert_eq!(cx.read_ram(0x4000, 4).unwrap(), &[0, 0, 0x3f, 0xff]);
                assert_eq!(cx.read_ram(0x200e, 2).unwrap(), &[0, 0]);
                assert_eq!(cx.read_ram(0x207c, 2).unwrap(), &[0, 1]);
                let taken = cx.time;
                cx.time = dsp.replies[0].0;
                assert!(cx.time - taken <= super::super::micros(cx.hz, 2_000));
                dsp.service(6, cx, 32_000);
                assert!(dsp.interrupt());
                assert_eq!(dsp.read(4, 2), (Some(0xdcd1), false));
                assert_eq!(dsp.read(6, 2), (Some(2), true));
                assert!(dsp.interrupt());

                assert!(dsp.write(0, 4, 0xcdd1_0002, cx, 32_000));
                cx.time = dsp.take_mail_at.unwrap();
                dsp.service(3, cx, 32_000);
                assert_eq!(dsp.read(4, 4), (Some(0x8071_feed), true));
            });
        }
    }
}
