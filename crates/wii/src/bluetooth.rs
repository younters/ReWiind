mod l2cap;
mod link;
mod setup;

use link::Peer;
pub use link::{REMOTE_NAME, remote_address};

use serde::{Deserialize, Serialize};

pub const DEFAULT_ADDRESS: [u8; 6] = [0x00, 0x1A, 0x7D, 0x50, 0x4F, 0x52];

const RESPONSE_DELAY: u64 = 100;
const CONNECTION_DELAY: u64 = 5_120_000;
const MAX_STORED_LINK_KEYS: usize = 255;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Event {
    ready: u64,
    packet: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct StoredKey {
    address: [u8; 6],
    key: [u8; 16],
}

mod local_name_serde {
    use serde::ser::SerializeSeq;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S>(bytes: &[u8; 248], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut sequence = serializer.serialize_seq(Some(bytes.len()))?;
        for byte in bytes {
            sequence.serialize_element(byte)?;
        }
        sequence.end()
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<[u8; 248], D::Error>
    where
        D: Deserializer<'de>,
    {
        let bytes = Vec::<u8>::deserialize(deserializer)?;
        let length = bytes.len();
        bytes.try_into().map_err(|_| {
            serde::de::Error::custom(format_args!("expected 248 local-name bytes, got {length}"))
        })
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Settings {
    #[serde(with = "local_name_serde")]
    local_name: [u8; 248],
    class_of_device: [u8; 3],
    scan_enable: u8,
    pin_type: u8,
    event_mask: [u8; 8],
    event_filter: u8,
    connection_accept_timeout: u16,
    page_timeout: u16,
    page_scan_activity: [u8; 4],
    inquiry_scan_activity: [u8; 4],
    authentication_enable: u8,
    encryption_mode: u8,
    voice_setting: [u8; 2],
    flow_control: u8,
    host_buffer_size: [u8; 7],
    current_access_codes: u8,
    inquiry_scan_type: u8,
    inquiry_mode: u8,
    page_scan_type: u8,
    default_link_policy: [u8; 2],
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            local_name: [0; 248],
            class_of_device: [0; 3],
            scan_enable: 0,
            pin_type: 0,
            event_mask: [0; 8],
            event_filter: 0,
            connection_accept_timeout: 0,
            page_timeout: 0,
            page_scan_activity: [0; 4],
            inquiry_scan_activity: [0; 4],
            authentication_enable: 0,
            encryption_mode: 0,
            voice_setting: [0; 2],
            flow_control: 0,
            host_buffer_size: [0; 7],
            current_access_codes: 0,
            inquiry_scan_type: 0,
            inquiry_mode: 0,
            page_scan_type: 0,
            default_link_policy: [0; 2],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Adapter {
    address: [u8; 6],
    settings: Settings,
    events: Vec<Event>,
    stored_keys: Vec<StoredKey>,
    counts: Vec<(u16, u64)>,
    reported_unknown: Vec<u16>,
    reported_bad_length: Vec<u16>,
    #[serde(default)]
    peers: [Peer; 4],
    #[serde(default)]
    bulk: std::collections::VecDeque<Vec<u8>>,
    #[serde(default)]
    traffic: Traffic,
}

impl Adapter {
    pub fn remote_connected(&self, index: usize) -> bool {
        self.peers[index].connected_now()
    }

    pub fn new(address: [u8; 6]) -> Self {
        Self {
            address,
            settings: Settings::default(),
            events: Vec::new(),
            stored_keys: (1..=4)
                .map(|number| StoredKey {
                    address: remote_address(number),
                    key: [number; 16],
                })
                .collect(),
            counts: Vec::new(),
            reported_unknown: Vec::new(),
            reported_bad_length: Vec::new(),
            peers: Default::default(),
            bulk: Default::default(),
            traffic: Default::default(),
        }
    }

    /// Handles one command packet (opcode, length, parameters) sent at `now` (microseconds).
    pub fn command(&mut self, now: u64, packet: &[u8]) -> Vec<Notice> {
        self.command_ready(now.saturating_add(RESPONSE_DELAY), 1_000_000, packet)
    }

    /// Applies a command at its USB completion cycle using the guest core clock.
    pub fn command_ready(&mut self, ready: u64, hz: u32, packet: &[u8]) -> Vec<Notice> {
        if packet.len() < 2 {
            return Vec::new();
        }

        let opcode = u16::from_le_bytes([packet[0], packet[1]]);
        self.count_command(opcode);
        self.trace(ready, "hci_command", opcode);

        if packet.len() < 3 || usize::from(packet[2]) != packet.len() - 3 {
            return self.bad_length(ready, opcode);
        }

        let parameters = &packet[3..];
        let Some(required) = required_parameters(opcode, parameters) else {
            self.schedule(ready, command_complete(opcode, 0x01, &[]));
            return self.report_unknown(opcode);
        };

        if parameters.len() < required {
            return self.bad_length(ready, opcode);
        }

        self.set_time(ready, hz);
        if !self.link_command(ready, hz, opcode, parameters) {
            self.dispatch(ready, hz, opcode, parameters);
        }
        Vec::new()
    }

    /// The time of the earliest queued event.
    pub fn next_time(&self) -> Option<u64> {
        self.events.first().map(|event| event.ready)
    }

    /// Removes and returns the oldest event ready at `now`, a whole event packet (code, length, parameters).
    pub fn take_event(&mut self, now: u64) -> Option<Vec<u8>> {
        if self.events.first()?.ready > now {
            return None;
        }
        let packet = self.events.remove(0).packet;
        self.trace(now, "hci_event", u16::from(packet[0]));
        Some(packet)
    }

    pub fn valid_state(&self) -> bool {
        self.events.iter().all(|event| {
            event.packet.len() >= 2 && usize::from(event.packet[1]) == event.packet.len() - 2
        }) && self.bulk.iter().all(|packet| packet.len() >= 8)
            && self.peers.iter().all(|peer| peer.remote.valid_state())
    }

    /// Commands received so far, by opcode, in order of first use.
    pub fn counts(&self) -> &[(u16, u64)] {
        &self.counts
    }

    pub fn scan_enable(&self) -> u8 {
        self.settings.scan_enable
    }

    pub fn class_of_device(&self) -> [u8; 3] {
        self.settings.class_of_device
    }

    pub fn local_name(&self) -> &[u8; 248] {
        &self.settings.local_name
    }

    pub fn link_key(&self, address: [u8; 6]) -> Option<[u8; 16]> {
        self.stored_keys
            .iter()
            .find(|stored| stored.address == address)
            .map(|stored| stored.key)
    }

    fn count_command(&mut self, opcode: u16) {
        if let Some((_, count)) = self
            .counts
            .iter_mut()
            .find(|(counted, _)| *counted == opcode)
        {
            *count = count.saturating_add(1);
        } else {
            self.counts.push((opcode, 1));
        }
    }

    fn report_unknown(&mut self, opcode: u16) -> Vec<Notice> {
        if self.reported_unknown.contains(&opcode) {
            Vec::new()
        } else {
            self.reported_unknown.push(opcode);
            vec![Notice::UnknownOpcode(opcode)]
        }
    }

    fn bad_length(&mut self, ready: u64, opcode: u16) -> Vec<Notice> {
        self.schedule(ready, command_complete(opcode, 0x12, &[]));
        if self.reported_bad_length.contains(&opcode) {
            Vec::new()
        } else {
            self.reported_bad_length.push(opcode);
            vec![Notice::BadLength(opcode)]
        }
    }

    fn schedule(&mut self, ready: u64, packet: Vec<u8>) {
        let position = self
            .events
            .iter()
            .position(|event| event.ready > ready)
            .unwrap_or(self.events.len());
        self.events.insert(position, Event { ready, packet });
    }

    fn dispatch(&mut self, ready: u64, hz: u32, opcode: u16, parameters: &[u8]) {
        let after = |us: u64| ready.saturating_add((us * u64::from(hz)).div_ceil(1_000_000));
        match opcode {
            0x0401 => {
                if self.pending_inquiry().is_some() {
                    self.schedule(ready, command_status(opcode, 0x0C));
                } else {
                    self.schedule(ready, command_status(opcode, 0));
                    let units = if parameters[3] == 0 {
                        1
                    } else {
                        u64::from(parameters[3])
                    };
                    self.schedule(after(units * 1_280_000), vec![0x01, 0x01, 0x00]);
                }
            }
            0x0402 => {
                if let Some(position) = self.pending_inquiry() {
                    self.events.remove(position);
                    self.schedule(ready, command_complete(opcode, 0, &[]));
                } else {
                    self.schedule(ready, command_complete(opcode, 0x0C, &[]));
                }
            }
            0x0405 => {
                let address = packet_address(parameters);
                self.schedule(ready, command_status(opcode, 0));
                self.schedule(after(CONNECTION_DELAY), connection_complete(0x04, address));
            }
            0x0409 | 0x040A => {
                self.schedule(ready, command_status(opcode, 0x02));
            }
            0x0408 => {
                let address = packet_address(parameters);
                if let Some(position) = self.pending_connection(address) {
                    self.events.remove(position);
                    self.schedule(
                        ready,
                        command_complete(opcode, 0, &packet_address_le(address)),
                    );
                    self.schedule(after(100), connection_complete(0x02, address));
                } else {
                    self.schedule(
                        ready,
                        command_complete(opcode, 0x02, &packet_address_le(address)),
                    );
                }
            }
            0x040B..=0x040E => {
                let address = packet_address_le(packet_address(parameters));
                self.schedule(ready, command_complete(opcode, 0, &address));
            }
            0x0419 => {
                let address = packet_address(parameters);
                self.schedule(ready, command_status(opcode, 0));
                self.schedule(after(CONNECTION_DELAY), remote_name_complete(0x04, address));
            }
            0x0C01 => {
                self.settings.event_mask.copy_from_slice(&parameters[..8]);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C03 => {
                self.reset();
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C05 => {
                self.settings.event_filter = parameters[0];
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C09 => {
                self.schedule(
                    ready,
                    command_complete(opcode, 0, &[self.settings.pin_type]),
                );
            }
            0x0C0A => {
                self.settings.pin_type = parameters[0];
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C0D => self.read_stored_link_keys(ready, opcode, parameters),
            0x0C11 => self.write_stored_link_keys(ready, opcode, parameters),
            0x0C12 => self.delete_stored_link_keys(ready, opcode, parameters),
            0x0C13 => {
                self.settings.local_name.copy_from_slice(&parameters[..248]);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C14 => {
                self.schedule(
                    ready,
                    command_complete(opcode, 0, &self.settings.local_name),
                );
            }
            0x0C16 => {
                self.settings.connection_accept_timeout =
                    u16::from_le_bytes([parameters[0], parameters[1]]);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C18 => {
                self.settings.page_timeout = u16::from_le_bytes([parameters[0], parameters[1]]);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C19 => {
                self.schedule(
                    ready,
                    command_complete(opcode, 0, &[self.settings.scan_enable]),
                );
            }
            0x0C1A => {
                self.settings.scan_enable = parameters[0];
                self.update_page_scan(ready, hz);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C1C => {
                self.settings
                    .page_scan_activity
                    .copy_from_slice(&parameters[..4]);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C1E => {
                self.settings
                    .inquiry_scan_activity
                    .copy_from_slice(&parameters[..4]);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C20 => {
                self.settings.authentication_enable = parameters[0];
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C22 => {
                self.settings.encryption_mode = parameters[0];
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C23 => {
                self.schedule(
                    ready,
                    command_complete(opcode, 0, &self.settings.class_of_device),
                );
            }
            0x0C24 => {
                self.settings
                    .class_of_device
                    .copy_from_slice(&parameters[..3]);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C26 => {
                self.settings
                    .voice_setting
                    .copy_from_slice(&parameters[..2]);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C31 => {
                self.settings.flow_control = parameters[0];
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C33 => {
                self.settings
                    .host_buffer_size
                    .copy_from_slice(&parameters[..7]);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C35 => {}
            0x0C3A => {
                self.settings.current_access_codes = parameters[0];
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C43 => {
                self.settings.inquiry_scan_type = parameters[0];
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C45 => {
                self.settings.inquiry_mode = parameters[0];
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x0C47 => {
                self.settings.page_scan_type = parameters[0];
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x080F => {
                self.settings
                    .default_link_policy
                    .copy_from_slice(&parameters[..2]);
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            0x1001 => {
                self.schedule(
                    ready,
                    command_complete(opcode, 0, &[0x03, 0x0A, 0x04, 0x03, 0x0F, 0x00, 0x61, 0x20]),
                );
            }
            0x1003 => {
                self.schedule(
                    ready,
                    command_complete(opcode, 0, &[0xFF, 0xFF, 0x8D, 0xFE, 0x9B, 0xF9, 0x00, 0x80]),
                );
            }
            0x1005 => {
                self.schedule(
                    ready,
                    command_complete(opcode, 0, &[0x53, 0x01, 0x40, 0x0A, 0x00, 0x00, 0x00]),
                );
            }
            0x1009 => {
                self.schedule(
                    ready,
                    command_complete(opcode, 0, &packet_address_le(self.address)),
                );
            }
            0xFC00..=0xFCFF => {
                self.schedule(ready, command_complete(opcode, 0, &[]));
            }
            _ => unreachable!("all non-vendor opcodes are dispatched above"),
        }
    }

    fn pending_inquiry(&self) -> Option<usize> {
        self.events
            .iter()
            .position(|event| event.packet.first() == Some(&0x01))
    }

    fn pending_connection(&self, address: [u8; 6]) -> Option<usize> {
        let address = packet_address_le(address);
        self.events.iter().position(|event| {
            event.packet.first() == Some(&0x03)
                && event.packet.get(2) == Some(&0x04)
                && event.packet.get(5..11) == Some(address.as_slice())
        })
    }

    fn read_stored_link_keys(&mut self, ready: u64, opcode: u16, parameters: &[u8]) {
        let address = packet_address(parameters);
        let selected: Vec<StoredKey> = if parameters[6] == 1 {
            self.stored_keys.clone()
        } else {
            self.stored_keys
                .iter()
                .find(|stored| stored.address == address)
                .cloned()
                .into_iter()
                .collect()
        };

        for chunk in selected.chunks(11) {
            let mut packet = Vec::with_capacity(3 + chunk.len() * 22);
            packet.extend([0x15, (1 + chunk.len() * 22) as u8, chunk.len() as u8]);
            for stored in chunk {
                packet.extend(packet_address_le(stored.address));
                packet.extend(stored.key);
            }
            self.schedule(ready, packet);
        }

        let count = selected.len() as u16;
        let mut returns = vec![0xFF, 0x00];
        returns.extend(count.to_le_bytes());
        self.schedule(ready, command_complete(opcode, 0, &returns));
    }

    fn write_stored_link_keys(&mut self, ready: u64, opcode: u16, parameters: &[u8]) {
        let count = usize::from(parameters[0]);
        let mut written = 0;
        for index in 0..count {
            let offset = 1 + index * 22;
            let address = packet_address(&parameters[offset..]);
            let mut key = [0; 16];
            key.copy_from_slice(&parameters[offset + 6..offset + 22]);

            if let Some(stored) = self
                .stored_keys
                .iter_mut()
                .find(|stored| stored.address == address)
            {
                stored.key = key;
                written += 1;
            } else if self.stored_keys.len() < MAX_STORED_LINK_KEYS {
                self.stored_keys.push(StoredKey { address, key });
                written += 1;
            }
        }
        self.schedule(ready, command_complete(opcode, 0, &[written]));
    }

    fn delete_stored_link_keys(&mut self, ready: u64, opcode: u16, parameters: &[u8]) {
        let deleted = if parameters[6] == 1 {
            let count = self.stored_keys.len();
            self.stored_keys.clear();
            count
        } else {
            let address = packet_address(parameters);
            if let Some(position) = self
                .stored_keys
                .iter()
                .position(|stored| stored.address == address)
            {
                self.stored_keys.remove(position);
                1
            } else {
                0
            }
        };
        self.schedule(
            ready,
            command_complete(opcode, 0, &(deleted as u16).to_le_bytes()),
        );
    }

    fn reset(&mut self) {
        for peer in &mut self.peers {
            peer.reset_link();
        }
        *self = Self {
            peers: std::mem::take(&mut self.peers),
            traffic: std::mem::take(&mut self.traffic),
            stored_keys: std::mem::take(&mut self.stored_keys),
            counts: std::mem::take(&mut self.counts),
            reported_unknown: std::mem::take(&mut self.reported_unknown),
            reported_bad_length: std::mem::take(&mut self.reported_bad_length),
            ..Self::new(self.address)
        };
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traffic {
    pub counts: std::collections::BTreeMap<String, std::collections::BTreeMap<u16, u64>>,
    pub first: Vec<TrafficEntry>,
    pub report_modes: std::collections::BTreeMap<u8, u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connection_responses: Vec<ConnectionResponse>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    remote_setup: Vec<setup::Entry>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    remote_setup_truncated: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrafficEntry {
    pub cycle: u64,
    pub kind: String,
    pub code: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionResponse {
    pub cycle: u64,
    pub from_remote: bool,
    pub handle: u16,
    pub identifier: u8,
    pub destination_cid: u16,
    pub source_cid: u16,
    pub result: u16,
    pub status: u16,
}

impl Adapter {
    pub fn traffic(&self) -> &Traffic {
        &self.traffic
    }

    fn trace(&mut self, cycle: u64, kind: &str, code: u16) {
        let counts = &mut self.traffic.counts;
        let by_code = match counts.get_mut(kind) {
            Some(counts) => counts,
            None => counts.entry(kind.to_owned()).or_default(),
        };
        *by_code.entry(code).or_default() += 1;
        if self.traffic.first.len() < 128 {
            self.traffic.first.push(TrafficEntry {
                cycle,
                kind: kind.to_owned(),
                code,
            });
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Notice {
    UnknownOpcode(u16),
    BadLength(u16),
}

fn required_parameters(opcode: u16, parameters: &[u8]) -> Option<usize> {
    let required = match opcode {
        0x0401 => 5,
        0x0402 => 0,
        0x0405 => 13,
        0x0406 => 3,
        0x040F | 0x0C28 => 4,
        0x0413 => 3,
        0x0411 | 0x041F | 0x0804 => 2,
        0x0803 => 10,
        0x0807 => 20,
        0x080B => 7,
        0x0408 => 6,
        0x0409 | 0x040A => 7,
        0x040B => 22,
        0x040C => 6,
        0x040D => 23,
        0x040E => 6,
        0x0419 => 10,
        0x041B | 0x041D => 2,
        0x0C01 => 8,
        0x0C03 => 0,
        0x0C05 => 1,
        0x0C09 => 0,
        0x0C0A => 1,
        0x0C0D | 0x0C12 => 7,
        0x0C11 => 1 + 22 * usize::from(parameters.first().copied().unwrap_or(0)),
        0x0C13 => 248,
        0x0C14 => 0,
        0x0C16 | 0x0C18 => 2,
        0x0C19 => 0,
        0x0C1A => 1,
        0x0C1C | 0x0C1E => 4,
        0x0C20 | 0x0C22 => 1,
        0x0C23 => 0,
        0x0C24 => 3,
        0x0C26 => 2,
        0x0C2D => 3,
        0x0C31 => 1,
        0x0C33 => 7,
        0x0C35 => 1,
        0x0C37 => 4,
        0x0C3A | 0x0C43 | 0x0C45 | 0x0C47 => 1,
        0x080D => 4,
        0x080F => 2,
        0x1001 | 0x1003 | 0x1005 | 0x1009 => 0,
        0xFC00..=0xFCFF => 0,
        _ => return None,
    };
    Some(required)
}

fn command_complete(opcode: u16, status: u8, returns: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(6 + returns.len());
    packet.extend([
        0x0E,
        (4 + returns.len()) as u8,
        0x01,
        opcode as u8,
        (opcode >> 8) as u8,
        status,
    ]);
    packet.extend(returns);
    packet
}

fn command_status(opcode: u16, status: u8) -> Vec<u8> {
    vec![0x0F, 0x04, status, 0x01, opcode as u8, (opcode >> 8) as u8]
}

fn connection_complete(status: u8, address: [u8; 6]) -> Vec<u8> {
    let mut packet = vec![0x03, 0x0B, status, 0x00, 0x00];
    packet.extend(packet_address_le(address));
    packet.extend([0x01, 0x00]);
    packet
}

fn remote_name_complete(status: u8, address: [u8; 6]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(257);
    packet.extend([0x07, 0xFF, status]);
    packet.extend(packet_address_le(address));
    packet.resize(257, 0);
    packet
}

fn packet_address(parameters: &[u8]) -> [u8; 6] {
    [
        parameters[5],
        parameters[4],
        parameters[3],
        parameters[2],
        parameters[1],
        parameters[0],
    ]
}

fn packet_address_le(address: [u8; 6]) -> [u8; 6] {
    [
        address[5], address[4], address[3], address[2], address[1], address[0],
    ]
}

#[cfg(test)]
#[path = "bluetooth_tests.rs"]
mod tests;
