//! The Controllers screen's model (spec 06d §5): what each port card says, the sources a
//! port's picker lists, and keeping the DSU rows in step when a port picks a DSU slot. The
//! drawing is in `settings.rs`; the shared assignment model and resolver are
//! `alchemii_gui::ports`.

use crate::host::dsu::{
    Battery, DsuExtension, DsuServerConfig, DsuServerStatus, DsuTargetKind, SlotConnectionState,
};
use alchemii_gui::controls::Controls;
use alchemii_gui::ports::{
    self as model, DsuRoute, Extension, Feed, Gamepad, Kind, Live, Port, Resolved, Source,
};

/// The sources the platform sees right now ([`crate::menu::Menu::sources`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sources {
    /// Game controllers by position (SDL on the desktop, the Gamepad API in the browser).
    pub gamepads: Vec<Option<Gamepad>>,
    pub keyboard: bool,
    /// Real Wii Remotes by driver slot, when the platform knows (a game has them).
    pub real_remotes: [bool; 4],
    /// The platform drives real Remotes at all.
    pub real_remote_support: bool,
    /// Phone remote pages by player; the browser only.
    pub phones: Option<[bool; 4]>,
    /// What the running game's Remotes have plugged in, where the platform knows.
    pub extensions: [Option<&'static str>; 4],
    /// Remotes whose MotionPlus was enabled explicitly for this run.
    pub motion_plus_override: [bool; 4],
}

/// What the cards and the picker show about a source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub source: Source,
    /// A short tag drawn as the source's icon: AUTO, OFF, PAD, KEYS, DSU, WII, PHONE.
    pub tag: &'static str,
    pub name: String,
    /// Connected, Waiting, Not connected, Connects in game…
    pub status: String,
    pub connected: bool,
}

/// The routes the edited DSU rows set up, live where the status says a slot is receiving.
pub fn routes(servers: &[DsuServerConfig], status: &[DsuServerStatus]) -> Vec<DsuRoute> {
    let mut routes = Vec::new();
    for (server, config) in servers.iter().enumerate() {
        for (slot, row) in config.slots.iter().enumerate() {
            let index = usize::from(row.target.player.wrapping_sub(1));
            let target = (row.enabled && index < 4).then(|| match row.target.kind {
                DsuTargetKind::WiiRemote => Port::remote(index),
                DsuTargetKind::GameCube => Port::gamecube(index),
            });
            routes.push(DsuRoute {
                server: server as u8,
                slot: slot as u8,
                target,
                both: row.auto,
                live: slot_state(status, server, slot) == SlotConnectionState::Receiving,
            });
        }
    }
    routes
}

fn slot_state(status: &[DsuServerStatus], server: usize, slot: usize) -> SlotConnectionState {
    status
        .get(server)
        .and_then(|status| status.slots.get(slot))
        .map_or(SlotConnectionState::Disabled, |slot| slot.state)
}

fn slot_battery(status: &[DsuServerStatus], server: usize, slot: usize) -> Option<&'static str> {
    let battery = status.get(server)?.slots.get(slot)?.battery;
    match battery {
        Battery::Charging => Some("Charging"),
        Battery::Charged | Battery::Full => Some("Battery full"),
        Battery::High | Battery::Medium => Some("Battery OK"),
        Battery::Low | Battery::NearlyEmpty => Some("Battery low"),
        _ => None,
    }
}

/// What resolves now from the edited settings.
pub fn resolve(
    controls: &Controls,
    sources: &Sources,
    servers: &[DsuServerConfig],
    status: &[DsuServerStatus],
) -> Resolved {
    let live = Live {
        gamepads: sources.gamepads.clone(),
        keyboard: sources.keyboard,
        real_remotes: sources.real_remotes,
        phones: sources.phones.unwrap_or_default(),
        dsu: routes(servers, status),
    };
    model::resolve(&controls.ports, &live)
}

/// How `source` is described to the player.
pub fn describe(
    source: &Source,
    sources: &Sources,
    controls: &Controls,
    servers: &[DsuServerConfig],
    status: &[DsuServerStatus],
) -> Choice {
    let live = Live {
        gamepads: sources.gamepads.clone(),
        ..Live::default()
    };
    let (tag, name, status, connected) = match source {
        Source::Auto => (
            "AUTO",
            "Automatic".to_owned(),
            "The next connected controller".to_owned(),
            true,
        ),
        Source::Off => ("OFF", "Nobody".to_owned(), "Not used".to_owned(), false),
        Source::Keyboard => (
            "KEYS",
            "Keyboard and mouse".to_owned(),
            if sources.keyboard {
                "Ready".to_owned()
            } else {
                "No keyboard here".to_owned()
            },
            sources.keyboard,
        ),
        Source::Gamepad { name, nth } => {
            let found = live.find_gamepad(name, *nth);
            let motion = found
                .and_then(|position| sources.gamepads[position].as_ref())
                .is_some_and(|pad| pad.motion);
            let shown = if *nth > 0 {
                format!("{name} ({})", nth + 1)
            } else {
                name.clone()
            };
            let status = match (found, motion) {
                (Some(_), true) => "Connected · motion".to_owned(),
                (Some(_), false) => "Connected".to_owned(),
                (None, _) => "Not connected".to_owned(),
            };
            ("PAD", shown, status, found.is_some())
        }
        Source::Dsu { server, slot } => {
            let (server, slot) = (usize::from(*server), usize::from(*slot));
            let address = servers.get(server).map_or_else(
                || format!("server {}", server + 1),
                |config| match config.port {
                    crate::host::dsu::DEFAULT_PORT => config.host.clone(),
                    port => format!("{}:{port}", config.host),
                },
            );
            let state = slot_state(status, server, slot);
            let mut text = match state {
                SlotConnectionState::Receiving => "Receiving · motion".to_owned(),
                SlotConnectionState::Waiting => "Waiting for the server".to_owned(),
                SlotConnectionState::Disconnected => "Disconnected".to_owned(),
                SlotConnectionState::Disabled if servers.get(server).is_none() => {
                    "Server removed".to_owned()
                }
                SlotConnectionState::Disabled => "Checks when saved".to_owned(),
            };
            if let Some(battery) = slot_battery(status, server, slot) {
                text = format!("{text} · {battery}");
            }
            let receiving = state == SlotConnectionState::Receiving;
            if servers
                .get(server)
                .is_some_and(|server| server.phone.is_some())
            {
                let text = match state {
                    SlotConnectionState::Receiving => text.replacen("Receiving", "Connected", 1),
                    SlotConnectionState::Waiting => "Not connected".to_owned(),
                    _ => text,
                };
                ("PHONE", format!("Phone · {address}"), text, receiving)
            } else {
                let name = format!("DSU {address} · slot {}", slot + 1);
                ("DSU", name, text, receiving)
            }
        }
        Source::RealRemote(n) => {
            let on = sources.real_remotes[usize::from(*n)];
            let status = if on {
                "Connected · motion".to_owned()
            } else if !controls.real_remotes {
                "Turn on Real Wii Remotes".to_owned()
            } else {
                "Connects when a game starts".to_owned()
            };
            ("WII", format!("Real Wii Remote {}", n + 1), status, on)
        }
        Source::Phone(n) => {
            let on = sources.phones.is_some_and(|phones| phones[usize::from(*n)]);
            (
                "PHONE",
                format!("Phone remote {}", n + 1),
                if on { "Connected" } else { "Not connected" }.to_owned(),
                on,
            )
        }
    };
    Choice {
        source: source.clone(),
        tag,
        name,
        status,
        connected,
    }
}

/// A source's name cut to what a card has room for (the picker shows it whole).
fn short(name: &str) -> String {
    for tail in [" Wireless Controller", " Controller"] {
        if let Some(head) = name.strip_suffix(tail)
            && !head.is_empty()
        {
            return head.to_owned();
        }
    }
    if let Some(rest) = name.strip_prefix("DSU ")
        && let Some((_, slot)) = rest.rsplit_once(" · ")
    {
        return format!("DSU {slot}");
    }
    if name.starts_with("Phone · ") {
        return "Phone".into();
    }
    if let Some(n) = name.strip_prefix("Real Wii Remote ") {
        return format!("Wii Remote {n}");
    }
    if name == "Keyboard and mouse" {
        return "Keyboard".into();
    }
    name.to_owned()
}

/// A status's first part, for a card's one line.
fn brief(status: &str) -> String {
    status.split(" · ").next().unwrap_or(status).to_owned()
}

/// A port card's lines: the chosen source (Auto names what it found), its live state and,
/// for a Remote, the extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub title: String,
    pub tag: &'static str,
    pub source: String,
    pub status: String,
    pub connected: bool,
    pub extension: Option<String>,
    pub motion_plus: bool,
    /// What the controller says about its battery, when it does.
    pub battery: Option<String>,
}

pub fn card(
    port: Port,
    controls: &Controls,
    sources: &Sources,
    servers: &[DsuServerConfig],
    status: &[DsuServerStatus],
    resolved: &Resolved,
) -> Card {
    let chosen = controls.ports.source(port);
    let feed = resolved.port(port);
    let describe = |source: &Source| describe(source, sources, controls, servers, status);
    let slot = match (chosen, &feed.main) {
        (Source::Auto, Some(Feed::Dsu { server, slot, .. })) => {
            Some((usize::from(*server), usize::from(*slot)))
        }
        (chosen, _) => dsu_row(chosen),
    };
    let battery = slot
        .and_then(|(server, slot)| slot_battery(status, server, slot))
        .map(str::to_owned);
    let (tag, source, status_line, connected) = match chosen {
        Source::Auto => {
            // Name what Auto found.
            let found = match feed.main {
                Some(Feed::Gamepad(position)) => sources.gamepad_source(position),
                Some(Feed::Dsu { server, slot, .. }) => Some(Source::Dsu { server, slot }),
                Some(Feed::RealRemote(n)) => Some(Source::RealRemote(n as u8)),
                None if feed.phone.is_some() => feed.phone.map(|n| Source::Phone(n as u8)),
                None if feed.keyboard => Some(Source::Keyboard),
                None => None,
            };
            match found {
                Some(found) => {
                    let found = describe(&found);
                    let extra = if feed.keyboard && found.source != Source::Keyboard {
                        " + keys"
                    } else {
                        ""
                    };
                    (
                        found.tag,
                        format!("Auto · {}", short(&found.name)),
                        format!("{}{extra}", brief(&found.status)),
                        true,
                    )
                }
                None => ("AUTO", "Auto".to_owned(), "No controller".to_owned(), false),
            }
        }
        chosen => {
            let choice = describe(chosen);
            (
                choice.tag,
                short(&choice.name),
                brief(&choice.status),
                choice.connected,
            )
        }
    };
    let own =
        can_use_own_accessory(port, sources, resolved) && controls.ports.own_accessory[port.index];
    let extension = (port.kind == Kind::Remote).then(|| {
        if own {
            return "Own accessories".to_owned();
        }
        match extension_label(port, controls, servers).as_str() {
            // A running game says what it came to.
            "Automatic" => sources.extensions[port.index]
                .unwrap_or("Auto extension")
                .to_owned(),
            other => other.to_owned(),
        }
    });
    Card {
        title: port.name(),
        tag,
        source,
        status: status_line,
        connected,
        extension,
        motion_plus: !cfg!(target_family = "wasm")
            && port.kind == Kind::Remote
            && !own
            && (controls.ports.motion_plus[port.index] || sources.motion_plus_override[port.index]),
        battery,
    }
}

impl Card {
    /// The full accessory line on a Remote card. Keep the extension itself for the icon.
    pub(crate) fn accessories(&self) -> Option<String> {
        let extension = self.extension.as_deref()?;
        Some(match extension {
            _ if !self.motion_plus => extension.to_owned(),
            "No extension" => "MotionPlus".to_owned(),
            "Auto extension" => "MotionPlus + Auto".to_owned(),
            "Classic Controller" => "MotionPlus + Classic".to_owned(),
            other => format!("MotionPlus + {other}"),
        })
    }
}

impl Sources {
    /// The saved source naming the controller at `position`.
    fn gamepad_source(&self, position: usize) -> Option<Source> {
        Live {
            gamepads: self.gamepads.clone(),
            ..Live::default()
        }
        .gamepad_source(position)
    }
}

/// The DSU row a port's DSU source edits.
fn dsu_row(source: &Source) -> Option<(usize, usize)> {
    match source {
        Source::Dsu { server, slot } => Some((usize::from(*server), usize::from(*slot))),
        _ => None,
    }
}

/// The row whose own extension a Remote takes: an explicit DSU slot's, but not a phone's.
fn extension_row(
    port: Port,
    controls: &Controls,
    servers: &[DsuServerConfig],
) -> Option<(usize, usize)> {
    let (server, slot) = dsu_row(controls.ports.source(port))?;
    let row = servers.get(server)?.slots.get(slot)?;
    (!row.auto).then_some((server, slot))
}

/// A Remote's extension as its card shows it: a DSU slot's own choice, else the port's.
pub fn extension_label(port: Port, controls: &Controls, servers: &[DsuServerConfig]) -> String {
    if let Some((server, slot)) = extension_row(port, controls, servers) {
        return match servers[server].slots[slot].extension {
            DsuExtension::None => "No extension",
            DsuExtension::Nunchuk => "Nunchuk",
            DsuExtension::Classic => "Classic",
        }
        .to_owned();
    }
    match controls.ports.extension[port.index] {
        Extension::Game if cfg!(target_family = "wasm") => "Game's extension".to_owned(),
        Extension::Game => "Automatic".to_owned(),
        Extension::None => "No extension".to_owned(),
        Extension::Nunchuk => "Nunchuk".to_owned(),
        Extension::Classic => "Classic".to_owned(),
    }
}

/// Steps a Remote's extension: a DSU slot's own (None, Nunchuk, Classic), else the port's.
pub fn step_extension(
    port: Port,
    controls: &mut Controls,
    servers: &mut [DsuServerConfig],
    forward: bool,
) {
    let step = |at: usize, n: usize| {
        if forward {
            (at + 1) % n
        } else {
            (at + n - 1) % n
        }
    };
    if let Some((server, slot)) = extension_row(port, controls, servers) {
        let row = &mut servers[server].slots[slot];
        const ALL: [DsuExtension; 3] = [
            DsuExtension::None,
            DsuExtension::Nunchuk,
            DsuExtension::Classic,
        ];
        let at = ALL.iter().position(|e| *e == row.extension).unwrap_or(0);
        row.extension = ALL[step(at, ALL.len())];
        return;
    }
    let all = Extension::ALL;
    let now = controls.ports.extension[port.index];
    let at = all.iter().position(|e| *e == now).unwrap_or(0);
    controls.ports.extension[port.index] = all[step(at, all.len())];
}

/// Whether `port` can use the real Remote's own accessory now: one is connected and plays it.
pub fn can_use_own_accessory(port: Port, sources: &Sources, resolved: &Resolved) -> bool {
    port.kind == Kind::Remote
        && matches!(resolved.port(port).main, Some(Feed::RealRemote(n)) if sources.real_remotes[n])
}

/// Every source `port`'s picker lists: Auto and Off, the keyboard, the connected controllers
/// (and a saved one that isn't), each saved DSU server's slots, real Remotes and phones.
pub fn choices(
    port: Port,
    controls: &Controls,
    sources: &Sources,
    servers: &[DsuServerConfig],
    status: &[DsuServerStatus],
) -> Vec<Choice> {
    let mut list = vec![Source::Auto, Source::Off];
    if sources.keyboard {
        list.push(Source::Keyboard);
    }
    let live = Live {
        gamepads: sources.gamepads.clone(),
        ..Live::default()
    };
    for position in 0..sources.gamepads.len() {
        if let Some(source) = live.gamepad_source(position) {
            list.push(source);
        }
    }
    let chosen = controls.ports.source(port);
    if matches!(chosen, Source::Gamepad { .. }) && !list.contains(chosen) {
        list.push(chosen.clone());
    }
    for (server, config) in servers.iter().enumerate().take(4) {
        for (slot, row) in config.slots.iter().enumerate() {
            // A phone is one controller: only its own slot.
            if config.phone.is_none() || row.enabled {
                list.push(Source::Dsu {
                    server: server as u8,
                    slot: slot as u8,
                });
            }
        }
    }
    if port.kind == Kind::Remote {
        if sources.real_remote_support {
            list.extend((0..4).map(Source::RealRemote));
        }
        if sources.phones.is_some() {
            list.extend((0..4).map(Source::Phone));
        }
    }
    list.iter()
        .map(|source| describe(source, sources, controls, servers, status))
        .collect()
}

/// Sets `port` to `source`. Picking a DSU slot also aims that slot's row at the port, turns
/// it on, and turns off another row aimed there, so the DSU pages agree (spec 06d §5).
pub fn pick(port: Port, source: Source, controls: &mut Controls, servers: &mut [DsuServerConfig]) {
    if let Some((server, slot)) = dsu_row(&source) {
        let kind = match port.kind {
            Kind::Remote => DsuTargetKind::WiiRemote,
            Kind::GameCube => DsuTargetKind::GameCube,
        };
        let player = port.index as u8 + 1;
        let auto = servers
            .get(server)
            .and_then(|config| config.slots.get(slot))
            .is_some_and(|row| row.auto);
        for (s, config) in servers.iter_mut().enumerate() {
            for (k, row) in config.slots.iter_mut().enumerate() {
                if (s, k) != (server, slot)
                    && row.enabled
                    && row.target.player == player
                    // A phone plays both of its player's ports.
                    && (auto || row.targets().any(|target| target.kind == kind))
                {
                    row.enabled = false;
                }
            }
        }
        if let Some(row) = servers
            .get_mut(server)
            .and_then(|config| config.slots.get_mut(slot))
        {
            // A row aimed elsewhere leaves the port that had it.
            let previous = row.enabled.then(|| match row.target.kind {
                DsuTargetKind::WiiRemote => Port::remote(usize::from(row.target.player - 1)),
                DsuTargetKind::GameCube => Port::gamecube(usize::from(row.target.player - 1)),
            });
            if let Some(previous) = previous
                && previous != port
                && *controls.ports.source(previous) == source
            {
                controls.ports.set(previous, Source::Auto);
            }
            row.enabled = true;
            if !auto {
                row.target.kind = kind;
            }
            row.target.player = player;
        }
    }
    controls.ports.set(port, source);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dualsense() -> Sources {
        Sources {
            gamepads: vec![Some(Gamepad {
                name: "DualSense".into(),
                guid: "g".into(),
                motion: true,
            })],
            keyboard: true,
            real_remote_support: true,
            ..Sources::default()
        }
    }

    #[test]
    fn auto_cards_name_what_they_found() {
        let controls = Controls::default();
        let sources = dualsense();
        let resolved = resolve(&controls, &sources, &[], &[]);
        let one = card(Port::remote(0), &controls, &sources, &[], &[], &resolved);
        assert_eq!(one.source, "Auto · DualSense");
        assert_eq!(one.status, "Connected + keys");
        assert_eq!(one.tag, "PAD");
        assert_eq!(one.extension.as_deref(), Some("Auto extension"));
        let mut playing = sources.clone();
        playing.extensions[0] = Some("Nunchuk");
        let one = card(Port::remote(0), &controls, &playing, &[], &[], &resolved);
        assert_eq!(one.extension.as_deref(), Some("Nunchuk"));
        let two = card(Port::remote(1), &controls, &sources, &[], &[], &resolved);
        assert_eq!((two.source.as_str(), two.connected), ("Auto", false));
        assert!(
            card(Port::gamecube(0), &controls, &sources, &[], &[], &resolved)
                .extension
                .is_none()
        );
    }

    #[test]
    fn picking_a_dsu_slot_aims_its_row_and_frees_the_old_port() {
        let mut controls = Controls::default();
        let mut servers = vec![DsuServerConfig::default()];
        pick(
            Port::remote(1),
            Source::Dsu { server: 0, slot: 0 },
            &mut controls,
            &mut servers,
        );
        let row = &servers[0].slots[0];
        assert!(row.enabled);
        assert_eq!(
            (row.target.kind, row.target.player),
            (DsuTargetKind::WiiRemote, 2)
        );
        // Moving it to GameCube 3 leaves Remote 2 on Auto.
        pick(
            Port::gamecube(2),
            Source::Dsu { server: 0, slot: 0 },
            &mut controls,
            &mut servers,
        );
        assert_eq!(controls.ports.remote[1], Source::Auto);
        assert_eq!(servers[0].slots[0].target.kind, DsuTargetKind::GameCube);
        // A second slot for GameCube 3 turns the first off.
        pick(
            Port::gamecube(2),
            Source::Dsu { server: 0, slot: 1 },
            &mut controls,
            &mut servers,
        );
        assert!(!servers[0].slots[0].enabled && servers[0].slots[1].enabled);
        assert!(crate::controllers::error(&servers).is_none());
    }

    #[test]
    fn pickers_list_what_each_port_can_use() {
        let controls = Controls::default();
        let servers = vec![DsuServerConfig::default()];
        let remote = choices(Port::remote(0), &controls, &dualsense(), &servers, &[]);
        let tags: Vec<_> = remote.iter().map(|choice| choice.tag).collect();
        assert_eq!(
            tags,
            [
                "AUTO", "OFF", "KEYS", "PAD", "DSU", "DSU", "DSU", "DSU", "WII", "WII", "WII",
                "WII"
            ]
        );
        let gc = choices(Port::gamecube(0), &controls, &dualsense(), &servers, &[]);
        assert!(gc.iter().all(|choice| choice.tag != "WII"));
    }

    #[test]
    fn own_accessories_are_for_a_connected_real_remote() {
        let mut controls = Controls::default();
        controls.ports.own_accessory[0] = true;
        controls.ports.motion_plus[0] = true;
        let shown = |real: bool, port| {
            let mut sources = dualsense();
            sources.real_remotes[0] = real;
            let mut controls = controls.clone();
            controls.ports.remote[0] = Source::RealRemote(0);
            let resolved = resolve(&controls, &sources, &[], &[]);
            let card = card(port, &controls, &sources, &[], &[], &resolved);
            (
                can_use_own_accessory(port, &sources, &resolved),
                card.accessories(),
            )
        };
        let label = |text: &str| Some(text.to_owned());
        assert_eq!(
            shown(false, Port::remote(0)),
            (false, label("MotionPlus + Auto"))
        );
        assert_eq!(
            shown(true, Port::remote(0)),
            (true, label("Own accessories"))
        );
        assert!(!shown(true, Port::remote(1)).0);
        assert!(!shown(true, Port::gamecube(0)).0);
    }

    #[test]
    fn extensions_step_on_the_port_or_its_dsu_row() {
        let mut controls = Controls::default();
        controls.ports.motion_plus[0] = true;
        let mut servers = vec![DsuServerConfig::default()];
        step_extension(Port::remote(0), &mut controls, &mut servers, true);
        assert_eq!(controls.ports.extension[0], Extension::None);
        pick(
            Port::remote(0),
            Source::Dsu { server: 0, slot: 0 },
            &mut controls,
            &mut servers,
        );
        step_extension(Port::remote(0), &mut controls, &mut servers, true);
        assert_eq!(servers[0].slots[0].extension, DsuExtension::Nunchuk);
        assert_eq!(
            extension_label(Port::remote(0), &controls, &servers),
            "Nunchuk"
        );
        let sources = dualsense();
        let resolved = resolve(&controls, &sources, &servers, &[]);
        let one = card(
            Port::remote(0),
            &controls,
            &sources,
            &servers,
            &[],
            &resolved,
        );
        assert_eq!(one.accessories().as_deref(), Some("MotionPlus + Nunchuk"));
    }
}
