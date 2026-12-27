//! The settings menu's DSU controller pages (spec 06c, docs/rune-gui-rust.md slice 5): the
//! servers in the per-user settings file's `dsu_servers`, each with four wire slots routed to
//! a Wii Remote or a GameCube port. Saving goes through `desktop::dsu`, which validates and
//! rejects conflicting rows; the platform's live status says which servers are sending.

use crate::host::dsu::{
    DsuExtension, DsuPointerMode, DsuServerConfig, DsuServerStatus, DsuSlotConfig, DsuTargetKind,
    SlotConnectionState, validate_for_apply,
};
use crate::settings::choice_row;
use alchemii_gui::display::Row;
use rune::Key;
use serde_json::{Value, json};

/// The saved DSU servers ([`crate::menu::Menu::settings`]).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DsuData {
    pub servers: Vec<DsuServerConfig>,
    /// Why saved rows are inactive (invalid, conflicting), as loaded.
    pub problems: Vec<String>,
    /// The configuration file sets the servers for this run, so edits here would not apply.
    pub overridden: bool,
}

/// A text field being typed into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Host,
    Port,
    /// The phone page's address, `host` or `host:port`.
    Phone,
}

/// Types `key` into a port number; false when typing ends (Return, Escape, Tab).
pub fn type_port(port: &mut u16, key: &Key) -> bool {
    match key {
        Key::Enter | Key::Escape | Key::Tab => return false,
        Key::Backspace => *port /= 10,
        Key::Text(text) => {
            for digit in text.chars().filter_map(|c| c.to_digit(10)) {
                if let Ok(next) = u16::try_from(u32::from(*port) * 10 + digit) {
                    *port = next;
                }
            }
        }
        _ => {}
    }
    true
}

/// Why `servers` can't be saved, if they can't.
pub fn error(servers: &[DsuServerConfig]) -> Option<String> {
    validate_for_apply(servers).err().map(|error| {
        let first = error.diagnostics.first().map(|row| row.message.clone());
        if error.conflicts.is_empty() {
            first.unwrap_or_else(|| error.to_string())
        } else {
            error.to_string()
        }
    })
}

/// Types `key` into `field`; false when typing ends (Return, Escape, Tab).
pub fn type_key(server: &mut DsuServerConfig, field: Field, key: &Key) -> bool {
    if field != Field::Host {
        return type_port(&mut server.port, key);
    }
    type_address(&mut server.host, key)
}

/// Types `key` into an address; false when typing ends (Return, Escape, Tab).
pub fn type_address(address: &mut String, key: &Key) -> bool {
    match key {
        Key::Enter | Key::Escape | Key::Tab => return false,
        Key::Backspace => {
            address.pop();
        }
        Key::Text(text) => {
            // Host names and addresses: letters, digits, dots, dashes, colons (IPv6).
            for c in text.chars() {
                if (c.is_ascii_alphanumeric() || ".-:_".contains(c)) && address.len() < 253 {
                    address.push(c);
                }
            }
        }
        _ => {}
    }
    true
}

/// One slot in a line: "Off", or where it goes.
pub fn summary(slot: &DsuSlotConfig) -> String {
    if !slot.enabled {
        return "Off".into();
    }
    if slot.auto {
        return format!("Phone · player {}", slot.target.player);
    }
    match slot.target.kind {
        DsuTargetKind::GameCube => format!("GameCube port {}", slot.target.player),
        DsuTargetKind::WiiRemote => {
            let extension = match slot.extension {
                DsuExtension::None => "",
                DsuExtension::Nunchuk => " + Nunchuk",
                DsuExtension::Classic => " + Classic",
            };
            format!("Wii Remote {}{extension}", slot.target.player)
        }
    }
}

/// A server's state in a word or two.
pub fn status_line(status: Option<&DsuServerStatus>) -> String {
    let Some(status) = status else {
        return "Not checked".into();
    };
    if let Some(error) = &status.error {
        return error.clone();
    }
    let receiving = status
        .slots
        .iter()
        .filter(|slot| slot.state == SlotConnectionState::Receiving)
        .count();
    match receiving {
        0 if status.receiving => "Connected".into(),
        0 => "Waiting".into(),
        1 => "1 controller".into(),
        n => format!("{n} controllers"),
    }
}

/// The phone's choice of controller: a Wii Remote and a GameCube controller.
const BOTH: &str = "both";

/// A slot page's rows; a GameCube port has no extension, motion or pointer.
pub fn slot_rows(saved: Option<&DsuSlotConfig>, slot: &DsuSlotConfig, locked: bool) -> Vec<Row> {
    let before = |f: &dyn Fn(&DsuSlotConfig) -> Value| saved.map_or(Value::Null, f);
    let on_off = || {
        vec![
            (json!(false), "Off".to_owned()),
            (json!(true), "On".to_owned()),
        ]
    };
    let mut rows = vec![choice_row(
        "dsu_enabled",
        "Slot",
        on_off(),
        json!(slot.enabled),
        before(&|s| json!(s.enabled)),
    )];
    if slot.enabled {
        // A phone plays both; choosing one makes it an ordinary slot.
        let kind = |slot: &DsuSlotConfig| match slot.auto {
            true => json!(BOTH),
            false => json!(slot.target.kind),
        };
        let mut kinds = vec![
            (json!(DsuTargetKind::WiiRemote), "Wii Remote".into()),
            (json!(DsuTargetKind::GameCube), "GameCube".into()),
        ];
        if slot.auto {
            kinds.insert(0, (json!(BOTH), "Both".into()));
        }
        rows.push(choice_row(
            "dsu_kind",
            "Controller",
            kinds,
            kind(slot),
            before(&kind),
        ));
        rows.push(choice_row(
            "dsu_player",
            if slot.target.kind == DsuTargetKind::GameCube {
                "Port"
            } else {
                "Player"
            },
            (1..=4u8).map(|n| (json!(n), n.to_string())).collect(),
            json!(slot.target.player),
            before(&|s| json!(s.target.player)),
        ));
        if slot.target.kind == DsuTargetKind::WiiRemote {
            // A phone's extension is its Remote's, on the Controllers screen.
            if !slot.auto {
                rows.push(choice_row(
                    "dsu_extension",
                    "Extension",
                    [
                        (DsuExtension::None, "None"),
                        (DsuExtension::Nunchuk, "Nunchuk"),
                        (DsuExtension::Classic, "Classic"),
                    ]
                    .into_iter()
                    .map(|(e, name)| (json!(e), name.to_owned()))
                    .collect(),
                    json!(slot.extension),
                    before(&|s| json!(s.extension)),
                ));
            }
            rows.push(choice_row(
                "dsu_motion",
                "Motion",
                on_off(),
                json!(slot.motion.enabled),
                before(&|s| json!(s.motion.enabled)),
            ));
            rows.push(choice_row(
                "dsu_pointer",
                "Pointer",
                [
                    (DsuPointerMode::Off, "Off"),
                    (DsuPointerMode::Gyro, "Gyro"),
                    (DsuPointerMode::Touch, "Touch pad"),
                ]
                .into_iter()
                .map(|(m, name)| (json!(m), name.to_owned()))
                .collect(),
                json!(slot.pointer.mode),
                before(&|s| json!(s.pointer.mode)),
            ));
        }
    }
    for row in &mut rows {
        row.locked = locked;
    }
    rows
}

/// Applies one slot row's choice.
pub fn set_slot(slot: &mut DsuSlotConfig, key: &str, value: Value) {
    match key {
        "dsu_enabled" => slot.enabled = value.as_bool().unwrap_or(false),
        "dsu_kind" => {
            if let Ok(kind) = serde_json::from_value(value) {
                slot.target.kind = kind;
                slot.auto = false;
            }
        }
        "dsu_player" => {
            if let Some(player) = value.as_u64().and_then(|n| u8::try_from(n).ok()) {
                slot.target.player = player;
            }
        }
        "dsu_extension" => {
            if let Ok(extension) = serde_json::from_value(value) {
                slot.extension = extension;
            }
        }
        "dsu_motion" => slot.motion.enabled = value.as_bool().unwrap_or(true),
        "dsu_pointer" => {
            if let Ok(mode) = serde_json::from_value(value) {
                slot.pointer.mode = mode;
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typing_keeps_hosts_and_ports_well_formed() {
        let mut server = DsuServerConfig {
            host: String::new(),
            port: 0,
            ..DsuServerConfig::default()
        };
        for key in ["192.168.1.2", " x/"] {
            type_key(&mut server, Field::Host, &Key::Text(key.into()));
        }
        assert_eq!(server.host, "192.168.1.2x");
        type_key(&mut server, Field::Host, &Key::Backspace);
        type_key(&mut server, Field::Port, &Key::Text("2676".into()));
        type_key(&mut server, Field::Port, &Key::Text("0".into()));
        type_key(&mut server, Field::Port, &Key::Text("9".into()));
        assert_eq!((server.host.as_str(), server.port), ("192.168.1.2", 26760));
        assert!(!type_key(&mut server, Field::Port, &Key::Enter));
    }

    #[test]
    fn gamecube_slots_offer_no_remote_rows() {
        let mut slot = DsuSlotConfig::for_wire_slot(1);
        assert_eq!(slot_rows(None, &slot, false).len(), 1);
        set_slot(&mut slot, "dsu_enabled", json!(true));
        assert_eq!(slot_rows(None, &slot, false).len(), 6);
        set_slot(&mut slot, "dsu_kind", json!(DsuTargetKind::GameCube));
        let keys: Vec<_> = slot_rows(None, &slot, false)
            .iter()
            .map(|row| row.key)
            .collect();
        assert_eq!(keys, ["dsu_enabled", "dsu_kind", "dsu_player"]);
        assert_eq!(summary(&slot), "GameCube port 2");
    }
}
