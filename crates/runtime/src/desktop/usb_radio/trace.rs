//! Spec 03g. Session numbers are allocated on successful connection and
//! never recycled. Only the guest thread feeds this observer, after transfer.
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct Trace {
    next: u64,
    active: HashMap<u16, Link>,
}

#[derive(Default)]
struct Link {
    number: u64,
    // L2CAP Connection Request for HID data, from either side.
    pending: Option<(bool, u8, u16)>,
    guest_channel: Option<u16>,
    reported: bool,
}

fn word(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

impl Trace {
    pub(super) fn clear(&mut self) {
        self.active.clear();
    }

    pub(super) fn event(&mut self, bytes: &[u8]) -> Option<String> {
        if bytes.len() != usize::from(*bytes.get(1)?) + 2 {
            return None;
        }
        match bytes {
            [3, 11, 0, lo, hi, _, _, _, _, _, _, 1, _] => {
                let handle = u16::from_le_bytes([*lo, *hi]);
                self.next += 1;
                self.active.insert(
                    handle,
                    Link {
                        number: self.next,
                        ..Link::default()
                    },
                );
                Some(format!("link #{} connected", self.next))
            }
            [5, 4, 0, lo, hi, _] => {
                let link = self.active.remove(&u16::from_le_bytes([*lo, *hi]))?;
                Some(format!("link #{} disconnected", link.number))
            }
            [6, 3, status, lo, hi] => {
                let link = self.active.get(&u16::from_le_bytes([*lo, *hi]))?;
                Some(if *status == 0 {
                    format!("link #{} authenticated", link.number)
                } else {
                    format!(
                        "link #{} authentication failed (status {status:02x})",
                        link.number
                    )
                })
            }
            [14, _, _, 3, 12, 0, ..] => {
                self.clear();
                None
            }
            _ => None,
        }
    }

    pub(super) fn acl(&mut self, incoming: bool, bytes: &[u8]) -> Option<String> {
        if bytes.len() < 8
            || usize::from(word(&bytes[2..])) != bytes.len() - 4
            || usize::from(word(&bytes[4..])) != bytes.len() - 8
        {
            return None;
        }
        let header = word(bytes);
        // Exclude continuations and broadcasts. A Remote data report fits
        // in one complete ACL packet (03c, Remote).
        if !matches!(header >> 12, 0 | 2 | 3) {
            return None;
        }
        let link = self.active.get_mut(&(header & 0xfff))?;
        let channel = word(&bytes[6..]);
        let mut payload = &bytes[8..];
        if channel == 1 {
            while payload.len() >= 4 {
                let n = usize::from(word(&payload[2..]));
                let (body, rest) = payload[4..].split_at_checked(n)?;
                let id = payload[1];
                match (payload[0], body) {
                    (2, [0x13, 0, lo, hi]) => {
                        link.pending = Some((incoming, id, u16::from_le_bytes([*lo, *hi])))
                    }
                    (3, [_, _, _, _, 0, 0, 0, 0])
                        if link.pending == Some((!incoming, id, word(&body[2..]))) =>
                    {
                        link.pending = None;
                        link.guest_channel = Some(if incoming {
                            word(&body[2..])
                        } else {
                            word(body)
                        });
                    }
                    _ => {}
                }
                payload = rest;
            }
            return None;
        }
        if !incoming || channel < 0x40 || link.guest_channel != Some(channel) || link.reported {
            return None;
        }
        let [0xa1, id, data @ ..] = payload else {
            return None;
        };
        let expected = match id {
            0x30 => 2,
            0x31 => 5,
            0x32 => 10,
            0x33 => 17,
            0x34..=0x37 | 0x3d..=0x3f => 21,
            _ => return None,
        };
        if data.len() != expected {
            return None;
        }
        link.reported = true;
        Some(format!(
            "link #{} first Remote input delivered to guest",
            link.number
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn acl(handle: u8, cid: u8, payload: &[u8]) -> Vec<u8> {
        let n = payload.len() as u8;
        let mut bytes = vec![handle, 0x21, n + 4, 0, n, 0, cid, 0];
        bytes.extend(payload);
        bytes
    }
    fn establish(trace: &mut Trace, handle: u8, number: u64, remote: bool) {
        assert_eq!(
            trace.event(&[3, 11, 0, handle, 1, 99, 98, 97, 96, 95, 94, 1, 0]),
            Some(format!("link #{number} connected"))
        );
        let (source, destination) = if remote { (0x41, 0x61) } else { (0x61, 0x41) };
        trace.acl(remote, &acl(handle, 1, &[2, 7, 4, 0, 0x13, 0, source, 0]));
        trace.acl(
            !remote,
            &acl(
                handle,
                1,
                &[3, 7, 8, 0, destination, 0, source, 0, 0, 0, 0, 0],
            ),
        );
    }

    #[test]
    fn concurrent_links_and_reused_handles_have_separate_first_reports() {
        let mut trace = Trace::default();
        establish(&mut trace, 77, 1, true);
        establish(&mut trace, 78, 2, false);
        assert_eq!(
            trace.event(&[6, 3, 0, 78, 1]).unwrap(),
            "link #2 authenticated"
        );
        assert_eq!(
            trace.event(&[6, 3, 6, 77, 1]).unwrap(),
            "link #1 authentication failed (status 06)"
        );
        let first = acl(77, 0x61, &[0xa1, 0x30, 0xaa, 0xbb]);
        let second = acl(78, 0x61, &[0xa1, 0x31, 1, 2, 3, 4, 5]);
        assert_eq!(
            trace.acl(true, &second).unwrap(),
            "link #2 first Remote input delivered to guest"
        );
        assert_eq!(
            trace.acl(true, &first).unwrap(),
            "link #1 first Remote input delivered to guest"
        );
        assert!(trace.acl(true, &first).is_none());
        assert_eq!(
            trace.event(&[5, 4, 0, 77, 1, 0x16]).unwrap(),
            "link #1 disconnected"
        );
        assert!(trace.acl(true, &first).is_none());
        establish(&mut trace, 77, 3, true);
        assert_eq!(
            trace.acl(true, &first).unwrap(),
            "link #3 first Remote input delivered to guest"
        );
        assert!(trace.acl(true, &second).is_none());
    }

    #[test]
    fn ignore_unrelated_data_and_short_guest_reads() {
        let mut trace = Trace::default();
        establish(&mut trace, 77, 1, true);
        let data = [0xa1, 0x30, 0, 0];
        let full = acl(77, 0x61, &data);
        for n in 0..full.len() {
            assert!(trace.acl(true, &full[..n]).is_none());
        }
        assert!(trace.acl(false, &full).is_none());
        assert!(trace.acl(true, &acl(78, 0x61, &data)).is_none());
        assert!(trace.acl(true, &acl(77, 0x60, &data)).is_none());
        assert!(
            trace
                .acl(true, &acl(77, 0x61, &[0xa1, 0x22, 1, 2, 3, 4]))
                .is_none()
        );
        assert!(
            trace
                .acl(true, &acl(77, 0x61, &[0xa1, 0x37, 1, 2]))
                .is_none()
        );
        assert!(trace.acl(true, &full).is_some());
    }
}
