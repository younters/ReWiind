use super::*;
use crate::remote::Buttons;

const HZ: u32 = 1_000_000;
const ADDR: [u8; 6] = [0x51, 0x4f, 0x50, 0xab, 0x17, 0];

struct Link {
    adapter: Adapter,
    now: u64,
}

impl Link {
    fn new() -> Self {
        let mut adapter = Adapter::new(crate::bluetooth::DEFAULT_ADDRESS);
        adapter.set_remote(0, Some(Input::default()), 0, HZ);
        Self { adapter, now: 0 }
    }

    fn command(&mut self, opcode: u16, parameters: &[u8], expected: &[u8]) {
        self.now += 100;
        let mut packet = opcode.to_le_bytes().to_vec();
        packet.push(parameters.len() as u8);
        packet.extend(parameters);
        assert!(self.adapter.command_ready(self.now, HZ, &packet).is_empty());
        assert_eq!(self.adapter.take_event(self.now).as_deref(), Some(expected));
    }

    fn at(&mut self, at: u64) {
        self.adapter.service_link(at, HZ);
        self.now = at;
    }

    fn event(&mut self, delay: u64, bytes: &[u8]) {
        assert!(self.adapter.take_event(self.now + delay - 1).is_none());
        self.at(self.now + delay);
        assert_eq!(self.adapter.take_event(self.now).as_deref(), Some(bytes));
    }

    fn status(&mut self, opcode: u16, parameters: &[u8], expected: u8) {
        let [lo, hi] = opcode.to_le_bytes();
        self.command(opcode, parameters, &[0x0f, 4, expected, 1, lo, hi]);
    }

    fn connect_outbound(&mut self) {
        self.status(0x0405, &[ADDR.as_slice(), &[0; 7]].concat(), 0);
        self.event(
            20_000,
            &[3, 11, 0, 1, 1, 0x51, 0x4f, 0x50, 0xab, 0x17, 0, 1, 0],
        );
    }

    fn acl(&mut self, cid: u16, payload: &[u8]) {
        self.now += 100;
        let mut bytes = vec![1, 0x21];
        bytes.extend((payload.len() as u16 + 4).to_le_bytes());
        bytes.extend((payload.len() as u16).to_le_bytes());
        bytes.extend(cid.to_le_bytes());
        bytes.extend(payload);
        self.adapter.bulk_out(self.now, HZ, &bytes);
        self.event(500, &[0x13, 5, 1, 1, 1, 1, 0]);
    }

    fn bulk(&mut self, cid: u16, payload: &[u8]) {
        let bytes = self.adapter.take_bulk(self.now).unwrap();
        let mut expected = vec![1, 0x21];
        expected.extend((payload.len() as u16 + 4).to_le_bytes());
        expected.extend((payload.len() as u16).to_le_bytes());
        expected.extend(cid.to_le_bytes());
        expected.extend(payload);
        assert_eq!(bytes, expected);
    }

    fn restore(&mut self) {
        let serialized = serde_json::to_vec(&self.adapter).unwrap();
        let restored = serde_json::from_slice(&serialized).unwrap();
        assert_eq!(self.adapter, restored);
        self.adapter = restored;
    }
}

#[test]
fn present_remote_hci_commands_have_exact_timed_events() {
    let mut link = Link::new();
    link.status(0x0419, &[ADDR.as_slice(), &[0; 4]].concat(), 0);
    let mut name = vec![7, 255, 0];
    name.extend(ADDR);
    name.extend(b"Nintendo RVL-CNT-01");
    name.resize(257, 0);
    link.event(1_000, &name);
    link.connect_outbound();
    let cases: &[(u16, &[u8], &[u8])] = &[
        (0x0413, &[1, 1, 1], &[8, 4, 0, 1, 1, 1]),
        (
            0x041b,
            &[1, 1],
            &[0x0b, 11, 0, 1, 1, 0xbc, 2, 4, 0x38, 8, 0, 0, 0],
        ),
        (0x041d, &[1, 1], &[0x0c, 8, 0, 1, 1, 2, 0xf, 0, 0x29, 2]),
        (0x041f, &[1, 1], &[0x1c, 5, 0, 1, 1, 0, 0]),
        (0x040f, &[1, 1, 0x18, 0xcc], &[0x1d, 5, 0, 1, 1, 0x18, 0xcc]),
        (
            0x080b,
            &[0x51, 0x4f, 0x50, 0xab, 0x17, 0, 1],
            &[0x12, 8, 0, 0x51, 0x4f, 0x50, 0xab, 0x17, 0, 1],
        ),
        (
            0x0803,
            &[1, 1, 8, 0, 8, 0, 1, 0, 0, 0],
            &[0x14, 6, 0, 1, 1, 2, 8, 0],
        ),
        (0x0804, &[1, 1], &[0x14, 6, 0, 1, 1, 0, 0, 0]),
        (
            0x0807,
            &[
                1, 1, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17,
            ],
            &[
                0x0d, 21, 0, 1, 1, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17,
            ],
        ),
    ];
    for &(opcode, parameters, event) in cases {
        link.status(opcode, parameters, 0);
        link.restore();
        link.event(1_000, event);
    }

    for opcode in [0x080d_u16, 0x0c28, 0x0c37] {
        let [lo, hi] = opcode.to_le_bytes();
        link.command(opcode, &[1, 1, 0, 0], &[0x0e, 6, 1, lo, hi, 0, 1, 1]);
    }
    link.command(0x0c2d, &[1, 1, 0], &[0x0e, 7, 1, 0x2d, 0x0c, 0, 1, 1, 0]);

    for negative in [true, false] {
        link.status(0x0411, &[1, 1], 0);
        link.event(1_000, &[0x17, 6, 0x51, 0x4f, 0x50, 0xab, 0x17, 0]);
        link.command(
            0x040c,
            &ADDR,
            &[&[0x0e, 10, 1, 0x0c, 4, 0], ADDR.as_slice()].concat(),
        );
        link.event(1_000, &[0x16, 6, 0x51, 0x4f, 0x50, 0xab, 0x17, 0]);
        let (reply, parameters) = if negative {
            (0x0e, ADDR.to_vec())
        } else {
            (0x0d, [&ADDR[..], &[0; 17][..]].concat())
        };
        link.restore();
        link.command(
            0x0400 | u16::from(reply),
            &parameters,
            &[&[0x0e, 10, 1, reply, 4, 0], ADDR.as_slice()].concat(),
        );
        if !negative {
            link.event(
                1_000,
                &[&[0x18, 23], ADDR.as_slice(), &[1; 16], &[0]].concat(),
            );
        }
        link.event(1_000, &[6, 3, if negative { 6 } else { 0 }, 1, 1]);
    }

    link.adapter.set_remote(0, None, link.now, HZ);
    assert_eq!(
        link.adapter.take_event(link.now),
        Some(vec![5, 4, 0, 1, 1, 0x15])
    );
}

#[test]
fn rejected_page_waits_ten_seconds_and_refused_channel_drops_the_link() {
    let mut link = Link::new();
    link.command(0x0c1a, &[2], &[0x0e, 4, 1, 0x1a, 0x0c, 0]);
    link.adapter.set_remote(
        0,
        Some(Input {
            buttons: Buttons(Buttons::B),
            ..Default::default()
        }),
        link.now,
        HZ,
    );
    link.at(link.now);
    let request = [4, 10, 0x51, 0x4f, 0x50, 0xab, 0x17, 0, 4, 0x25, 0, 1];
    assert_eq!(
        link.adapter.take_event(link.now).as_deref(),
        Some(request.as_slice())
    );
    link.status(0x040a, &[ADDR.as_slice(), &[0x0f]].concat(), 0);
    link.event(
        1_000,
        &[3, 11, 0x0f, 0, 0, 0x51, 0x4f, 0x50, 0xab, 0x17, 0, 1, 0],
    );
    assert_eq!(link.adapter.link_deadline(), Some(link.now + 9_999_000));
    link.restore();
    link.event(9_999_000, &request);

    link.status(0x0409, &[ADDR.as_slice(), &[1]].concat(), 0);
    link.event(
        1_000,
        &[3, 11, 0, 1, 1, 0x51, 0x4f, 0x50, 0xab, 0x17, 0, 1, 0],
    );
    let complete = link.now;
    link.at(complete + 1_999);
    assert!(!link.adapter.bulk_ready());
    link.at(complete + 2_000);
    link.bulk(1, &[2, 1, 4, 0, 0x11, 0, 0x40, 0]);
    let payload = [3, 1, 8, 0, 0, 0, 0x40, 0, 2, 0, 0, 0];
    let mut packet = vec![1, 0x21, 16, 0, 12, 0, 1, 0];
    packet.extend(payload);
    link.adapter.bulk_out(link.now, HZ, &packet);
    assert_eq!(
        link.adapter.take_event(link.now),
        Some(vec![5, 4, 0, 1, 1, 0x16])
    );
    link.event(500, &[0x13, 5, 1, 1, 1, 1, 0]);
    assert!(link.adapter.link_deadline().is_none());
}

fn open_channels(link: &mut Link) {
    link.connect_outbound();
    for (i, psm) in [0x11, 0x13, 1].into_iter().enumerate() {
        let local = 0x40 + i as u8;
        let peer = 0x70 + i as u8;
        let id = i as u8 + 1;
        link.acl(1, &[2, 0x90, 4, 0, psm, 0, peer, 0]);
        link.bulk(1, &[3, 0x90, 8, 0, local, 0, peer, 0, 0, 0, 0, 0]);
        link.bulk(1, &[4, id, 8, 0, peer, 0, 0, 0, 1, 2, 0x80, 2]);
        link.acl(1, &[4, 0x91, 4, 0, local, 0, 0, 0]);
        link.bulk(1, &[5, 0x91, 6, 0, peer, 0, 0, 0, 0, 0]);
        link.restore();
        link.acl(1, &[5, id, 6, 0, local, 0, 0, 0, 0, 0]);
    }
}

#[test]
fn program_opened_channels_handle_signalling_sdp_hid_and_sniff_cadence() {
    let mut link = Link::new();
    open_channels(&mut link);
    link.acl(0x42, &[2, 0x12, 0x34, 0, 0]);
    link.bulk(0x72, &[1, 0x12, 0x34, 0, 2, 0, 3]);
    for (request, response) in [
        (&[8, 5, 2, 0, 0xef, 0xfe][..], &[9, 5, 2, 0, 0xef, 0xfe][..]),
        (
            &[10, 6, 2, 0, 2, 0][..],
            &[11, 6, 8, 0, 2, 0, 0, 0, 0, 0, 0, 0][..],
        ),
        (&[10, 7, 2, 0, 3, 0][..], &[11, 7, 4, 0, 3, 0, 1, 0][..]),
        (&[0xff, 8, 0, 0][..], &[1, 8, 2, 0, 0, 0][..]),
        (
            &[6, 9, 4, 0, 0x42, 0, 0x72, 0][..],
            &[7, 9, 4, 0, 0x42, 0, 0x72, 0][..],
        ),
    ] {
        link.acl(1, request);
        link.bulk(1, response);
    }
    link.acl(0x40, &[0x42]);
    link.bulk(0x70, &[3]);
    link.acl(0x40, &[0x52, 0x12, 6, 0x31]);
    link.bulk(0x70, &[0]);

    link.status(0x0803, &[1, 1, 8, 0, 8, 0, 1, 0, 0, 0], 0);
    link.event(1_000, &[0x14, 6, 0, 1, 1, 2, 8, 0]);
    for payload in [
        &[0xa1, 0x30, 0, 0][..],
        &[0xa1, 0x22, 0, 0, 0x12, 0][..],
        &[0xa1, 0x31, 0, 0, 0x80, 0x80, 0x9a][..],
        &[0xa1, 0x31, 0, 0, 0x80, 0x80, 0x9a][..],
    ] {
        assert_eq!(link.adapter.link_deadline(), Some(link.now + 5_000));
        link.at(link.now + 5_000);
        link.bulk(0x71, payload);
    }
    assert_eq!(link.adapter.traffic().report_modes.get(&0x31), Some(&1));
}

fn setup_write(port: u8, offset: u8, value: u8) -> [u8; 23] {
    let mut packet = [0; 23];
    packet[..8].copy_from_slice(&[0xa2, 0x16, 4, port, 0, offset, 1, value]);
    packet
}

#[test]
fn motion_plus_setup_survives_ordinary_traffic_and_tracks_delayed_delivery() {
    use crate::remote::ExtensionKind;
    use serde_json::json;

    let mut link = Link::new();
    link.adapter
        .remote_mut(0)
        .plug_extension(ExtensionKind::None, true);
    // No adapter reset to clear a spurious status from the inactive attachment.
    open_channels(&mut link);
    let first = link.adapter.link_deadline().unwrap();
    link.at(first);
    link.bulk(0x71, &[0xa1, 0x30, 0, 0]);

    link.acl(0x41, &[0xa2, 0x12, 4, 0x33]);
    for i in 1..=130 {
        link.at(first + i * 10_000);
        let packet = link.adapter.take_bulk(link.now).unwrap();
        assert_eq!(&packet[8..10], &[0xa1, 0x33]);
    }
    let start = link.now;
    link.acl(0x41, &setup_write(0xa6, 0xf0, 0x55));
    link.acl(0x41, &setup_write(0xa6, 0xfe, 5));
    for i in 1..=4 {
        link.at(start + i * 10_000);
    }
    // Two write acknowledgements are ahead of the status. No data while stopped.
    link.bulk(0x71, &[0xa1, 0x22, 0, 0, 0x16, 0]);
    link.restore();
    link.bulk(0x71, &[0xa1, 0x22, 0, 0, 0x16, 0]);
    let interim = serde_json::to_value(link.adapter.traffic()).unwrap();
    assert_eq!(interim["remote_setup"][5]["delivered_cycle"], json!(null));
    link.bulk(0x71, &[0xa1, 0x20, 0, 0, 2, 0, 0, 200]);
    assert!(!link.adapter.bulk_ready());
    link.acl(0x41, &[0xa2, 0x12, 0, 0x37]);
    link.at(start + 50_000);
    let packet = link.adapter.take_bulk(link.now).unwrap();
    assert_eq!(&packet[8..10], &[0xa1, 0x37]);
    assert_eq!(&packet[25..], &[0x7f, 0x7f, 0x7f, 0x7f, 0x7e, 0x7e]);
    let traffic = serde_json::to_value(link.adapter.traffic()).unwrap();
    assert_eq!(traffic["first"].as_array().unwrap().len(), 128);
    assert_eq!(traffic["counts"]["hid_in"]["51"], 130);
    assert_eq!(traffic["report_modes"], json!({"51": 1, "55": 1}));
    assert_eq!(
        traffic["remote_setup"],
        json!([
            {"cycle":first, "remote":1, "event":"data_report", "report_id":48, "delivered_cycle":first},
            {"cycle":first+100, "remote":1, "event":"mode_request", "report_id":51, "continuous":true},
            {"cycle":first+10000, "remote":1, "event":"data_report", "report_id":51, "delivered_cycle":first+10000},
            {"cycle":start+100, "remote":1, "event":"initialize", "port":"motion", "phase":"start"},
            {"cycle":start+700, "remote":1, "event":"motion_plus_mode", "port":"motion", "mode":5},
            {"cycle":start+30000, "remote":1, "event":"status_report", "extension_present":true, "delivered_cycle":start+40000},
            {"cycle":start+40100, "remote":1, "event":"mode_request", "report_id":55, "continuous":false},
            {"cycle":start+50000, "remote":1, "event":"data_report", "report_id":55, "delivered_cycle":start+50000}
        ])
    );
    assert!(traffic.get("remote_setup_truncated").is_none());
}

#[test]
fn setup_records_the_device_at_request_time_across_deactivation() {
    use crate::remote::ExtensionKind;
    use serde_json::json;

    let mut link = Link::new();
    link.adapter
        .remote_mut(0)
        .plug_extension(ExtensionKind::None, true);
    open_channels(&mut link);
    let first = link.adapter.link_deadline().unwrap();
    link.at(first);
    link.bulk(0x71, &[0xa1, 0x30, 0, 0]);
    let identity = |port| [0xa2, 0x17, 4, port, 0, 0xfa, 0, 6];
    let calibration = |port| [0xa2, 0x17, 4, port, 0, 0x20, 0, 1];

    // Complete standard initialization while mode 5 is active with an empty back port.
    link.acl(0x41, &setup_write(0xa6, 0xf0, 0x55));
    link.acl(0x41, &setup_write(0xa6, 0xfe, 5));
    // Mode 5 takes the specified 20 ms to become active before initialization reads it.
    link.adapter.set_time(first + 20_700, HZ);
    link.acl(0x41, &setup_write(0xa4, 0xfb, 0));
    link.acl(0x41, &identity(0xa4));
    link.acl(0x41, &calibration(0xa4));
    link.acl(0x41, &identity(0xa6));

    // Deactivate and attach a Nunchuk before even the first reply can be delivered.
    link.acl(0x41, &setup_write(0xa4, 0xf0, 0x55));
    link.acl(0x41, &identity(0xa4));
    link.acl(0x41, &identity(0xa6));
    link.acl(0x41, &calibration(0xa6));
    link.adapter
        .remote_mut(0)
        .plug_extension(ExtensionKind::Nunchuk, true);
    link.acl(0x41, &setup_write(0xa4, 0xf0, 0x55));
    link.acl(0x41, &identity(0xa4));
    assert!(!link.adapter.bulk_ready());
    link.restore();

    let traffic = serde_json::to_value(link.adapter.traffic()).unwrap();
    let entries = traffic["remote_setup"].as_array().unwrap();
    assert_eq!(entries.len(), 13);
    assert_eq!(&entries[3..], json!([
        {"cycle":first+1300, "remote":1, "event":"initialize", "port":"standard", "phase":"complete"},
        {"cycle":first+1900, "remote":1, "event":"read_identity", "port":"standard", "device":"active_motion_plus", "mode":5},
        {"cycle":first+2500, "remote":1, "event":"read_calibration", "port":"standard", "device":"active_motion_plus", "mode":5},
        {"cycle":first+3100, "remote":1, "event":"read_identity", "port":"motion", "device":"absent"},
        {"cycle":first+3700, "remote":1, "event":"initialize", "port":"standard", "phase":"start"},
        {"cycle":first+4300, "remote":1, "event":"read_identity", "port":"standard", "device":"absent"},
        {"cycle":first+4900, "remote":1, "event":"read_identity", "port":"motion", "device":"inactive_motion_plus"},
        {"cycle":first+5500, "remote":1, "event":"read_calibration", "port":"motion", "device":"inactive_motion_plus"},
        {"cycle":first+6100, "remote":1, "event":"initialize", "port":"standard", "phase":"start"},
        {"cycle":first+6700, "remote":1, "event":"read_identity", "port":"standard", "device":"plain_extension"}
    ]).as_array().unwrap());

    // Check the actual identity replies independently of the diagnostic.
    let mut tick = first;
    let mut next = || {
        tick += 10_000;
        link.at(tick);
        let packet = link.adapter.take_bulk(tick).unwrap();
        assert_eq!(packet[8], 0xa1);
        packet[9..].to_vec()
    };
    let ack = [0x22, 0, 0, 0x16, 0];
    assert_eq!(next(), ack);
    assert_eq!(next(), ack);
    assert_eq!(next()[3] & 2, 2);
    assert_eq!(next(), ack);
    assert_eq!(
        &next()[..12],
        &[0x21, 0, 0, 0x50, 0, 0xfa, 0, 0, 0xa4, 0x20, 5, 5]
    );
    assert_eq!(&next()[..7], &[0x21, 0, 0, 0, 0, 0x20, 0x7d]);
    assert_eq!(&next()[..6], &[0x21, 0, 0, 0xf7, 0, 0xfa]);
    assert_eq!(next(), ack);
    for _ in 0..2 {
        assert_eq!(&next()[..4], &[0x20, 0, 0, 0]);
    }
    assert_eq!(&next()[..6], &[0x21, 0, 0, 0xf7, 0, 0xfa]);
    assert_eq!(
        &next()[..12],
        &[0x21, 0, 0, 0x50, 0, 0xfa, 0, 0, 0xa6, 0x20, 5, 5]
    );
    assert_eq!(&next()[..7], &[0x21, 0, 0, 0, 0, 0x20, 0x7d]);
    assert_eq!(&next()[..4], &[0x20, 0, 0, 2]);
    assert_eq!(next(), ack);
    assert_eq!(
        &next()[..12],
        &[0x21, 0, 0, 0x50, 0, 0xfa, 0, 0, 0xa4, 0x20, 0, 0]
    );
}

#[test]
fn setup_tracks_each_link_and_leaves_dropped_packets_undelivered() {
    let mut link = Link::new();
    open_channels(&mut link);
    // A second configured HID link with the same channel numbers on its own handle.
    link.adapter.peers[1] = link.adapter.peers[0].clone();
    let first = link.adapter.link_deadline().unwrap();
    link.at(first);
    link.at(first + 1_000);
    link.adapter.set_remote(0, None, link.now, HZ);
    assert_eq!(link.adapter.take_bulk(link.now).unwrap()[0], 2);
    assert!(!link.adapter.bulk_ready());
    let traffic = serde_json::to_value(link.adapter.traffic()).unwrap();
    assert_eq!(
        traffic["remote_setup"],
        serde_json::json!([
            {"cycle":first, "remote":1, "event":"data_report", "report_id":48, "delivered_cycle":null},
            {"cycle":first, "remote":2, "event":"data_report", "report_id":48, "delivered_cycle":first+1000}
        ])
    );
}

#[test]
fn a_status_request_marks_the_next_data_report_without_a_mode_change() {
    let mut link = Link::new();
    open_channels(&mut link);
    let first = link.adapter.link_deadline().unwrap();
    link.at(first);
    link.acl(0x41, &[0xa2, 0x12, 4, 0x30]);
    link.at(first + 10_000);
    link.at(first + 20_000);
    link.acl(0x41, &[0xa2, 0x15, 0]);
    for i in 3..=5 {
        link.at(first + i * 10_000);
    }
    link.restore();
    // The unread reports include two ordinary repeats that need no diagnostics.
    for (i, id) in [0x30, 0x30, 0x30, 0x20, 0x30, 0x30].into_iter().enumerate() {
        let packet = link.adapter.take_bulk(link.now + i as u64).unwrap();
        assert_eq!(packet[9], id);
    }
    let traffic = serde_json::to_value(link.adapter.traffic()).unwrap();
    let setup = traffic["remote_setup"].as_array().unwrap();
    assert_eq!(setup.len(), 6);
    assert_eq!(setup[0]["delivered_cycle"], link.now);
    assert_eq!(setup[2]["delivered_cycle"], link.now + 1);
    assert_eq!(setup[3]["event"], "status_request");
    assert_eq!(setup[4]["extension_present"], false);
    assert_eq!(setup[4]["delivered_cycle"], link.now + 3);
    assert_eq!(setup[5]["report_id"], 0x30);
    assert_eq!(setup[5]["delivered_cycle"], link.now + 4);
}

#[test]
fn overlapping_control_requests_preserve_the_remote_request() {
    let mut link = Link::new();
    link.connect_outbound();
    link.at(link.now + 2_000);
    link.bulk(1, &[2, 1, 4, 0, 0x11, 0, 0x40, 0]);
    link.acl(1, &[2, 0x90, 4, 0, 0x11, 0, 0x70, 0]);
    link.bulk(1, &[3, 0x90, 8, 0, 0x40, 0, 0x70, 0, 0, 0, 0, 0]);
    link.bulk(1, &[4, 2, 8, 0, 0x70, 0, 0, 0, 1, 2, 0x80, 2]);
    link.restore();
    link.acl(1, &[3, 1, 8, 0, 0, 0, 0x40, 0, 1, 0, 2, 0]);
    assert!(!link.adapter.bulk_ready());
    let packet = [
        1, 0x21, 16, 0, 12, 0, 1, 0, 3, 1, 8, 0, 0, 0, 0x40, 0, 2, 0, 0, 0,
    ];
    link.adapter.bulk_out(link.now, HZ, &packet);
    assert_eq!(
        link.adapter.take_event(link.now),
        Some(vec![5, 4, 0, 1, 1, 0x16])
    );
    let responses = &link.adapter.traffic().connection_responses;
    assert_eq!(responses.len(), 3);
    let fields = |response: &crate::bluetooth::ConnectionResponse| {
        (
            response.from_remote,
            response.handle,
            response.identifier,
            response.destination_cid,
            response.source_cid,
            response.result,
            response.status,
        )
    };
    assert_eq!(fields(&responses[0]), (true, 0x101, 0x90, 0x40, 0x70, 0, 0));
    assert_eq!(fields(&responses[1]), (false, 0x101, 1, 0, 0x40, 1, 2));
    assert_eq!(fields(&responses[2]), (false, 0x101, 1, 0, 0x40, 2, 0));
    assert_eq!(responses[2].cycle, link.now);
    link.restore();
}

#[test]
fn a_real_accessory_starts_and_ends_with_its_own_connection() {
    let lost = [5, 4, 0, 1, 1, 0x15];
    let mut link = Link::new();
    link.connect_outbound();
    let accessory = crate::remote::Accessory::new();
    link.adapter
        .set_remote_accessory(0, Some(accessory.clone()), link.now, HZ);
    assert_eq!(
        link.adapter.take_event(link.now).as_deref(),
        Some(&lost[..])
    );
    link.adapter
        .set_remote(0, Some(Input::default()), link.now, HZ);
    link.connect_outbound();
    // The same one again changes nothing.
    link.adapter
        .set_remote_accessory(0, Some(accessory.clone()), link.now, HZ);
    assert!(link.adapter.take_event(link.now).is_none());

    // A loaded state holds no connection to a real accessory: with the same one there, or
    // with none, the guest starts over.
    let saved = serde_json::to_vec(&link.adapter).unwrap();
    for present in [Some(accessory), None] {
        link.adapter = serde_json::from_slice(&saved).unwrap();
        link.adapter
            .set_remote_accessory(0, present.clone(), link.now, HZ);
        assert_eq!(
            link.adapter.take_event(link.now).as_deref(),
            Some(&lost[..])
        );
        assert!(link.adapter.remote(0).uses_accessory(present.as_ref()));
    }
}

#[test]
fn motion_plus_deadlines_wake_the_adapter_at_the_exact_time() {
    use crate::remote::ExtensionKind;

    let mut link = Link::new();
    let start = 1_000_000;
    link.adapter
        .set_remote(0, Some(Input::default()), start, HZ);
    let remote = link.adapter.remote_mut(0);
    remote.plug_extension(ExtensionKind::None, true);
    let mut write = [0u8; 22];
    write[..7].copy_from_slice(&[0x16, 4, 0xa6, 0, 0xf0, 1, 0x55]);
    remote.output(&write);
    write[..7].copy_from_slice(&[0x16, 4, 0xa6, 0, 0xfe, 1, 5]);
    remote.output(&write);
    while link.adapter.remote_mut(0).poll().is_some() {}
    let active = start + 20_000;
    assert_eq!(link.adapter.link_deadline(), Some(active));
    link.at(active - 1);
    assert_eq!(link.adapter.remote_mut(0).active_motion_plus_mode(), None);
    assert_eq!(link.adapter.link_deadline(), Some(active));
    link.at(active);
    assert_eq!(
        link.adapter.remote_mut(0).active_motion_plus_mode(),
        Some(5)
    );
    assert_eq!(
        link.adapter.remote_mut(0).poll().unwrap(),
        [0x20, 0, 0, 2, 0, 0, 200]
    );
    assert_eq!(link.adapter.remote_mut(0).poll(), None);
    let ready = active + 500_000;
    assert_eq!(link.adapter.link_deadline(), Some(ready));
    link.at(ready - 1);
    assert_eq!(link.adapter.link_deadline(), Some(ready));
    link.at(ready);
    assert_eq!(link.adapter.link_deadline(), None);
}
