use super::*;
use crate::{Config, HardwareConfig, Machine, NullBus, Profile, hw::SilentHost};

const SEEDS: u16 = 0x1000;
const LIST: u16 = 0x2000;
const VOICE: u16 = 0x3000;
const SEND: u16 = 0x4000;
const RETURN: u16 = 0x5000;
const SURROUND: u16 = 0x6000;
const STEREO: u16 = 0x6800;
const REMOTES: [u16; 4] = [0x7000, 0x7100, 0x7200, 0x7300];
const SOURCE: u32 = 0x1000_1000;

fn machine() -> Machine {
    let mut machine = Machine::new(Config::new(Profile::Wii), NullBus);
    machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
    machine
}

fn put_words(cx: &mut Context<'_>, at: impl Into<u32>, words: &[u16]) {
    let bytes: Vec<_> = words.iter().flat_map(|word| word.to_be_bytes()).collect();
    assert!(cx.write_ram(at.into(), &bytes));
}

fn words(cx: &Context<'_>, at: impl Into<u32>, len: usize) -> Vec<u16> {
    cx.read_ram(at.into(), len * 2)
        .unwrap()
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(u16::from_be_bytes)
        .collect()
}

fn abi(numbering: Numbering) -> Abi {
    Abi {
        numbering,
        voice_bytes: 320,
        updates: numbering == Numbering::Old,
        biquad: true,
        seed_bytes: 120,
        sync: numbering == Numbering::New,
    }
}

fn voice(format: u16, start: u32, length: u16) -> [u16; VOICE_WORDS] {
    let mut voice = [0; VOICE_WORDS];
    voice[3] = VOICE;
    voice[4] = 2;
    voice[8] = 1;
    voice[10] = UNITY;
    voice[58] = UNITY;
    voice[61] = format;
    for (index, address) in [
        (62, start),
        (64, start + u32::from(length - 1)),
        (66, start),
    ] {
        voice[index] = (address >> 16) as u16;
        voice[index + 1] = address as u16;
    }
    voice[84] = 0x0800;
    voice
}

fn put_voice(cx: &mut Context<'_>, abi: Abi, voice: &[u16; VOICE_WORDS]) {
    let mut stored = vec![0; abi.stored_words()];
    for (index, &value) in voice.iter().enumerate() {
        if abi.has_word(index) {
            stored[abi.voice_index(index)] = value;
        }
    }
    put_words(cx, VOICE, &stored);
}

fn voice_word(cx: &Context<'_>, abi: Abi, index: usize) -> u16 {
    words(cx, u32::from(VOICE) + 2 * abi.voice_index(index) as u32, 1)[0]
}

fn queue_voices(list: &mut Vec<u16>, numbering: Numbering) {
    list.extend([4, 0, VOICE]);
    if numbering == Numbering::Old {
        list.push(5);
    }
}

fn queue_output(list: &mut Vec<u16>, numbering: Numbering, dolby: bool) {
    list.push(numbering.opcode(if dolby { 12 } else { 11 }));
    if numbering == Numbering::New {
        list.push(UNITY);
    }
    list.extend([0, SURROUND, 0, STEREO]);
}

fn run(ax: &mut WiiAx, abi: Abi, cx: &mut Context<'_>, mut list: Vec<u16>) {
    let (_, output) = abi.numbering.decode(abi.numbering.opcode(11)).unwrap();
    assert!(matches!(output, 4 | 5));
    list.push(abi.numbering.opcode(14));
    let len = (list.len() * 2).next_multiple_of(4);
    list.resize(len / 2, 0);
    put_words(cx, LIST, &list);
    let syncs = ax.render(abi, cx, u32::from(LIST), len as u16, |reason| {
        panic!("{reason}")
    });
    assert_eq!(syncs, usize::from(abi.sync));
}

#[test]
fn remote_outputs_write_exactly_eighteen_samples_for_each_remote() {
    machine().hardware_operation(0, |_, cx| {
        for numbering in [Numbering::Old, Numbering::NewFixedVolume, Numbering::New] {
            let abi = abi(numbering);
            let mut ax = WiiAx::default();
            put_words(cx, SOURCE, &[4096; 512]);
            let mut voice = voice(0x0a, SOURCE / 2, 512);
            voice[114] = UNITY;
            for enabled in [true, false] {
                voice[112] = u16::from(enabled);
                put_voice(cx, abi, &voice);
                let mut list = vec![0, 0, SEEDS];
                queue_voices(&mut list, numbering);
                list.push(numbering.opcode(13));
                for remote in REMOTES {
                    put_words(cx, remote, &[0x5555; 20]);
                    list.extend([0, remote]);
                }
                queue_output(&mut list, numbering, false);
                run(&mut ax, abi, cx, list);
                for (remote, pointer) in REMOTES.into_iter().enumerate() {
                    let samples = words(cx, pointer, 20);
                    assert_eq!(
                        samples[..18],
                        [if remote == 0 && enabled { 4096 } else { 0 }; 18]
                    );
                    assert_eq!(samples[18..], [0x5555; 2]);
                }
                assert_eq!(voice_word(cx, abi, 67), 0x0800 + 96);
            }
        }
    });
}

#[test]
fn pcm_tone_keeps_pitch_level_and_ramped_volume() {
    let tone = |pos: f64| (8192.0 * (pos * std::f64::consts::TAU / 32.0).sin()).round();
    machine().hardware_operation(0, |_, cx| {
        let numbering = Numbering::New;
        let abi = abi(numbering);
        let source: Vec<_> = (0..512).map(|i| tone(f64::from(i)) as i16 as u16).collect();
        put_words(cx, SOURCE, &source);
        for ratio in [0x8000_u32, 0x10000] {
            for step in [0, 32] {
                let mut voice = voice(0x0a, SOURCE / 2, 512);
                voice[4] = 1;
                voice[10] = 0x4000;
                voice[11] = step;
                voice[88] = (ratio >> 16) as u16;
                voice[89] = ratio as u16;
                put_voice(cx, abi, &voice);
                let mut ax = WiiAx::default();
                let mut output = Vec::new();
                for _ in 0..3 {
                    let mut list = vec![0, 0, SEEDS];
                    queue_voices(&mut list, numbering);
                    queue_output(&mut list, numbering, false);
                    run(&mut ax, abi, cx, list);
                    for &[right, left] in words(cx, STEREO, 192).as_chunks::<2>().0 {
                        assert_eq!(right, 0);
                        output.push(left as i16);
                    }
                }
                let period = 32.0 * 65536.0 / f64::from(ratio);
                let peaks: Vec<_> = output
                    .windows(3)
                    .enumerate()
                    .filter_map(|(i, x)| (x[1] >= x[0] && x[1] > x[2] && x[1] > 1000).then_some(i))
                    .collect();
                let actual_period =
                    (peaks[peaks.len() - 1] - peaks[0]) as f64 / (peaks.len() - 1) as f64;
                assert!((actual_period / period - 1.0).abs() <= 0.01);
                let (mut actual_power, mut expected_power) = (0.0, 0.0);
                for (i, &sample) in output.iter().enumerate().skip(2) {
                    let gain = f64::from(0x4000 + step * i as u16) / 32768.0;
                    actual_power += f64::from(sample).powi(2);
                    expected_power += (tone(i as f64 * 32.0 / period) * gain).powi(2);
                }
                assert!((10.0 * (actual_power / expected_power).log10()).abs() <= 1.0);
                assert_eq!(voice_word(cx, abi, 10), 0x4000 + step * 288);
            }
        }
    });
}

#[test]
fn aux_send_and_return_preserve_channels_and_gain() {
    machine().hardware_operation(0, |_, cx| {
        let numbering = Numbering::New;
        let abi = abi(numbering);
        let mut ax = WiiAx::default();
        let mut voice = voice(0x19, SOURCE, 512);
        voice[10] = 0;
        voice[14] = UNITY;
        voice[84] = 0x0100;
        assert!(cx.write_ram(SOURCE, &[16; 512]));
        put_voice(cx, abi, &voice);

        let mut list = vec![0, 0, SEEDS];
        queue_voices(&mut list, numbering);
        list.extend([5, UNITY, 0, SEND, 0, RETURN]);
        queue_output(&mut list, numbering, false);
        run(&mut ax, abi, cx, list);
        assert_eq!(words(cx, STEREO, 192), [0; 192]);

        let send = cx.read_ram(u32::from(SEND), 3 * PLANE_BYTES).unwrap();
        assert!(plane_words(&send[..PLANE_BYTES]).all(|sample| sample == 4096));
        assert!(plane_words(&send[PLANE_BYTES..]).all(|sample| sample == 0));
        let scaled: Vec<_> = plane_words(send)
            .flat_map(|sample| (sample / 4).to_be_bytes())
            .collect();
        assert!(cx.write_ram(u32::from(RETURN), &scaled));
        let mut list = vec![0, 0, SEEDS, 5, UNITY, 0, 0, 0, RETURN];
        queue_output(&mut list, numbering, false);
        run(&mut ax, abi, cx, list);
        assert!(
            words(cx, STEREO, 192)
                .as_chunks::<2>()
                .0
                .iter()
                .all(|&pair| pair == [0, 1024])
        );
    });
}

#[test]
fn ended_and_looped_voices_publish_their_state_after_the_frame() {
    machine().hardware_operation(0, |_, cx| {
        let numbering = Numbering::New;
        let abi = abi(numbering);
        let mut ax = WiiAx::default();
        put_words(cx, SOURCE, &[4096; 40]);
        for looped in [false, true] {
            let mut voice = voice(0x0a, SOURCE / 2, 40);
            voice[59] = 1;
            voice[60] = u16::from(looped);
            put_voice(cx, abi, &voice);
            let mut list = vec![0, 0, SEEDS];
            queue_voices(&mut list, numbering);
            queue_output(&mut list, numbering, true);
            run(&mut ax, abi, cx, list);
            assert_eq!(voice_word(cx, abi, 8), u16::from(looped));
            assert_eq!(voice_word(cx, abi, 58), UNITY + 96);
            assert_eq!(
                voice_word(cx, abi, 67),
                0x0800 + if looped { 16 } else { 0 }
            );
            for (index, &[right, left]) in
                words(cx, STEREO, 192).as_chunks::<2>().0.iter().enumerate()
            {
                assert_eq!(right, 0);
                assert_eq!(
                    left,
                    if index < 40 || looped {
                        4096 + index as u16 / 8
                    } else {
                        0
                    }
                );
            }
        }
    });
}

#[test]
fn old_slice_updates_take_effect_at_the_next_millisecond() {
    machine().hardware_operation(0, |_, cx| {
        let numbering = Numbering::Old;
        let abi = abi(numbering);
        let mut ax = WiiAx::default();
        put_words(cx, SOURCE, &[4096; 512]);
        let mut voice = voice(0x0a, SOURCE / 2, 512);
        voice[10] = 0x2000;
        voice[54] = 1;
        voice[57] = RETURN;
        put_voice(cx, abi, &voice);
        put_words(cx, RETURN, &[10, UNITY]);
        let mut list = vec![0, 0, SEEDS];
        queue_voices(&mut list, numbering);
        queue_output(&mut list, numbering, false);
        run(&mut ax, abi, cx, list);
        let output = words(cx, STEREO, 192);
        for (i, &sample) in output.as_chunks::<2>().0.iter().enumerate() {
            assert_eq!(sample, [0, if i < 32 { 1024 } else { 4096 }]);
        }
        assert_eq!(voice_word(cx, abi, 10), UNITY);

        // The next list can render the already selected voice list.
        let mut list = vec![0, 0, SEEDS, 5];
        queue_output(&mut list, numbering, false);
        run(&mut ax, abi, cx, list);
        assert!(
            words(cx, STEREO, 192)
                .as_chunks::<2>()
                .0
                .iter()
                .all(|&pair| pair == [0, 4096])
        );
        assert_eq!(voice_word(cx, abi, 67), 0x0800 + 192);
    });
}

#[test]
fn adpcm_decodes_a_packet_from_mem2_with_both_predictor_terms() {
    use crate::gfx::copy::CopyRows;
    use crate::rendering::{Command, Copy, CopyPixels, Range, Rect, Sink};
    use std::{cell::RefCell, rc::Rc};

    const PACKET: [u8; 8] = [0x02, 0x78, 0x13, 0x42, 0x7e, 0x05, 0x65, 0x10];
    struct Readback(Rc<RefCell<Vec<u32>>>);
    impl Sink for Readback {
        fn submit(&mut self, _: Command) {}

        fn read_copy(&mut self, range: Range) -> Option<CopyPixels> {
            self.0.borrow_mut().push(range.address);
            let mut rgba = vec![0; 8 * 4 * 4];
            for (pixel, value) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(PACKET) {
                pixel[0] = value;
            }
            Some(CopyPixels { size: [8, 4], rgba })
        }
    }

    let mut machine = machine();
    let reads = Rc::new(RefCell::new(Vec::new()));
    machine.set_render_sink(crate::RenderMode::External, Readback(Rc::clone(&reads)));
    machine.hardware_operation(0, |_, cx| {
        let numbering = Numbering::New;
        let abi = abi(numbering);
        let mut ax = WiiAx::default();
        let unrelated = SOURCE + 0x1000;
        let mut output = cx.render_output.take().unwrap();
        for destination in [SOURCE, unrelated] {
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
        let mut voice = voice(0, SOURCE * 2, 16);
        voice[68] = 1024;
        voice[69] = (-256_i16) as u16;
        voice[86] = 80;
        voice[87] = 35;
        put_voice(cx, abi, &voice);
        let mut list = vec![0, 0, SEEDS];
        queue_voices(&mut list, numbering);
        queue_output(&mut list, numbering, false);
        run(&mut ax, abi, cx, list);
        let mut expected = [0_u16; FRAME];
        let (mut newer, mut older) = (80_i32, 35_i32);
        for (sample, code) in expected
            .iter_mut()
            .zip([7, -8, 1, 3, 4, 2, 7, -2, 0, 5, 6, 5, 1, 0])
        {
            let decoded = (code * 8192 + newer * 1024 - older * 256 + 1024) >> 11;
            *sample = decoded as i16 as u16;
            (newer, older) = (decoded, newer);
        }
        for (&[right, left], expect) in words(cx, STEREO, 192)
            .as_chunks::<2>()
            .0
            .iter()
            .zip(expected)
        {
            assert_eq!([right, left], [0, expect]);
        }
        assert_eq!(voice_word(cx, abi, 8), 0);
        assert_eq!(*reads.borrow(), [SOURCE]);
        assert!(
            cx.render_output
                .as_ref()
                .unwrap()
                .may_have_copy_line(unrelated, 4)
        );
    });
}

#[test]
fn mixing_matches_the_widened_gain() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let edges = [i16::MIN, i16::MIN + 1, -1, 0, 1, i16::MAX - 1, i16::MAX];
    for case in 0..20_000 {
        let samples: [i16; FRAME] = std::array::from_fn(|i| {
            if case % 4 == 0 {
                edges[i % edges.len()]
            } else {
                next() as i16
            }
        });
        // Destinations near the limits, so that the saturating add is exercised too.
        let start: [i32; FRAME] = std::array::from_fn(|i| match (case + i) % 3 {
            0 => i32::MAX - (next() % 0x2_0000) as i32,
            1 => i32::MIN + (next() % 0x2_0000) as i32,
            _ => next() as i32 >> 8,
        });
        let volume = match case % 5 {
            0 => [u16::MAX, next() as u16],
            1 => [next() as u16, 0],
            _ => [next() as u16, next() as u16],
        };
        let (mut dest, mut gain) = (start, volume);
        let last = mix_volume(&mut dest, &samples, &mut gain);

        let (mut expected, [mut level, step]) = (start, volume);
        let mut expected_last = 0;
        for (out, &sample) in expected.iter_mut().zip(&samples) {
            expected_last = apply_gain(i32::from(sample), level);
            *out = out.saturating_add(expected_last);
            level = level.wrapping_add(step);
        }
        if volume == [0, 0] {
            continue;
        }
        assert_eq!(dest, expected, "case {case}");
        assert_eq!(last, pcm(expected_last), "case {case}");
        assert_eq!(gain, [level, step], "case {case}");
    }
}

#[test]
fn stored_runs_cover_exactly_the_stored_words() {
    for (updates, biquad) in [(false, false), (false, true), (true, false), (true, true)] {
        let abi = Abi {
            updates,
            biquad,
            ..abi(Numbering::New)
        };
        let mut seen = vec![None; abi.stored_words()];
        let mut covered = [false; VOICE_WORDS];
        for (start, stored, length) in abi.stored_runs() {
            for offset in 0..length {
                assert!(!covered[start + offset]);
                covered[start + offset] = true;
                assert_eq!(seen[stored + offset].replace(start + offset), None);
            }
        }
        for index in 0..VOICE_WORDS {
            assert_eq!(
                covered[index],
                abi.has_word(index),
                "{updates} {biquad} {index}"
            );
            if abi.has_word(index) {
                assert_eq!(seen[abi.voice_index(index)], Some(index));
            }
        }
    }
}

#[test]
fn stopped_voices_without_updates_or_delay_are_stored_back_unchanged() {
    machine().hardware_operation(0, |_, cx| {
        for numbering in [Numbering::Old, Numbering::NewFixedVolume, Numbering::New] {
            let abi = abi(numbering);
            let mut stored: Vec<u16> = (0..abi.stored_words() as u16)
                .map(|i| i.wrapping_mul(0x9e37) | 1)
                .collect();
            stored[..4].copy_from_slice(&[0, 0, 0, VOICE]);
            stored[8] = 0;
            stored[34] = 0;
            if abi.updates {
                stored[53..56].fill(0);
            }
            assert!(idle_voice(&stored, abi));
            for index in [8, 34].into_iter().chain(abi.updates.then_some(54)) {
                let mut busy = stored.clone();
                busy[index] = 1;
                assert!(!idle_voice(&busy, abi));
            }

            // What rendering the voice word by word would do with it: nothing.
            let mut voice = [0; VOICE_WORDS];
            for (index, word) in voice.iter_mut().enumerate() {
                if abi.has_word(index) {
                    *word = stored[abi.voice_index(index)];
                }
            }
            let before = voice;
            let mut mix = Mix {
                planes: [[0; FRAME]; 12],
                remote: [[0; FRAME]; 8],
            };
            mix.render_voice(cx, &mut voice, abi).unwrap();
            assert_eq!(voice, before);

            put_words(cx, VOICE, &stored);
            mix.voices(cx, u32::from(VOICE), abi, &mut |reason: String| {
                panic!("{reason}")
            })
            .unwrap();
            assert_eq!(words(cx, VOICE, stored.len()), stored);
            assert!(
                mix.planes
                    .iter()
                    .chain(&mix.remote)
                    .flatten()
                    .all(|&sample| sample == 0)
            );
        }
    });
}
