//! UI-agnostic native DSU controller settings, persistence, live status, and input sampling
//! API (spec 06c §§1, 3–5).
//!
//! Used directly by the game-only desktop shell (`window.rs`) and designed to sit cleanly
//! underneath the Rune settings screen without coupling to any GUI toolkit.

use std::{
    io::ErrorKind,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use alchemii_dsu::scan::{Found, Interface, Plan, Scan, subnet_hosts};
pub use alchemii_dsu::{
    Activity, AddressPolicy, ApplyError, Battery, Conflict, DEFAULT_PORT, DsuClient, DsuExtension,
    DsuMotionConfig, DsuPhone, DsuPointerConfig, DsuPointerMode, DsuPose, DsuServerConfig,
    DsuSlotConfig, DsuTarget, DsuTargetKind, EndpointSpec, EndpointStatus, MAX_SERVERS,
    MappedGameCube, MappedRemote, PadReport, PointerState, RowDiagnostic, SLOTS_PER_SERVER,
    STORAGE_KEY, SlotConnectionState, SlotRef, SlotSnapshot, SlotStatus, TouchBounds,
    ValidatedConfig, calibrate_motion_sign, map_acceleration, map_gamecube, map_remote,
    parse_host_port, recenter_held, scan, stick_axis, validate_for_apply, validate_saved,
};
use alchemii_wii::remote::ExtensionKind;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Converts a DSU extension preference into Alchemii's Wii Remote extension kind.
pub fn to_extension_kind(ext: DsuExtension) -> ExtensionKind {
    match ext {
        DsuExtension::None => ExtensionKind::None,
        DsuExtension::Nunchuk => ExtensionKind::Nunchuk,
        DsuExtension::Classic => ExtensionKind::Classic,
    }
}

/// Loaded native DSU server preferences with per-row validation and conflict diagnostics.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DsuPreferences {
    pub servers: Vec<DsuServerConfig>,
    /// Per server, which wire slots (0..4) are valid, enabled, and conflict-free.
    pub active_slots: Vec<[bool; SLOTS_PER_SERVER]>,
    pub diagnostics: Vec<RowDiagnostic>,
    pub conflicts: Vec<Conflict>,
    /// True when `--config` explicitly supplied `dsu_servers` (including an empty list `[]`),
    /// replacing the per-user `settings.json` list for this invocation (spec 06c §1).
    pub overridden_by_config: bool,
}

impl DsuPreferences {
    pub fn endpoint_specs(&self) -> Vec<EndpointSpec> {
        self.servers
            .iter()
            .zip(&self.active_slots)
            .take(MAX_SERVERS)
            .map(|(server, &enabled_slots)| EndpointSpec {
                host: server.host.trim().to_owned(),
                port: server.port,
                enabled_slots,
            })
            .collect()
    }
}

/// Error returned when saving/applying DSU preferences fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DsuSaveError {
    /// Validation or destination conflict error; carries every conflicting row.
    Validation(ApplyError),
    /// Atomic write or settings.json I/O error.
    Io(String),
}

impl std::fmt::Display for DsuSaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Validation(err) => write!(f, "{err}"),
            Self::Io(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for DsuSaveError {}

/// Live status of one configured DSU server and its four wire slots (for Rune or diagnostics).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DsuServerStatus {
    pub host: String,
    pub port: u16,
    pub resolved: Option<String>,
    pub receiving: bool,
    pub error: Option<String>,
    pub slots: [SlotStatus; SLOTS_PER_SERVER],
}

fn read_json_object(path: &Path) -> Result<Value, String> {
    match std::fs::read(path) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|error| format!("{}: {error}", path.display()))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(json!({})),
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}

fn parse_servers_lenient(raw: &Value) -> DsuPreferences {
    let Some(items) = raw.as_array() else {
        return DsuPreferences {
            diagnostics: vec![RowDiagnostic {
                server: 0,
                slot: None,
                message: format!("{STORAGE_KEY} must be a JSON array"),
            }],
            ..DsuPreferences::default()
        };
    };

    let mut parsed_servers = Vec::with_capacity(items.len());
    let mut parse_diagnostics = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let mut item = item.clone();
        let slots = item
            .as_object_mut()
            .and_then(|object| object.remove("slots"));
        let parsed = (|| {
            let mut server = serde_json::from_value::<DsuServerConfig>(item)?;
            if let Some(slots) = slots {
                let rows = serde_json::from_value::<[Value; SLOTS_PER_SERVER]>(slots)?;
                for (slot, row) in rows.into_iter().enumerate() {
                    match serde_json::from_value::<DsuSlotConfig>(row) {
                        Ok(row) => server.slots[slot] = row,
                        Err(error) => parse_diagnostics.push(RowDiagnostic {
                            server: idx,
                            slot: Some(slot),
                            message: format!("invalid DSU slot entry: {error}"),
                        }),
                    }
                }
            }
            Ok::<_, serde_json::Error>(server)
        })();
        match parsed {
            Ok(server) => parsed_servers.push(server),
            Err(error) => {
                parse_diagnostics.push(RowDiagnostic {
                    server: idx,
                    slot: None,
                    message: format!("invalid DSU server entry: {error}"),
                });
                parsed_servers.push(DsuServerConfig {
                    host: String::new(),
                    port: 0,
                    ..DsuServerConfig::default()
                });
            }
        }
    }

    let validated = validate_saved(parsed_servers);
    // Avoid duplicating endpoint diagnostics on entries that already failed JSON deserialization.
    let mut diagnostics: Vec<_> = validated
        .diagnostics
        .into_iter()
        .filter(|diag| {
            !parse_diagnostics
                .iter()
                .any(|bad| bad.server == diag.server && bad.slot.is_none() && diag.slot.is_none())
        })
        .collect();
    diagnostics.append(&mut parse_diagnostics);

    DsuPreferences {
        servers: validated.servers,
        active_slots: validated.active_slots,
        diagnostics,
        conflicts: validated.conflicts,
        overridden_by_config: false,
    }
}

/// Loads native DSU server preferences from the per-user `settings.json`, overridden when an
/// explicitly supplied `--config` file contains `dsu_servers` (including `[]`).
pub fn load_preferences(config_path: Option<&Path>) -> Result<DsuPreferences, String> {
    let settings_path = super::paths::settings()?;
    load_preferences_at(&settings_path, config_path)
}

/// Loads native DSU server preferences from explicit `settings_path` and optional `config_path`.
pub fn load_preferences_at(
    settings_path: &Path,
    config_path: Option<&Path>,
) -> Result<DsuPreferences, String> {
    if let Some(config) = config_path {
        let cfg_value = read_json_object(config)?;
        if let Some(explicit) = cfg_value.get(STORAGE_KEY) {
            let mut prefs = parse_servers_lenient(explicit);
            prefs.overridden_by_config = true;
            return Ok(prefs);
        }
    }
    let settings = read_json_object(settings_path)?;
    match settings.get(STORAGE_KEY) {
        Some(saved) => Ok(parse_servers_lenient(saved)),
        None => Ok(DsuPreferences::default()),
    }
}

/// Atomically saves `servers` under `dsu_servers` in per-user `settings.json`, preserving all
/// other keys, after rejecting invalid rows or destination conflicts (spec 06c §1).
pub fn save_preferences(servers: &[DsuServerConfig]) -> Result<(), DsuSaveError> {
    let settings_path = super::paths::settings().map_err(DsuSaveError::Io)?;
    save_preferences_at(&settings_path, servers)
}

/// Atomically saves `servers` under `dsu_servers` in `settings_path`, preserving other keys.
pub fn save_preferences_at(
    settings_path: &Path,
    servers: &[DsuServerConfig],
) -> Result<(), DsuSaveError> {
    validate_for_apply(servers).map_err(DsuSaveError::Validation)?;
    let encoded = serde_json::to_value(servers).map_err(|err| DsuSaveError::Io(err.to_string()))?;
    edit_settings_atomic(settings_path, |settings| {
        settings[STORAGE_KEY] = encoded;
    })
    .map_err(DsuSaveError::Io)
}

fn edit_settings_atomic<T>(path: &Path, update: impl FnOnce(&mut Value) -> T) -> Result<T, String> {
    let parent = path.parent().ok_or("settings path has no parent")?;
    let _lock = (|| {
        std::fs::create_dir_all(parent)?;
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(parent.join(".settings.lock"))?;
        lock.lock()?;
        Ok::<_, std::io::Error>(lock)
    })()
    .map_err(|error| format!("{}: {error}", path.display()))?;
    let mut settings = read_json_object(path)?;
    if !settings.is_object() {
        return Err("settings.json must hold a JSON object".into());
    }
    let before = settings.clone();
    let result = update(&mut settings);
    if settings != before {
        let bytes = serde_json::to_vec_pretty(&settings).map_err(|error| error.to_string())?;
        super::write_host_file(path, &bytes)
            .map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(result)
}

/// Sampled GameCube input from a fresh DSU slot targeting a GameCube port.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DsuGameCubeSample {
    pub mapped: MappedGameCube,
}

/// Sampled Wii Remote input from a fresh DSU slot targeting a Wii Remote.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DsuRemoteSample {
    pub mapped: MappedRemote,
    /// True when pointer mode is Gyro or Touch: DSU owns the pointer even if `pointer` is `None`.
    pub owns_pointer: bool,
    pub pointer: Option<[f32; 2]>,
    pub extension: ExtensionKind,
}

/// Combined live DSU input sample across all 4 GameCube ports and 4 Wii Remotes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DsuFrameSample {
    pub gamecube: [Option<DsuGameCubeSample>; 4],
    pub remotes: [Option<DsuRemoteSample>; 4],
}

fn sample_pointer(
    state: &mut PointerState,
    snap: &SlotSnapshot,
    pointer: DsuPointerConfig,
    motion: DsuMotionConfig,
    extension: DsuExtension,
) -> Option<[f32; 2]> {
    let point = state.sample(
        &snap.report,
        snap.generation,
        snap.received_at,
        pointer,
        motion,
    );
    // Centre on the current report's aim. Doing this before integrating a fast swing
    // would let every new report move the pointer while the button is held (06c §4).
    if pointer.mode == DsuPointerMode::Gyro && recenter_held(&snap.report, extension) {
        state.recenter();
        Some([0.5, 0.5])
    } else {
        point
    }
}

/// Live native DSU controller manager: owns the shared UDP client, per-slot pointer
/// integration state, live status queries, calibration actions, and atomic Apply.
pub struct DsuManager {
    client: DsuClient,
    preferences: DsuPreferences,
    settings_path: Option<PathBuf>,
    pointers: Vec<[Option<(u64, PointerState)>; SLOTS_PER_SERVER]>,
    /// How each player holds their phone in this game, over the saved row's own pose.
    pub(super) poses: [Option<DsuPose>; 4],
    /// What the menus know of each live slot, while one is open.
    #[cfg(feature = "window-shell")]
    menu: Vec<((usize, usize), MenuSlot)>,
    /// Since when each server has sent nothing.
    quiet: [Option<Instant>; MAX_SERVERS],
    /// The search for silent phones, and when the last one began.
    search: Option<Scan>,
    searched: Option<Instant>,
}

/// One live slot as the menus use it.
#[cfg(feature = "window-shell")]
struct MenuSlot {
    source: u64,
    /// The inputs held since before the menu saw this slot; they count once released.
    held: u32,
    /// Apart from the game's, which keeps its own centre.
    pointer: PointerState,
}

/// Every phone and DSU pad as the menus read them.
#[cfg(feature = "window-shell")]
#[derive(Default)]
pub(super) struct MenuSample {
    pub pads: Vec<[f32; alchemii_dsu::protocol::MENU_VALUES]>,
    /// Where the first one with a pointer points, in window fractions; the inner `None` is
    /// beside the window, the outer one no pointer at all.
    pub point: Option<Option<[f32; 2]>>,
}

/// A slot must be silent this long before its row moves to the server's live slot…
const MOVE_AFTER: Duration = Duration::from_secs(1);
/// …and a phone this long before it is looked for, which happens at most this often.
const SEARCH_AFTER: Duration = Duration::from_secs(3);
const SEARCH_EVERY: Duration = Duration::from_secs(15);

/// The /24 around `host`, a phone's last address, if this computer is still on its network
/// (their /22s agree); our own address is left out.
fn subnet_of(host: Ipv4Addr) -> Vec<Ipv4Addr> {
    let own = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).and_then(|socket| {
        // Connecting a UDP socket sends nothing; it picks the route.
        socket.connect((host, DEFAULT_PORT))?;
        socket.local_addr()
    });
    let Ok(SocketAddr::V4(own)) = own else {
        return Vec::new();
    };
    let own = *own.ip();
    if (own.to_bits() ^ host.to_bits()) >> 10 != 0 {
        return Vec::new();
    }
    let mut hosts = subnet_hosts(&[Interface {
        ip: host,
        prefix: 24,
    }]);
    hosts.retain(|&other| other != own);
    hosts
}

/// The sender that is the phone `mac` at a new address: the only one with its MAC, or,
/// where one side has none, the only sender there is.
fn returning(mac: [u8; 6], found: &[Found]) -> Option<&Found> {
    let mut same = found.iter().filter(|found| found.mac() == mac);
    match (found, mac) {
        ([only], _) if mac == [0; 6] || only.mac() == [0; 6] => Some(only),
        (_, [0, 0, 0, 0, 0, 0]) => None,
        _ => same.next().filter(|_| same.next().is_none()),
    }
}

#[cfg(test)]
static MANAGERS_CREATED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

impl DsuManager {
    /// Creates a manager from already-loaded preferences (without binding a settings path).
    pub fn new(preferences: DsuPreferences) -> Self {
        #[cfg(test)]
        MANAGERS_CREATED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let client = DsuClient::new(AddressPolicy::Any);
        client.set_endpoints(preferences.endpoint_specs());
        let pointers = vec![Default::default(); preferences.servers.len()];
        Self {
            client,
            preferences,
            settings_path: None,
            pointers,
            poses: [None; 4],
            #[cfg(feature = "window-shell")]
            menu: Vec::new(),
            quiet: [None; MAX_SERVERS],
            search: None,
            searched: None,
        }
    }

    /// Loads preferences from per-user `settings.json` (honoring any `--config` override)
    /// and starts the shared DSU client if any active endpoints exist.
    pub fn load(config_path: Option<&Path>) -> Result<Self, String> {
        let settings_path = super::paths::settings()?;
        let preferences = load_preferences_at(&settings_path, config_path)?;
        let mut manager = Self::new(preferences);
        manager.settings_path = Some(settings_path);
        Ok(manager)
    }

    /// Loads preferences from explicit paths (for tests or custom embedding).
    pub fn load_at(settings_path: PathBuf, config_path: Option<&Path>) -> Result<Self, String> {
        let preferences = load_preferences_at(&settings_path, config_path)?;
        let mut manager = Self::new(preferences);
        manager.settings_path = Some(settings_path);
        Ok(manager)
    }

    pub fn preferences(&self) -> &DsuPreferences {
        &self.preferences
    }

    /// Whether the current active server list came from an explicit `--config` override.
    pub fn overridden_by_config(&self) -> bool {
        self.preferences.overridden_by_config
    }

    /// Validates and saves to per-user `settings.json`. Updates the live rows immediately
    /// when the invocation inherits the per-user list.
    pub fn apply(&mut self, servers: Vec<DsuServerConfig>) -> Result<(), DsuSaveError> {
        validate_for_apply(&servers).map_err(DsuSaveError::Validation)?;
        if let Some(path) = &self.settings_path {
            save_preferences_at(path, &servers)?;
        }
        if !self.overridden_by_config() {
            self.apply_validated(servers);
        }
        Ok(())
    }

    /// Validates and applies in memory without writing `settings.json`.
    pub fn apply_in_memory(&mut self, servers: Vec<DsuServerConfig>) -> Result<(), ApplyError> {
        validate_for_apply(&servers)?;
        self.apply_validated(servers);
        Ok(())
    }

    fn apply_validated(&mut self, servers: Vec<DsuServerConfig>) {
        let old_servers = std::mem::take(&mut self.preferences.servers);
        let validated = validate_saved(servers);
        self.preferences = DsuPreferences {
            servers: validated.servers,
            active_slots: validated.active_slots,
            diagnostics: validated.diagnostics,
            conflicts: validated.conflicts,
            overridden_by_config: self.preferences.overridden_by_config,
        };
        let specs = self.preferences.endpoint_specs();
        self.client.set_endpoints(specs);

        let mut next_pointers =
            vec![[const { None }; SLOTS_PER_SERVER]; self.preferences.servers.len()];
        for (server_idx, (server, pointers)) in self
            .preferences
            .servers
            .iter()
            .zip(&mut next_pointers)
            .enumerate()
        {
            let old_server = old_servers.get(server_idx);
            let same_endpoint = old_server.is_some_and(|old| {
                old.host.trim() == server.host.trim() && old.port == server.port
            });
            for (slot_idx, pointer) in pointers.iter_mut().enumerate() {
                let changed = !same_endpoint
                    || old_server.is_none_or(|old| old.slots[slot_idx] != server.slots[slot_idx]);
                if changed {
                    self.client.invalidate_slot(server_idx, slot_idx);
                } else if let Some(prev) = self.pointers.get(server_idx) {
                    *pointer = prev[slot_idx].clone();
                }
            }
        }
        self.pointers = next_pointers;
    }

    /// Keeps the saved servers reachable (spec 06c §5): a row whose slot is silent moves to
    /// its server's live slot, and a phone that went silent is looked for on the network it
    /// was last on. True when the servers changed; they are saved, too.
    pub fn tick(&mut self) -> bool {
        self.tick_with(|servers| Plan {
            hosts: servers
                .iter()
                .filter_map(|server| server.host.parse().ok())
                .filter(Ipv4Addr::is_private)
                .flat_map(subnet_of)
                .collect(),
            ports: servers.iter().map(|server| server.port).collect(),
            addresses: Vec::new(),
        })
    }

    fn tick_with(&mut self, plan: impl Fn(&[&DsuServerConfig]) -> Plan) -> bool {
        let now = Instant::now();
        let mut servers = self.preferences.servers.clone();
        let mut lost = Vec::new();
        for (n, status) in self.client.status().iter().enumerate().take(MAX_SERVERS) {
            let on: Vec<_> = status.slots.iter().filter(|slot| slot.enabled).collect();
            if status.receiving || on.is_empty() {
                self.quiet[n] = None;
                continue;
            }
            let quiet = now.duration_since(*self.quiet[n].get_or_insert(now));
            let live: Vec<_> = status.slots.iter().filter(|slot| slot.present).collect();
            if let ([from], [to]) = (on.as_slice(), live.as_slice())
                && from.slot != to.slot
                && quiet >= MOVE_AFTER
            {
                servers[n]
                    .slots
                    .swap(usize::from(from.slot), usize::from(to.slot));
            } else if servers[n].phone.is_some() && quiet >= SEARCH_AFTER {
                lost.push(n);
            }
        }
        if let Some(snapshot) = self.search.as_ref().map(Scan::snapshot) {
            if snapshot.finished {
                self.search = None;
                self.take_found(&mut servers, &lost, snapshot.found);
            }
        } else if !lost.is_empty()
            && self
                .searched
                .is_none_or(|at| now.duration_since(at) >= SEARCH_EVERY)
        {
            self.searched = Some(now);
            let phones: Vec<_> = lost.iter().map(|&n| &servers[n]).collect();
            let plan = plan(&phones);
            if plan != Plan::default() {
                self.search = Some(Scan::start(plan));
            }
        }
        if servers == self.preferences.servers {
            return false;
        }
        if let Some(path) = &self.settings_path
            && !self.overridden_by_config()
            && let Err(error) = save_preferences_at(path, &servers)
        {
            eprintln!("DSU: {error}");
        }
        self.apply_validated(servers);
        true
    }

    /// Gives each `lost` phone the address it answered from.
    fn take_found(&self, servers: &mut [DsuServerConfig], lost: &[usize], mut found: Vec<Found>) {
        found.retain(|found| {
            !servers
                .iter()
                .any(|server| server.host.trim() == found.host && server.port == found.port)
        });
        for &n in lost {
            let server = &mut servers[n];
            let mac = server.phone.unwrap_or_default().mac;
            let Some(back) = returning(mac, &found).cloned() else {
                continue;
            };
            found.retain(|other| *other != back);
            let from = server.slots.iter().position(|slot| slot.enabled);
            if let (Some(from), Some(to)) = (from, back.live_slot())
                && back.slots[from].is_none()
            {
                server.slots.swap(from, to);
            }
            server.phone = Some(DsuPhone { mac: back.mac() });
            server.host = back.host;
            server.port = back.port;
        }
    }

    /// Live status for every configured server and its four slots (Waiting, Receiving,
    /// Disconnected, Disabled, error, and battery when known).
    pub fn status(&self) -> Vec<DsuServerStatus> {
        let live = self.client.status();
        self.preferences
            .servers
            .iter()
            .enumerate()
            .map(|(idx, server)| {
                let diagnostic = self
                    .preferences
                    .diagnostics
                    .iter()
                    .find(|d| d.server == idx && d.slot.is_none())
                    .map(|d| d.message.clone());
                if let Some(ep) = live.get(idx) {
                    DsuServerStatus {
                        host: server.host.clone(),
                        port: server.port,
                        resolved: ep.resolved.clone(),
                        receiving: ep.receiving,
                        error: diagnostic.or_else(|| ep.error.clone()),
                        slots: ep.slots,
                    }
                } else {
                    DsuServerStatus {
                        host: server.host.clone(),
                        port: server.port,
                        resolved: None,
                        receiving: false,
                        error: diagnostic,
                        slots: std::array::from_fn(|slot| SlotStatus {
                            slot: slot as u8,
                            enabled: false,
                            state: SlotConnectionState::Disabled,
                            battery: Battery::Unavailable,
                            present: false,
                            activity: Activity::default(),
                        }),
                    }
                }
            })
            .collect()
    }

    /// Recenters gyro aim on all active DSU slots without modifying picture calibration.
    pub fn recenter_pointer(&mut self) {
        for (_, pointer) in self.pointers.iter_mut().flatten().flatten() {
            pointer.recenter();
        }
    }

    /// Clears gyro integration and touch tracking across all slots (pause, disconnect, reboot).
    pub fn clear_pointer_integration(&mut self) {
        self.pointers.fill_with(Default::default);
    }

    /// Calibrates the flat-pose motion sign for `(server, slot)` from its current live report.
    pub fn calibrate_motion(&mut self, server: usize, slot: usize) -> Result<i8, String> {
        let snap = self
            .client
            .snapshot(server, slot)
            .ok_or_else(|| "Nothing arrives from it right now.".to_string())?;
        let sign = calibrate_motion_sign(&snap.report).map_err(str::to_string)?;
        let mut servers = self.preferences.servers.clone();
        let row = servers
            .get_mut(server)
            .and_then(|s| s.slots.get_mut(slot))
            .ok_or_else(|| "invalid DSU server or slot index".to_string())?;
        row.motion.calibration_sign = sign;
        if let Some(path) = &self.settings_path
            && !self.overridden_by_config()
        {
            save_preferences_at(path, &servers).map_err(|err| err.to_string())?;
        }
        self.preferences.servers[server].slots[slot]
            .motion
            .calibration_sign = sign;
        Ok(sign)
    }

    /// Returns the currently active touch contact `(x, y)` on `(server, slot)` for two-corner
    /// touch calibration UI flows.
    pub fn active_touch_position(&self, server: usize, slot: usize) -> Option<[u16; 2]> {
        let snap = self.client.snapshot(server, slot)?;
        snap.report
            .touches
            .iter()
            .find(|t| t.active)
            .map(|t| [t.x, t.y])
    }

    /// Saves calibrated touch bounds from two opposite corners for `(server, slot)`.
    pub fn calibrate_touch_corners(
        &mut self,
        server: usize,
        slot: usize,
        corner_a: [u16; 2],
        corner_b: [u16; 2],
    ) -> Result<TouchBounds, String> {
        let bounds = TouchBounds::from_corners(corner_a, corner_b).map_err(str::to_string)?;
        let mut servers = self.preferences.servers.clone();
        let row = servers
            .get_mut(server)
            .and_then(|s| s.slots.get_mut(slot))
            .ok_or_else(|| "invalid DSU server or slot index".to_string())?;
        row.pointer.touch_bounds = Some(bounds);
        if let Some(path) = &self.settings_path
            && !self.overridden_by_config()
        {
            save_preferences_at(path, &servers).map_err(|err| err.to_string())?;
        }
        self.preferences.servers[server].slots[slot]
            .pointer
            .touch_bounds = Some(bounds);
        Ok(bounds)
    }

    /// Configured extension choice for each Wii Remote 1..=4 that has an active DSU assignment.
    /// A phone's is automatic, so it has none here: the port decides (spec 06d §3).
    /// Stable across intermittent packet dropouts so extensions never plug/unplug repeatedly
    /// (spec 06c §4).
    pub fn configured_remote_extensions(&self) -> [Option<ExtensionKind>; 4] {
        let mut extensions = [None; 4];
        for (server_idx, server) in self
            .preferences
            .servers
            .iter()
            .enumerate()
            .take(MAX_SERVERS)
        {
            let active = self
                .preferences
                .active_slots
                .get(server_idx)
                .copied()
                .unwrap_or([false; SLOTS_PER_SERVER]);
            for (slot_idx, slot) in server.slots.iter().enumerate() {
                if active[slot_idx]
                    && !slot.auto
                    && slot.target.kind == DsuTargetKind::WiiRemote
                    && (1..=4).contains(&slot.target.player)
                {
                    extensions[usize::from(slot.target.player - 1)] =
                        Some(to_extension_kind(slot.extension));
                }
            }
        }
        extensions
    }

    /// Whether wire `slot` of `server` has a fresh connected report now.
    pub fn slot_live(&self, server: usize, slot: usize) -> bool {
        self.client.snapshot(server, slot).is_some()
    }

    /// Whether any active DSU slot targeting a Wii Remote uses Gyro pointer mode.
    pub fn has_gyro_pointer(&self) -> bool {
        self.preferences
            .servers
            .iter()
            .enumerate()
            .take(MAX_SERVERS)
            .any(|(server_idx, server)| {
                let active = self
                    .preferences
                    .active_slots
                    .get(server_idx)
                    .copied()
                    .unwrap_or([false; SLOTS_PER_SERVER]);
                server.slots.iter().enumerate().any(|(slot_idx, slot)| {
                    active[slot_idx]
                        && slot.target.kind == DsuTargetKind::WiiRemote
                        && slot.pointer.mode == DsuPointerMode::Gyro
                })
            })
    }

    /// The live slots that are switched on.
    fn live_slots(&self) -> impl Iterator<Item = ((usize, usize), DsuSlotConfig, SlotSnapshot)> {
        self.preferences
            .servers
            .iter()
            .zip(&self.preferences.active_slots)
            .enumerate()
            .take(MAX_SERVERS)
            .flat_map(move |(n, (server, active))| {
                server
                    .slots
                    .iter()
                    .zip(active)
                    .enumerate()
                    .filter(|(_, (_, active))| **active)
                    .filter_map(move |(slot, (row, _))| {
                        Some(((n, slot), row.clone(), self.client.snapshot(n, slot)?))
                    })
            })
    }

    pub fn any_live(&self) -> bool {
        self.live_slots().next().is_some()
    }

    /// HOME is held on a slot that plays no Remote, whose HOME would say so itself.
    #[cfg(feature = "window-shell")]
    pub(super) fn guide_held(&self) -> bool {
        self.live_slots().any(|(_, row, snap)| {
            snap.report.home
                && !row
                    .targets()
                    .any(|target| target.kind == DsuTargetKind::WiiRemote)
        })
    }

    /// The slots for an open menu, whatever game port each plays (spec 06c §4).
    #[cfg(feature = "window-shell")]
    pub(super) fn menu_sample(&mut self) -> MenuSample {
        let live: Vec<_> = self.live_slots().collect();
        self.menu
            .retain(|(id, _)| live.iter().any(|(other, ..)| other == id));
        let mut out = MenuSample::default();
        for (id, row, snap) in live {
            let mut values = snap.report.menu_values(row.a_at_bottom(), row.auto);
            let points = row.pointer.mode != DsuPointerMode::Off;
            if points {
                // R1 recentres the pointer instead of turning the page.
                values[9] = 0.;
            }
            let down = values
                .iter()
                .enumerate()
                .filter(|(_, value)| value.abs() > 0.5)
                .fold(0u32, |down, (n, _)| down | 1 << n);
            let at = match self.menu.iter().position(|(other, _)| *other == id) {
                Some(at) if self.menu[at].1.source == snap.source_generation => at,
                found => {
                    let slot = MenuSlot {
                        source: snap.source_generation,
                        held: down,
                        pointer: PointerState::default(),
                    };
                    match found {
                        Some(at) => {
                            self.menu[at].1 = slot;
                            at
                        }
                        None => {
                            self.menu.push((id, slot));
                            self.menu.len() - 1
                        }
                    }
                }
            };
            let slot = &mut self.menu[at].1;
            slot.held &= down;
            for (n, value) in values.iter_mut().enumerate() {
                if slot.held & 1 << n != 0 {
                    *value = 0.;
                }
            }
            out.pads.push(values);
            if points {
                let point = sample_pointer(
                    &mut slot.pointer,
                    &snap,
                    row.pointer,
                    row.motion,
                    DsuExtension::None,
                );
                out.point.get_or_insert(point);
            }
        }
        out
    }

    /// No menu is open: the next one starts with a centred pointer and ignores what is held.
    #[cfg(feature = "window-shell")]
    pub(super) fn menu_closed(&mut self) {
        self.menu.clear();
    }

    /// Samples the newest live state across all active DSU slots. Stale or disconnected slots
    /// clear their pointer integration and yield `None` so local inputs fall back cleanly.
    pub fn sample(&mut self) -> DsuFrameSample {
        self.sample_with_real_remotes([false; 4], [false; 4])
    }

    /// `classic` marks the phones' Remotes with a Classic Controller plugged in; the others
    /// read as a Remote with a Nunchuk, whether or not it is plugged in yet.
    pub(super) fn sample_with_real_remotes(
        &mut self,
        real_remotes: [bool; 4],
        classic: [bool; 4],
    ) -> DsuFrameSample {
        let mut out = DsuFrameSample::default();
        for (server_idx, server) in self
            .preferences
            .servers
            .iter()
            .enumerate()
            .take(MAX_SERVERS)
        {
            let active = self
                .preferences
                .active_slots
                .get(server_idx)
                .copied()
                .unwrap_or([false; SLOTS_PER_SERVER]);
            for (slot_idx, slot) in server.slots.iter().enumerate() {
                if !active[slot_idx] {
                    self.pointers[server_idx][slot_idx] = None;
                    continue;
                }
                let Some(snap) = self.client.snapshot(server_idx, slot_idx) else {
                    self.pointers[server_idx][slot_idx] = None;
                    continue;
                };
                if !(1..=4).contains(&slot.target.player) {
                    continue;
                }
                let player_idx = usize::from(slot.target.player - 1);
                let report = if slot.a_at_bottom() {
                    snap.report.a_at_bottom()
                } else {
                    snap.report
                };
                let plays = |kind| slot.targets().any(|target| target.kind == kind);
                if plays(DsuTargetKind::GameCube) {
                    out.gamecube[player_idx] = Some(DsuGameCubeSample {
                        mapped: map_gamecube(&report),
                    });
                }
                if !plays(DsuTargetKind::WiiRemote) {
                    continue;
                }
                let pointer = &mut self.pointers[server_idx][slot_idx];
                if real_remotes[player_idx] {
                    *pointer = None;
                    continue;
                }
                let extension = match (slot.auto, classic[player_idx]) {
                    (false, _) => slot.extension,
                    (true, true) => DsuExtension::Classic,
                    (true, false) => DsuExtension::Nunchuk,
                };
                let mut motion = slot.motion;
                if motion.pose.is_some() {
                    motion.pose = self.poses[player_idx].or(motion.pose);
                }
                // A Classic Controller has the letters of the GameCube table.
                let remote = if slot.auto && !slot.swap_ab && extension != DsuExtension::Classic {
                    snap.report.as_wii_remote()
                } else {
                    report
                };
                let mapped = map_remote(&remote, extension, motion);
                let owns_pointer = slot.pointer.mode != DsuPointerMode::Off;
                if pointer
                    .as_ref()
                    .is_some_and(|(source, _)| *source != snap.source_generation)
                {
                    *pointer = None;
                }
                let (_, state) = pointer
                    .get_or_insert_with(|| (snap.source_generation, PointerState::default()));
                let pointer = sample_pointer(state, &snap, slot.pointer, motion, extension);
                out.remotes[player_idx] = Some(DsuRemoteSample {
                    mapped,
                    owns_pointer,
                    pointer,
                    extension: to_extension_kind(extension),
                });
            }
        }
        out
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::net::UdpSocket;
    use std::time::{Duration, Instant};

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("alchemii-dsu-prefs-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            Self(root)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn server_packet(server_id: u32, msg_type: u32, body: &[u8]) -> Vec<u8> {
        let len = (4 + body.len()) as u16;
        let mut out = vec![0u8; 20 + body.len()];
        out[0..4].copy_from_slice(b"DSUS");
        out[4..6].copy_from_slice(&1001u16.to_le_bytes());
        out[6..8].copy_from_slice(&len.to_le_bytes());
        out[12..16].copy_from_slice(&server_id.to_le_bytes());
        out[16..20].copy_from_slice(&msg_type.to_le_bytes());
        out[20..].copy_from_slice(body);
        let crc = alchemii_dsu::crc32(&out);
        out[8..12].copy_from_slice(&crc.to_le_bytes());
        out
    }

    #[test]
    fn settings_persistence_preserves_other_keys_and_config_override_works() {
        let scratch = Scratch::new("persist");
        let settings_path = scratch.0.join("settings.json");
        std::fs::write(
            &settings_path,
            br#"{"volume": 0.5, "unknown_key": [1, 2, 3]}"#,
        )
        .unwrap();

        // Absent list enables nothing.
        let initial = load_preferences_at(&settings_path, None).unwrap();
        assert!(initial.servers.is_empty());
        assert!(!initial.overridden_by_config);

        // Save valid server list atomically, preserving other keys.
        let mut s1 = DsuServerConfig::default();
        s1.slots[0].enabled = true;
        s1.slots[0].target = DsuTarget {
            kind: DsuTargetKind::WiiRemote,
            player: 1,
        };
        s1.slots[0].extension = DsuExtension::Nunchuk;
        save_preferences_at(&settings_path, std::slice::from_ref(&s1)).unwrap();

        let raw: Value = serde_json::from_slice(&std::fs::read(&settings_path).unwrap()).unwrap();
        assert_eq!(raw["volume"], 0.5);
        assert_eq!(raw["unknown_key"], json!([1, 2, 3]));
        let loaded = load_preferences_at(&settings_path, None).unwrap();
        assert_eq!(loaded.servers, vec![s1.clone()]);
        assert!(loaded.active_slots[0][0]);
        assert!(!loaded.overridden_by_config);

        // Explicit --config with empty dsu_servers replaces saved list.
        let empty_cfg = scratch.0.join("empty-config.json");
        std::fs::write(&empty_cfg, br#"{"dsu_servers": []}"#).unwrap();
        let overridden = load_preferences_at(&settings_path, Some(&empty_cfg)).unwrap();
        assert!(overridden.servers.is_empty());
        assert!(overridden.overridden_by_config);

        // --config without dsu_servers falls back to settings.json.
        let other_cfg = scratch.0.join("other-config.json");
        std::fs::write(&other_cfg, br#"{"volume": 0.8}"#).unwrap();
        let inherited = load_preferences_at(&settings_path, Some(&other_cfg)).unwrap();
        assert_eq!(inherited.servers.len(), 1);
        assert!(!inherited.overridden_by_config);

        let mut manager = DsuManager::load_at(settings_path.clone(), Some(&empty_cfg)).unwrap();
        manager.apply(vec![s1.clone()]).unwrap();
        assert!(manager.overridden_by_config());
        assert!(manager.preferences().servers.is_empty());
        assert_eq!(
            load_preferences_at(&settings_path, None).unwrap().servers,
            vec![s1]
        );
        assert_eq!(
            std::fs::read(&empty_cfg).unwrap(),
            br#"{"dsu_servers": []}"#
        );
    }

    #[test]
    fn invalid_saved_servers_and_slots_leave_valid_sibling_rows_active() {
        let scratch = Scratch::new("invalid");
        let settings_path = scratch.0.join("settings.json");
        let mut server = DsuServerConfig::default();
        server.slots.iter_mut().for_each(|slot| slot.enabled = true);
        server.slots[2].target.player = 6;
        let mut row_errors = serde_json::to_value(server).unwrap();
        row_errors["slots"][1]["pointer"]["mode"] = json!("unsupported");
        std::fs::write(
            &settings_path,
            serde_json::to_vec(&json!({
                STORAGE_KEY: [
                    { "host": "invalid host" },
                    { "port": "invalid port" },
                    row_errors
                ]
            }))
            .unwrap(),
        )
        .unwrap();
        let manager = DsuManager::load_at(settings_path, None).unwrap();
        let preferences = manager.preferences();
        assert_eq!(
            preferences.active_slots,
            [[false; 4], [false; 4], [true, false, false, true],]
        );
        for (server, slot) in [(0, None), (1, None), (2, Some(1)), (2, Some(2))] {
            assert!(
                preferences
                    .diagnostics
                    .iter()
                    .any(|d| d.server == server && d.slot == slot)
            );
        }
        assert!(
            manager.status()[..2]
                .iter()
                .all(|server| server.error.is_some())
        );
        assert_eq!(
            manager.configured_remote_extensions(),
            [
                Some(ExtensionKind::None),
                None,
                None,
                Some(ExtensionKind::None)
            ]
        );
    }

    /// A phone on wire slot 1 that answers every request, until `stop`.
    fn phone(mac: u8, stop: &std::sync::Arc<std::sync::atomic::AtomicBool>) -> u16 {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        let port = socket.local_addr().unwrap().port();
        let stop = std::sync::Arc::clone(stop);
        std::thread::spawn(move || {
            let mut counter = 0u32;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let mut request = [0u8; 256];
                let Ok((_, from)) = socket.recv_from(&mut request) else {
                    continue;
                };
                let kind = u32::from_le_bytes(request[16..20].try_into().unwrap());
                let mut body = [0u8; 80];
                body[..12].copy_from_slice(&[1, 2, 2, 0, mac, 0, 0, 0, 0, 0, 5, 1]);
                counter += 1;
                body[12..16].copy_from_slice(&counter.to_le_bytes());
                body[20..24].fill(128);
                let reply = match kind {
                    alchemii_dsu::MSG_PORT_INFO => {
                        body[11] = 0;
                        server_packet(7, kind, &body[..12])
                    }
                    // By slot, it only has slot 1.
                    alchemii_dsu::MSG_PAD_DATA if request[20] == 0 || request[21] == 1 => {
                        server_packet(7, kind, &body)
                    }
                    _ => continue,
                };
                let _ = socket.send_to(&reply, from);
            }
        });
        port
    }

    /// The owner's case: only wire slot 0 was enabled while the phone sends on slot 1. Then
    /// the phone comes back at another address.
    #[test]
    fn a_silent_row_follows_its_phone_to_the_live_slot_and_a_new_address() {
        use std::sync::{Arc, atomic::*};
        let scratch = Scratch::new("follow");
        let settings_path = scratch.0.join("settings.json");
        let first = Arc::new(AtomicBool::new(false));
        let mut server = DsuServerConfig {
            port: phone(9, &first),
            phone: Some(DsuPhone {
                mac: [9, 0, 0, 0, 0, 0],
            }),
            ..DsuServerConfig::default()
        };
        server.slots[0].enabled = true;
        server.slots[0].auto = true;
        save_preferences_at(&settings_path, &[server]).unwrap();
        let mut manager = DsuManager::load_at(settings_path.clone(), None).unwrap();
        let follow = |manager: &mut DsuManager, port: u16| {
            let deadline = Instant::now() + Duration::from_secs(12);
            loop {
                manager.tick_with(|_| Plan {
                    hosts: vec![Ipv4Addr::LOCALHOST],
                    ports: vec![port],
                    addresses: Vec::new(),
                });
                let sample = manager.sample();
                if manager.preferences().servers[0].port == port && sample.remotes[0].is_some() {
                    // Player 1 on both consoles.
                    assert!(sample.gamecube[0].is_some());
                    break;
                }
                assert!(Instant::now() < deadline, "the phone was not followed");
                std::thread::sleep(Duration::from_millis(20));
            }
            let saved = load_preferences_at(&settings_path, None).unwrap().servers;
            assert_eq!(saved, manager.preferences().servers);
            assert!(!saved[0].slots[0].enabled && saved[0].slots[1].enabled);
            assert_eq!(saved[0].port, port);
        };
        let port = manager.preferences().servers[0].port;
        follow(&mut manager, port);
        let second = Arc::new(AtomicBool::new(false));
        let moved = phone(9, &second);
        first.store(true, Ordering::Relaxed);
        follow(&mut manager, moved);
        second.store(true, Ordering::Relaxed);
    }

    #[test]
    fn a_returning_phone_is_known_by_mac_or_by_being_the_only_one() {
        let sender = |mac: u8| {
            let mut body = [0u8; 80];
            body[..12].copy_from_slice(&[1, 2, 2, 0, mac, 0, 0, 0, 0, 0, 5, 1]);
            let packet = server_packet(1, alchemii_dsu::MSG_PAD_DATA, &body);
            let Some(alchemii_dsu::ServerMessage::PadData(report)) =
                alchemii_dsu::parse_server_message(&packet).map(|packet| packet.message)
            else {
                panic!("a valid report")
            };
            Found {
                host: format!("10.0.0.{mac}"),
                port: 26760,
                slots: [None, Some(*report), None, None],
                gyro: [false; 4],
            }
        };
        let (mine, other, nameless) = (sender(3), sender(4), sender(0));
        let mac = [3, 0, 0, 0, 0, 0];
        let pick = |mac, found: &[Found]| returning(mac, found).map(|found| found.host.clone());
        assert_eq!(
            pick(mac, &[other.clone(), mine.clone()]),
            Some("10.0.0.3".into())
        );
        assert_eq!(pick(mac, std::slice::from_ref(&other)), None);
        assert_eq!(pick(mac, &[mine.clone(), mine.clone()]), None);
        assert_eq!(
            pick(mac, std::slice::from_ref(&nameless)),
            Some("10.0.0.0".into())
        );
        assert_eq!(
            pick([0; 6], std::slice::from_ref(&other)),
            Some("10.0.0.4".into())
        );
        assert_eq!(pick([0; 6], &[other, mine]), None);
    }

    /// What a game built before phones were automatic makes of the new settings: its enums
    /// and rows, copied as they were. Unknown fields are ignored there; an unknown value
    /// would drop the slot.
    #[test]
    fn an_older_build_reads_a_connected_phone_as_an_ordinary_slot() {
        #[derive(Deserialize, Debug, PartialEq)]
        #[serde(rename_all = "snake_case")]
        enum OldKind {
            GameCube,
            WiiRemote,
        }
        #[derive(Deserialize)]
        struct OldTarget {
            kind: OldKind,
            player: u8,
        }
        #[derive(Deserialize, Debug, PartialEq)]
        #[serde(rename_all = "snake_case")]
        enum OldExtension {
            None,
            Nunchuk,
            Classic,
        }
        #[derive(Deserialize)]
        struct OldMotion {
            enabled: bool,
            calibration_sign: i8,
            other_landscape_side: bool,
        }
        #[derive(Deserialize, Debug, PartialEq)]
        #[serde(rename_all = "snake_case")]
        enum OldMode {
            Off,
            Gyro,
            Touch,
        }
        #[derive(Deserialize)]
        struct OldPointer {
            mode: OldMode,
            sensitivity: f32,
        }
        #[derive(Deserialize)]
        struct OldSlot {
            enabled: bool,
            target: OldTarget,
            extension: OldExtension,
            motion: OldMotion,
            pointer: OldPointer,
        }
        #[derive(Deserialize)]
        struct OldServer {
            host: String,
            port: u16,
            slots: [OldSlot; 4],
        }
        let mut server = DsuServerConfig {
            host: "192.168.1.20".into(),
            phone: Some(DsuPhone { mac: [1; 6] }),
            ..DsuServerConfig::default()
        };
        server.slots[1] = DsuSlotConfig {
            enabled: true,
            target: DsuTarget {
                kind: DsuTargetKind::WiiRemote,
                player: 1,
            },
            extension: DsuExtension::Nunchuk,
            motion: DsuMotionConfig {
                calibration_sign: -1,
                pose: Some(DsuPose::Pointing),
                ..DsuMotionConfig::default()
            },
            pointer: DsuPointerConfig {
                mode: DsuPointerMode::Gyro,
                ..DsuPointerConfig::default()
            },
            auto: true,
            swap_ab: true,
        };
        let text = serde_json::to_string(&[server]).unwrap();
        let old: Vec<OldServer> = serde_json::from_str(&text).unwrap();
        assert_eq!((old[0].host.as_str(), old[0].port), ("192.168.1.20", 26760));
        let slot = &old[0].slots[1];
        assert!(slot.enabled && !old[0].slots[0].enabled);
        assert_eq!(
            (&slot.target.kind, slot.target.player),
            (&OldKind::WiiRemote, 1)
        );
        assert_eq!(slot.extension, OldExtension::Nunchuk);
        assert!(slot.motion.enabled && !slot.motion.other_landscape_side);
        assert_eq!(slot.motion.calibration_sign, -1);
        assert_eq!(slot.pointer.mode, OldMode::Gyro);
        assert_eq!(slot.pointer.sensitivity, 1.0);
    }

    #[test]
    fn hand_edited_conflicts_stay_inactive_and_apply_rejects_conflicts() {
        let scratch = Scratch::new("conflicts");
        let settings_path = scratch.0.join("settings.json");
        let mut s1 = DsuServerConfig::default();
        s1.slots[0].enabled = true;
        s1.slots[0].target = DsuTarget {
            kind: DsuTargetKind::GameCube,
            player: 2,
        };
        s1.slots[1].enabled = true;
        s1.slots[1].target = DsuTarget {
            kind: DsuTargetKind::GameCube,
            player: 2,
        };
        std::fs::write(
            &settings_path,
            serde_json::to_vec(&json!({ STORAGE_KEY: [&s1] })).unwrap(),
        )
        .unwrap();

        let loaded = load_preferences_at(&settings_path, None).unwrap();
        assert_eq!(loaded.conflicts.len(), 1);
        assert!(!loaded.active_slots[0][0]);
        assert!(!loaded.active_slots[0][1]);

        let mut manager = DsuManager::load_at(settings_path.clone(), None).unwrap();
        let mut s2 = DsuServerConfig::default();
        s2.slots[3] = s1.slots[0].clone();
        let before = std::fs::read(&settings_path).unwrap();
        let err = manager.apply(vec![s1, s2]).unwrap_err();
        for row in ["server 1 slot 1", "server 1 slot 2", "server 2 slot 4"] {
            assert!(err.to_string().contains(row));
        }
        match err {
            DsuSaveError::Validation(apply_err) => {
                assert_eq!(apply_err.conflicts.len(), 1);
                assert_eq!(apply_err.conflicts[0].rows.len(), 3);
            }
            other => panic!("expected validation error, got {other:?}"),
        }
        assert_eq!(std::fs::read(&settings_path).unwrap(), before);
        assert_eq!(manager.preferences(), &loaded);
    }

    #[test]
    fn manager_samples_live_loopback_and_invalidates_changed_rows_on_apply() {
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        server
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let port = server.local_addr().unwrap().port();

        let mut cfg = DsuServerConfig {
            host: "127.0.0.1".into(),
            port,
            ..DsuServerConfig::default()
        };
        cfg.slots[0].enabled = true;
        cfg.slots[0].target = DsuTarget {
            kind: DsuTargetKind::WiiRemote,
            player: 1,
        };
        cfg.slots[0].extension = DsuExtension::Nunchuk;
        cfg.slots[0].pointer.mode = DsuPointerMode::Gyro;

        let mut manager = DsuManager::new(DsuPreferences::default());
        manager.apply_in_memory(vec![cfg.clone()]).unwrap();
        assert_eq!(
            manager.configured_remote_extensions()[0],
            Some(ExtensionKind::Nunchuk)
        );
        assert!(manager.has_gyro_pointer());
        assert_eq!(
            manager.status()[0].slots[0].state,
            SlotConnectionState::Waiting
        );
        assert_eq!(
            manager.status()[0].slots[1].state,
            SlotConnectionState::Disabled
        );

        let mut buf = [0u8; 256];
        let (_, from) = server.recv_from(&mut buf).unwrap();
        let mut body = [0u8; 80];
        body[0] = 0; // slot 0
        body[1] = 2; // connected
        body[10] = 4; // high battery
        body[11] = 1; // up
        body[12..16].copy_from_slice(&1u32.to_le_bytes());
        body[17] = 0x20; // A
        body[20..24].copy_from_slice(&[128, 128, 128, 128]);
        body[36..42].copy_from_slice(&[1, 8, 50, 0, 40, 0]); // touch [50, 40]
        body[60..64].copy_from_slice(&(-1.0f32).to_le_bytes()); // inverted flat Y
        let pkt = server_packet(0x4444, alchemii_dsu::MSG_PAD_DATA, &body);
        server.send_to(&pkt, from).unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut sampled = DsuFrameSample::default();
        while Instant::now() < deadline {
            sampled = manager.sample();
            if sampled.remotes[0].is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let rem = sampled.remotes[0].expect("fresh DSU remote sample");
        assert_eq!(rem.mapped.buttons, alchemii_dsu::mapping::REMOTE_A);
        assert!(rem.owns_pointer);
        assert_eq!(rem.pointer, Some([0.5, 0.5]));
        assert_eq!(manager.status()[0].slots[0].battery, Battery::High);
        assert_eq!(
            manager.status()[0].slots[0].state,
            SlotConnectionState::Receiving
        );

        // Motion calibration picks -1 for inverted flat Y.
        assert_eq!(manager.calibrate_motion(0, 0).unwrap(), -1);
        let after_cal = manager.sample().remotes[0].unwrap();
        assert_eq!(after_cal.mapped.acceleration, Some([0.0, 0.0, 1.0]));
        assert_eq!(manager.active_touch_position(0, 0), Some([50, 40]));
        assert!(
            manager
                .calibrate_touch_corners(0, 0, [0, 0], [0, 80])
                .is_err()
        );
        let bounds = manager
            .calibrate_touch_corners(0, 0, [100, 80], [0, 0])
            .unwrap();
        assert_eq!(
            manager.preferences().servers[0].slots[0]
                .pointer
                .touch_bounds,
            Some(bounds)
        );
        manager.recenter_pointer();
        assert_eq!(
            manager.sample().remotes[0].unwrap().pointer,
            Some([0.5, 0.5])
        );

        // Applying an edit to slot 0 (changing target to Remote 2) invalidates slot 0 immediately.
        cfg.slots[0].target.player = 2;
        cfg.slots[0].pointer.mode = DsuPointerMode::Touch;
        cfg.slots[0].pointer.touch_bounds = Some(bounds);
        manager.apply_in_memory(vec![cfg]).unwrap();
        let immediate = manager.sample();
        assert!(immediate.remotes[0].is_none());
        assert!(immediate.remotes[1].is_none());
        body[12..16].copy_from_slice(&2u32.to_le_bytes());
        let connected = server_packet(0x4444, alchemii_dsu::MSG_PAD_DATA, &body);
        server.send_to(&connected, from).unwrap();
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            if let Some(touch) = manager.sample().remotes[1] {
                assert!(touch.owns_pointer);
                assert_eq!(touch.pointer, Some([0.5, 0.5]));
                break;
            }
            assert!(
                Instant::now() < deadline,
                "DSU touch report was not sampled"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        body[1] = 0;
        body[11] = 0;
        body[12..16].copy_from_slice(&3u32.to_le_bytes());
        let disconnected = server_packet(0x4444, alchemii_dsu::MSG_PAD_DATA, &body);
        server.send_to(&disconnected, from).unwrap();
        let deadline = Instant::now() + Duration::from_millis(500);
        while manager.status()[0].slots[0].state != SlotConnectionState::Disconnected {
            assert!(Instant::now() < deadline, "DSU disconnect was not received");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(manager.sample().remotes[1].is_none());
        assert_eq!(
            manager.configured_remote_extensions()[1],
            Some(ExtensionKind::Nunchuk)
        );
    }

    pub(in crate::desktop) fn write_wii_fixture(root: &Path) {
        // A synthetic DOL configures a 16 x 4 VI framebuffer, then spins.
        let mut program = vec![0x3c60_cc00_u32]; // lis r3, 0xcc00
        for (offset, value) in [
            (0x1c, 0x0010_0000_u32),
            (0x24, 0x0010_0000),
            (0x48, 0x0101_0000),
            (0x04, 16),
            (0x0c, (2 << 16) | 2),
            (0x10, (2 << 16) | 2),
            (0x00, (((4 << 4) | 2) << 16) | 3),
        ] {
            program.extend([
                0x3c80_0000 | (value >> 16),    // lis r4, upper
                0x6084_0000 | (value & 0xffff), // ori r4, r4, lower
                0x9083_2000 | offset,           // stw r4, VI offset(r3)
            ]);
        }
        program.push(0x4800_0000); // b .
        let code: Vec<_> = program.into_iter().flat_map(u32::to_be_bytes).collect();
        let mut dol = vec![0; 0x100];
        let mut word = |offset: usize, value: u32| {
            dol[offset..offset + 4].copy_from_slice(&value.to_be_bytes())
        };
        word(0, 0x100);
        word(0x48, 0x8000_4000);
        word(0x90, code.len() as u32);
        word(0xe0, 0x8000_4000);
        dol.extend(code);

        let mut boot = [0; 0x440];
        boot[..6].copy_from_slice(b"PDSU01");
        for (offset, value) in [
            (0x18, 0x5d1c_9ea3_u32),
            (0x420, 0x3000 / 4),
            (0x424, 0x4000 / 4),
            (0x428, 3),
            (0x42c, 3),
        ] {
            boot[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        }
        let sys = root.join("sys");
        std::fs::create_dir_all(&sys).unwrap();
        std::fs::write(sys.join("boot.bin"), boot).unwrap();
        std::fs::write(sys.join("bi2.bin"), [0; 0x2000]).unwrap();
        std::fs::write(sys.join("apploader.img"), [0; 0x20]).unwrap();
        std::fs::write(sys.join("main.dol"), dol).unwrap();
        std::fs::write(sys.join("fst.bin"), [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]).unwrap();
    }

    #[test]
    fn scripted_exact_capture_ignores_saved_and_explicit_dsu_settings() {
        use crate::desktop::{DiscIdentity, executable_hash, run};
        use crate::{Config, INTERFACE_VERSION, Profile, RuntimeTable};
        use std::{ffi::OsString, process::Command};

        // Run with isolated per-user settings and no process-wide environment mutation.
        const TEST_ROOT: &str = "ALCHEMII_TEST_EXACT_DSU_ROOT";
        let Some(root) = std::env::var_os(TEST_ROOT).map(PathBuf::from) else {
            let scratch = Scratch::new("exact");
            let name = concat!(
                "desktop::dsu::tests::",
                "scripted_exact_capture_ignores_saved_and_explicit_dsu_settings"
            );
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", name])
                .env(TEST_ROOT, &scratch.0)
                .env("ALCHEMII_TEST_DIRECTORY", &scratch.0)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };
        let settings = super::super::paths::settings().unwrap();
        assert!(settings.starts_with(&root));
        let server = UdpSocket::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        let mut endpoint = DsuServerConfig {
            port: server.local_addr().unwrap().port(),
            ..Default::default()
        };
        endpoint.slots[0].enabled = true;
        let empty = json!({ STORAGE_KEY: [] });
        let populated = json!({ STORAGE_KEY: [endpoint] });
        let input = root.join("script.txt");
        std::fs::write(
            &input,
            "remote-extension 1 none\n\
             0 remote-motion-plus 1 on\n\
             1 remote 1 A 0.25 0.75 picture rates -32 -45 21\n\
             2 remote-extension 1 nunchuk\n",
        )
        .unwrap();
        let disc_path = root.join("disc");
        write_wii_fixture(&disc_path);
        let disc = super::super::Disc::open(&disc_path).unwrap();
        let identity = DiscIdentity {
            identifier: "PDSU01",
            number: 0,
            revision: 0,
            dol_hash: executable_hash(&disc),
        };
        static TABLE: RuntimeTable = RuntimeTable {
            version: INTERFACE_VERSION,
            regions: &[],
        };
        let capture = |saved: &Value, config: Option<&Value>| {
            std::fs::create_dir_all(settings.parent().unwrap()).unwrap();
            std::fs::write(&settings, serde_json::to_vec(saved).unwrap()).unwrap();
            let frames = root.join("frames.json");
            let recording = root.join("recording.txt");
            let mut options: Vec<OsString> = [
                "--frames".into(),
                "5".into(),
                "--max-cycles".into(),
                "1000000".into(),
                "--frame-hashes".into(),
                "--input".into(),
                input.clone().into(),
                "--record-input".into(),
                recording.clone().into(),
                "--result".into(),
                frames.clone().into(),
            ]
            .into();
            if let Some(config) = config {
                let explicit = root.join("explicit.json");
                std::fs::write(&explicit, serde_json::to_vec(config).unwrap()).unwrap();
                options.extend([OsString::from("--config"), explicit.into_os_string()]);
            }
            let config = Config {
                core_hz: 1_000_000,
                ..Config::new(Profile::Wii)
            };
            assert_eq!(
                run(&disc_path, &identity, &TABLE, config, options, false),
                Ok(0)
            );
            let recorded = std::fs::read_to_string(recording).unwrap();
            assert!(recorded.contains("remote-motion-plus 1 on"), "{recorded}");
            assert!(recorded.contains(" picture rates -32 -45 21"), "{recorded}");
            assert!(
                recorded.contains("2 remote-extension 1 nunchuk"),
                "{recorded}"
            );
            (std::fs::read(frames).unwrap(), recorded)
        };
        let baseline = capture(&empty, Some(&empty));
        assert_eq!(capture(&populated, None), baseline);
        assert_eq!(capture(&empty, Some(&populated)), baseline);
        assert_eq!(
            capture(&populated, Some(&json!({ STORAGE_KEY: "malformed" }))),
            baseline
        );
        assert_eq!(
            MANAGERS_CREATED.load(std::sync::atomic::Ordering::Relaxed),
            0,
            "Exact capture must never construct a live DSU manager",
        );
        assert_eq!(
            server.recv_from(&mut [0; 128]).unwrap_err().kind(),
            ErrorKind::WouldBlock
        );
    }
}
