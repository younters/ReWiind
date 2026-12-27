//! A loopback phone through the desktop port resolver, the Remote latch and input replay
//! (spec 06c §§4, 6, 7.8). Only the DSU wire and the guest's output reports are synthetic.

use super::*;
use crate::desktop::{capture::parse_script, parse};
use alchemii_dsu::{
    DsuExtension, DsuPointerMode, DsuPose, DsuServerConfig, MSG_PAD_DATA, protocol,
};
use alchemii_real_remote::{output, parse_motion_plus};
use remote::ExtensionKind::{None as Bare, Nunchuk};
use std::net::UdpSocket;

fn gyro_calibration(guest: &mut remote::Remote, port: u8) -> [u8; 32] {
    guest.output(&output::read_memory(true, [port, 0, 0x20], 32, false));
    let mut cal = [0; 32];
    for (address, half) in [0x20, 0x30].into_iter().zip(cal.as_chunks_mut::<16>().0) {
        let reply = guest.poll().unwrap();
        assert_eq!(reply[0], 0x21);
        assert_eq!(&reply[3..6], &[0xF0, 0, address]);
        half.copy_from_slice(&reply[6..22]);
    }
    cal
}

#[test]
fn loopback_motion_plus_reaches_the_guest_and_replays_without_a_phone() {
    let mut args = parse(["--play"].map(Into::into)).unwrap();
    let ports = ports::Ports::read(&serde_json::json!({
        "controller_ports": {"motion_plus": [true]}
    }));
    start_remotes(
        &mut args.remote_extensions,
        &ports,
        &Default::default(),
        args.fast.play,
    );
    assert!(args.fast.play);
    let boot = args.remote_extensions[0];
    let selected = args.remote_extensions.map(|remote| remote.motion_plus);
    assert_eq!(selected, [true, false, false, false]);
    let mut guest = remote::Remote::new();
    guest.plug_extension(boot.kind, boot.motion_plus);
    assert_eq!(guest.extension(), (Bare, true));

    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut server = DsuServerConfig {
        port: socket.local_addr().unwrap().port(),
        ..Default::default()
    };
    let slot = &mut server.slots[1];
    slot.enabled = true;
    slot.auto = true;
    slot.target.player = 1;
    slot.extension = DsuExtension::Nunchuk;
    slot.motion.pose = Some(DsuPose::Pointing);
    slot.motion.calibration_sign = -1;
    slot.pointer.mode = DsuPointerMode::Gyro;
    slot.pointer.sensitivity = 2.0;
    slot.pointer.invert_x = true;
    slot.pointer.invert_y = true;
    let mut manager = DsuManager::new(Default::default());
    manager.apply_in_memory(vec![server.clone()]).unwrap();
    let (_, client) = socket.recv_from(&mut [0; 128]).unwrap();
    let mut counter = 0u32;
    let mut send = |gyro: Option<[f32; 3]>| {
        let mut body = [0; alchemii_dsu::PAD_BODY_BYTES];
        body[0] = 1;
        body[1] = if gyro.is_some() { 2 } else { 0 };
        body[2] = 2;
        body[11] = u8::from(gyro.is_some());
        counter += 1;
        body[12..16].copy_from_slice(&counter.to_le_bytes());
        body[17] = 0x48; // Phone A and R1 (hold the pointer at centre).
        body[20..24].fill(128);
        body[48..56].copy_from_slice(&1234_u64.to_le_bytes()); // Unchanged for gyro-only updates.
        body[60..64].copy_from_slice(&(-1.0_f32).to_le_bytes());
        let rates = gyro.unwrap_or_default().map(f32::to_le_bytes);
        body[68..].copy_from_slice(rates.as_flattened());
        let packet = protocol::encode_server_packet(42, MSG_PAD_DATA, &body);
        socket.send_to(&packet, client).unwrap();
    };

    let recorder = Rc::new(RefCell::new(InputRecorder::in_memory()));
    recorder.borrow_mut().boot_remotes(args.remote_extensions);
    let mut host = DesktopHost(
        Default::default(),
        Default::default(),
        None,
        Some(recorder.clone()),
    );
    let mapping = Mapping::new(None, None).unwrap();
    let mut sample = |manager: &mut DsuManager, field, expected: Option<[f32; 3]>| {
        let deadline = Instant::now() + Duration::from_secs(2);
        let (frame, resolved, routes) = loop {
            let (resolved, routes) = resolve_ports(&ports, None, None, manager);
            let frame = route_dsu(&manager.sample(), &resolved, selected);
            if frame.remotes[0].map(|r| r.mapped.rates) == expected {
                break (frame, resolved, routes);
            }
            assert!(
                Instant::now() < deadline,
                "field {field}: {frame:?}, expected {expected:?}"
            );
            thread::sleep(Duration::from_millis(5));
        };
        let inputs = std::array::from_fn(|slot| PortInputs::routed(&resolved, slot, |_| None));
        let input = UiInput {
            players: sample_routed_players(
                &mapping,
                &Shell::default(),
                inputs,
                &frame,
                &mut Default::default(),
                0.0,
                None,
                None,
            ),
            dsu_extensions: routed_dsu_extensions(
                &ports,
                manager.configured_remote_extensions(),
                &routes,
            ),
            ..Default::default()
        };
        assert_eq!(input.remote_topology(0, boot), (Bare, true));
        host.0.borrow_mut().update_input(&input);
        let latched = host.remote(0, field, 0).unwrap();
        assert_eq!(latched.extension.rates, expected.unwrap_or_default());
        latched
    };
    let normal = [21.0, 32.0, -45.0];
    let rates = [-32.0, -45.0, 21.0];
    send(Some(normal));
    let first = sample(&mut manager, 0, Some(rates));
    assert_eq!(first.buttons.0, remote::Buttons::A);
    assert_eq!(first.acceleration, [0.0, 0.0, 1.0]);
    assert_eq!(first.pointer, remote::Pointer::picture([0.5, 0.5]));
    send(Some([440.0, -100.0, -1000.0]));
    let fast = sample(&mut manager, 1, Some([100.0, -1000.0, 440.0]));
    assert_eq!(fast.pointer, first.pointer);

    // Read both ranges as a guest would, before and after activating MotionPlus.
    let inactive = gyro_calibration(&mut guest, 0xA6);
    guest.output(&output::write_register([0xA6, 0, 0xF0], &[0x55], false));
    guest.output(&output::write_register([0xA6, 0, 0xFE], &[4], false));
    guest.advance_time(20_000);
    for id in [0x22, 0x22, 0x20] {
        assert_eq!(guest.poll().unwrap()[0], id);
    }
    let cal = gyro_calibration(&mut guest, 0xA4);
    assert_eq!(cal, inactive);
    guest.output(&output::mode_report(true, 0x37, false));
    for input in [first, fast] {
        guest.set_input(input);
        let report = guest.poll().unwrap();
        assert_eq!(report[0], 0x37);
        let sample: &[u8; 6] = report[16..22].try_into().unwrap();
        let (decoded, passthrough) = parse_motion_plus(sample);
        assert!(!passthrough);
        let slow = [sample[3] & 2 != 0, sample[4] & 2 != 0, sample[3] & 1 != 0];
        for (axis, expected) in input.extension.rates.into_iter().enumerate() {
            assert!((decoded[axis] - expected).abs() < 0.2);
            // Independently recover each rate from its reported zero and reference.
            let half = &cal[if slow[axis] { 16 } else { 0 }..];
            let word = |i: usize| f64::from(u16::from_be_bytes([half[i], half[i + 1]])) / 4.0;
            let zero = word(2 * axis);
            let reference = word(6 + 2 * axis);
            let raw = u16::from_le_bytes([sample[axis], sample[axis + 3] >> 2]);
            let step = 6.0 * f64::from(half[12]) / (reference - zero);
            let measured = (f64::from(raw) - zero) * step;
            assert!((measured - f64::from(expected)).abs() <= step.abs());
        }
    }

    // Silence expires the contribution. The selection survives expiry and reconnect.
    let stale = sample(&mut manager, 2, None);
    assert_eq!(stale.buttons.0, 0);
    send(Some(normal));
    let reconnected = sample(&mut manager, 3, Some(rates));
    assert_eq!(reconnected, first);
    send(None);
    assert_eq!(sample(&mut manager, 4, None), stale);

    // An explicit None used to unplug MotionPlus. Off and uncalibrated Touch still pass gyro.
    server.slots[1].auto = false;
    server.slots[1].extension = DsuExtension::None;
    for (field, mode) in [(5, DsuPointerMode::Off), (6, DsuPointerMode::Touch)] {
        server.slots[1].pointer.mode = mode;
        manager.apply_in_memory(vec![server.clone()]).unwrap();
        send(Some(normal));
        assert_eq!(sample(&mut manager, field, Some(rates)).pointer, None);
    }
    server.slots[1].motion.enabled = false;
    manager.apply_in_memory(vec![server]).unwrap();
    send(Some(normal));
    let disabled = sample(&mut manager, 7, Some([0.0; 3]));
    assert_eq!(disabled.buttons.0, remote::Buttons::B);

    drop(manager);
    drop(socket);
    let text = recorder.borrow().to_script();
    assert_eq!(text.matches("remote-motion-plus").count(), 1);
    let script = parse_script(&text).unwrap();
    let mut replay = Arguments::default();
    script.apply_extensions(&mut replay);
    assert_eq!(replay.remote_extensions[0].kind, Bare);
    assert_eq!(script.remote_motion_plus(0, 0), Some(true));
    for (field, state) in [
        (0, first),
        (1, fast),
        (2, stale),
        (3, reconnected),
        (4, stale),
        (7, disabled),
    ] {
        assert_eq!(script.remote(0, field), Some(state));
    }
}

#[test]
fn saved_motion_plus_only_applies_in_live_wii_play_and_flags_only_last_one_run() {
    let ports = ports::Ports::read(&serde_json::json!({
        "controller_ports": {"motion_plus": [false, true], "extension": ["nunchuk", "classic"]}
    }));
    let launch = |options: &[&str], wii: bool| {
        let mut args = parse(options.iter().copied().map(Into::into)).unwrap();
        start_remotes(
            &mut args.remote_extensions,
            &ports,
            &Default::default(),
            wii && args.fast.play,
        );
        args.remote_extensions
            .map(|remote| (remote.kind, remote.motion_plus))
    };
    let selected = launch(
        &[
            "--play",
            "--remote-1-motion-plus",
            "--remote-1-extension",
            "none",
        ],
        true,
    );
    assert_eq!(selected[0], (Bare, true));
    assert_eq!(selected[1], (remote::ExtensionKind::Classic, true));
    let ordinary = launch(&["--play"], true);
    assert_eq!(ordinary[0], (Nunchuk, false));
    assert_eq!(ordinary[1], (remote::ExtensionKind::Classic, true));
    for other in [launch(&[], true), launch(&["--play"], false)] {
        assert!(other.into_iter().all(|(_, attached)| !attached));
    }
}

#[test]
fn changing_extensions_does_not_change_the_motion_plus_selection() {
    for flags in [vec!["--play"], vec!["--play", "--remote-2-motion-plus"]] {
        let selected = flags.len() == 2;
        let args = parse(flags.into_iter().map(Into::into)).unwrap();
        let boot = args.remote_extensions[1];
        assert!(!boot.given, "MotionPlus leaves the extension automatic");
        let mut input = UiInput::default();
        for kind in [Bare, Nunchuk, Bare] {
            input.emulated[1] = Some(kind);
            assert_eq!(input.remote_topology(1, boot), (kind, selected));
        }
        input.dsu_extensions[1] = Some(Nunchuk);
        assert_eq!(input.remote_topology(1, boot), (Nunchuk, selected));
    }
}
