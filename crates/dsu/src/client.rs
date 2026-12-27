//! Non-blocking UDP DSU client worker with off-thread resolution, renewal, backoff, server-ID
//! retirement, wrapping counter ordering, and monotonic 500 ms slot expiry (spec 06c §3).

use crate::config::{SLOTS_PER_SERVER, is_local_or_loopback};
use crate::protocol::{
    Battery, PadReport, ServerMessage, SlotMetadata, encode_pad_data_request,
    encode_port_info_request, encode_version_request, is_newer_counter, parse_server_message,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashSet, hash_map::RandomState},
    hash::{BuildHasher, Hasher},
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs, UdpSocket},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

pub const RENEWAL_INTERVAL: Duration = Duration::from_millis(500);
pub const INITIAL_SILENT_WINDOW: Duration = Duration::from_secs(2);
pub const SLOT_EXPIRY: Duration = Duration::from_millis(500);
const BACKOFF_STEPS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(2),
    Duration::from_secs(4),
];
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(2);
const MAX_PACKETS_PER_TICK: usize = 64;

/// Controls which resolved peer IP addresses the client is allowed to send UDP packets to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressPolicy {
    /// Native desktop client: any resolvable host/IP.
    Any,
    /// Browser relay (`alchemii serve`): loopback or local-network addresses only (spec 06c §3).
    LocalOnly,
}

/// Desired configuration for one DSU server endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EndpointSpec {
    pub host: String,
    pub port: u16,
    /// Wire slots 0..=3 that should be queried and subscribed.
    pub enabled_slots: [bool; SLOTS_PER_SERVER],
}

impl EndpointSpec {
    pub fn any_enabled(&self) -> bool {
        self.enabled_slots.iter().any(|&enabled| enabled)
    }

    fn enabled_slot_ids(&self) -> Vec<u8> {
        self.enabled_slots
            .iter()
            .enumerate()
            .filter_map(|(idx, &enabled)| enabled.then_some(idx as u8))
            .collect()
    }
}

/// Live connection state of one wire slot (spec 06c §1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotConnectionState {
    #[default]
    Disabled,
    Waiting,
    Receiving,
    Disconnected,
}

/// Latest accepted live report for one slot.
#[derive(Clone, Debug)]
pub struct SlotSnapshot {
    pub report: PadReport,
    pub received_at: Instant,
    /// Monotonically increasing per-client report sequence number.
    pub generation: u64,
    /// Generation of the first report from this connected source.
    pub source_generation: u64,
}

/// What a slot's reports showed in the last moment, for the "it works" lights.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    pub buttons: bool,
    pub sticks: bool,
    pub motion: bool,
}

/// How long an [`Activity`] light stays on, so a short press is seen.
const ACTIVITY_HOLD: Duration = Duration::from_millis(400);
/// How long a port-info reply counts as current: longer than the slowest renewal.
const PRESENT_HOLD: Duration = Duration::from_secs(5);

/// Status of one wire slot for UI or HTTP status reporting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotStatus {
    pub slot: u8,
    pub enabled: bool,
    pub state: SlotConnectionState,
    pub battery: Battery,
    /// The server lately reported a connected controller here, whether or not the slot is
    /// enabled.
    #[serde(default)]
    pub present: bool,
    #[serde(default)]
    pub activity: Activity,
}

/// Status of one configured DSU server endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EndpointStatus {
    pub host: String,
    pub port: u16,
    pub resolved: Option<String>,
    pub receiving: bool,
    pub error: Option<String>,
    pub slots: [SlotStatus; SLOTS_PER_SERVER],
}

#[derive(Clone, Copy)]
struct CounterWindow {
    last_counter: u32,
    expires_at: Instant,
}

#[derive(Default)]
struct SlotRuntime {
    enabled: bool,
    latest: Option<SlotSnapshot>,
    counter: Option<CounterWindow>,
    metadata: Option<SlotMetadata>,
    explicitly_disconnected: bool,
    /// When the server last reported a connected controller.
    present: Option<Instant>,
    /// When buttons, sticks and motion last showed something.
    active: [Option<Instant>; 3],
}

impl SlotRuntime {
    fn clear_all(&mut self) -> bool {
        let had_live = self.latest.take().is_some();
        self.counter = None;
        self.metadata = None;
        self.explicitly_disconnected = false;
        self.present = None;
        self.active = [None; 3];
        had_live
    }

    fn observe(&mut self, report: &PadReport, now: Instant) {
        let previous = self.latest.as_ref().map(|latest| latest.report.accel);
        let shaken = previous.is_some_and(|previous| {
            previous
                .iter()
                .zip(report.accel)
                .any(|(a, b)| (a - b).abs() > 0.05)
        });
        let deflected = |stick: [u8; 2]| stick.iter().any(|&axis| axis.abs_diff(128) > 32);
        let seen = [
            report.buttons1 != 0 || report.buttons2 != 0 || report.home || report.touch_click,
            deflected(report.left_stick) || deflected(report.right_stick),
            shaken || report.gyro.iter().any(|rate| rate.abs() > 15.0),
        ];
        for (at, seen) in self.active.iter_mut().zip(seen) {
            if seen {
                *at = Some(now);
            }
        }
    }

    fn expire(&mut self, now: Instant) -> bool {
        if let Some(window) = self.counter
            && now >= window.expires_at
        {
            self.counter = None;
            return self.latest.take().is_some();
        }
        false
    }

    fn is_live(&self, now: Instant) -> bool {
        self.latest.is_some() && self.counter.is_some_and(|window| now < window.expires_at)
    }

    fn status(&self, slot: u8, now: Instant) -> SlotStatus {
        let state = if !self.enabled {
            SlotConnectionState::Disabled
        } else if self.is_live(now) {
            SlotConnectionState::Receiving
        } else if self.explicitly_disconnected || self.metadata.is_some_and(|meta| meta.state == 0)
        {
            SlotConnectionState::Disconnected
        } else {
            SlotConnectionState::Waiting
        };
        let battery = if self.enabled {
            self.metadata
                .map_or(Battery::Unavailable, |meta| meta.battery)
        } else {
            Battery::Unavailable
        };
        let within = |at: Option<Instant>, hold| at.is_some_and(|at| now.duration_since(at) < hold);
        let [buttons, sticks, motion] = self.active.map(|at| within(at, ACTIVITY_HOLD));
        SlotStatus {
            slot,
            enabled: self.enabled,
            state,
            battery,
            present: within(self.present, PRESENT_HOLD),
            activity: Activity {
                buttons,
                sticks,
                motion,
            },
        }
    }
}

struct EndpointShared {
    spec: EndpointSpec,
    resolved: Option<SocketAddr>,
    error: Option<String>,
    slots: [SlotRuntime; SLOTS_PER_SERVER],
}

impl EndpointShared {
    fn new(spec: EndpointSpec) -> Self {
        let mut slots: [SlotRuntime; SLOTS_PER_SERVER] =
            std::array::from_fn(|_| SlotRuntime::default());
        for (idx, &enabled) in spec.enabled_slots.iter().enumerate() {
            slots[idx].enabled = enabled;
        }
        Self {
            spec,
            resolved: None,
            error: None,
            slots,
        }
    }

    fn expire(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for slot in &mut self.slots {
            changed |= slot.expire(now);
        }
        changed
    }

    fn any_live(&self, now: Instant) -> bool {
        self.slots.iter().any(|slot| slot.is_live(now))
    }

    fn earliest_expiry(&self) -> Option<Instant> {
        self.slots
            .iter()
            .filter_map(|slot| slot.counter.map(|w| w.expires_at))
            .min()
    }
}

struct SharedState {
    endpoints: Vec<EndpointShared>,
    config_epoch: u64,
    change_seq: u64,
    next_generation: u64,
    shutdown: bool,
}

impl SharedState {
    fn new() -> Self {
        Self {
            endpoints: Vec::new(),
            config_epoch: 0,
            change_seq: 0,
            next_generation: 1,
            shutdown: false,
        }
    }
}

/// Session state owned exclusively by the worker thread for one endpoint.
struct WorkerEndpoint {
    spec: EndpointSpec,
    socket: Option<UdpSocket>,
    resolved: Option<SocketAddr>,
    client_id: u32,
    active_server_id: Option<u32>,
    retired_server_ids: HashSet<u32>,
    session_started: Instant,
    silent_since: Option<Instant>,
    next_send: Instant,
    backoff_step: usize,
    sent_version_probe: bool,
}

impl WorkerEndpoint {
    fn new(spec: EndpointSpec, now: Instant) -> Self {
        Self {
            spec,
            socket: None,
            resolved: None,
            client_id: generate_client_id(),
            active_server_id: None,
            retired_server_ids: HashSet::new(),
            session_started: now,
            silent_since: Some(now),
            next_send: now,
            backoff_step: 0,
            sent_version_probe: false,
        }
    }

    fn schedule_error_backoff(&mut self, now: Instant) {
        self.socket = None;
        self.resolved = None;
        self.sent_version_probe = false;
        let delay = BACKOFF_STEPS[self.backoff_step.min(BACKOFF_STEPS.len() - 1)];
        self.backoff_step = (self.backoff_step + 1).min(BACKOFF_STEPS.len() - 1);
        self.next_send = now + delay;
    }

    fn schedule_next_renewal(&mut self, now: Instant, any_live: bool) {
        if any_live {
            self.silent_since = None;
            self.backoff_step = 0;
            self.next_send = now + RENEWAL_INTERVAL;
            return;
        }
        let silent_since = *self.silent_since.get_or_insert(now);
        if now.saturating_duration_since(silent_since) < INITIAL_SILENT_WINDOW {
            self.backoff_step = 0;
            self.next_send = now + RENEWAL_INTERVAL;
        } else {
            let delay = BACKOFF_STEPS[self.backoff_step.min(BACKOFF_STEPS.len() - 1)];
            self.backoff_step = (self.backoff_step + 1).min(BACKOFF_STEPS.len() - 1);
            self.next_send = now + delay;
        }
    }
}

/// Shared DSU UDP client running on a single background worker thread (spec 06c §3).
pub struct DsuClient {
    policy: AddressPolicy,
    shared: Arc<(Mutex<SharedState>, Condvar)>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl DsuClient {
    pub fn new(policy: AddressPolicy) -> Self {
        Self {
            policy,
            shared: Arc::new((Mutex::new(SharedState::new()), Condvar::new())),
            worker: Mutex::new(None),
        }
    }

    fn ensure_worker(&self) {
        let mut guard = self.worker.lock().expect("DSU worker lock");
        if guard.is_some() {
            return;
        }
        let shared = Arc::clone(&self.shared);
        let policy = self.policy;
        if let Ok(handle) = thread::Builder::new()
            .name("alchemii-dsu".into())
            .spawn(move || worker_loop(shared, policy))
        {
            *guard = Some(handle);
        }
    }

    /// Replaces the active endpoint list. Unchanged endpoints keep running; changed or
    /// added endpoints restart immediately and removed endpoints stop renewal (spec 06c §3).
    pub fn set_endpoints(&self, specs: Vec<EndpointSpec>) {
        if specs.iter().any(EndpointSpec::any_enabled) {
            self.ensure_worker();
        }
        let (lock, condvar) = &*self.shared;
        let mut state = lock.lock().expect("DSU state lock");
        let previous = std::mem::take(&mut state.endpoints);
        let mut next = Vec::with_capacity(specs.len());
        let mut changed = previous.len() != specs.len();

        for (idx, spec) in specs.into_iter().enumerate() {
            let reused = previous.get(idx).is_some_and(|old| old.spec == spec);
            if reused {
                // Move existing runtime state forward only if spec at same index is identical.
                // Because `previous` was taken, we'll preserve below.
                next.push(EndpointShared::new(spec));
            } else {
                changed = true;
                next.push(EndpointShared::new(spec));
            }
        }
        // Preserve live state for unchanged indices.
        for (old, new_ep) in previous.into_iter().zip(next.iter_mut()) {
            if old.spec == new_ep.spec {
                *new_ep = old;
            }
        }
        state.endpoints = next;
        if changed {
            state.config_epoch = state.config_epoch.wrapping_add(1);
            state.change_seq = state.change_seq.wrapping_add(1);
            condvar.notify_all();
        }
    }

    /// Immediately invalidates one slot's cached state before the next input sample
    /// (used when a slot's target/extension/pointer settings change on Apply).
    pub fn invalidate_slot(&self, server: usize, slot: usize) {
        let (lock, condvar) = &*self.shared;
        let mut state = lock.lock().expect("DSU state lock");
        if let Some(ep) = state.endpoints.get_mut(server)
            && let Some(slot_state) = ep.slots.get_mut(slot)
            && slot_state.clear_all()
        {
            state.change_seq = state.change_seq.wrapping_add(1);
            condvar.notify_all();
        }
    }

    /// Returns the latest live (unexpired) pad report for `(server, slot)`.
    pub fn snapshot(&self, server: usize, slot: usize) -> Option<SlotSnapshot> {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().expect("DSU state lock");
        let now = Instant::now();
        let ep = state.endpoints.get_mut(server)?;
        let slot_rt = ep.slots.get_mut(slot)?;
        slot_rt.expire(now);
        slot_rt.latest.clone()
    }

    /// Atomically returns `(change_seq, [Option<SlotSnapshot>; 4])` for one endpoint.
    pub fn endpoint_snapshot(
        &self,
        server: usize,
    ) -> Option<(u64, [Option<SlotSnapshot>; SLOTS_PER_SERVER])> {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().expect("DSU state lock");
        let now = Instant::now();
        let (expired, snaps) = {
            let ep = state.endpoints.get_mut(server)?;
            let expired = ep.expire(now);
            let snaps = std::array::from_fn(|s| ep.slots[s].latest.clone());
            (expired, snaps)
        };
        if expired {
            state.change_seq = state.change_seq.wrapping_add(1);
        }
        Some((state.change_seq, snaps))
    }

    /// Waits up to `timeout` until `change_seq` advances past `last_seq`.
    pub fn wait_for_change(&self, last_seq: u64, timeout: Duration) -> u64 {
        let (lock, condvar) = &*self.shared;
        let state = lock.lock().expect("DSU state lock");
        let (state, _) = condvar
            .wait_timeout_while(state, timeout, |s| s.change_seq == last_seq && !s.shutdown)
            .expect("DSU condvar wait");
        state.change_seq
    }

    /// Current change sequence counter.
    pub fn change_seq(&self) -> u64 {
        self.shared.0.lock().expect("DSU state lock").change_seq
    }

    /// Returns status for every configured endpoint and its four wire slots.
    pub fn status(&self) -> Vec<EndpointStatus> {
        let (lock, _) = &*self.shared;
        let mut state = lock.lock().expect("DSU state lock");
        let now = Instant::now();
        state
            .endpoints
            .iter_mut()
            .map(|ep| {
                ep.expire(now);
                let slots = std::array::from_fn(|idx| ep.slots[idx].status(idx as u8, now));
                let receiving = slots
                    .iter()
                    .any(|slot| slot.state == SlotConnectionState::Receiving);
                EndpointStatus {
                    host: ep.spec.host.clone(),
                    port: ep.spec.port,
                    resolved: ep.resolved.map(|addr| addr.to_string()),
                    receiving,
                    error: ep.error.clone(),
                    slots,
                }
            })
            .collect()
    }
}

impl Drop for DsuClient {
    fn drop(&mut self) {
        {
            let (lock, condvar) = &*self.shared;
            let mut state = lock.lock().expect("DSU state lock");
            state.shutdown = true;
            state.endpoints.clear();
            condvar.notify_all();
        }
        if let Some(handle) = self.worker.lock().expect("DSU worker lock").take() {
            let _ = handle.join();
        }
    }
}

pub(crate) fn generate_client_id() -> u32 {
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
    if let Ok(dur) = SystemTime::now().duration_since(UNIX_EPOCH) {
        hasher.write_u128(dur.as_nanos());
    }
    let id = (hasher.finish() as u32) ^ ((hasher.finish() >> 32) as u32);
    if id == 0 { 1 } else { id }
}

pub(crate) fn resolve_endpoint(
    host: &str,
    port: u16,
    policy: AddressPolicy,
) -> Result<SocketAddr, String> {
    let trimmed = host.trim();
    if trimmed.is_empty() || port == 0 {
        return Err("invalid DSU server address".into());
    }
    let addrs: Vec<SocketAddr> = if let Ok(ip) = trimmed.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        (trimmed, port)
            .to_socket_addrs()
            .map_err(|error| format!("could not resolve {trimmed}:{port}: {error}"))?
            .collect()
    };
    if addrs.is_empty() {
        return Err(format!("could not resolve {trimmed}:{port}"));
    }
    match policy {
        AddressPolicy::Any => Ok(addrs[0]),
        AddressPolicy::LocalOnly => addrs
            .into_iter()
            .find(|addr| is_local_or_loopback(addr.ip()))
            .ok_or_else(|| {
                "the DSU server must be on this computer or the local network".to_string()
            }),
    }
}

pub(crate) fn bind_udp_for(target: SocketAddr) -> Result<UdpSocket, String> {
    let bind_addr: SocketAddr = match target {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let socket = UdpSocket::bind(bind_addr)
        .map_err(|error| format!("could not open UDP socket: {error}"))?;
    socket
        .set_nonblocking(true)
        .map_err(|error| format!("could not configure non-blocking UDP socket: {error}"))?;
    Ok(socket)
}

fn send_requests(ep: &mut WorkerEndpoint) -> Result<(), String> {
    let Some(socket) = &ep.socket else {
        return Err("UDP socket not open".into());
    };
    let Some(target) = ep.resolved else {
        return Err("endpoint not resolved".into());
    };
    let enabled = ep.spec.enabled_slot_ids();
    if enabled.is_empty() {
        return Ok(());
    }
    if !ep.sent_version_probe {
        let probe = encode_version_request(ep.client_id);
        socket
            .send_to(&probe, target)
            .map_err(|error| format!("could not reach {target}: {error}"))?;
        ep.sent_version_probe = true;
    }
    // All four, so a controller on a slot that isn't enabled can be offered or followed.
    if let Some(port_req) = encode_port_info_request(ep.client_id, &[0, 1, 2, 3]) {
        socket
            .send_to(&port_req, target)
            .map_err(|error| format!("could not reach {target}: {error}"))?;
    }
    for slot in enabled {
        let reg = encode_pad_data_request(ep.client_id, 1, slot, [0; 6]);
        socket
            .send_to(&reg, target)
            .map_err(|error| format!("could not reach {target}: {error}"))?;
    }
    Ok(())
}

fn worker_loop(shared: Arc<(Mutex<SharedState>, Condvar)>, policy: AddressPolicy) {
    let (lock, condvar) = &*shared;
    let mut observed_epoch = u64::MAX;
    let mut workers: Vec<WorkerEndpoint> = Vec::new();
    let mut recv_buf = [0u8; 2048];

    loop {
        // 1. Sync configuration changes or exit on shutdown.
        {
            let state = lock.lock().expect("DSU state lock");
            if state.shutdown {
                return;
            }
            if state.config_epoch != observed_epoch {
                let now = Instant::now();
                let mut next_workers = Vec::with_capacity(state.endpoints.len());
                let old_workers = std::mem::take(&mut workers);
                let mut old_iter = old_workers.into_iter();
                for ep in &state.endpoints {
                    if let Some(old) = old_iter.next()
                        && old.spec == ep.spec
                    {
                        next_workers.push(old);
                    } else {
                        next_workers.push(WorkerEndpoint::new(ep.spec.clone(), now));
                    }
                }
                workers = next_workers;
                observed_epoch = state.config_epoch;
            }
            if workers.is_empty() {
                drop(
                    condvar.wait_while(state, |s| !s.shutdown && s.config_epoch == observed_epoch),
                );
                continue;
            }
        }

        let now = Instant::now();
        let mut any_socket = false;
        let mut earliest_wake = now + Duration::from_secs(1);

        // 2. Drive resolution, initial requests, renewal, and backoff for each endpoint.
        for (idx, worker) in workers.iter_mut().enumerate() {
            if !worker.spec.any_enabled() {
                worker.socket = None;
                worker.resolved = None;
                continue;
            }

            if now >= worker.next_send {
                let mut err_msg = None;
                if worker.resolved.is_none() || worker.socket.is_none() {
                    match resolve_endpoint(&worker.spec.host, worker.spec.port, policy)
                        .and_then(|addr| bind_udp_for(addr).map(|sock| (addr, sock)))
                    {
                        Ok((addr, sock)) => {
                            worker.resolved = Some(addr);
                            worker.socket = Some(sock);
                            worker.sent_version_probe = false;
                            worker.session_started = now;
                        }
                        Err(msg) => {
                            err_msg = Some(msg);
                        }
                    }
                }
                if err_msg.is_none()
                    && let Err(msg) = send_requests(worker)
                {
                    err_msg = Some(msg);
                }

                let mut state = lock.lock().expect("DSU state lock");
                if state.config_epoch != observed_epoch || state.shutdown {
                    break;
                }
                let mut expired = false;
                if let Some(ep_shared) = state.endpoints.get_mut(idx) {
                    expired = ep_shared.expire(now);
                    if let Some(msg) = err_msg {
                        ep_shared.error = Some(msg);
                        ep_shared.resolved = None;
                        worker.schedule_error_backoff(now);
                    } else {
                        ep_shared.resolved = worker.resolved;
                        ep_shared.error = None;
                        let live = ep_shared.any_live(now);
                        worker.schedule_next_renewal(now, live);
                    }
                }
                if expired {
                    state.change_seq = state.change_seq.wrapping_add(1);
                    condvar.notify_all();
                }
            }

            if worker.socket.is_some() {
                any_socket = true;
            }
            if worker.next_send < earliest_wake {
                earliest_wake = worker.next_send;
            }
        }

        // 3. Drain incoming UDP datagrams on every open non-blocking socket.
        let mut received_any = false;
        for (idx, worker) in workers.iter_mut().enumerate() {
            let Some(expected_peer) = worker.resolved else {
                continue;
            };
            let mut socket_failed: Option<String> = None;
            let mut batch = Vec::new();

            if let Some(socket) = &worker.socket {
                for _ in 0..MAX_PACKETS_PER_TICK {
                    match socket.recv_from(&mut recv_buf) {
                        Ok((len, from)) => {
                            if from != expected_peer {
                                continue;
                            }
                            if let Some(packet) = parse_server_message(&recv_buf[..len]) {
                                batch.push((Instant::now(), packet));
                            }
                        }
                        Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                        Err(err) => {
                            socket_failed = Some(format!("UDP receive error: {err}"));
                            break;
                        }
                    }
                }
            }

            if let Some(msg) = socket_failed {
                let fail_now = Instant::now();
                worker.schedule_error_backoff(fail_now);
                let mut state = lock.lock().expect("DSU state lock");
                if state.config_epoch == observed_epoch
                    && let Some(ep_shared) = state.endpoints.get_mut(idx)
                {
                    ep_shared.error = Some(msg);
                    ep_shared.resolved = None;
                }
                continue;
            }

            if batch.is_empty() {
                continue;
            }
            received_any = true;

            let mut state = lock.lock().expect("DSU state lock");
            if state.config_epoch != observed_epoch || state.shutdown {
                break;
            }
            let mut notify = false;
            let mut became_live = false;
            let mut next_gen = state.next_generation;
            if let Some(ep_shared) = state.endpoints.get_mut(idx) {
                for (recv_time, packet) in batch {
                    // Server ID tracking and retirement (spec 06c §3).
                    if worker.retired_server_ids.contains(&packet.server_id) {
                        continue;
                    }
                    if let Some(current_id) = worker.active_server_id {
                        if packet.server_id != current_id {
                            worker.retired_server_ids.insert(current_id);
                            worker.active_server_id = Some(packet.server_id);
                            for slot in &mut ep_shared.slots {
                                notify |= slot.clear_all();
                            }
                        }
                    } else {
                        worker.active_server_id = Some(packet.server_id);
                    }

                    match packet.message {
                        ServerMessage::Version { .. } | ServerMessage::PortInfoAmbiguous => {
                            // Valid protocol traffic, but does not supply input or refresh expiry.
                        }
                        ServerMessage::PortInfo(meta) => {
                            let slot_idx = usize::from(meta.slot);
                            let slot = &mut ep_shared.slots[slot_idx];
                            slot.present = (meta.state == 2).then_some(recv_time);
                            if !slot.enabled {
                                continue;
                            }
                            notify |= slot.expire(recv_time);
                            slot.metadata = Some(meta);
                            if meta.state == 0 {
                                slot.explicitly_disconnected = true;
                                // Clear live state; keep counter window until its 500 ms expiry.
                                if slot.latest.take().is_some() {
                                    notify = true;
                                }
                            } else {
                                slot.explicitly_disconnected = false;
                            }
                        }
                        ServerMessage::PadData(report) => {
                            let slot_idx = usize::from(report.meta.slot);
                            let slot = &mut ep_shared.slots[slot_idx];
                            if !slot.enabled {
                                continue;
                            }
                            notify |= slot.expire(recv_time);
                            if let Some(window) = slot.counter
                                && !is_newer_counter(report.packet_counter, window.last_counter)
                            {
                                continue;
                            }
                            slot.metadata = Some(report.meta);
                            if report.is_live() {
                                let generation = next_gen;
                                next_gen = next_gen.wrapping_add(1);
                                let source_generation = slot
                                    .latest
                                    .as_ref()
                                    .filter(|latest| latest.report.meta.mac == report.meta.mac)
                                    .map_or(generation, |latest| latest.source_generation);
                                slot.explicitly_disconnected = false;
                                slot.present = Some(recv_time);
                                slot.observe(&report, recv_time);
                                slot.latest = Some(SlotSnapshot {
                                    report: *report,
                                    received_at: recv_time,
                                    generation,
                                    source_generation,
                                });
                                slot.counter = Some(CounterWindow {
                                    last_counter: report.packet_counter,
                                    expires_at: recv_time + SLOT_EXPIRY,
                                });
                                ep_shared.error = None;
                                became_live = true;
                                notify = true;
                            } else {
                                slot.explicitly_disconnected = true;
                                if slot.latest.take().is_some() {
                                    notify = true;
                                }
                                // Keep the counter through an explicit disconnect until the same
                                // 500 ms expiry would have elapsed (spec 06c §3).
                                if let Some(window) = &mut slot.counter {
                                    window.last_counter = report.packet_counter;
                                }
                            }
                        }
                    }
                }
            }
            state.next_generation = next_gen;
            if became_live {
                let live_now = Instant::now();
                worker.silent_since = None;
                worker.backoff_step = 0;
                let renewal = live_now + RENEWAL_INTERVAL;
                if renewal < worker.next_send {
                    worker.next_send = renewal;
                }
            }
            if notify {
                state.change_seq = state.change_seq.wrapping_add(1);
                condvar.notify_all();
            }
        }

        // 4. Expire stale slots and compute wait time until next poll, expiry, or renewal.
        let wait_now = Instant::now();
        let mut state = lock.lock().expect("DSU state lock");
        if state.shutdown || state.config_epoch != observed_epoch {
            continue;
        }
        let mut expired_any = false;
        for ep in &mut state.endpoints {
            expired_any |= ep.expire(wait_now);
            if let Some(exp) = ep.earliest_expiry()
                && exp < earliest_wake
            {
                earliest_wake = exp;
            }
        }
        if expired_any {
            state.change_seq = state.change_seq.wrapping_add(1);
            condvar.notify_all();
        }
        if received_any {
            continue;
        }
        let mut wait = earliest_wake.saturating_duration_since(wait_now);
        if any_socket && wait > ACTIVE_POLL_INTERVAL {
            wait = ACTIVE_POLL_INTERVAL;
        }
        if !wait.is_zero() {
            drop(condvar.wait_timeout_while(state, wait, |s| {
                !s.shutdown && s.config_epoch == observed_epoch
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{
        MSG_PAD_DATA, MSG_PORT_INFO, MSG_VERSION, PAD_BODY_BYTES, encode_server_packet,
    };

    struct FakeDsuServer {
        socket: UdpSocket,
        addr: SocketAddr,
        server_id: u32,
    }

    impl FakeDsuServer {
        fn bind(server_id: u32) -> Self {
            let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let addr = socket.local_addr().unwrap();
            Self {
                socket,
                addr,
                server_id,
            }
        }

        fn recv_client_msg(&self) -> (u32, Vec<u8>, SocketAddr) {
            let mut buf = [0u8; 512];
            let (len, from) = self.socket.recv_from(&mut buf).unwrap();
            assert!(len >= 20);
            assert_eq!(&buf[0..4], b"DSUC");
            let msg_type = u32::from_le_bytes(buf[16..20].try_into().unwrap());
            (msg_type, buf[..len].to_vec(), from)
        }

        fn send_version(&self, to: SocketAddr) {
            let pkt = encode_server_packet(self.server_id, MSG_VERSION, &1001u16.to_le_bytes());
            self.socket.send_to(&pkt, to).unwrap();
        }

        fn send_port_info(&self, to: SocketAddr, slot: u8, state: u8, battery: u8) {
            let body = [slot, state, 2, 2, 1, 2, 3, 4, 5, 6, battery, 0];
            let pkt = encode_server_packet(self.server_id, MSG_PORT_INFO, &body);
            self.socket.send_to(&pkt, to).unwrap();
        }

        fn send_pad(
            &self,
            to: SocketAddr,
            slot: u8,
            state: u8,
            connected: u8,
            counter: u32,
            buttons2: u8,
        ) {
            let mut body = [0u8; PAD_BODY_BYTES];
            body[0] = slot;
            body[1] = state;
            body[2] = 2; // full gyro
            body[3] = 2; // bluetooth
            body[10] = 5; // full battery
            body[11] = connected;
            body[12..16].copy_from_slice(&counter.to_le_bytes());
            body[17] = buttons2;
            body[20..24].copy_from_slice(&[128, 128, 128, 128]);
            body[60..64].copy_from_slice(&1.0f32.to_le_bytes());
            let pkt = encode_server_packet(self.server_id, MSG_PAD_DATA, &body);
            self.socket.send_to(&pkt, to).unwrap();
        }
    }

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if pred() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        pred()
    }

    /// Spec 06c §6 item 1: initial handshake (version, port info, per-slot registration),
    /// optional version reply, counter wrap, reordering, duplicate rejection, latest state,
    /// wrong-peer rejection, server restart + old ID retirement, explicit disconnect keeping
    /// counter until expiry, and silence releasing held buttons.
    #[test]
    fn loopback_fake_server_full_lifecycle() {
        let mut server = FakeDsuServer::bind(0xAAAA_0001);
        let client = DsuClient::new(AddressPolicy::LocalOnly);
        client.set_endpoints(vec![EndpointSpec {
            host: server.addr.ip().to_string(),
            port: server.addr.port(),
            enabled_slots: [true, false, true, false],
        }]);

        // Initial burst: version probe, port-info for every slot, registrations for slot 0 and 2.
        let mut seen = Vec::new();
        let mut client_addr = None;
        for _ in 0..4 {
            let (kind, pkt, from) = server.recv_client_msg();
            client_addr = Some(from);
            seen.push((kind, pkt));
        }
        let client_addr = client_addr.unwrap();
        assert_eq!(seen[0].0, MSG_VERSION);
        assert_eq!(seen[1].0, MSG_PORT_INFO);
        assert_eq!(&seen[1].1[20..28], &[4, 0, 0, 0, 0, 1, 2, 3]);
        assert_eq!(seen[2].0, MSG_PAD_DATA);
        assert_eq!(&seen[2].1[20..28], &[1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(seen[3].0, MSG_PAD_DATA);
        assert_eq!(&seen[3].1[20..28], &[1, 2, 0, 0, 0, 0, 0, 0]);

        // Optional version reply: send pad data immediately without version reply.
        server.send_pad(client_addr, 0, 2, 1, u32::MAX - 1, 0x20); // A held
        assert!(wait_until(Duration::from_secs(2), || {
            client
                .snapshot(0, 0)
                .is_some_and(|s| s.report.buttons2 == 0x20)
        }));

        // Disabled slot 1 is ignored even if server sends reports for it.
        server.send_pad(client_addr, 1, 2, 1, 1, 0x20);
        thread::sleep(Duration::from_millis(30));
        assert!(client.snapshot(0, 1).is_none());

        // Its port info shows that a controller is there; the pressed A lights up.
        server.send_port_info(client_addr, 1, 2, 5);
        assert!(wait_until(Duration::from_secs(1), || {
            client.status()[0].slots[1].present
        }));
        let status = client.status()[0].slots;
        assert_eq!(status[1].state, SlotConnectionState::Disabled);
        assert!(status[0].activity.buttons && !status[0].activity.sticks);

        // Wrong peer (different port on same IP) is dropped.
        let imposter = FakeDsuServer::bind(0xAAAA_0001);
        imposter.send_pad(client_addr, 0, 2, 1, u32::MAX, 0x40);
        thread::sleep(Duration::from_millis(30));
        assert_eq!(client.snapshot(0, 0).unwrap().report.buttons2, 0x20);

        // Wrapping counter: u32::MAX -> 0 -> 1 accepted; duplicate and older rejected.
        server.send_pad(client_addr, 0, 2, 1, u32::MAX, 0x40);
        server.send_pad(client_addr, 0, 2, 1, 0, 0x10);
        server.send_pad(client_addr, 0, 2, 1, 1, 0x80);
        assert!(wait_until(Duration::from_secs(1), || {
            client
                .snapshot(0, 0)
                .is_some_and(|s| s.report.packet_counter == 1 && s.report.buttons2 == 0x80)
        }));
        // Out-of-order (counter 0) and duplicate (counter 1) do not replace latest state.
        server.send_pad(client_addr, 0, 2, 1, 0, 0x20);
        server.send_pad(client_addr, 0, 2, 1, 1, 0x20);
        thread::sleep(Duration::from_millis(30));
        assert_eq!(client.snapshot(0, 0).unwrap().report.buttons2, 0x80);

        // Explicit disconnect via pad-down clears slot and keeps counter until 500 ms expiry.
        server.send_pad(client_addr, 0, 0, 0, 2, 0);
        assert!(wait_until(Duration::from_secs(1), || {
            client.snapshot(0, 0).is_none()
        }));
        assert_eq!(
            client.status()[0].slots[0].state,
            SlotConnectionState::Disconnected
        );
        // Reordered old connected packet (counter 1 < 2) must be rejected while counter window lives.
        server.send_pad(client_addr, 0, 2, 1, 1, 0x20);
        thread::sleep(Duration::from_millis(30));
        assert!(client.snapshot(0, 0).is_none());
        // Fresh connected packet (counter 3 > 2) restores immediately.
        server.send_pad(client_addr, 0, 2, 1, 3, 0x20);
        assert!(wait_until(Duration::from_secs(1), || {
            client
                .snapshot(0, 0)
                .is_some_and(|s| s.report.packet_counter == 3)
        }));

        // Unambiguous port-info disconnect clears slot, keeping counter window.
        server.send_port_info(client_addr, 0, 0, 0);
        assert!(wait_until(Duration::from_secs(1), || {
            client.snapshot(0, 0).is_none()
        }));
        server.send_pad(client_addr, 0, 2, 1, 3, 0x20); // duplicate rejected
        thread::sleep(Duration::from_millis(30));
        assert!(client.snapshot(0, 0).is_none());
        server.send_pad(client_addr, 0, 2, 1, 4, 0x20); // newer accepted
        assert!(wait_until(Duration::from_secs(1), || {
            client
                .snapshot(0, 0)
                .is_some_and(|s| s.report.packet_counter == 4)
        }));

        // Server restart with new server ID clears slots, retires old ID, accepts new baseline.
        let source_before_restart = client.snapshot(0, 0).unwrap().source_generation;
        let old_id = server.server_id;
        server.server_id = 0xBBBB_0002;
        server.send_version(client_addr);
        assert!(wait_until(Duration::from_secs(1), || {
            client.snapshot(0, 0).is_none()
        }));
        // Packet from retired old ID must be ignored.
        let mut stale_body = [0u8; PAD_BODY_BYTES];
        stale_body[0] = 0;
        stale_body[1] = 2;
        stale_body[11] = 1;
        stale_body[12..16].copy_from_slice(&100u32.to_le_bytes());
        stale_body[17] = 0x40;
        server
            .socket
            .send_to(
                &encode_server_packet(old_id, MSG_PAD_DATA, &stale_body),
                client_addr,
            )
            .unwrap();
        thread::sleep(Duration::from_millis(30));
        assert!(client.snapshot(0, 0).is_none());

        // New server ID starts fresh counter baseline at 0.
        server.send_pad(client_addr, 0, 2, 1, 0, 0x20);
        assert!(wait_until(Duration::from_secs(1), || {
            client.snapshot(0, 0).is_some_and(|s| {
                s.report.packet_counter == 0
                    && s.report.buttons2 == 0x20
                    && s.source_generation != source_before_restart
            })
        }));

        // Silence > 500 ms expires the slot and releases held buttons, even if port-info/version arrive!
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(350) {
            server.send_version(client_addr);
            server.send_port_info(client_addr, 0, 2, 5);
            thread::sleep(Duration::from_millis(50));
        }
        assert!(wait_until(Duration::from_millis(400), || {
            client.snapshot(0, 0).is_none()
        }));

        // After 500 ms expiry, same server ID restarting at counter 0 is accepted as new baseline.
        server.send_pad(client_addr, 0, 2, 1, 0, 0x40);
        assert!(wait_until(Duration::from_secs(1), || {
            client
                .snapshot(0, 0)
                .is_some_and(|s| s.report.packet_counter == 0 && s.report.buttons2 == 0x40)
        }));
    }

    #[test]
    fn two_endpoints_on_same_ip_distinct_ports_stay_isolated() {
        let server_a = FakeDsuServer::bind(0x1111);
        let server_b = FakeDsuServer::bind(0x2222);
        let client = DsuClient::new(AddressPolicy::Any);
        client.set_endpoints(vec![
            EndpointSpec {
                host: "127.0.0.1".into(),
                port: server_a.addr.port(),
                enabled_slots: [true, false, false, false],
            },
            EndpointSpec {
                host: "127.0.0.1".into(),
                port: server_b.addr.port(),
                enabled_slots: [true, false, false, false],
            },
        ]);

        let (_, _, client_a) = server_a.recv_client_msg();
        let (_, _, client_b) = server_b.recv_client_msg();
        server_a.send_pad(client_a, 0, 2, 1, 1, 0x20); // A
        server_b.send_pad(client_b, 0, 2, 1, 1, 0x40); // B

        assert!(wait_until(Duration::from_secs(2), || {
            client
                .snapshot(0, 0)
                .is_some_and(|s| s.report.buttons2 == 0x20)
                && client
                    .snapshot(1, 0)
                    .is_some_and(|s| s.report.buttons2 == 0x40)
        }));
    }

    #[test]
    fn renewal_and_silent_backoff_cadence() {
        let server = FakeDsuServer::bind(0x3333);
        let client = DsuClient::new(AddressPolicy::LocalOnly);
        client.set_endpoints(vec![EndpointSpec {
            host: "127.0.0.1".into(),
            port: server.addr.port(),
            enabled_slots: [true, false, false, false],
        }]);

        // Initial burst (version, port-info, reg).
        for _ in 0..3 {
            let _ = server.recv_client_msg();
        }
        // Within initial 2s silence window, renewal arrives around ~500 ms.
        let t0 = Instant::now();
        let (kind, _, from) = server.recv_client_msg();
        let elapsed = t0.elapsed();
        assert_eq!(kind, MSG_PORT_INFO);
        assert!(
            elapsed >= Duration::from_millis(350) && elapsed <= Duration::from_millis(900),
            "expected ~500 ms initial renewal, got {elapsed:?}"
        );
        let _ = server.recv_client_msg(); // pad registration

        // Sending a fresh report restores 500 ms cadence and live status.
        server.send_pad(from, 0, 2, 1, 1, 0x20);
        assert!(wait_until(Duration::from_secs(1), || {
            client.status()[0].receiving
        }));
    }

    #[test]
    fn local_only_policy_refuses_non_local_ip() {
        let client = DsuClient::new(AddressPolicy::LocalOnly);
        client.set_endpoints(vec![EndpointSpec {
            host: "8.8.8.8".into(),
            port: 26760,
            enabled_slots: [true, false, false, false],
        }]);
        assert!(wait_until(Duration::from_secs(2), || {
            client.status().first().is_some_and(|s| s.error.is_some())
        }));
        let st = &client.status()[0];
        assert!(st.resolved.is_none());
        assert!(st.error.as_deref().unwrap().contains("local network"));
    }
}
