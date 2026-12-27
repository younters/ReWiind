//! Site-listener relay from the shared UDP client to the page (spec 06c §3).
use super::RESPONSE_HEADERS;
use alchemii_dsu::{
    AddressPolicy, DsuClient, EndpointSpec, PAD_BODY_BYTES, SLOTS_PER_SERVER, SlotConnectionState,
    SlotSnapshot, client::SLOT_EXPIRY, is_local_or_loopback, parse_host_port,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    net::{IpAddr, TcpStream},
    sync::Mutex,
    time::{Duration, Instant},
};

pub(super) const HOST_PREFIX: &str = "/__alchemii/dsu/";
const FRAME_BYTES: usize = 1 + PAD_BODY_BYTES;
const HEARTBEAT: Duration = Duration::from_secs(1);
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Selection {
    id: u64,
    address: Option<String>,
    enabled: [bool; SLOTS_PER_SERVER],
}

#[derive(Deserialize)]
struct Connect {
    address: String,
    slots: Option<Vec<usize>>,
}

pub(super) struct Relay {
    selection: Mutex<Selection>,
    client: DsuClient,
}

impl Relay {
    pub(super) fn new() -> Self {
        Self {
            selection: Mutex::new(Selection::default()),
            client: DsuClient::new(AddressPolicy::LocalOnly),
        }
    }

    pub(super) fn connect(&self, body: &[u8]) -> Result<Value, &'static str> {
        let request: Connect = serde_json::from_slice(body)
            .map_err(|_| "expected a DSU address and optional array of slot IDs")?;
        let mut enabled = [true; SLOTS_PER_SERVER];
        if let Some(slots) = request.slots {
            enabled.fill(false);
            for slot in slots {
                let selected = enabled.get_mut(slot).ok_or("DSU slot IDs must be 0–3")?;
                if std::mem::replace(selected, true) {
                    return Err("DSU slot IDs must be unique");
                }
            }
        }
        let text = request.address.trim();
        let (address, endpoint) = if text.is_empty() {
            enabled.fill(false);
            (None, None)
        } else {
            let (host, port) = parse_host_port(text)?;
            if host
                .parse::<IpAddr>()
                .is_ok_and(|ip| !is_local_or_loopback(ip))
            {
                return Err("the DSU server must be on this computer or the local network");
            }
            (
                Some(text.to_owned()),
                Some(EndpointSpec {
                    host,
                    port,
                    enabled_slots: enabled,
                }),
            )
        };

        let mut selection = self.selection.lock().expect("DSU selection lock");
        if address.is_none() || selection.address != address || selection.enabled != enabled {
            selection.id = selection.id.wrapping_add(1);
            selection.address = address;
            selection.enabled = enabled;
            self.client.set_endpoints(endpoint.into_iter().collect());
        }
        Ok(self.status_for(&selection))
    }

    pub(super) fn status(&self) -> Value {
        self.status_for(&self.selection.lock().expect("DSU selection lock"))
    }

    fn status_for(&self, selection: &Selection) -> Value {
        let endpoint = self.client.status().pop();
        let slots: [Value; SLOTS_PER_SERVER] = std::array::from_fn(|slot| {
            let status = endpoint.as_ref().map(|ep| ep.slots[slot]);
            json!({
                "slot": slot,
                "enabled": selection.enabled[slot],
                "state": status.map_or(SlotConnectionState::Disabled, |s| s.state),
                "battery": status.and_then(|s| s.battery.label()),
                "battery_raw": status.map_or(0, |s| s.battery.raw()),
            })
        });
        json!({
            "address": selection.address,
            "selection_id": selection.id,
            "resolved": endpoint.as_ref().and_then(|ep| ep.resolved.as_deref()),
            "receiving": endpoint.as_ref().is_some_and(|ep| ep.receiving),
            "error": endpoint.as_ref().and_then(|ep| ep.error.as_deref()),
            "slots": slots,
        })
    }

    pub(super) fn stream(&self, stream: &mut TcpStream) -> io::Result<()> {
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        let id = self.selection.lock().expect("DSU selection lock").id;
        write!(
            stream,
            "HTTP/1.1 200 OK\r\n{RESPONSE_HEADERS}Cache-Control: no-store\r\nContent-Type: application/octet-stream\r\nAlchemii-DSU-Selection: {id}\r\n\r\n"
        )?;

        let mut sent = [None; SLOTS_PER_SERVER];
        let mut heartbeat_at = Instant::now() + HEARTBEAT;
        loop {
            let (seq, slots) = {
                let selection = self.selection.lock().expect("DSU selection lock");
                if selection.id != id {
                    return Ok(());
                }
                self.client
                    .endpoint_snapshot(0)
                    .unwrap_or_else(|| (self.client.change_seq(), std::array::from_fn(|_| None)))
            };

            let mut frames = [0; FRAME_BYTES * SLOTS_PER_SERVER];
            let length = changed_frames(&slots, &mut sent, &mut frames);
            if length != 0 || Instant::now() >= heartbeat_at {
                // No socket writes hold either lock. Take a new snapshot after each write,
                // so reports received while the reader stalls coalesce by slot.
                stream.write_all(&frames[..length.max(FRAME_BYTES)])?;
                heartbeat_at = Instant::now() + HEARTBEAT;
            }
            let wake_at = slots.iter().flatten().fold(heartbeat_at, |next, slot| {
                next.min(slot.received_at + SLOT_EXPIRY)
            });
            self.client
                .wait_for_change(seq, wake_at.saturating_duration_since(Instant::now()));
        }
    }
}

fn changed_frames(
    slots: &[Option<SlotSnapshot>; SLOTS_PER_SERVER],
    sent: &mut [Option<u64>; SLOTS_PER_SERVER],
    out: &mut [u8; FRAME_BYTES * SLOTS_PER_SERVER],
) -> usize {
    let mut length = 0;
    for (slot, (snapshot, last)) in slots.iter().zip(sent).enumerate() {
        let generation = snapshot.as_ref().map(|snapshot| snapshot.generation);
        if generation == *last {
            continue;
        }
        let frame = &mut out[length..length + FRAME_BYTES];
        if let Some(snapshot) = snapshot {
            frame[0] = 1;
            frame[1..].copy_from_slice(&snapshot.report.raw_body);
        } else {
            frame[0] = 2;
            frame[1] = slot as u8;
        }
        *last = generation;
        length += FRAME_BYTES;
    }
    length
}
