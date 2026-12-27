//! DSU server configuration, validation, conflict detection, and local-network checks (spec 06c §1, §3).

use crate::protocol::DEFAULT_PORT;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};

pub const MAX_SERVERS: usize = 4;
pub const SLOTS_PER_SERVER: usize = 4;
pub const STORAGE_KEY: &str = "dsu_servers";

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum DsuTargetKind {
    GameCube,
    #[default]
    WiiRemote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct DsuTarget {
    pub kind: DsuTargetKind,
    /// Player number (1..=4).
    pub player: u8,
}

impl Default for DsuTarget {
    fn default() -> Self {
        Self {
            kind: DsuTargetKind::WiiRemote,
            player: 1,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DsuExtension {
    #[default]
    None,
    Nunchuk,
    Classic,
}

/// How the phone or controller is held (spec 06c §4).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DsuPose {
    /// Its far edge toward the screen, like an upright Remote.
    #[default]
    Pointing,
    /// Like a Remote held sideways, the D-pad under the left thumb.
    Sideways,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DsuMotionConfig {
    pub enabled: bool,
    /// Flat-pose calibration sign: `+1` or `-1` (spec 06c §4).
    pub calibration_sign: i8,
    /// Negates Remote X and Y for senders using the opposite landscape orientation.
    pub other_landscape_side: bool,
    /// How it is held. Rows saved before this existed have none: they keep the sideways
    /// motion without the turned D-pad.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pose: Option<DsuPose>,
}

impl Default for DsuMotionConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            calibration_sign: 1,
            other_landscape_side: false,
            pose: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DsuPointerMode {
    #[default]
    Off,
    Gyro,
    Touch,
}

/// Calibrated touch pad bounds determined from two opposite corners (spec 06c §4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TouchBounds {
    pub min_x: u16,
    pub min_y: u16,
    pub max_x: u16,
    pub max_y: u16,
}

impl TouchBounds {
    pub fn from_corners(a: [u16; 2], b: [u16; 2]) -> Result<Self, &'static str> {
        let min_x = a[0].min(b[0]);
        let max_x = a[0].max(b[0]);
        let min_y = a[1].min(b[1]);
        let max_y = a[1].max(b[1]);
        if min_x == max_x || min_y == max_y {
            return Err("touch corner calibration requires non-zero X and Y spans");
        }
        Ok(Self {
            min_x,
            min_y,
            max_x,
            max_y,
        })
    }

    pub fn is_valid(self) -> bool {
        self.min_x < self.max_x && self.min_y < self.max_y
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DsuPointerConfig {
    pub mode: DsuPointerMode,
    /// Aim sensitivity from 0.5 to 2.0 (default 1.0).
    pub sensitivity: f32,
    pub invert_x: bool,
    pub invert_y: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub touch_bounds: Option<TouchBounds>,
}

impl Default for DsuPointerConfig {
    fn default() -> Self {
        Self {
            mode: DsuPointerMode::Off,
            sensitivity: 1.0,
            invert_x: false,
            invert_y: false,
            touch_bounds: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DsuSlotConfig {
    pub enabled: bool,
    pub target: DsuTarget,
    pub extension: DsuExtension,
    pub motion: DsuMotionConfig,
    pub pointer: DsuPointerConfig,
    /// A connected phone: it plays Remote n in Wii games and GameCube port n in GameCube
    /// games, and its extension follows the port (spec 06d §3). `target` and `extension` then
    /// hold what a game built before this existed uses instead.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub auto: bool,
    /// Its A and B (and X and Y) are the other way round from what [`Self::a_at_bottom`]
    /// takes for granted.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub swap_ab: bool,
}

impl Default for DsuSlotConfig {
    fn default() -> Self {
        Self::for_wire_slot(0)
    }
}

impl DsuSlotConfig {
    pub fn for_wire_slot(wire_slot: u8) -> Self {
        Self {
            enabled: false,
            target: DsuTarget {
                kind: DsuTargetKind::WiiRemote,
                player: wire_slot.min(3) + 1,
            },
            extension: DsuExtension::None,
            motion: DsuMotionConfig::default(),
            pointer: DsuPointerConfig::default(),
            auto: false,
            swap_ab: false,
        }
    }

    /// Whether its bottom face button is A and its right one B, as phone apps print them;
    /// otherwise the right one is A (spec 06c §4).
    pub fn a_at_bottom(&self) -> bool {
        self.auto != self.swap_ab
    }

    /// Every destination this row plays.
    pub fn targets(&self) -> impl Iterator<Item = DsuTarget> + use<> {
        let DsuTarget { kind, player } = self.target;
        let both = self.auto;
        [DsuTargetKind::GameCube, DsuTargetKind::WiiRemote]
            .into_iter()
            .filter(move |&each| both || each == kind)
            .map(move |kind| DsuTarget { kind, player })
    }
}

/// Marks a server added by "Connect a phone".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DsuPhone {
    /// The live slot's MAC bytes, all zero when it reports none. A phone whose address
    /// changed is recognised by them.
    pub mac: [u8; 6],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DsuServerConfig {
    pub host: String,
    pub port: u16,
    pub slots: [DsuSlotConfig; SLOTS_PER_SERVER],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<DsuPhone>,
}

impl Default for DsuServerConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: DEFAULT_PORT,
            slots: std::array::from_fn(|slot| DsuSlotConfig::for_wire_slot(slot as u8)),
            phone: None,
        }
    }
}

/// Identifies one row in the server/slot configuration table (0-based indices).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct SlotRef {
    pub server: usize,
    pub slot: usize,
}

/// Two or more enabled rows assigned to the same destination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    pub target: DsuTarget,
    pub rows: Vec<SlotRef>,
}

/// Diagnostic attached to an inactive server or slot row loaded from disk.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowDiagnostic {
    pub server: usize,
    /// `None` for a server-level error (host/port/excess server), `Some(0..4)` for a slot row.
    pub slot: Option<usize>,
    pub message: String,
}

/// Error returned when interactive Apply rejects an invalid or conflicting configuration.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplyError {
    pub diagnostics: Vec<RowDiagnostic>,
    pub conflicts: Vec<Conflict>,
}

impl ApplyError {
    pub fn is_empty(&self) -> bool {
        self.diagnostics.is_empty() && self.conflicts.is_empty()
    }
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if !self.conflicts.is_empty() {
            for (index, conflict) in self.conflicts.iter().enumerate() {
                if index != 0 {
                    write!(f, "; ")?;
                }
                let kind = match conflict.target.kind {
                    DsuTargetKind::GameCube => "GameCube port",
                    DsuTargetKind::WiiRemote => "Wii Remote",
                };
                write!(
                    f,
                    "multiple enabled DSU slots target {kind} {}",
                    conflict.target.player
                )?;
                for (index, row) in conflict.rows.iter().enumerate() {
                    let separator = if index == 0 { ": " } else { ", " };
                    write!(
                        f,
                        "{separator}server {} slot {}",
                        row.server + 1,
                        row.slot + 1
                    )?;
                }
            }
            Ok(())
        } else if let Some(diag) = self.diagnostics.first() {
            write!(f, "{}", diag.message)
        } else {
            write!(f, "invalid DSU configuration")
        }
    }
}

impl std::error::Error for ApplyError {}

/// Result of validating a saved configuration (spec 06c §1).
/// Invalid endpoints/slots and all rows participating in a conflict stay inactive with
/// diagnostics; valid non-conflicting rows remain active.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ValidatedConfig {
    pub servers: Vec<DsuServerConfig>,
    /// Per server (up to `MAX_SERVERS`), which wire slots are valid and active.
    pub active_slots: Vec<[bool; SLOTS_PER_SERVER]>,
    pub diagnostics: Vec<RowDiagnostic>,
    pub conflicts: Vec<Conflict>,
}

fn validate_endpoint(server: &DsuServerConfig) -> Option<String> {
    let host = server.host.trim();
    if host.is_empty() {
        return Some("server host must not be empty".into());
    }
    if host
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Some(format!("invalid server host {host:?}"));
    }
    if server.port == 0 {
        return Some("server port must be between 1 and 65535".into());
    }
    None
}

fn validate_slot(slot: &DsuSlotConfig) -> Option<String> {
    if !(1..=4).contains(&slot.target.player) {
        return Some(format!(
            "player number must be between 1 and 4 (got {})",
            slot.target.player
        ));
    }
    if !matches!(slot.motion.calibration_sign, -1 | 1) {
        return Some(format!(
            "motion calibration sign must be 1 or -1 (got {})",
            slot.motion.calibration_sign
        ));
    }
    if !slot.pointer.sensitivity.is_finite() || !(0.5..=2.0).contains(&slot.pointer.sensitivity) {
        return Some(format!(
            "pointer sensitivity must be between 0.5 and 2.0 (got {})",
            slot.pointer.sensitivity
        ));
    }
    if let Some(bounds) = slot.pointer.touch_bounds
        && !bounds.is_valid()
    {
        return Some("touch bounds must have non-zero X and Y spans".into());
    }
    None
}

/// Validates a saved server list leniently: invalid endpoints, invalid slots, and ALL rows
/// sharing a conflicted destination stay inactive and produce diagnostics (spec 06c §1).
pub fn validate_saved(servers: Vec<DsuServerConfig>) -> ValidatedConfig {
    let mut active_slots = vec![[false; SLOTS_PER_SERVER]; servers.len()];
    let mut diagnostics = Vec::new();
    let mut by_target: BTreeMap<DsuTarget, Vec<SlotRef>> = BTreeMap::new();

    for (server_idx, server) in servers.iter().enumerate() {
        if server_idx >= MAX_SERVERS {
            diagnostics.push(RowDiagnostic {
                server: server_idx,
                slot: None,
                message: format!("at most {MAX_SERVERS} DSU servers are supported"),
            });
            continue;
        }
        let endpoint_err = validate_endpoint(server);
        if let Some(message) = &endpoint_err {
            diagnostics.push(RowDiagnostic {
                server: server_idx,
                slot: None,
                message: message.clone(),
            });
        }
        for (slot_idx, slot) in server.slots.iter().enumerate() {
            if let Some(message) = validate_slot(slot) {
                diagnostics.push(RowDiagnostic {
                    server: server_idx,
                    slot: Some(slot_idx),
                    message,
                });
                continue;
            }
            if endpoint_err.is_none() && slot.enabled {
                active_slots[server_idx][slot_idx] = true;
                for target in slot.targets() {
                    by_target.entry(target).or_default().push(SlotRef {
                        server: server_idx,
                        slot: slot_idx,
                    });
                }
            }
        }
    }

    let mut conflicts = Vec::new();
    for (target, rows) in by_target {
        if rows.len() > 1 {
            let kind = match target.kind {
                DsuTargetKind::GameCube => "GameCube port",
                DsuTargetKind::WiiRemote => "Wii Remote",
            };
            for row in &rows {
                active_slots[row.server][row.slot] = false;
                diagnostics.push(RowDiagnostic {
                    server: row.server,
                    slot: Some(row.slot),
                    message: format!(
                        "conflicts with another enabled DSU slot on {kind} {}",
                        target.player
                    ),
                });
            }
            conflicts.push(Conflict { target, rows });
        }
    }

    ValidatedConfig {
        servers,
        active_slots,
        diagnostics,
        conflicts,
    }
}

/// Validates a configuration for interactive Apply (spec 06c §1).
/// Rejects excess servers, invalid endpoints/slots, and any destination conflict.
pub fn validate_for_apply(servers: &[DsuServerConfig]) -> Result<(), ApplyError> {
    let validated = validate_saved(servers.to_vec());
    let err = ApplyError {
        diagnostics: validated.diagnostics,
        conflicts: validated.conflicts,
    };
    if err.is_empty() { Ok(()) } else { Err(err) }
}

/// Parses `host[:port]` (supporting IPv4, `[IPv6]:port`, bare IPv6, or hostname[:port]).
/// Omitted port defaults to `26760`. Port 0 and malformed strings are rejected.
pub fn parse_host_port(text: &str) -> Result<(String, u16), &'static str> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("enter a DSU server address, like 127.0.0.1:26760");
    }
    if trimmed
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err("DSU server address contains invalid whitespace or control characters");
    }
    if let Ok(addr) = trimmed.parse::<SocketAddr>() {
        if addr.port() == 0 {
            return Err("DSU server port must be between 1 and 65535");
        }
        return Ok((addr.ip().to_string(), addr.port()));
    }
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Ok((ip.to_string(), DEFAULT_PORT));
    }
    if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((host, after)) = rest.split_once(']') else {
            return Err("unclosed IPv6 bracket in DSU server address");
        };
        if host.is_empty() || host.parse::<IpAddr>().is_err() {
            return Err("invalid IPv6 address");
        }
        let port = if after.is_empty() {
            DEFAULT_PORT
        } else if let Some(port_str) = after.strip_prefix(':') {
            port_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p != 0)
                .ok_or("DSU server port must be between 1 and 65535")?
        } else {
            return Err("invalid characters after IPv6 address");
        };
        return Ok((host.to_string(), port));
    }
    let (host, port) = match trimmed.rsplit_once(':') {
        Some((host, port_str)) if !host.contains(':') => {
            let port = port_str
                .parse::<u16>()
                .ok()
                .filter(|&p| p != 0)
                .ok_or("DSU server port must be between 1 and 65535")?;
            (host, port)
        }
        Some(_) => return Err("wrap IPv6 addresses with a port in brackets, like [::1]:26760"),
        None => (trimmed, DEFAULT_PORT),
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        return Err("enter a valid host name or IP address, like 192.168.1.20:26760");
    }
    Ok((host.to_string(), port))
}

/// Whether `ip` is loopback or on the local network (private, link-local, CGNAT, or IPv6 ULA).
/// Matches Alchemii's local-network check in spec 06b §5.3 and spec 06c §3.
pub fn is_local_or_loopback(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || (a == 100 && (64..128).contains(&b))
        }
        IpAddr::V6(ip) => {
            if ip.is_loopback() {
                return true;
            }
            if let Some(v4) = ip.to_ipv4_mapped() {
                return is_local_or_loopback(IpAddr::V4(v4));
            }
            let first = ip.segments()[0];
            first & 0xFE00 == 0xFC00 || first & 0xFFC0 == 0xFE80
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_port_parsing_and_local_network_checks() {
        assert_eq!(
            parse_host_port("192.168.1.20").unwrap(),
            ("192.168.1.20".into(), 26760)
        );
        assert_eq!(
            parse_host_port("127.0.0.1:26761").unwrap(),
            ("127.0.0.1".into(), 26761)
        );
        assert_eq!(
            parse_host_port("[::1]:26762").unwrap(),
            ("::1".into(), 26762)
        );
        assert_eq!(parse_host_port("[::1]").unwrap(), ("::1".into(), 26760));
        assert_eq!(parse_host_port("::1").unwrap(), ("::1".into(), 26760));
        assert_eq!(
            parse_host_port("phone.local:26765").unwrap(),
            ("phone.local".into(), 26765)
        );
        assert!(parse_host_port("").is_err());
        assert!(parse_host_port("127.0.0.1:0").is_err());
        assert!(parse_host_port(":26760").is_err());
        assert!(parse_host_port("bad host").is_err());

        assert!(is_local_or_loopback("127.0.0.1".parse().unwrap()));
        assert!(is_local_or_loopback("::1".parse().unwrap()));
        assert!(is_local_or_loopback("192.168.1.20".parse().unwrap()));
        assert!(is_local_or_loopback("10.0.0.5".parse().unwrap()));
        assert!(is_local_or_loopback("169.254.1.2".parse().unwrap()));
        assert!(is_local_or_loopback("100.64.1.2".parse().unwrap()));
        assert!(is_local_or_loopback("fd00::1".parse().unwrap()));
        assert!(is_local_or_loopback("fe80::1".parse().unwrap()));
        assert!(!is_local_or_loopback("8.8.8.8".parse().unwrap()));
        assert!(!is_local_or_loopback("0.0.0.0".parse().unwrap()));
        assert!(!is_local_or_loopback(
            "2001:4860:4860::8888".parse().unwrap()
        ));
    }

    #[test]
    fn conflicts_deactivate_all_conflicting_rows_and_reject_apply() {
        let mut s1 = DsuServerConfig::default();
        s1.slots[0].enabled = true;
        s1.slots[0].target = DsuTarget {
            kind: DsuTargetKind::WiiRemote,
            player: 1,
        };
        s1.slots[1].enabled = true;
        s1.slots[1].target = DsuTarget {
            kind: DsuTargetKind::GameCube,
            player: 1,
        };

        let mut s2 = DsuServerConfig {
            host: "127.0.0.1".into(),
            port: 26761,
            ..DsuServerConfig::default()
        };
        s2.slots[0].enabled = true;
        s2.slots[0].target = DsuTarget {
            kind: DsuTargetKind::WiiRemote,
            player: 1,
        };

        let saved = validate_saved(vec![s1.clone(), s2.clone()]);
        assert_eq!(saved.conflicts.len(), 1);
        assert_eq!(
            saved.conflicts[0].rows,
            vec![
                SlotRef { server: 0, slot: 0 },
                SlotRef { server: 1, slot: 0 }
            ]
        );
        // Both conflicting rows are inactive; non-conflicting GC slot 1 stays active.
        assert!(!saved.active_slots[0][0]);
        assert!(!saved.active_slots[1][0]);
        assert!(saved.active_slots[0][1]);

        let err = validate_for_apply(&[s1, s2]).unwrap_err();
        assert_eq!(err.conflicts.len(), 1);
        assert_eq!(err.conflicts[0].rows.len(), 2);
    }

    #[test]
    fn a_phone_claims_both_consoles_and_old_rows_read_unchanged() {
        let mut server = DsuServerConfig::default();
        server.slots[0].enabled = true;
        server.slots[0].auto = true;
        server.slots[1].enabled = true;
        server.slots[1].target = DsuTarget {
            kind: DsuTargetKind::GameCube,
            player: 1,
        };
        let err = validate_for_apply(std::slice::from_ref(&server)).unwrap_err();
        assert_eq!(err.conflicts.len(), 1);
        assert_eq!(err.conflicts[0].target.kind, DsuTargetKind::GameCube);
        server.slots[1].target.player = 2;
        assert!(validate_for_apply(&[server]).is_ok());

        // A row nobody connected through the phone page writes none of the new keys.
        let text = serde_json::to_string(&DsuServerConfig::default()).unwrap();
        for key in ["auto", "pose", "phone"] {
            assert!(!text.contains(&format!("\"{key}\"")), "{key}");
        }
    }

    #[test]
    fn touch_bounds_reject_zero_spans() {
        assert!(TouchBounds::from_corners([10, 20], [10, 100]).is_err());
        assert!(TouchBounds::from_corners([10, 20], [100, 20]).is_err());
        let bounds = TouchBounds::from_corners([200, 100], [50, 20]).unwrap();
        assert_eq!(
            bounds,
            TouchBounds {
                min_x: 50,
                min_y: 20,
                max_x: 200,
                max_y: 100
            }
        );
    }
}
