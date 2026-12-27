//! The guest's Remote, the driver and a mock real Remote whose accessory answers random bytes:
//! what the guest sends must reach the mock unchanged and in order, and what the mock answers
//! must reach the guest unchanged, or not at all.

use super::accessory::{ANSWER_MS, SILENT_MS};
use super::test_reports::*;
use super::*;
use alchemii_wii::remote::{Remote, accessory_bytes};

/// A fixed sequence of random numbers (xorshift).
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn byte(&mut self) -> u8 {
        (self.next() >> 24) as u8
    }
    fn bytes(&mut self, count: usize) -> Vec<u8> {
        (0..count).map(|_| self.byte()).collect()
    }
    fn below(&mut self, limit: u64) -> u64 {
        (self.next() >> 16) % limit
    }
}

fn is_accessory_access(report: &[u8]) -> bool {
    matches!(report, [0x16 | 0x17, flags, block, ..]
        if flags & 0x0C != 0 && matches!(block & 0xFE, 0xA4 | 0xA6))
}

struct Rig {
    guest: Remote,
    driver: RealRemote<Fake<framing::Hidapi>>,
    random: Random,
    now: u64,
    /// Accesses to the accessory the mock received.
    received: Vec<Vec<u8>>,
    /// What the mock answered to them.
    answered: Vec<Vec<u8>>,
    /// What the guest received, data reports apart.
    guest_got: Vec<Vec<u8>>,
    /// The mock ignores accesses.
    mute: bool,
    /// The accessory's part of the mock's flags.
    present: bool,
    /// The mode the driver last set.
    mode: u8,
    logs: Vec<String>,
}

impl Rig {
    fn new(seed: u64) -> Self {
        let mut driver = RealRemote::new(0, "remote".into(), "address".into(), FakeDevice::new());
        driver.set_trace(true);
        driver.set_own_accessory(true);
        let mut rig = Rig {
            guest: Remote::new(),
            driver,
            random: Random(seed),
            now: 0,
            received: Vec::new(),
            answered: Vec::new(),
            guest_got: Vec::new(),
            mute: false,
            present: true,
            mode: 0,
            logs: Vec::new(),
        };
        let link = rig.driver.accessory().unwrap();
        while !link.is_ready() {
            assert!(rig.now < 5_000, "setup did not finish");
            rig.step();
        }
        rig.guest.set_accessory(Some(link));
        rig.guest.output(&[0x12, 0x00, 0x30]);
        for _ in 0..5 {
            rig.step();
        }
        assert!(rig.received.is_empty(), "setup touched the accessory");
        rig.guest_got.clear();
        rig
    }

    /// The mock's side: answers what arrived.
    fn mock(&mut self) {
        let sent = self.driver.transport_mut().take_sent();
        let mut accesses = 0;
        for report in sent {
            if is_accessory_access(&report) {
                accesses += 1;
                assert_eq!(accesses, 1, "one access at a time");
                self.received.push(report.clone());
                if !self.mute {
                    self.answer(&report);
                }
                continue;
            }
            let reply = match report[0] {
                0x12 => {
                    self.mode = report[2];
                    continue;
                }
                0x15 => status(Buttons::default(), 0x10 | u8::from(self.present) << 1, 150),
                0x16 => ack(0x16, 0),
                0x17 => {
                    let block = sample_accel_cal([512; 3], [616; 3]);
                    let device = self.driver.transport_mut();
                    device.push_report(read_reply(0x0016, 0, &block[..16]));
                    read_reply(0x0026, 0, &block[16..])
                }
                _ => continue,
            };
            self.driver.transport_mut().push_report(reply);
        }
    }

    /// Random answers in the form of the real ones: buttons, results and data are all random.
    fn answer(&mut self, request: &[u8]) {
        let mut replies = Vec::new();
        if request[0] == 0x16 {
            let mut reply = vec![0x22];
            reply.extend(self.random.bytes(2));
            reply.push(0x16);
            reply.push(if self.random.below(4) == 0 { 7 } else { 0 });
            replies.push(reply);
        } else {
            let start = u16::from_be_bytes([request[3], request[4]]);
            let size = u16::from_be_bytes([request[5], request[6]]);
            for offset in (0..size).step_by(16) {
                let failed = self.random.below(6) == 0;
                let mut reply = vec![0x21];
                reply.extend(self.random.bytes(2));
                reply.push(if failed {
                    0xF7
                } else {
                    (((size - offset).min(16) - 1) << 4) as u8
                });
                reply.extend(start.wrapping_add(offset).to_be_bytes());
                reply.extend(self.random.bytes(16));
                replies.push(reply);
                if failed {
                    break;
                }
            }
        }
        for reply in replies {
            self.answered.push(reply.clone());
            self.driver.transport_mut().push_report(reply);
        }
    }

    /// 10 ms: the driver runs, the mock answers, the guest gets one report period.
    fn step(&mut self) -> Option<Vec<u8>> {
        self.driver.poll(self.now);
        self.logs.extend(self.driver.drain_logs());
        self.mock();
        self.now += 10;
        let report = self.guest.poll()?;
        if report[0] < 0x30 {
            self.guest_got.push(report.clone());
        }
        Some(report)
    }

    fn random_access(&mut self) -> Vec<u8> {
        let block = [0xA4, 0xA5, 0xA6, 0xA7][self.random.below(4) as usize];
        let flags = 0x04 | (self.random.byte() & 1);
        let register = self.random.byte();
        if self.random.below(2) == 0 {
            let mut report = vec![0x16, flags, block, 0, register];
            // The size and the unused bytes too go out as the guest wrote them.
            report.extend(self.random.bytes(17));
            report
        } else {
            let size = self.random.below(40) as u8 + 1;
            vec![0x17, flags, block, 0, register, 0, size]
        }
    }
}

#[test]
fn accesses_and_answers_pass_unchanged_and_in_order() {
    let mut rig = Rig::new(0x1234_5678_9ABC_DEF1);
    let mut sent = Vec::new();
    for _ in 0..300 {
        for _ in 0..rig.random.below(4) {
            let access = rig.random_access();
            rig.guest.output(&access);
            sent.push(access);
        }
        for _ in 0..rig.random.below(12) + 8 {
            rig.step();
        }
    }
    for _ in 0..100 {
        rig.step();
    }
    assert!(sent.len() > 300);
    assert_eq!(rig.received, sent);
    assert_eq!(rig.guest_got, rig.answered);
}

#[test]
fn emulated_parts_stay_emulated_and_answers_keep_their_places() {
    let mut rig = Rig::new(77);
    // A camera register write, an accessory read, a status request, an EEPROM read.
    let mut camera = vec![0x16, 0x04, 0xB0, 0, 0x33, 1, 1];
    camera.resize(22, 0);
    rig.guest.output(&camera);
    rig.guest.output(&[0x17, 0x04, 0xA4, 0, 0xFA, 0, 6]);
    rig.guest.output(&[0x15, 0]);
    rig.guest.output(&[0x17, 0x00, 0, 0, 0x16, 0, 10]);
    for _ in 0..10 {
        rig.step();
    }
    assert_eq!(rig.received, [vec![0x17, 0x04, 0xA4, 0, 0xFA, 0, 6]]);
    assert_eq!(rig.guest_got.len(), 4);
    assert_eq!(rig.guest_got[0], ack(0x16, 0));
    assert_eq!(rig.guest_got[1], rig.answered[0]);
    // The accessory flag is the real one.
    assert_eq!(rig.guest_got[2][..4], [0x20, 0, 0, 0x02]);
    assert_eq!(rig.guest_got[3][..6], [0x21, 0, 0, 0x90, 0, 0x16]);
}

#[test]
fn an_access_without_an_answer_stays_unanswered() {
    let mut rig = Rig::new(5);
    rig.mute = true;
    let first = vec![0x17, 0x04, 0xA6, 0, 0xFA, 0, 6];
    rig.guest.output(&first);
    let second = vec![0x17, 0x04, 0xA4, 0, 0xFA, 0, 6];
    rig.guest.output(&second);
    for _ in 0..5 {
        assert_eq!(rig.step(), None);
    }
    assert_eq!(rig.received, std::slice::from_ref(&first));
    rig.mute = false;
    for _ in 0..ANSWER_MS / 10 + 10 {
        rig.step();
    }
    assert_eq!(rig.received, [first, second]);
    assert_eq!(rig.answered.len(), 1);
    assert_eq!(rig.guest_got, rig.answered);
    assert!(
        rig.logs
            .iter()
            .any(|line| line.ends_with("read 6 bytes at a600fa: no answer"))
    );
}

#[test]
fn a_foreign_answer_is_not_handed_to_the_guest() {
    let mut rig = Rig::new(9);
    rig.mute = true;
    rig.guest.output(&[0x17, 0x04, 0xA4, 0, 0xFA, 0, 6]);
    rig.step();
    let foreign = read_reply(0x0020, 0, &[0xAB; 16]);
    rig.driver.transport_mut().push_report(foreign);
    rig.driver.transport_mut().push_report(ack(0x16, 0));
    for _ in 0..5 {
        rig.step();
    }
    assert!(rig.guest_got.is_empty());
    let noted = |what: &str| rig.logs.iter().any(|line| line.contains(what));
    assert!(noted("a read Alchemii did not send"));
    assert!(noted("a write Alchemii did not send"));
}

#[test]
fn accessory_bytes_are_copied_in_every_mode_that_has_them() {
    let mut rig = Rig::new(31);
    for mode in [0x32, 0x34, 0x35, 0x36, 0x37, 0x3D] {
        rig.guest.output(&[0x12, 0x04, mode]);
        // Until the Remote reports in this mode the guest gets no data report.
        assert_eq!(rig.step(), None);
        rig.step();
        assert_eq!(rig.mode, mode);
        let (start, length) = accessory_bytes(mode).unwrap();
        for _ in 0..20 {
            let mut report = rig.random.bytes(start + length);
            report[0] = mode;
            rig.driver.transport_mut().push_report(report.clone());
            let got = rig.step().unwrap();
            assert_eq!(got.len(), start + length);
            assert_eq!(got[0], mode);
            assert_eq!(got[start..], report[start..]);
        }
    }
    // A mode without them: the driver uses its own, and the guest's report is made here.
    rig.guest.output(&[0x12, 0x04, 0x31]);
    assert_eq!(rig.step().unwrap()[0], 0x31);
    rig.step();
    assert_eq!(rig.mode, 0x37);
}

#[test]
fn plugging_reaches_the_guest_as_a_status_report() {
    let mut rig = Rig::new(3);
    rig.guest.output(&[0x12, 0x04, 0x35]);
    for _ in 0..5 {
        rig.step();
    }
    for (flags, mode_again) in [(0x10, true), (0x12, true), (0x12, true)] {
        rig.mode = 0;
        rig.driver
            .transport_mut()
            .push_report(status(Buttons::default(), flags, 150));
        rig.step();
        rig.step();
        assert_eq!(rig.mode == 0x35, mode_again);
    }
    let flags: Vec<_> = rig.guest_got.iter().map(|got| (got[0], got[3])).collect();
    assert_eq!(flags, [(0x20, 0x00), (0x20, 0x02)]);
    // As with the emulated port, data reports stop until the guest sets the mode.
    let mut report = rig.random.bytes(22);
    report[0] = 0x35;
    rig.driver.transport_mut().push_report(report);
    assert_eq!(rig.step(), None);
}

#[test]
fn a_lost_remote_answers_nothing_more() {
    let mut rig = Rig::new(21);
    rig.mute = true;
    let link = rig.driver.accessory().unwrap();
    rig.guest.output(&[0x17, 0x04, 0xA4, 0, 0xFA, 0, 6]);
    rig.guest.output(&[0x17, 0x04, 0xA4, 0, 0x20, 0, 16]);
    rig.step();
    rig.driver.transport_mut().push_disconnect();
    rig.step();
    assert!(!rig.driver.is_connected());
    rig.driver.set_own_accessory(false);
    assert!(!link.is_ready());
    assert!(link.take_request().is_none());
    rig.guest.output(&[0x17, 0x04, 0xA4, 0, 0xFA, 0, 6]);
    assert!(link.take_request().is_none());
    assert!(rig.guest_got.is_empty());
}

#[test]
fn a_new_guest_connection_gets_no_answer_to_an_old_access() {
    let mut rig = Rig::new(8);
    rig.mute = true;
    let access = [0x17, 0x04, 0xA4, 0, 0xFA, 0, 6];
    rig.guest.output(&access);
    rig.step();
    rig.guest.disconnect();
    rig.answer(&access);
    rig.mute = false;
    rig.answered.clear();
    rig.guest.output(&access);
    for _ in 0..10 {
        rig.step();
    }
    assert_eq!(rig.received.len(), 2);
    assert_eq!(rig.guest_got, rig.answered);
}

#[test]
fn logs_and_save_states_hold_no_accessory_data() {
    let mut rig = Rig::new(0xF00D);
    rig.guest.output(&[0x12, 0x04, 0x37]);
    let mut write = vec![0x16, 0x04, 0xA4, 0, 0x40, 16];
    write.extend([0xC7; 16]);
    rig.guest.output(&write);
    rig.guest.output(&[0x17, 0x04, 0xA4, 0, 0x20, 0, 16]);
    rig.mute = true;
    for _ in 0..5 {
        rig.step();
    }
    let answers = [ack(0x16, 0), read_reply(0x0020, 0, &[0xC7; 16])];
    for answer in answers {
        rig.driver.transport_mut().push_report(answer);
        for _ in 0..5 {
            rig.step();
        }
    }
    let data = data_0x37(Buttons::default(), [512; 3], &[], [0xC7; 6]);
    rig.driver.transport_mut().push_report(data);
    assert_eq!(rig.step().unwrap()[16..], [0xC7; 6]);
    assert_eq!(rig.guest_got.len(), 2);
    let debug = format!("{:?}", rig.guest);
    for line in rig.logs.iter().chain([&debug]) {
        assert!(!line.contains("c7") && !line.contains("199"), "{line}");
    }
    assert!(
        rig.logs
            .iter()
            .any(|line| line.contains("read 16 bytes at a40020: result 0"))
    );
}

#[test]
fn the_player_is_told_once_when_no_accessory_answers() {
    let mut rig = Rig::new(2);
    rig.mute = true;
    let link = rig.driver.accessory().unwrap();
    let mut told = 0;
    for step in 0..(2 * SILENT_MS + 3 * ANSWER_MS) / 10 {
        if step % 200 == 0 {
            rig.guest.output(&[0x17, 0x04, 0xA6, 0, 0xFA, 0, 6]);
        }
        rig.step();
        if link.take_silent() {
            told += 1;
            assert!(step * 10 >= SILENT_MS);
        }
    }
    assert_eq!(told, 1);
}

#[test]
fn the_manager_switches_a_connected_remote_over() {
    let mut manager = RealRemoteManager::<Fake<framing::Hidapi>>::new();
    manager.attach("remote".into(), "address".into(), FakeDevice::new());
    assert_eq!(manager.accessories(), [None, None, None, None]);
    manager.set_own_accessories([true, false, false, false]);
    let first = manager.accessories()[0].clone();
    assert!(first.is_some());
    manager.set_own_accessories([true, true, false, false]);
    assert_eq!(manager.accessories()[0], first);
    manager.set_own_accessories([false; 4]);
    assert_eq!(manager.accessories()[0], None);
    // One that connects later starts with it.
    manager.set_own_accessories([false, true, false, false]);
    manager.attach("remote".into(), "address".into(), FakeDevice::new());
    assert!(manager.accessories()[1].is_some());
}

#[test]
fn an_answer_waits_for_the_emulated_ones_before_it() {
    let mut rig = Rig::new(41);
    for _ in 0..6 {
        rig.guest.output(&[0x11, 0x12]);
    }
    rig.guest.output(&[0x17, 0x04, 0xA4, 0, 0xFA, 0, 6]);
    for _ in 0..10 {
        rig.step();
    }
    assert_eq!(rig.guest_got[..6], vec![ack(0x11, 0); 6]);
    assert_eq!(rig.guest_got[6..], rig.answered);
}
