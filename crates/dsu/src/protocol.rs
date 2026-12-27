//! DSU (cemuhook) UDP wire encoding, validation, and IEEE CRC-32 (spec 06c §2–3).

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 26760;
pub const CLIENT_MAGIC: &[u8; 4] = b"DSUC";
pub const SERVER_MAGIC: &[u8; 4] = b"DSUS";
pub const WIRE_VERSION: u16 = 1001;

pub const HEADER_BYTES: usize = 20;
pub const VERSION_BODY_BYTES: usize = 2;
pub const VERSION_PACKET_BYTES: usize = HEADER_BYTES + VERSION_BODY_BYTES;
pub const PORT_INFO_BODY_BYTES: usize = 12;
pub const PORT_INFO_PACKET_BYTES: usize = HEADER_BYTES + PORT_INFO_BODY_BYTES;
pub const PAD_BODY_BYTES: usize = 80;
pub const PAD_PACKET_BYTES: usize = HEADER_BYTES + PAD_BODY_BYTES;

pub const MSG_VERSION: u32 = 0x10_0000;
pub const MSG_PORT_INFO: u32 = 0x10_0001;
pub const MSG_PAD_DATA: u32 = 0x10_0002;

/// Battery status decoded from wire byte 30 (spec 06c §2).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Battery {
    #[default]
    Unavailable,
    NearlyEmpty,
    Low,
    Medium,
    High,
    Full,
    Charging,
    Charged,
    Unknown(u8),
}

impl Battery {
    pub fn from_wire(byte: u8) -> Self {
        match byte {
            0x00 => Self::Unavailable,
            0x01 => Self::NearlyEmpty,
            0x02 => Self::Low,
            0x03 => Self::Medium,
            0x04 => Self::High,
            0x05 => Self::Full,
            0xEE => Self::Charging,
            0xEF => Self::Charged,
            other => Self::Unknown(other),
        }
    }

    pub fn raw(self) -> u8 {
        match self {
            Self::Unavailable => 0x00,
            Self::NearlyEmpty => 0x01,
            Self::Low => 0x02,
            Self::Medium => 0x03,
            Self::High => 0x04,
            Self::Full => 0x05,
            Self::Charging => 0xEE,
            Self::Charged => 0xEF,
            Self::Unknown(byte) => byte,
        }
    }

    /// Human-readable battery description when known, or `None` when unavailable/unknown.
    pub fn label(self) -> Option<&'static str> {
        match self {
            Self::NearlyEmpty => Some("nearly_empty"),
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Full => Some("full"),
            Self::Charging => Some("charging"),
            Self::Charged => Some("charged"),
            Self::Unavailable | Self::Unknown(_) => None,
        }
    }
}

/// Slot metadata at offsets 20..31 in port info and pad data messages (spec 06c §2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotMetadata {
    /// Wire slot ID (0..=3).
    pub slot: u8,
    /// Wire state: 0 disconnected, 1 reserved, 2 connected.
    pub state: u8,
    /// Controller model metadata (0..=3 or unknown; informational only).
    pub model: u8,
    /// Transport metadata (0 unspecified, 1 USB, 2 Bluetooth; informational only).
    pub transport: u8,
    /// Six MAC bytes in wire order (all zero if unavailable).
    pub mac: [u8; 6],
    /// Battery byte decoded as `Battery`.
    pub battery: Battery,
}

/// One touch contact record (6 bytes, offsets 56 and 62 in pad data).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TouchPoint {
    pub active: bool,
    pub id: u8,
    pub x: u16,
    pub y: u16,
}

/// How many inputs [`PadReport::menu_values`] has.
pub const MENU_VALUES: usize = 19;

/// Validated pad data report (80-byte body after the 20-byte header, spec 06c §2).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PadReport {
    pub meta: SlotMetadata,
    /// Offset 31: connection flag (`false` down, `true` up).
    pub connected: bool,
    /// Offset 32..36: wrapping u32 packet counter for this client.
    pub packet_counter: u32,
    /// Offset 36: bits 7..0 = Left, Down, Right, Up, Options, R3, L3, Share.
    pub buttons1: u8,
    /// Offset 37: bits 7..0 = Y, B, A, X, R1, L1, R2, L2.
    pub buttons2: u8,
    /// Offset 38: Home button.
    pub home: bool,
    /// Offset 39: Touch click button.
    pub touch_click: bool,
    /// Offsets 40..42: Left stick X, Y (0..=255, centre 128, right/up positive).
    pub left_stick: [u8; 2],
    /// Offsets 42..44: Right stick X, Y (0..=255, centre 128, right/up positive).
    pub right_stick: [u8; 2],
    /// Offsets 44..56: Analog Left, Down, Right, Up, Y, B, A, X, R1, L1, R2, L2.
    pub analog: [u8; 12],
    /// Offsets 56..68: Two touch contact records.
    pub touches: [TouchPoint; 2],
    /// Offsets 68..76: Motion timestamp in microseconds.
    pub motion_timestamp_us: u64,
    /// Offsets 76..88: Accelerometer X, Y, Z in g (finite).
    pub accel: [f32; 3],
    /// Offsets 88..100: Gyro pitch, yaw, roll in degrees per second (finite).
    pub gyro: [f32; 3],
    /// Exact validated 80-byte pad body for loopback relay streaming.
    pub raw_body: [u8; PAD_BODY_BYTES],
}

impl PadReport {
    /// Whether this report supplies live controller input (slot state == 2 and connection flag == 1).
    pub fn is_live(&self) -> bool {
        self.meta.state == 2 && self.connected
    }

    /// The report with its bottom button as A, its right one as B, its left one as X and its
    /// top one as Y: the wire names them the other way round (spec 06c §4).
    pub fn a_at_bottom(&self) -> Self {
        let mut report = *self;
        // Bits 7..4 are Y, B, A, X, so each pair trades places: read them backwards.
        let faces = (report.buttons2 & 0xF0).reverse_bits() << 4;
        report.buttons2 = faces | report.buttons2 & 0x0F;
        report.analog[4..8].reverse();
        report
    }

    /// The report of a phone that shows a Wii Remote, with its buttons named as
    /// [`crate::mapping::map_remote`] reads them: it sends A as the bottom button, B as the
    /// left, 1 as the top and 2 as the right one (spec 06c §4).
    pub fn as_wii_remote(&self) -> Self {
        let mut report = *self;
        let on = |bit: u8, to: u8| if self.buttons2 & bit != 0 { to } else { 0 };
        report.buttons2 = self.buttons2 & 0x0F
            | on(0x40, 0x20)
            | on(0x80, 0x40)
            | on(0x10, 0x80)
            | on(0x20, 0x10);
        report
    }

    /// The report as one controller of a menu (spec 06c §4): the bindings' order of
    /// `alchemii_gui::pads`, buttons 0 or 1 and axes -1 to 1. The D-pad keeps the direction it
    /// is shown in, however the phone is held.
    ///
    /// `a_at_bottom` tells which button is A. A `phone` shows B on the right, or on the left
    /// while it shows a Wii Remote; nothing in the report says which, so both go back.
    pub fn menu_values(&self, a_at_bottom: bool, phone: bool) -> [f32; MENU_VALUES] {
        const LEFT: u8 = 0x80;
        const BOTTOM: u8 = 0x40;
        const RIGHT: u8 = 0x20;
        let (a, b) = match (a_at_bottom, phone) {
            (true, true) => (BOTTOM, LEFT | RIGHT),
            (true, false) => (BOTTOM, RIGHT),
            (false, _) => (RIGHT, BOTTOM),
        };
        let [first, second] = [self.buttons1, self.buttons2];
        let mut values = [0.; MENU_VALUES];
        for (index, on) in [
            (0, second & a != 0),
            (1, second & b != 0),
            (4, first & 0x08 != 0),
            (5, first & 0x80 != 0),
            (6, first & 0x20 != 0),
            (7, first & 0x40 != 0),
            (8, first & 0x10 != 0),
            (9, second & 0x08 != 0),
            (16, second & 0x04 != 0),
            (18, self.home),
        ] {
            values[index] = f32::from(u8::from(on));
        }
        values[12] = crate::mapping::stick_axis(self.left_stick[0]);
        values[13] = crate::mapping::stick_axis(self.left_stick[1]);
        values
    }

    pub fn analog_a(&self) -> u8 {
        self.analog[6]
    }

    pub fn analog_b(&self) -> u8 {
        self.analog[5]
    }

    pub fn analog_r2(&self) -> u8 {
        self.analog[10]
    }

    pub fn analog_l2(&self) -> u8 {
        self.analog[11]
    }
}

/// Decoded body of a valid `DSUS` server message.
#[derive(Clone, Debug, PartialEq)]
pub enum ServerMessage {
    Version {
        max_version: u16,
    },
    PortInfo(SlotMetadata),
    /// An all-zero 12-byte port-info body allowed by the protocol for an absent controller.
    PortInfoAmbiguous,
    PadData(Box<PadReport>),
}

/// A validated `DSUS` server packet with its sender ID and message body.
#[derive(Clone, Debug, PartialEq)]
pub struct ServerPacket {
    pub server_id: u32,
    pub message: ServerMessage,
}

/// Standard IEEE CRC-32 (polynomial 0xEDB88320).
pub fn crc32(bytes: &[u8]) -> u32 {
    !crc32_update(!0u32, bytes)
}

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
        }
    }
    crc
}

fn verify_packet_crc(declared: &[u8]) -> bool {
    if declared.len() < HEADER_BYTES {
        return false;
    }
    let expected = u32::from_le_bytes([declared[8], declared[9], declared[10], declared[11]]);
    let mut crc = !0u32;
    crc = crc32_update(crc, &declared[..8]);
    crc = crc32_update(crc, &[0u8; 4]);
    crc = crc32_update(crc, &declared[12..]);
    !crc == expected
}

/// Wrapping counter comparison: a forward distance of 1 through 2^31 - 1 is newer (spec 06c §3).
pub fn is_newer_counter(new: u32, old: u32) -> bool {
    let diff = new.wrapping_sub(old);
    (1..=0x7FFF_FFFF).contains(&diff)
}

fn write_header(buf: &mut [u8], client_id: u32, msg_type: u32, body_len: usize) {
    let declared_len = (4 + body_len) as u16;
    buf[0..4].copy_from_slice(CLIENT_MAGIC);
    buf[4..6].copy_from_slice(&WIRE_VERSION.to_le_bytes());
    buf[6..8].copy_from_slice(&declared_len.to_le_bytes());
    buf[8..12].fill(0);
    buf[12..16].copy_from_slice(&client_id.to_le_bytes());
    buf[16..20].copy_from_slice(&msg_type.to_le_bytes());
}

fn finalize_crc(buf: &mut [u8]) {
    let crc = crc32(buf);
    buf[8..12].copy_from_slice(&crc.to_le_bytes());
}

/// Encodes a `0x100000` version probe request (20 bytes).
pub fn encode_version_request(client_id: u32) -> [u8; HEADER_BYTES] {
    let mut buf = [0u8; HEADER_BYTES];
    write_header(&mut buf, client_id, MSG_VERSION, 0);
    finalize_crc(&mut buf);
    buf
}

/// Encodes a `0x100001` port-info request for 1..=4 wire slot IDs (0..=3).
/// Returns `None` if `slots` is empty, has more than 4 entries, or contains a slot > 3.
pub fn encode_port_info_request(client_id: u32, slots: &[u8]) -> Option<Vec<u8>> {
    if slots.is_empty() || slots.len() > 4 || slots.iter().any(|&slot| slot > 3) {
        return None;
    }
    let body_len = 4 + slots.len();
    let mut buf = vec![0u8; HEADER_BYTES + body_len];
    write_header(&mut buf, client_id, MSG_PORT_INFO, body_len);
    buf[20..24].copy_from_slice(&(slots.len() as i32).to_le_bytes());
    buf[24..24 + slots.len()].copy_from_slice(slots);
    finalize_crc(&mut buf);
    Some(buf)
}

/// Encodes a `0x100002` pad-data registration/renewal request (28 bytes).
/// Flag 1 selects by slot, flag 2 selects by MAC, 0 subscribes to all.
pub fn encode_pad_data_request(client_id: u32, flags: u8, slot: u8, mac: [u8; 6]) -> [u8; 28] {
    let mut buf = [0u8; 28];
    write_header(&mut buf, client_id, MSG_PAD_DATA, 8);
    buf[20] = flags;
    buf[21] = slot;
    buf[22..28].copy_from_slice(&mac);
    finalize_crc(&mut buf);
    buf
}

fn parse_bool(byte: u8) -> Option<bool> {
    match byte {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

fn parse_slot_metadata(bytes: &[u8]) -> Option<SlotMetadata> {
    if bytes.len() < 11 {
        return None;
    }
    let slot = bytes[0];
    let state = bytes[1];
    if slot > 3 || state > 2 {
        return None;
    }
    let mut mac = [0u8; 6];
    mac.copy_from_slice(&bytes[4..10]);
    Some(SlotMetadata {
        slot,
        state,
        model: bytes[2],
        transport: bytes[3],
        mac,
        battery: Battery::from_wire(bytes[10]),
    })
}

fn parse_touch(bytes: &[u8]) -> TouchPoint {
    let active = bytes[0] != 0;
    let id = bytes[1];
    let x = u16::from_le_bytes([bytes[2], bytes[3]]);
    let y = u16::from_le_bytes([bytes[4], bytes[5]]);
    TouchPoint { active, id, x, y }
}

fn parse_f32_le(bytes: &[u8]) -> Option<f32> {
    let value = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    value.is_finite().then_some(value)
}

/// Parses and strictly validates one `DSUS` server datagram (spec 06c §2–3).
/// For a longer datagram, only the declared prefix is validated and parsed.
pub fn parse_server_message(datagram: &[u8]) -> Option<ServerPacket> {
    if datagram.len() < HEADER_BYTES || &datagram[0..4] != SERVER_MAGIC {
        return None;
    }
    let version = u16::from_le_bytes([datagram[4], datagram[5]]);
    if version != WIRE_VERSION {
        return None;
    }
    let declared_len = usize::from(u16::from_le_bytes([datagram[6], datagram[7]]));
    if declared_len < 4 {
        return None;
    }
    let total_len = 16usize.checked_add(declared_len)?;
    if datagram.len() < total_len {
        return None;
    }
    let declared = &datagram[..total_len];
    if !verify_packet_crc(declared) {
        return None;
    }
    let server_id = u32::from_le_bytes([declared[12], declared[13], declared[14], declared[15]]);
    let msg_type = u32::from_le_bytes([declared[16], declared[17], declared[18], declared[19]]);
    let body = &declared[HEADER_BYTES..];

    let message = match msg_type {
        MSG_VERSION => {
            if body.len() != VERSION_BODY_BYTES {
                return None;
            }
            let max_version = u16::from_le_bytes([body[0], body[1]]);
            ServerMessage::Version { max_version }
        }
        MSG_PORT_INFO => {
            if body.len() != PORT_INFO_BODY_BYTES || body[11] != 0 {
                return None;
            }
            if body == [0u8; PORT_INFO_BODY_BYTES] {
                ServerMessage::PortInfoAmbiguous
            } else {
                ServerMessage::PortInfo(parse_slot_metadata(&body[..11])?)
            }
        }
        MSG_PAD_DATA => {
            if body.len() != PAD_BODY_BYTES {
                return None;
            }
            let meta = parse_slot_metadata(&body[..11])?;
            let connected = parse_bool(body[11])?;
            let packet_counter = u32::from_le_bytes([body[12], body[13], body[14], body[15]]);
            let buttons1 = body[16];
            let buttons2 = body[17];
            // Senders disagree on "pressed" here: one iPhone app sends 255 for HOME.
            let home = body[18] != 0;
            let touch_click = body[19] != 0;
            let left_stick = [body[20], body[21]];
            let right_stick = [body[22], body[23]];
            let mut analog = [0u8; 12];
            analog.copy_from_slice(&body[24..36]);
            let touches = [parse_touch(&body[36..42]), parse_touch(&body[42..48])];
            let motion_timestamp_us = u64::from_le_bytes([
                body[48], body[49], body[50], body[51], body[52], body[53], body[54], body[55],
            ]);
            let accel = [
                parse_f32_le(&body[56..60])?,
                parse_f32_le(&body[60..64])?,
                parse_f32_le(&body[64..68])?,
            ];
            let gyro = [
                parse_f32_le(&body[68..72])?,
                parse_f32_le(&body[72..76])?,
                parse_f32_le(&body[76..80])?,
            ];
            let mut raw_body = [0u8; PAD_BODY_BYTES];
            raw_body.copy_from_slice(body);
            ServerMessage::PadData(Box::new(PadReport {
                meta,
                connected,
                packet_counter,
                buttons1,
                buttons2,
                home,
                touch_click,
                left_stick,
                right_stick,
                analog,
                touches,
                motion_timestamp_us,
                accel,
                gyro,
                raw_body,
            }))
        }
        _ => return None,
    };

    Some(ServerPacket { server_id, message })
}

/// Encodes one `DSUS` server message: the fake phones of the tests, here and in the crates
/// that use this one. The product only ever receives these.
#[doc(hidden)]
pub fn encode_server_packet(server_id: u32, msg_type: u32, body: &[u8]) -> Vec<u8> {
    let declared_len = (4 + body.len()) as u16;
    let mut buf = vec![0u8; HEADER_BYTES + body.len()];
    buf[0..4].copy_from_slice(SERVER_MAGIC);
    buf[4..6].copy_from_slice(&WIRE_VERSION.to_le_bytes());
    buf[6..8].copy_from_slice(&declared_len.to_le_bytes());
    buf[8..12].fill(0);
    buf[12..16].copy_from_slice(&server_id.to_le_bytes());
    buf[16..20].copy_from_slice(&msg_type.to_le_bytes());
    buf[20..].copy_from_slice(body);
    finalize_crc(&mut buf);
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spec 06c §6 item 2: exact CRC test vectors.
    #[test]
    fn a_menu_reads_a_and_b_wherever_the_sender_has_them() {
        let mut body = [0u8; PAD_BODY_BYTES];
        body[..12].copy_from_slice(&[0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 5, 1]);
        body[20..24].fill(128);
        let read = |buttons: [u8; 2], a_at_bottom, phone| {
            let mut body = body;
            body[16..18].copy_from_slice(&buttons);
            body[21] = 255;
            let bytes = encode_server_packet(1, MSG_PAD_DATA, &body);
            let ServerMessage::PadData(report) = parse_server_message(&bytes).unwrap().message
            else {
                panic!("not a pad");
            };
            let values = report.menu_values(a_at_bottom, phone);
            assert_eq!([values[12], values[13]], [0., 1.]);
            let on: Vec<_> = (0..12).filter(|&n| values[n] > 0.5).collect();
            on
        };
        let (left, bottom, right) = ([0, 0x80], [0, 0x40], [0, 0x20]);
        // A phone: A at the bottom, B at the right or, as a Wii Remote, at the left.
        assert_eq!(read(bottom, true, true), [0]);
        assert_eq!(read(right, true, true), [1]);
        assert_eq!(read(left, true, true), [1]);
        // Other senders name their buttons by place, or say that A is at the bottom.
        assert_eq!(read(right, false, false), [0]);
        assert_eq!(read(bottom, false, false), [1]);
        assert_eq!(read(right, true, false), [1]);
        assert_eq!(read(left, true, false), [0usize; 0]);
        // Up, right, down, left as shown, and Options.
        for (bit, index) in [(0x10, 8), (0x20, 6), (0x40, 7), (0x80, 5), (0x08, 4)] {
            assert_eq!(read([bit, 0], true, true), [index]);
        }
    }

    #[test]
    fn crc_vectors_match_spec() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

        let version_req = encode_version_request(0x0102_0304);
        assert_eq!(version_req.len(), 20);
        assert_eq!(
            u32::from_le_bytes(version_req[8..12].try_into().unwrap()),
            0xC80A_F7E4
        );

        let slot3_reg = encode_pad_data_request(0x0102_0304, 1, 3, [0; 6]);
        assert_eq!(slot3_reg.len(), 28);
        assert_eq!(
            u32::from_le_bytes(slot3_reg[8..12].try_into().unwrap()),
            0x13A5_D245
        );
    }

    #[test]
    fn port_info_request_encodes_requested_slots() {
        let packet = encode_port_info_request(0x1122_3344, &[0, 2]).unwrap();
        assert_eq!(packet.len(), 26);
        assert_eq!(&packet[0..4], b"DSUC");
        assert_eq!(u16::from_le_bytes([packet[4], packet[5]]), 1001);
        assert_eq!(u16::from_le_bytes([packet[6], packet[7]]), 10);
        assert_eq!(i32::from_le_bytes(packet[20..24].try_into().unwrap()), 2);
        assert_eq!(&packet[24..26], &[0, 2]);
        assert!(verify_packet_crc(&packet));
        assert!(encode_port_info_request(1, &[]).is_none());
        assert!(encode_port_info_request(1, &[0, 1, 2, 3, 0]).is_none());
        assert!(encode_port_info_request(1, &[4]).is_none());
    }

    #[test]
    fn server_layouts_trailing_bytes_and_unknown_metadata_accepted() {
        // Version reply with trailing bytes after declared length.
        let mut ver = encode_server_packet(42, MSG_VERSION, &1001u16.to_le_bytes());
        ver.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        let parsed = parse_server_message(&ver).unwrap();
        assert_eq!(parsed.server_id, 42);
        assert_eq!(parsed.message, ServerMessage::Version { max_version: 1001 });

        // Port info reply with unknown model/transport/battery metadata.
        let port_body = [2, 2, 99, 77, 1, 2, 3, 4, 5, 6, 0xAB, 0];
        let port_pkt = encode_server_packet(42, MSG_PORT_INFO, &port_body);
        match parse_server_message(&port_pkt).unwrap().message {
            ServerMessage::PortInfo(meta) => {
                assert_eq!(meta.slot, 2);
                assert_eq!(meta.state, 2);
                assert_eq!(meta.model, 99);
                assert_eq!(meta.transport, 77);
                assert_eq!(meta.battery, Battery::Unknown(0xAB));
            }
            other => panic!("unexpected {other:?}"),
        }

        // All-zero port info is ambiguous, not an error.
        let zero_port = encode_server_packet(42, MSG_PORT_INFO, &[0; 12]);
        assert_eq!(
            parse_server_message(&zero_port).unwrap().message,
            ServerMessage::PortInfoAmbiguous
        );

        // Non-zero trailing byte in port info is rejected.
        let mut bad_port = port_body;
        bad_port[11] = 1;
        assert!(
            parse_server_message(&encode_server_packet(42, MSG_PORT_INFO, &bad_port)).is_none()
        );

        // Valid pad report.
        let mut body = [0u8; PAD_BODY_BYTES];
        body[0] = 1; // slot 1
        body[1] = 2; // connected
        body[10] = 0xEE; // charging
        body[11] = 1; // connection up
        body[12..16].copy_from_slice(&7u32.to_le_bytes());
        body[56..60].copy_from_slice(&0.0f32.to_le_bytes());
        body[60..64].copy_from_slice(&1.0f32.to_le_bytes());
        body[64..68].copy_from_slice(&0.0f32.to_le_bytes());
        let mut pad_pkt = encode_server_packet(99, MSG_PAD_DATA, &body);
        pad_pkt.extend_from_slice(&[1, 2, 3]);
        match parse_server_message(&pad_pkt).unwrap().message {
            ServerMessage::PadData(report) => {
                assert_eq!(report.meta.slot, 1);
                assert_eq!(report.meta.battery, Battery::Charging);
                assert!(report.is_live());
                assert_eq!(report.packet_counter, 7);
                assert_eq!(report.accel, [0.0, 1.0, 0.0]);
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn malformed_and_seeded_fuzz_packets_never_panic_or_validate_invalid_bodies() {
        let mut valid_body = [0u8; PAD_BODY_BYTES];
        valid_body[0] = 0;
        valid_body[1] = 2;
        valid_body[11] = 1;
        let valid_pad = encode_server_packet(1, MSG_PAD_DATA, &valid_body);

        // Unsupported version
        let mut bad_ver = valid_pad.clone();
        bad_ver[4..6].copy_from_slice(&1002u16.to_le_bytes());
        finalize_crc(&mut bad_ver);
        assert!(parse_server_message(&bad_ver).is_none());

        // Unknown message type
        let unknown_type = encode_server_packet(1, 0x10_0003, &[0; 8]);
        assert!(parse_server_message(&unknown_type).is_none());

        // Invalid slot, state, boolean fields, and nonfinite floats with valid CRC.
        for (offset, val) in [
            (0usize, 4u8), // slot > 3
            (1, 3),        // state > 2
            (11, 2),       // connection flag not 0/1
        ] {
            let mut body = valid_body;
            body[offset] = val;
            assert!(
                parse_server_message(&encode_server_packet(1, MSG_PAD_DATA, &body)).is_none(),
                "offset {offset} = {val} must be rejected"
            );
        }
        // Any nonzero value is a press or a touch.
        for value in [1, 255] {
            let mut body = valid_body;
            for offset in [18, 19, 36, 42] {
                body[offset] = value;
            }
            let packet = encode_server_packet(1, MSG_PAD_DATA, &body);
            let Some(ServerPacket {
                message: ServerMessage::PadData(report),
                ..
            }) = parse_server_message(&packet)
            else {
                panic!("{value} is a valid button value");
            };
            assert!(report.home && report.touch_click);
            assert!(report.touches.iter().all(|touch| touch.active));
        }
        for float_offset in [56usize, 60, 64, 68, 72, 76] {
            for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
                let mut body = valid_body;
                body[float_offset..float_offset + 4].copy_from_slice(&bad.to_le_bytes());
                assert!(
                    parse_server_message(&encode_server_packet(1, MSG_PAD_DATA, &body)).is_none(),
                    "nonfinite {bad} at {float_offset} must be rejected"
                );
            }
        }

        // Wrong lengths for each message type with valid CRC.
        assert!(parse_server_message(&encode_server_packet(1, MSG_VERSION, &[0])).is_none());
        assert!(parse_server_message(&encode_server_packet(1, MSG_VERSION, &[0; 3])).is_none());
        assert!(parse_server_message(&encode_server_packet(1, MSG_PORT_INFO, &[0; 11])).is_none());
        assert!(parse_server_message(&encode_server_packet(1, MSG_PORT_INFO, &[0; 13])).is_none());
        assert!(parse_server_message(&encode_server_packet(1, MSG_PAD_DATA, &[0; 79])).is_none());
        assert!(parse_server_message(&encode_server_packet(1, MSG_PAD_DATA, &[0; 81])).is_none());

        // Fixed-seed xorshift64 fuzzing over random bytes and mutated valid packets.
        let mut seed = 0x5EED_06C0_D500_0001u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..5_000 {
            let len = (next() as usize) % 256;
            let mut buf = vec![0u8; len];
            for byte in &mut buf {
                *byte = next() as u8;
            }
            let _ = parse_server_message(&buf);
        }
        // Mutate valid packet and also test CRC-valid mutated bodies.
        for _ in 0..2_000 {
            let mut pkt = valid_pad.clone();
            let mutations = 1 + (next() as usize) % 4;
            for _ in 0..mutations {
                let idx = (next() as usize) % pkt.len();
                pkt[idx] ^= (next() as u8).max(1);
            }
            // Without fixing CRC, mutated packet must be rejected.
            assert!(parse_server_message(&pkt).is_none());

            // Now with valid header + recomputed CRC, parser must never panic and any
            // accepted packet must satisfy all invariants.
            let mut body = valid_body;
            for _ in 0..mutations {
                let idx = (next() as usize) % body.len();
                body[idx] = next() as u8;
            }
            let recrc = encode_server_packet(1, MSG_PAD_DATA, &body);
            if let Some(ServerPacket {
                message: ServerMessage::PadData(report),
                ..
            }) = parse_server_message(&recrc)
            {
                assert!(report.meta.slot <= 3);
                assert!(report.meta.state <= 2);
                assert!(report.accel.iter().all(|v| v.is_finite()));
                assert!(report.gyro.iter().all(|v| v.is_finite()));
            }
        }
    }

    #[test]
    fn wrapping_counter_ordering_handles_wrap_and_duplicates() {
        assert!(is_newer_counter(1, 0));
        assert!(!is_newer_counter(0, 0));
        assert!(!is_newer_counter(0, 1));
        assert!(is_newer_counter(0, u32::MAX));
        assert!(is_newer_counter(5, u32::MAX - 2));
        assert!(!is_newer_counter(u32::MAX, 0));
        assert!(is_newer_counter(0x7FFF_FFFF, 0));
        assert!(!is_newer_counter(0x8000_0000, 0));
    }
}
