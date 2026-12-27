use super::{Adapter, ConnectionResponse, link::after};
use serde::{Deserialize, Serialize};

const SIGNAL: u16 = 1;
const PSMS: [u16; 3] = [0x11, 0x13, 1];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Channel {
    remote_cid: Option<u16>,
    connect_id: Option<u8>,
    config_id: Option<u8>,
    peer_configured: bool,
    configured: bool,
}

impl Channel {
    pub fn open(&self) -> bool {
        self.remote_cid.is_some() && self.peer_configured && self.configured
    }
}

fn local_cid(channel: usize) -> u16 {
    0x40 + channel as u16
}

fn local_channel(cid: u16) -> Option<usize> {
    usize::from(cid)
        .checked_sub(0x40)
        .filter(|&i| i < PSMS.len())
}

fn word(bytes: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([bytes[offset], bytes[offset + 1]])
}

impl Adapter {
    pub fn take_bulk(&mut self, now: u64) -> Option<Vec<u8>> {
        let packet = self.bulk.pop_front()?;
        self.trace(now, "acl_in", word(&packet, 0) & 0x0fff);
        self.note_bulk_delivery(now, packet[0]);
        Some(packet)
    }

    pub fn bulk_ready(&self) -> bool {
        !self.bulk.is_empty()
    }

    pub(super) fn drop_bulk(&mut self, index: usize) {
        self.bulk.retain(|packet| packet[0] != index as u8 + 1);
    }

    pub fn bulk_out(&mut self, now: u64, hz: u32, packet: &[u8]) {
        if packet.len() < 4 {
            return;
        }
        self.set_time(now, hz);
        let header = word(packet, 0);
        let handle = header & 0x0fff;
        let [lo, hi] = handle.to_le_bytes();
        self.trace(now, "acl_out", handle);
        self.event(after(now, hz, 500), 0x13, &[1, lo, hi, 1, 0]);
        let Some(index) = handle
            .checked_sub(0x101)
            .map(usize::from)
            .filter(|&i| i < 4)
        else {
            return;
        };
        let peer = &mut self.peers[index];
        if !peer.connected_now()
            || header >> 14 != 0
            || usize::from(word(packet, 2)) != packet.len() - 4
        {
            return;
        }
        let fragment = &mut peer.fragment;
        match header >> 12 {
            0 | 2 | 3 => fragment.clear(),
            1 if !fragment.is_empty() => {}
            _ => return,
        }
        fragment.extend_from_slice(&packet[4..]);
        if fragment.len() < 4 {
            return;
        }
        let total = usize::from(word(fragment, 0)) + 4;
        if fragment.len() < total {
            return;
        }
        let frame = std::mem::take(fragment);
        if frame.len() == total {
            self.l2cap(now, hz, index, word(&frame, 2), &frame[4..]);
        }
    }

    fn l2cap(&mut self, now: u64, hz: u32, index: usize, cid: u16, payload: &[u8]) {
        if cid == SIGNAL {
            let mut remaining = payload;
            while remaining.len() >= 4 {
                let (code, id) = (remaining[0], remaining[1]);
                let size = usize::from(word(remaining, 2));
                let Some((data, rest)) = remaining[4..].split_at_checked(size) else {
                    break;
                };
                self.trace(now, "l2cap_out", u16::from(code));
                if !self.signal_command(now, hz, index, code, id, data) {
                    break;
                }
                remaining = rest;
            }
            return;
        }
        let Some(channel) = local_channel(cid) else {
            return;
        };
        if self.peers[index].channels[channel].remote_cid.is_none() || payload.is_empty() {
            return;
        }
        match channel {
            0 => {
                let handshake = if payload[0] == 0x52 {
                    self.hid_output(now, hz, index, &payload[1..]);
                    0
                } else {
                    self.trace(now, "hid_control_out", u16::from(payload[0]));
                    3
                };
                self.trace(now, "hid_handshake", u16::from(handshake));
                self.send_channel(index, 0, &[handshake]);
            }
            1 if payload[0] == 0xA2 => self.hid_output(now, hz, index, &payload[1..]),
            1 => self.trace(now, "hid_data_out", u16::from(payload[0])),
            2 if payload.len() >= 3 => {
                self.trace(now, "sdp_out", u16::from(payload[0]));
                self.trace(now, "sdp_in", 1);
                self.send_channel(index, 2, &[1, payload[1], payload[2], 0, 2, 0, 3]);
            }
            _ => {}
        }
    }

    fn hid_output(&mut self, now: u64, hz: u32, index: usize, report: &[u8]) {
        if let Some(&id) = report.first() {
            self.trace(now, "hid_out", u16::from(id));
            if id == 0x12 && report.len() >= 3 {
                *self.traffic.report_modes.entry(report[2]).or_default() += 1;
            }
            self.peers[index].remote.set_time_ticks(now, hz);
            self.note_remote_output(now, index, report);
            self.peers[index].remote.output(report);
        }
    }

    fn send(&mut self, index: usize, cid: u16, payload: &[u8]) {
        if payload.len() + 4 > 339 {
            return;
        }
        let mut packet = vec![index as u8 + 1, 0x21];
        packet.extend((payload.len() as u16 + 4).to_le_bytes());
        packet.extend((payload.len() as u16).to_le_bytes());
        packet.extend(cid.to_le_bytes());
        packet.extend(payload);
        self.bulk.push_back(packet);
    }

    pub(super) fn send_channel(&mut self, index: usize, channel: usize, payload: &[u8]) {
        if let Some(cid) = self.peers[index].channels[channel].remote_cid {
            self.send(index, cid, payload);
        }
    }

    fn record_connection_response(
        &mut self,
        now: u64,
        index: usize,
        id: u8,
        data: &[u8],
        from_remote: bool,
    ) {
        self.traffic.connection_responses.push(ConnectionResponse {
            cycle: now,
            from_remote,
            handle: 0x101 + index as u16,
            identifier: id,
            destination_cid: word(data, 0),
            source_cid: word(data, 2),
            result: word(data, 4),
            status: word(data, 6),
        });
    }

    fn signal(&mut self, now: u64, index: usize, code: u8, id: u8, data: &[u8]) {
        self.trace(now, "l2cap_in", u16::from(code));
        if code == 3 {
            self.record_connection_response(now, index, id, data, true);
        }
        let mut payload = vec![code, id];
        payload.extend((data.len() as u16).to_le_bytes());
        payload.extend(data);
        self.send(index, SIGNAL, &payload);
    }

    fn identifier(&mut self, index: usize) -> u8 {
        let id = &mut self.peers[index].identifier;
        *id = id.wrapping_add(1).max(1);
        *id
    }

    pub(super) fn open_hid(&mut self, now: u64, index: usize) {
        let channels = &self.peers[index].channels;
        let channel = usize::from(channels[0].open());
        if channels[channel].remote_cid.is_some() || channels[channel].connect_id.is_some() {
            return;
        }
        let id = self.identifier(index);
        self.peers[index].channels[channel].connect_id = Some(id);
        let mut parameters = PSMS[channel].to_le_bytes().to_vec();
        parameters.extend(local_cid(channel).to_le_bytes());
        self.signal(now, index, 2, id, &parameters);
    }

    fn configure(&mut self, now: u64, index: usize, channel: usize, cid: u16) {
        let id = self.identifier(index);
        let state = &mut self.peers[index].channels[channel];
        state.remote_cid = Some(cid);
        state.config_id = Some(id);
        let mut parameters = cid.to_le_bytes().to_vec();
        parameters.extend([0, 0, 1, 2, 0x80, 2]);
        self.signal(now, index, 4, id, &parameters);
    }

    fn signal_command(
        &mut self,
        now: u64,
        hz: u32,
        index: usize,
        code: u8,
        id: u8,
        data: &[u8],
    ) -> bool {
        match code {
            1 | 7 | 9 | 11 => {}
            2 if data.len() == 4 => {
                let psm = word(data, 0);
                let cid = word(data, 2);
                let channel = PSMS.iter().position(|&known| known == psm);
                let available = channel.filter(|&i| {
                    let state = &self.peers[index].channels[i];
                    state.remote_cid.is_none() || state.connect_id.is_some()
                });
                let destination = available.map_or(0, local_cid);
                let result = match (channel, available, cid >= 0x40) {
                    (None, _, _) => 2,
                    (_, Some(_), true) => 0,
                    _ => 4,
                };
                let mut parameters = destination.to_le_bytes().to_vec();
                parameters.extend(cid.to_le_bytes());
                parameters.extend([result, 0, 0, 0]);
                self.signal(now, index, 3, id, &parameters);
                if let Some(channel) = available.filter(|_| result == 0)
                    && self.peers[index].channels[channel].remote_cid.is_none()
                {
                    self.configure(now, index, channel, cid);
                }
            }
            3 if data.len() == 8 => {
                self.record_connection_response(now, index, id, data, false);
                if let Some(channel) = local_channel(word(data, 2))
                    .filter(|&i| self.peers[index].channels[i].connect_id == Some(id))
                {
                    match word(data, 4) {
                        0 if word(data, 0) >= 0x40 => {
                            let state = &mut self.peers[index].channels[channel];
                            state.connect_id = None;
                            if state.remote_cid.is_none() {
                                self.configure(now, index, channel, word(data, 0));
                            }
                        }
                        1 => {}
                        _ => {
                            self.disconnect_remote(now, index, 0x16);
                            return false;
                        }
                    }
                }
            }
            4 if data.len() >= 4 => {
                if let Some(channel) = local_channel(word(data, 0))
                    && let Some(cid) = self.peers[index].channels[channel].remote_cid
                {
                    let mut parameters = cid.to_le_bytes().to_vec();
                    parameters.extend([data[2], data[3], 0, 0]);
                    parameters.extend(&data[4..]);
                    self.signal(now, index, 5, id, &parameters);
                    if word(data, 2) & 1 == 0 {
                        self.peers[index].channels[channel].peer_configured = true;
                        self.channel_configured(now, hz, index, channel);
                    }
                }
            }
            5 if data.len() >= 6 => {
                if let Some(channel) = local_channel(word(data, 0))
                    .filter(|&i| self.peers[index].channels[i].config_id == Some(id))
                    && word(data, 2) & 1 == 0
                    && word(data, 4) == 0
                {
                    let state = &mut self.peers[index].channels[channel];
                    state.configure_complete();
                    self.channel_configured(now, hz, index, channel);
                }
            }
            6 if data.len() == 4 => {
                if let Some(channel) = local_channel(word(data, 0))
                    .filter(|&i| self.peers[index].channels[i].remote_cid == Some(word(data, 2)))
                {
                    self.signal(now, index, 7, id, data);
                    self.peers[index].channels[channel] = Channel::default();
                    self.peers[index].update_reporting(now, hz);
                }
            }
            8 => self.signal(now, index, 9, id, data),
            10 if data.len() == 2 => {
                let mut parameters = data.to_vec();
                if word(data, 0) == 2 {
                    parameters.extend([0; 6]);
                } else {
                    parameters.extend([1, 0]);
                }
                self.signal(now, index, 11, id, &parameters);
            }
            _ => self.signal(now, index, 1, id, &[0, 0]),
        }
        true
    }

    fn channel_configured(&mut self, now: u64, hz: u32, index: usize, channel: usize) {
        let peer = &mut self.peers[index];
        if channel == 0 && peer.channels[0].open() && peer.open_at.is_none() {
            self.open_hid(now, index);
        }
        self.peers[index].update_reporting(now, hz);
    }
}

impl Channel {
    fn configure_complete(&mut self) {
        self.configured = true;
        self.config_id = None;
    }
}
