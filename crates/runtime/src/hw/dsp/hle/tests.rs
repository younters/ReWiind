use super::{AudioProgram, Playback, Selection};
use crate::hw::SilentHost;
use crate::hw::dsp::{DSP_IRQ, Dsp, DspUpload, HALT, Loader, RESET};
use crate::{Config, HardwareConfig, Machine, NullBus, Profile};

#[test]
fn identifies_only_full_gamecube_upload_tuples() {
    use AudioProgram::*;

    for (length, digest, start, profile) in [
        (
            7456,
            "4d929790d1dc04648bdfb1848876e515dd2cbe6921ee48c34298f1021629935b",
            0,
            MarioKartDoubleDash,
        ),
        (
            6112,
            "822241f28924bad24005761c652f4f26496cb45e151c5f9d675c9d218fbbcc34",
            0,
            LuigisMansion,
        ),
        (
            6624,
            "be04d4ee80c858c79a5a140379095f13e86ae3a3a575a0a08683b1dcda4d1c77",
            0x10,
            EarlyAx,
        ),
        (
            7872,
            "ccfb81d9afa40688deff1a70e5da4bba1038a23713b4813a22ad900689a79e22",
            0x10,
            LaterAx,
        ),
    ] {
        let identify = |length, digest, destination, start| {
            AudioProgram::identify(Profile::GameCube, length, digest, destination, start)
        };
        let mut changed = digest.to_owned();
        changed.replace_range(..2, "00");
        assert_eq!(identify(length, &changed, 0, start), None);
        assert_eq!(identify(length, digest, 0, start), Some(profile));
        assert_eq!(identify(length + 1, digest, 0, start), None);
        assert_eq!(identify(length, digest, 1, start), None);
        assert_eq!(identify(length, digest, 0, start + 1), None);
        assert_eq!(
            AudioProgram::identify(Profile::Wii, length, digest, 0, start),
            None
        );

        let upload = DspUpload {
            length,
            sha256: digest.to_owned(),
            destination: 0,
            start,
            switch: None,
            audio_hle: None,
        };
        let selection = Selection::at_upload(&upload, Profile::GameCube, 120);
        assert_eq!(selection.profile, Some(profile));
        assert_eq!(
            selection.fallback_reason.as_deref(),
            (profile != EarlyAx).then_some("profile_unverified")
        );
        assert_eq!(
            selection.fallback_cycle,
            (profile != EarlyAx).then_some(120)
        );
        let selection = Selection::at_upload(&upload, Profile::Wii, 120);
        assert_eq!(
            selection.fallback_reason.as_deref(),
            Some("unsupported_console")
        );
    }
}

#[test]
fn fallback_preserves_pending_mails_masked_interrupt_and_reset() {
    const ADDRESS: u32 = 0x100;
    // Reply, assert the interrupt, and loop without consuming the CPU mail.
    let code = [0x16fc_u16, 0x1234, 0x16fd, 0x5678, 0x16fb, 1, 0x029f, 6];
    let bytes: Vec<_> = code.into_iter().flat_map(u16::to_be_bytes).collect();

    let mut machine = Machine::new(Config::new(Profile::GameCube), NullBus);
    machine.attach_gamecube(HardwareConfig::default(), vec![], None, SilentHost);
    machine.write_physical(ADDRESS, &bytes).unwrap();
    let mut check = |request: bool| {
        let mut dsp = Dsp {
            control: 0,
            loader: Loader {
                address: ADDRESS,
                length: bytes.len() as u32,
                ..Loader::default()
            },
            audio_hle: request.then(Playback::default),
            ..Dsp::default()
        };
        machine
            .hardware_operation(0, |_, cx| {
                dsp.start_upload(0, cx);
                assert!(dsp.write(0, 4, 0x7654_3210, cx, 32_000));
            })
            .unwrap();
        machine
            .hardware_operation(18, |_, cx| dsp.sync(cx))
            .unwrap();
        assert!(!dsp.interrupt());
        assert_eq!(dsp.read(0, 4).0, Some(0xf654_3210));
        assert_eq!(dsp.read(4, 2).0, Some(0x9234));

        let snapshot = serde_json::to_vec(&dsp).unwrap();
        let mut dsp: Dsp = serde_json::from_slice(&snapshot).unwrap();
        assert_eq!(serde_json::to_vec(&dsp).unwrap(), snapshot);
        machine
            .hardware_operation(20, |_, cx| {
                dsp.write_control(u16::MAX, DSP_IRQ << 1 | HALT, cx);
                assert!(dsp.interrupt());
                assert_eq!(dsp.read(4, 4), (Some(0x9234_5678), true));
                dsp.write_control(u16::MAX, DSP_IRQ | RESET | HALT, cx);
                assert!(!dsp.interrupt());
                assert_eq!(dsp.read(0, 2).0.unwrap() & 0x8000, 0);
                assert_eq!(dsp.read(4, 2).0.unwrap() & 0x8000, 0);
            })
            .unwrap();

        let mut state = serde_json::to_value(dsp).unwrap();
        if request {
            let selection = state["uploads"][0]
                .as_object_mut()
                .unwrap()
                .remove("audio_hle")
                .unwrap();
            assert_eq!(selection["fallback_reason"], "unrecognized_upload");
            assert_eq!(selection["fallback_cycle"], 0);
            state.as_object_mut().unwrap().remove("audio_hle");
        }
        state
    };
    assert_eq!(check(false), check(true));
}

#[test]
fn play_report_counts_render_completions_without_double_counting_blocks() {
    let upload = DspUpload {
        length: 7456,
        sha256: "4d929790d1dc04648bdfb1848876e515dd2cbe6921ee48c34298f1021629935b".into(),
        destination: 0,
        start: 0,
        switch: None,
        audio_hle: None,
    };
    let mut selection = Selection::at_upload(&upload, Profile::GameCube, 0);
    assert!(
        selection
            .enable_play(&upload, Profile::GameCube, &[], 0)
            .is_some()
    );
    selection.complete_play(0, 486_000_000, true);
    selection.complete_play(24_300, 486_000_000, false);
    assert_eq!(selection.native_blocks, Some(1));
    assert_eq!(selection.play.unwrap().max_completion_us, 50);
}
