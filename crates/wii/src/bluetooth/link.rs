use super::{
    Adapter, command_complete, command_status, connection_complete, packet_address,
    packet_address_le, remote_name_complete,
};
use crate::remote::{Accessory, Input, PictureSettings, Remote};
use serde::{Deserialize, Serialize};

pub const REMOTE_NAME: &[u8] = b"Nintendo RVL-CNT-01";

pub const fn remote_address(number: u8) -> [u8; 6] {
    [0, 0x17, 0xAB, 0x50, 0x4F, 0x50 + number]
}

pub(super) fn after(now: u64, hz: u32, us: u64) -> u64 {
    now.saturating_add((us * u64::from(hz)).div_ceil(1_000_000))
}

fn handle(index: usize) -> [u8; 2] {
    [index as u8 + 1, 1]
}

fn address(index: usize) -> [u8; 6] {
    packet_address_le(remote_address(index as u8 + 1))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Phase {
    #[default]
    Idle,
    Requested,
    Paging(u64),
    Accepting(u64),
    Disconnecting(u64),
    Connected,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Authentication {
    #[default]
    None,
    Key,
    Pin,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Peer {
    pub remote: Remote,
    pub input: Option<Input>,
    phase: Phase,
    authentication: Authentication,
    page_at: Option<u64>,
    retry_at: Option<u64>,
    press_only: bool,
    connect_press: bool,
    pub open_at: Option<u64>,
    pub report_at: Option<u64>,
    pub channels: [super::l2cap::Channel; 3],
    pub fragment: Vec<u8>,
    pub identifier: u8,
    sniff: Option<u16>,
    first_report: bool,
    #[serde(default, skip_serializing_if = "super::setup::Stream::empty")]
    pub setup: super::setup::Stream,
}

impl Peer {
    pub fn reset_link(&mut self) {
        self.remote.disconnect();
        self.phase = Phase::Idle;
        self.authentication = Authentication::None;
        self.page_at = None;
        self.retry_at = None;
        self.press_only = false;
        self.connect_press = false;
        self.open_at = None;
        self.report_at = None;
        self.channels = Default::default();
        self.fragment.clear();
        self.identifier = 0;
        self.sniff = None;
        self.first_report = true;
        self.setup = Default::default();
    }

    fn page(&mut self, now: u64, hz: u32, scanning: bool) {
        if !scanning || self.input.is_none() || self.phase != Phase::Idle {
            self.page_at = None;
        } else if self.connect_press {
            self.page_at = Some(self.retry_at.unwrap_or(now).max(now));
        } else if !self.press_only && self.page_at.is_none() {
            self.page_at = Some(after(now, hz, 500_000).max(self.retry_at.unwrap_or(now)));
        }
    }

    fn connected(&mut self, when: u64, hz: u32) {
        self.phase = Phase::Connected;
        self.first_report = true;
        self.open_at = Some(after(when, hz, 2_000));
        self.page_at = None;
        self.connect_press = false;
    }

    pub fn connected_now(&self) -> bool {
        self.phase == Phase::Connected
    }

    fn next_time(&self) -> Option<u64> {
        let paging = match self.phase {
            Phase::Paging(at) | Phase::Accepting(at) | Phase::Disconnecting(at) => Some(at),
            _ => None,
        };
        [
            paging,
            self.page_at,
            self.open_at,
            self.report_at,
            self.remote.next_extension_deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn period(&self) -> u64 {
        if self.sniff.is_some_and(|interval| interval <= 8) {
            5_000
        } else {
            10_000
        }
    }

    pub fn update_reporting(&mut self, now: u64, hz: u32) {
        if self.channels[0].open() && self.channels[1].open() {
            let period = self.period();
            self.report_at.get_or_insert_with(|| after(now, hz, period));
        } else {
            self.report_at = None;
        }
    }
}

impl Adapter {
    pub fn has_present_remote(&self) -> bool {
        self.peers.iter().any(|peer| peer.input.is_some())
    }

    pub fn remote(&self, index: usize) -> &Remote {
        &self.peers[index].remote
    }

    pub fn remote_mut(&mut self, index: usize) -> &mut Remote {
        &mut self.peers[index].remote
    }

    pub fn set_time(&mut self, now: u64, hz: u32) {
        for peer in &mut self.peers {
            peer.remote.set_time_ticks(now, hz);
        }
    }

    pub fn set_remote(&mut self, index: usize, input: Option<Input>, now: u64, hz: u32) {
        self.peers[index].remote.set_time_ticks(now, hz);
        let peer = &mut self.peers[index];
        if let Some(input) = input {
            let old_buttons = peer.input.map_or(0, |old| old.buttons.0);
            if self.settings.scan_enable & 2 != 0
                && input.buttons.0 & !old_buttons != 0
                && peer.phase == Phase::Idle
            {
                peer.connect_press = true;
            }
            peer.remote.set_input(input);
        } else if peer.input.is_some() {
            let old_phase = peer.phase;
            peer.reset_link();
            if matches!(old_phase, Phase::Connected | Phase::Disconnecting(_)) {
                self.drop_bulk(index);
                self.event(now, 5, &[0, handle(index)[0], 1, 0x15]);
            } else if matches!(old_phase, Phase::Paging(_) | Phase::Accepting(_)) {
                self.event_connection(now, index, 4);
            }
        }
        self.peers[index].input = input;
        self.peers[index].page(now, hz, self.settings.scan_enable & 2 != 0);
    }

    /// Which real Remote's own accessory the guest uses on this Remote, if any (spec 03f
    /// section 6). A change ends the guest's connection: the next one is to the new accessory.
    pub fn set_remote_accessory(
        &mut self,
        index: usize,
        accessory: Option<Accessory>,
        now: u64,
        hz: u32,
    ) {
        if self.peers[index].remote.uses_accessory(accessory.as_ref()) {
            return;
        }
        self.set_remote(index, None, now, hz);
        self.peers[index].remote.set_accessory(accessory);
    }

    pub(super) fn update_page_scan(&mut self, now: u64, hz: u32) {
        for peer in &mut self.peers {
            // A held button also qualifies when page scan first becomes enabled.
            if self.settings.scan_enable & 2 != 0 && peer.phase == Phase::Idle && !peer.press_only {
                peer.connect_press |= peer.input.is_some_and(|input| input.buttons.0 != 0);
            }
            peer.page(now, hz, self.settings.scan_enable & 2 != 0);
        }
    }

    pub fn link_deadline(&self) -> Option<u64> {
        self.peers.iter().filter_map(Peer::next_time).min()
    }

    pub fn service_link(&mut self, now: u64, hz: u32) {
        self.service_link_with_picture_settings(now, hz, PictureSettings::default);
    }

    pub fn service_link_with_picture_settings(
        &mut self,
        now: u64,
        hz: u32,
        mut picture_settings: impl FnMut() -> PictureSettings,
    ) {
        self.set_time(now, hz);
        let settings = std::cell::OnceCell::new();
        for index in 0..self.peers.len() {
            if self.peers[index].page_at.is_some_and(|at| at <= now) {
                let peer = &mut self.peers[index];
                peer.page_at = None;
                peer.retry_at = None;
                peer.phase = Phase::Requested;
                peer.connect_press = false;
                let mut parameters = address(index).to_vec();
                parameters.extend([0x04, 0x25, 0x00, 1]);
                self.event(now, 4, &parameters);
            }
            if matches!(self.peers[index].phase, Phase::Disconnecting(at) if at <= now) {
                self.disconnect_remote(now, index, 0x16);
            }
            if matches!(self.peers[index].phase, Phase::Paging(at) | Phase::Accepting(at) if at <= now)
            {
                self.peers[index].connected(now, hz);
                self.event_connection(now, index, 0);
            }
            if self.peers[index].open_at.is_some_and(|at| at <= now) {
                self.peers[index].open_at = None;
                self.open_hid(now, index);
            }
            let peer = &mut self.peers[index];
            if peer.report_at.is_some_and(|at| at <= now) {
                peer.report_at = Some(after(now, hz, peer.period()));
                let report = if std::mem::take(&mut peer.first_report) {
                    peer.remote.initial_report()
                } else {
                    peer.remote
                        .poll_with_picture_settings(|| *settings.get_or_init(&mut picture_settings))
                };
                if let Some(report) = report {
                    self.note_remote_input(now, index, &report);
                    let mut payload = vec![0xA1];
                    payload.extend(report);
                    self.trace(now, "hid_in", u16::from(payload[1]));
                    self.send_channel(index, 1, &payload);
                }
            }
        }
    }

    pub(super) fn link_command(&mut self, now: u64, hz: u32, opcode: u16, p: &[u8]) -> bool {
        let later = after(now, hz, 1_000);
        match opcode {
            0x0405 | 0x0408..=0x040E | 0x0419 | 0x080B => {
                let peer = (0..4).find(|&i| p[..6] == address(i) && self.peers[i].input.is_some());
                let Some(index) = peer else {
                    if opcode == 0x080B {
                        self.schedule(now, command_status(opcode, 2));
                        return true;
                    }
                    return false;
                };
                self.address_command(now, hz, later, opcode, index, p);
            }
            0x0406 | 0x040F | 0x0411 | 0x0413 | 0x041B | 0x041D | 0x041F | 0x0803 | 0x0804
            | 0x0807 | 0x080D | 0x0C28 | 0x0C2D | 0x0C37 => {
                let peer = (0..4).find(|&i| p[..2] == handle(i) && self.peers[i].connected_now());
                let Some(index) = peer else {
                    match opcode {
                        0x080D | 0x0C28 | 0x0C37 => {
                            self.schedule(now, command_complete(opcode, 2, &p[..2]))
                        }
                        0x0C2D => self.schedule(now, command_complete(opcode, 2, &[p[0], p[1], 0])),
                        _ => self.schedule(now, command_status(opcode, 2)),
                    }
                    return true;
                };
                self.handle_command(now, hz, later, opcode, index, p);
            }
            _ => return false,
        }
        true
    }

    fn address_command(
        &mut self,
        now: u64,
        hz: u32,
        later: u64,
        opcode: u16,
        index: usize,
        p: &[u8],
    ) {
        let addr = address(index);
        match opcode {
            0x0405 => {
                let peer = &mut self.peers[index];
                if matches!(peer.phase, Phase::Idle | Phase::Requested) {
                    peer.page_at = None;
                    peer.phase = Phase::Paging(after(now, hz, 20_000));
                    self.schedule(now, command_status(opcode, 0));
                } else {
                    self.schedule(now, command_status(opcode, 0x0C));
                }
            }
            0x0408 => {
                let peer = &mut self.peers[index];
                if matches!(peer.phase, Phase::Paging(_)) {
                    peer.phase = Phase::Idle;
                    peer.press_only = true;
                    self.schedule(now, command_complete(opcode, 0, &addr));
                    self.event_connection(later, index, 2);
                } else {
                    self.schedule(now, command_complete(opcode, 2, &addr));
                }
            }
            0x0409 | 0x040A => {
                if self.peers[index].phase != Phase::Requested {
                    self.schedule(now, command_status(opcode, 2));
                    return;
                }
                self.schedule(now, command_status(opcode, 0));
                if opcode == 0x040A {
                    let peer = &mut self.peers[index];
                    peer.phase = Phase::Idle;
                    peer.retry_at = Some(after(now, hz, 10_000_000));
                    peer.page(now, hz, self.settings.scan_enable & 2 != 0);
                    self.event_connection(later, index, p[6]);
                } else {
                    let complete = if p[6] == 0 {
                        self.role_change(later, index, 0);
                        after(later, hz, 1_000)
                    } else {
                        later
                    };
                    self.peers[index].phase = Phase::Accepting(complete);
                }
            }
            0x040B..=0x040E => {
                self.schedule(now, command_complete(opcode, 0, &addr));
                let auth = self.peers[index].authentication;
                match (opcode, auth) {
                    (0x040B, Authentication::Key) => self.authentication_complete(later, index, 0),
                    (0x040C, Authentication::Key) => {
                        self.peers[index].authentication = Authentication::Pin;
                        self.event(later, 0x16, &addr);
                    }
                    (0x040D, Authentication::Pin) => {
                        let mut parameters = addr.to_vec();
                        parameters.extend([index as u8 + 1; 16]);
                        parameters.push(0);
                        self.event(later, 0x18, &parameters);
                        self.authentication_complete(after(later, hz, 1_000), index, 0);
                    }
                    (0x040E, Authentication::Pin) => self.authentication_complete(later, index, 6),
                    _ => {}
                }
            }
            0x0419 => {
                self.schedule(now, command_status(opcode, 0));
                let mut packet = remote_name_complete(0, packet_address(p));
                packet[9..9 + REMOTE_NAME.len()].copy_from_slice(REMOTE_NAME);
                self.schedule(later, packet);
            }
            0x080B => {
                let status = if self.peers[index].connected_now() {
                    0
                } else {
                    2
                };
                self.schedule(now, command_status(opcode, status));
                if status == 0 {
                    self.role_change(later, index, p[6]);
                }
            }
            _ => unreachable!(),
        }
    }

    fn handle_command(
        &mut self,
        now: u64,
        hz: u32,
        later: u64,
        opcode: u16,
        index: usize,
        p: &[u8],
    ) {
        let [lo, hi] = handle(index);
        let mut parameters = vec![0, lo, hi];
        let event = match opcode {
            0x0406 => {
                self.schedule(now, command_status(opcode, 0));
                let peer = &mut self.peers[index];
                peer.phase = Phase::Disconnecting(later);
                peer.open_at = None;
                peer.report_at = None;
                return;
            }
            0x040F => {
                parameters.extend(&p[2..4]);
                0x1D
            }
            0x0411 => {
                self.schedule(now, command_status(opcode, 0));
                self.peers[index].authentication = Authentication::Key;
                self.event(later, 0x17, &address(index));
                return;
            }
            0x0413 => {
                parameters.push(p[2]);
                0x08
            }
            0x041B => {
                parameters.extend([0xBC, 2, 4, 0x38, 8, 0, 0, 0]);
                0x0B
            }
            0x041D => {
                parameters.extend([2, 0x0F, 0, 0x29, 2]);
                0x0C
            }
            0x041F => {
                parameters.extend([0, 0]);
                0x1C
            }
            0x0803 | 0x0804 => {
                let interval = if opcode == 0x0803 {
                    u16::from_le_bytes([p[2], p[3]])
                } else {
                    0
                };
                let peer = &mut self.peers[index];
                peer.sniff = (opcode == 0x0803).then_some(interval);
                peer.report_at = None;
                peer.update_reporting(later, hz);
                parameters.push(if opcode == 0x0803 { 2 } else { 0 });
                parameters.extend(interval.to_le_bytes());
                0x14
            }
            0x0807 => {
                parameters.extend(&p[2..20]);
                0x0D
            }
            0x0C2D => {
                self.schedule(now, command_complete(opcode, 0, &[lo, hi, 0]));
                return;
            }
            0x080D | 0x0C28 | 0x0C37 => {
                self.schedule(now, command_complete(opcode, 0, &[lo, hi]));
                return;
            }
            _ => unreachable!(),
        };
        self.schedule(now, command_status(opcode, 0));
        self.event(later, event, &parameters);
    }

    fn authentication_complete(&mut self, at: u64, index: usize, status: u8) {
        self.peers[index].authentication = Authentication::None;
        let [lo, hi] = handle(index);
        self.event(at, 6, &[status, lo, hi]);
    }

    fn role_change(&mut self, at: u64, index: usize, role: u8) {
        let mut parameters = vec![0];
        parameters.extend(address(index));
        parameters.push(role);
        self.event(at, 0x12, &parameters);
    }

    fn event_connection(&mut self, at: u64, index: usize, status: u8) {
        let mut packet = connection_complete(status, remote_address(index as u8 + 1));
        if status == 0 {
            packet[3..5].copy_from_slice(&handle(index));
        }
        self.schedule(at, packet);
    }

    pub(super) fn event(&mut self, at: u64, code: u8, parameters: &[u8]) {
        let mut packet = vec![code, parameters.len() as u8];
        packet.extend_from_slice(parameters);
        self.schedule(at, packet);
    }

    pub(super) fn disconnect_remote(&mut self, at: u64, index: usize, reason: u8) {
        self.peers[index].reset_link();
        self.peers[index].press_only = true;
        self.drop_bulk(index);
        let [lo, hi] = handle(index);
        self.event(at, 5, &[0, lo, hi, reason]);
    }
}

#[cfg(test)]
#[path = "link_tests.rs"]
mod tests;
