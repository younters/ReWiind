//! How each transport carries a Wii Remote's HID reports (spec 09 section 3, spec 03f section 2).
//!
//! Inside this crate a report is a byte string that starts with its report ID. A transport is a
//! [`Link`] that moves the platform's packets, wrapped in [`Framed`] with the [`Framing`] of that
//! platform, so every platform runs the same setup, parsing and conversion code.

use std::fmt::Debug;
use std::marker::PhantomData;

/// A report from the remote, or the end of the connection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// An input report, starting with its report ID.
    Report(Vec<u8>),
    /// The link closed.
    Disconnected,
}

/// One remote's report channel, as the protocol driver sees it.
pub trait Transport {
    /// Sends one output report, starting with its report ID.
    fn send(&mut self, report: &[u8]) -> Result<(), String>;
    /// Takes the next event from the remote, if any.
    fn recv(&mut self) -> Option<Event>;
}

/// What a platform link delivers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkEvent<P> {
    /// One packet as the platform delivers it.
    Packet(P),
    /// The link closed.
    Disconnected,
}

/// A platform connection that moves packets in the platform's own framing.
pub trait Link {
    /// The platform's packet.
    type Packet;
    /// Sends one packet.
    fn write(&mut self, packet: Self::Packet) -> Result<(), String>;
    /// Takes the next packet or the end of the connection, if any.
    fn read(&mut self) -> Option<LinkEvent<Self::Packet>>;
}

/// Conversion between reports and one platform's packets.
pub trait Framing {
    /// The platform's packet.
    type Packet: Clone + Debug + PartialEq;
    /// Host to remote: the packet carrying an output report.
    fn encode_output(report: &[u8]) -> Self::Packet;
    /// Remote to host: the input report a packet carries, or `None` for anything else.
    fn decode_input(packet: &Self::Packet) -> Option<Vec<u8>>;
    /// The remote's side (fake devices): the packet carrying an input report.
    fn encode_input(report: &[u8]) -> Self::Packet;
    /// The remote's side (fake devices): the output report a packet carries.
    fn decode_output(packet: &Self::Packet) -> Option<Vec<u8>>;
}

/// IOBluetooth on macOS: the L2CAP data channel (PSM 0x13), where every input report arrives
/// after 0xA1 and every output report is sent after 0xA2 (wiki, spec 03f section 2).
#[derive(Clone, Copy, Debug)]
pub struct Bluetooth;

/// Prefix of input reports on the data channel.
pub const INPUT_PREFIX: u8 = 0xA1;
/// Prefix of output reports on the data channel.
pub const OUTPUT_PREFIX: u8 = 0xA2;

fn prefixed(prefix: u8, report: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(report.len() + 1);
    packet.push(prefix);
    packet.extend_from_slice(report);
    packet
}

fn unprefixed(prefix: u8, packet: &[u8]) -> Option<Vec<u8>> {
    match packet.split_first() {
        Some((&first, report)) if first == prefix && !report.is_empty() => Some(report.to_vec()),
        _ => None,
    }
}

impl Framing for Bluetooth {
    type Packet = Vec<u8>;

    fn encode_output(report: &[u8]) -> Vec<u8> {
        prefixed(OUTPUT_PREFIX, report)
    }

    fn decode_input(packet: &Vec<u8>) -> Option<Vec<u8>> {
        unprefixed(INPUT_PREFIX, packet)
    }

    fn encode_input(report: &[u8]) -> Vec<u8> {
        prefixed(INPUT_PREFIX, report)
    }

    fn decode_output(packet: &Vec<u8>) -> Option<Vec<u8>> {
        unprefixed(OUTPUT_PREFIX, packet)
    }
}

/// `hidapi` on Linux and Windows: the HID layer adds the transaction prefix, and a buffer is the
/// report ID followed by the report's data, in both directions (spec 09 section 3).
#[derive(Clone, Copy, Debug)]
pub struct Hidapi;

impl Framing for Hidapi {
    type Packet = Vec<u8>;

    fn encode_output(report: &[u8]) -> Vec<u8> {
        report.to_vec()
    }

    fn decode_input(packet: &Vec<u8>) -> Option<Vec<u8>> {
        (!packet.is_empty()).then(|| packet.clone())
    }

    fn encode_input(report: &[u8]) -> Vec<u8> {
        report.to_vec()
    }

    fn decode_output(packet: &Vec<u8>) -> Option<Vec<u8>> {
        (!packet.is_empty()).then(|| packet.clone())
    }
}

/// A WebHID report: `sendReport(id, data)` and the `inputreport` event's `reportId` and `data`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HidReport {
    /// The report ID, passed separately from the data.
    pub id: u8,
    /// The report's data after its ID.
    pub data: Vec<u8>,
}

/// WebHID in Chromium-based browsers (spec 09 section 4).
#[derive(Clone, Copy, Debug)]
pub struct WebHid;

fn split(report: &[u8]) -> HidReport {
    match report.split_first() {
        Some((&id, data)) => HidReport {
            id,
            data: data.to_vec(),
        },
        None => HidReport {
            id: 0,
            data: Vec::new(),
        },
    }
}

fn joined(packet: &HidReport) -> Vec<u8> {
    let mut report = Vec::with_capacity(packet.data.len() + 1);
    report.push(packet.id);
    report.extend_from_slice(&packet.data);
    report
}

impl Framing for WebHid {
    type Packet = HidReport;

    fn encode_output(report: &[u8]) -> HidReport {
        split(report)
    }

    fn decode_input(packet: &HidReport) -> Option<Vec<u8>> {
        (packet.id != 0).then(|| joined(packet))
    }

    fn encode_input(report: &[u8]) -> HidReport {
        split(report)
    }

    fn decode_output(packet: &HidReport) -> Option<Vec<u8>> {
        (packet.id != 0).then(|| joined(packet))
    }
}

/// A platform link with its framing applied: the transport every platform hands the driver.
pub struct Framed<F: Framing, L: Link<Packet = F::Packet>> {
    link: L,
    framing: PhantomData<F>,
}

impl<F: Framing, L: Link<Packet = F::Packet>> Framed<F, L> {
    /// Wraps a platform link.
    pub fn new(link: L) -> Self {
        Self {
            link,
            framing: PhantomData,
        }
    }

    /// The platform link.
    pub fn link(&self) -> &L {
        &self.link
    }

    /// The platform link, mutably.
    pub fn link_mut(&mut self) -> &mut L {
        &mut self.link
    }
}

impl<F: Framing, L: Link<Packet = F::Packet>> Transport for Framed<F, L> {
    fn send(&mut self, report: &[u8]) -> Result<(), String> {
        self.link.write(F::encode_output(report))
    }

    fn recv(&mut self) -> Option<Event> {
        loop {
            match self.link.read()? {
                LinkEvent::Disconnected => return Some(Event::Disconnected),
                LinkEvent::Packet(packet) => {
                    if let Some(report) = F::decode_input(&packet) {
                        return Some(Event::Report(report));
                    }
                }
            }
        }
    }
}

/// A fake remote on the far side of a platform link: the tests feed it input reports and read
/// back what the driver sent, both through the platform's packets (spec 03f section 7 item 1).
#[cfg(any(test, feature = "fake"))]
#[derive(Debug)]
pub struct FakeDevice<F: Framing> {
    incoming: std::collections::VecDeque<LinkEvent<F::Packet>>,
    sent: Vec<F::Packet>,
}

#[cfg(any(test, feature = "fake"))]
impl<F: Framing> Link for FakeDevice<F> {
    type Packet = F::Packet;

    fn write(&mut self, packet: F::Packet) -> Result<(), String> {
        self.sent.push(packet);
        Ok(())
    }

    fn read(&mut self) -> Option<LinkEvent<F::Packet>> {
        self.incoming.pop_front()
    }
}

/// A fake remote behind a platform's framing.
#[cfg(any(test, feature = "fake"))]
pub type Fake<F> = Framed<F, FakeDevice<F>>;

#[cfg(any(test, feature = "fake"))]
impl<F: Framing> FakeDevice<F> {
    /// A fake remote with nothing queued, already wrapped in its framing.
    #[allow(clippy::new_ret_no_self)]
    pub fn new() -> Fake<F> {
        Framed::new(Self {
            incoming: std::collections::VecDeque::new(),
            sent: Vec::new(),
        })
    }
}

#[cfg(any(test, feature = "fake"))]
impl<F: Framing> Fake<F> {
    /// Queues an input report (starting with its ID) as the platform would deliver it.
    pub fn push_report(&mut self, report: Vec<u8>) {
        let packet = F::encode_input(&report);
        self.link.incoming.push_back(LinkEvent::Packet(packet));
    }

    /// Queues a platform packet as is.
    pub fn push_packet(&mut self, packet: F::Packet) {
        self.link.incoming.push_back(LinkEvent::Packet(packet));
    }

    /// Queues the end of the connection.
    pub fn push_disconnect(&mut self) {
        self.link.incoming.push_back(LinkEvent::Disconnected);
    }

    /// The output reports sent so far, read back from the platform's packets.
    pub fn sent(&self) -> Vec<Vec<u8>> {
        self.link.sent.iter().map(Self::output).collect()
    }

    /// Takes the output reports sent so far.
    pub fn take_sent(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.link.sent)
            .iter()
            .map(Self::output)
            .collect()
    }

    /// Takes the platform packets sent so far.
    pub fn take_packets(&mut self) -> Vec<F::Packet> {
        std::mem::take(&mut self.link.sent)
    }

    fn output(packet: &F::Packet) -> Vec<u8> {
        F::decode_output(packet).unwrap_or_else(|| panic!("malformed output packet {packet:?}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_platform_frames_reports_as_it_carries_them() {
        let leds = [0x11, 0x10];
        assert_eq!(Bluetooth::encode_output(&leds), vec![0xA2, 0x11, 0x10]);
        assert_eq!(Hidapi::encode_output(&leds), vec![0x11, 0x10]);
        assert_eq!(
            WebHid::encode_output(&leds),
            HidReport {
                id: 0x11,
                data: vec![0x10]
            }
        );
        let status = [0x20, 0, 0, 0x02, 0, 0, 0xC0];
        assert_eq!(
            Bluetooth::decode_input(&[&[0xA1][..], &status].concat()),
            Some(status.to_vec())
        );
        assert_eq!(Bluetooth::decode_input(&status.to_vec()), None);
        assert_eq!(Bluetooth::decode_input(&vec![0xA1]), None);
        assert_eq!(
            Hidapi::decode_input(&status.to_vec()),
            Some(status.to_vec())
        );
        assert_eq!(Hidapi::decode_input(&Vec::new()), None);
        assert_eq!(
            WebHid::decode_input(&HidReport {
                id: 0x20,
                data: status[1..].to_vec()
            }),
            Some(status.to_vec())
        );
        assert_eq!(
            WebHid::decode_input(&HidReport {
                id: 0,
                data: vec![1]
            }),
            None
        );
    }

    #[test]
    fn framed_transport_skips_foreign_packets_and_reports_disconnects() {
        let mut fake = FakeDevice::<Bluetooth>::new();
        fake.push_packet(vec![0x42, 0x30, 0, 0]);
        fake.push_report(vec![0x30, 0x00, 0x08]);
        fake.push_disconnect();
        assert_eq!(fake.recv(), Some(Event::Report(vec![0x30, 0x00, 0x08])));
        assert_eq!(fake.recv(), Some(Event::Disconnected));
        assert_eq!(fake.recv(), None);
        fake.send(&[0x15, 0x00]).unwrap();
        assert_eq!(fake.take_packets(), vec![vec![0xA2, 0x15, 0x00]]);
    }
}
