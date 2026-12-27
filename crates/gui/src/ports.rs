//! Which input source plays each emulated controller port (spec 06d): Wii Remotes 1–4 and
//! GameCube ports 1–4, each fed by any source the platform has — a game controller, the
//! keyboard, a DSU server slot, a real Wii Remote or a phone. One saved model
//! ([`Ports`], the configuration file's `controller_ports`) and one resolver ([`resolve`])
//! serve the desktop and the browser; the browser page mirrors the resolver in
//! `gamepads.mjs` and both check the shared vectors in `tests/ports-vectors.json`.

use serde_json::{Map, Value, json};

/// Ports of each kind.
pub const PORTS: usize = 4;
/// The configuration file's key.
pub const STORAGE_KEY: &str = "controller_ports";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Remote,
    GameCube,
}

/// One emulated port; `index` is 0–3 (shown as 1–4).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Port {
    pub kind: Kind,
    pub index: usize,
}

impl Port {
    pub const fn remote(index: usize) -> Port {
        Port {
            kind: Kind::Remote,
            index,
        }
    }
    pub const fn gamecube(index: usize) -> Port {
        Port {
            kind: Kind::GameCube,
            index,
        }
    }
    /// Wii Remotes 1–4 then GameCube ports 1–4.
    pub fn all() -> impl Iterator<Item = Port> {
        (0..PORTS)
            .map(Port::remote)
            .chain((0..PORTS).map(Port::gamecube))
    }
    pub fn name(self) -> String {
        match self.kind {
            Kind::Remote => format!("Wii Remote {}", self.index + 1),
            Kind::GameCube => format!("GameCube {}", self.index + 1),
        }
    }
}

/// What a port is set to play from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// Plug and play: the resolver picks (spec 06d §2).
    #[default]
    Auto,
    /// Nothing plays this port.
    Off,
    Keyboard,
    /// A game controller by name or GUID (case ignored); `nth` tells apart identical ones
    /// (0 is the first connected).
    Gamepad {
        name: String,
        nth: u8,
    },
    /// A DSU server's wire slot (server and slot 0–3, shown as 1–4).
    Dsu {
        server: u8,
        slot: u8,
    },
    /// A real Wii Remote by the driver slot it connected in (0–3).
    RealRemote(u8),
    /// A phone remote page by its player number (0–3); browser only.
    Phone(u8),
}

impl Source {
    pub fn to_value(&self) -> Value {
        match self {
            Source::Auto => json!("auto"),
            Source::Off => json!("off"),
            Source::Keyboard => json!("keyboard"),
            Source::Gamepad { name, nth } if *nth == 0 => json!({ "gamepad": name }),
            Source::Gamepad { name, nth } => json!({ "gamepad": name, "nth": nth }),
            Source::Dsu { server, slot } => json!({ "dsu": [server, slot] }),
            Source::RealRemote(n) => json!({ "real_remote": n }),
            Source::Phone(n) => json!({ "phone": n }),
        }
    }

    /// Reads a saved source; anything unrecognised is Auto.
    pub fn from_value(value: &Value) -> Source {
        let small = |value: &Value, max: u64| value.as_u64().filter(|n| *n < max).map(|n| n as u8);
        match value {
            Value::String(name) => match name.as_str() {
                "off" => Source::Off,
                "keyboard" => Source::Keyboard,
                _ => Source::Auto,
            },
            Value::Object(map) => {
                if let Some(name) = map.get("gamepad").and_then(Value::as_str)
                    && !name.trim().is_empty()
                {
                    return Source::Gamepad {
                        name: name.trim().to_owned(),
                        nth: map.get("nth").and_then(|n| small(n, 16)).unwrap_or(0),
                    };
                }
                if let Some([server, slot]) = map
                    .get("dsu")
                    .and_then(Value::as_array)
                    .and_then(|pair| <&[Value; 2]>::try_from(pair.as_slice()).ok())
                    && let (Some(server), Some(slot)) = (small(server, 4), small(slot, 4))
                {
                    return Source::Dsu { server, slot };
                }
                if let Some(n) = map.get("real_remote").and_then(|n| small(n, 4)) {
                    return Source::RealRemote(n);
                }
                if let Some(n) = map.get("phone").and_then(|n| small(n, 4)) {
                    return Source::Phone(n);
                }
                Source::Auto
            }
            _ => Source::Auto,
        }
    }

    /// Whether `kind` ports can use this source (real Remotes and phones are Remotes only).
    pub fn fits(&self, kind: Kind) -> bool {
        !matches!(
            (self, kind),
            (Source::RealRemote(_) | Source::Phone(_), Kind::GameCube)
        )
    }
}

/// The extension plugged into a Wii Remote port.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Extension {
    /// Automatic: what the launch options set, else a bare Remote that gets a Nunchuk once
    /// its stick is used (spec 06d §3). Saved as `game`, as before it was automatic. The
    /// browser still leaves this to the game page.
    #[default]
    Game,
    None,
    Nunchuk,
    Classic,
}

impl Extension {
    pub const ALL: [Extension; 4] = [
        Extension::Game,
        Extension::None,
        Extension::Nunchuk,
        Extension::Classic,
    ];
    pub fn key(self) -> &'static str {
        match self {
            Extension::Game => "game",
            Extension::None => "none",
            Extension::Nunchuk => "nunchuk",
            Extension::Classic => "classic",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Extension::Game if cfg!(target_family = "wasm") => "As the game sets",
            Extension::Game => "Automatic",
            Extension::None => "None",
            Extension::Nunchuk => "Nunchuk",
            Extension::Classic => "Classic Controller",
        }
    }
    fn from_key(key: Option<&str>) -> Extension {
        Extension::ALL
            .into_iter()
            .find(|e| Some(e.key()) == key)
            .unwrap_or_default()
    }
}

/// The saved port assignments.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ports {
    pub remote: [Source; PORTS],
    pub gamecube: [Source; PORTS],
    pub extension: [Extension; PORTS],
    /// Emulated MotionPlus is independent of the Remote's ordinary extension.
    pub motion_plus: [bool; PORTS],
    /// The game uses the real Remote's own accessory while one plays the port (spec 03f §6).
    pub own_accessory: [bool; PORTS],
}

impl Ports {
    /// Reads `controller_ports` from the configuration file's object. Without it, the older
    /// `controller_slots` list (a controller name per player) becomes explicit gamepad ports.
    pub fn read(config: &Value) -> Ports {
        let mut ports = Ports::default();
        if let Some(saved) = config.get(STORAGE_KEY).and_then(Value::as_object) {
            for (kind, list) in [
                ("remote", &mut ports.remote),
                ("gamecube", &mut ports.gamecube),
            ] {
                if let Some(saved) = saved.get(kind).and_then(Value::as_array) {
                    for (port, value) in list.iter_mut().zip(saved) {
                        *port = Source::from_value(value);
                    }
                }
            }
            if let Some(saved) = saved.get("extension").and_then(Value::as_array) {
                for (port, value) in ports.extension.iter_mut().zip(saved) {
                    *port = Extension::from_key(value.as_str());
                }
            }
            for (key, list) in [
                ("motion_plus", &mut ports.motion_plus),
                ("own_accessory", &mut ports.own_accessory),
            ] {
                if let Some(saved) = saved.get(key).and_then(Value::as_array) {
                    for (port, value) in list.iter_mut().zip(saved) {
                        *port = value == true;
                    }
                }
            }
            for kind in [Kind::Remote, Kind::GameCube] {
                for index in 0..PORTS {
                    let port = Port { kind, index };
                    if !ports.source(port).fits(kind) {
                        ports.set_raw(port, Source::Auto);
                    }
                }
                ports.dedupe(kind);
            }
            return ports;
        }
        if let Some(slots) = config.get("controller_slots").and_then(Value::as_array) {
            for (index, name) in slots.iter().take(PORTS).enumerate() {
                if let Some(name) = name.as_str().map(str::trim).filter(|n| !n.is_empty()) {
                    let source = Source::Gamepad {
                        name: name.to_owned(),
                        nth: 0,
                    };
                    ports.remote[index] = source.clone();
                    ports.gamecube[index] = source;
                }
            }
            ports.dedupe(Kind::Remote);
            ports.dedupe(Kind::GameCube);
        }
        ports
    }

    /// Writes `controller_ports` into the configuration file's object (removing the older
    /// `controller_slots`); all-default ports leave no key.
    pub fn write(&self, config: &mut Map<String, Value>) {
        config.remove("controller_slots");
        if *self == Ports::default() {
            config.remove(STORAGE_KEY);
            return;
        }
        let list = |sources: &[Source; PORTS]| {
            Value::Array(sources.iter().map(Source::to_value).collect::<Vec<_>>())
        };
        let mut value = Map::new();
        value.insert("remote".into(), list(&self.remote));
        value.insert("gamecube".into(), list(&self.gamecube));
        if self.extension != [Extension::Game; PORTS] {
            value.insert(
                "extension".into(),
                json!(self.extension.map(Extension::key)),
            );
        }
        for (key, list) in [
            ("motion_plus", self.motion_plus),
            ("own_accessory", self.own_accessory),
        ] {
            if list != [false; PORTS] {
                value.insert(key.into(), json!(list));
            }
        }
        config.insert(STORAGE_KEY.into(), Value::Object(value));
    }

    pub fn source(&self, port: Port) -> &Source {
        match port.kind {
            Kind::Remote => &self.remote[port.index],
            Kind::GameCube => &self.gamecube[port.index],
        }
    }

    fn set_raw(&mut self, port: Port, source: Source) {
        match port.kind {
            Kind::Remote => self.remote[port.index] = source,
            Kind::GameCube => self.gamecube[port.index] = source,
        }
    }

    /// Sets `port`'s source. A source plays one port of each kind, so another port of the
    /// same kind that had it goes back to Auto. A source that can't play this kind is ignored.
    pub fn set(&mut self, port: Port, source: Source) {
        if !source.fits(port.kind) {
            return;
        }
        if is_device(&source) {
            for index in (0..PORTS).filter(|&i| i != port.index) {
                let other = Port {
                    kind: port.kind,
                    index,
                };
                if *self.source(other) == source {
                    self.set_raw(other, Source::Auto);
                }
            }
        }
        self.set_raw(port, source);
    }

    /// Hand-edited files may name one source twice: the lower port keeps it.
    fn dedupe(&mut self, kind: Kind) {
        for index in 0..PORTS {
            let source = self.source(Port { kind, index }).clone();
            if is_device(&source) {
                for later in index + 1..PORTS {
                    let other = Port { kind, index: later };
                    if *self.source(other) == source {
                        self.set_raw(other, Source::Auto);
                    }
                }
            }
        }
    }
}

/// A source that names one input device (not Auto or Off).
fn is_device(source: &Source) -> bool {
    !matches!(source, Source::Auto | Source::Off)
}

/// A connected game controller, at the stable position it took when it connected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gamepad {
    pub name: String,
    pub guid: String,
    /// It has a gyroscope or accelerometer.
    pub motion: bool,
}

/// A DSU wire slot the saved servers route (spec 06c §1) and whether it is sending now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DsuRoute {
    pub server: u8,
    pub slot: u8,
    /// Where its saved row sends it; None for a disabled row.
    pub target: Option<Port>,
    /// A connected phone: it plays the target's player on both consoles.
    pub both: bool,
    pub live: bool,
}

impl DsuRoute {
    /// The port of `kind` this route plays.
    pub fn target_for(&self, kind: Kind) -> Option<Port> {
        self.target
            .filter(|target| self.both || target.kind == kind)
            .map(|Port { index, .. }| Port { kind, index })
    }
}

/// The route an explicit DSU source names. A sender can move to another wire slot (a phone
/// app's slot setting, say) and take its row along, so a slot that is off stands for its
/// server's only enabled one.
pub fn dsu_route(routes: &[DsuRoute], server: u8, slot: u8) -> Option<&DsuRoute> {
    let on = |route: &&DsuRoute| route.server == server && route.target.is_some();
    routes
        .iter()
        .filter(on)
        .find(|route| route.slot == slot)
        .or_else(|| {
            let mut enabled = routes.iter().filter(on);
            enabled.next().filter(|_| enabled.next().is_none())
        })
}

/// The sources connected right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Live {
    /// By position; a position keeps its controller until it disconnects.
    pub gamepads: Vec<Option<Gamepad>>,
    pub keyboard: bool,
    /// Real Wii Remotes by driver slot.
    pub real_remotes: [bool; PORTS],
    /// Phone remote pages by player.
    pub phones: [bool; PORTS],
    pub dsu: Vec<DsuRoute>,
}

impl Live {
    /// The position of the gamepad `source` names, if it is connected.
    pub fn find_gamepad(&self, name: &str, nth: u8) -> Option<usize> {
        self.gamepads
            .iter()
            .enumerate()
            .filter(|(_, pad)| {
                pad.as_ref().is_some_and(|pad| {
                    pad.name.eq_ignore_ascii_case(name) || pad.guid.eq_ignore_ascii_case(name)
                })
            })
            .nth(usize::from(nth))
            .map(|(position, _)| position)
    }

    /// The saved source for the gamepad at `position` (its name, and which of that name).
    pub fn gamepad_source(&self, position: usize) -> Option<Source> {
        let pad = self.gamepads.get(position)?.as_ref()?;
        let nth = self.gamepads[..position]
            .iter()
            .flatten()
            .filter(|other| other.name.eq_ignore_ascii_case(&pad.name))
            .count();
        Some(Source::Gamepad {
            name: pad.name.clone(),
            nth: nth as u8,
        })
    }
}

/// The device that drives a port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feed {
    /// The gamepad at this position.
    Gamepad(usize),
    /// This DSU route; the runtime reads it through the route's saved target.
    Dsu { server: u8, slot: u8, target: Port },
    /// The real Remote in this driver slot.
    RealRemote(usize),
}

/// What plays one port: a main device, and the keyboard and a phone added on top.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PortFeed {
    pub main: Option<Feed>,
    pub keyboard: bool,
    pub phone: Option<usize>,
}

impl PortFeed {
    pub fn is_idle(&self) -> bool {
        self.main.is_none() && !self.keyboard && self.phone.is_none()
    }
}

/// Every port's feed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Resolved {
    pub remote: [PortFeed; PORTS],
    pub gamecube: [PortFeed; PORTS],
}

impl Resolved {
    pub fn port(&self, port: Port) -> &PortFeed {
        match port.kind {
            Kind::Remote => &self.remote[port.index],
            Kind::GameCube => &self.gamecube[port.index],
        }
    }
    fn port_mut(&mut self, port: Port) -> &mut PortFeed {
        match port.kind {
            Kind::Remote => &mut self.remote[port.index],
            Kind::GameCube => &mut self.gamecube[port.index],
        }
    }
    /// The port, if any, the gamepad at `position` drives as `kind`.
    pub fn gamepad_port(&self, kind: Kind, position: usize) -> Option<usize> {
        let feeds = match kind {
            Kind::Remote => &self.remote,
            Kind::GameCube => &self.gamecube,
        };
        feeds
            .iter()
            .position(|feed| feed.main == Some(Feed::Gamepad(position)))
    }
}

/// Decides what plays each port (spec 06d §2).
///
/// An explicit source plays its port only while connected; its port is idle otherwise and
/// nothing moves in. Auto ports take, in priority order, a real Remote (Remotes only), a
/// live DSU slot routed to them, then a game controller; the keyboard joins port 1 and a
/// phone joins its own player's Remote. A game controller pairs with the Auto port at its
/// own position when it can, so another controller dropping out never moves it.
pub fn resolve(ports: &Ports, live: &Live) -> Resolved {
    let mut resolved = Resolved::default();
    for kind in [Kind::Remote, Kind::GameCube] {
        let port = |index| Port { kind, index };
        let auto = |index| *ports.source(port(index)) == Source::Auto;
        // What explicit ports claim; Auto doesn't use them.
        let mut claimed_pads = vec![false; live.gamepads.len()];
        let mut claimed_real = [false; PORTS];
        let mut claimed_phone = [false; PORTS];
        let mut claimed_dsu: Vec<(u8, u8)> = Vec::new();
        let mut keyboard_claimed = false;
        for index in 0..PORTS {
            let feed = resolved.port_mut(port(index));
            match ports.source(port(index)) {
                Source::Auto | Source::Off => {}
                Source::Keyboard => {
                    keyboard_claimed = true;
                    feed.keyboard = live.keyboard;
                }
                Source::Gamepad { name, nth } => {
                    // Claimed while connected; a missing one claims nothing.
                    if let Some(position) = live.find_gamepad(name, *nth) {
                        claimed_pads[position] = true;
                        feed.main = Some(Feed::Gamepad(position));
                    }
                }
                Source::Dsu { server, slot } => {
                    if let Some(route) = dsu_route(&live.dsu, *server, *slot) {
                        claimed_dsu.push((route.server, route.slot));
                        feed.main =
                            route
                                .target_for(kind)
                                .filter(|_| route.live)
                                .map(|target| Feed::Dsu {
                                    server: route.server,
                                    slot: route.slot,
                                    target,
                                });
                    }
                }
                Source::RealRemote(n) => {
                    let n = usize::from(*n);
                    claimed_real[n] = true;
                    if kind == Kind::Remote && live.real_remotes[n] {
                        feed.main = Some(Feed::RealRemote(n));
                    }
                }
                Source::Phone(n) => {
                    let n = usize::from(*n);
                    claimed_phone[n] = true;
                    if kind == Kind::Remote && live.phones[n] {
                        feed.phone = Some(n);
                    }
                }
            }
        }

        // Auto game controllers: own position first, then the lowest Auto port left.
        let mut paired: [Option<usize>; PORTS] = [None; PORTS];
        let free: Vec<usize> = live
            .gamepads
            .iter()
            .enumerate()
            .filter(|(position, pad)| pad.is_some() && !claimed_pads[*position])
            .map(|(position, _)| position)
            .collect();
        let mut left = Vec::new();
        for &position in &free {
            if position < PORTS && auto(position) && paired[position].is_none() {
                paired[position] = Some(position);
            } else {
                left.push(position);
            }
        }
        for position in left {
            if let Some(index) = (0..PORTS).find(|&i| auto(i) && paired[i].is_none()) {
                paired[index] = Some(position);
            }
        }

        // Auto real Remotes: their own driver slot first, then the lowest Auto port left.
        let mut real: [Option<usize>; PORTS] = [None; PORTS];
        if kind == Kind::Remote {
            let mut left = Vec::new();
            for n in (0..PORTS).filter(|&n| live.real_remotes[n] && !claimed_real[n]) {
                if auto(n) && real[n].is_none() {
                    real[n] = Some(n);
                } else {
                    left.push(n);
                }
            }
            for n in left {
                if let Some(index) = (0..PORTS).find(|&i| auto(i) && real[i].is_none()) {
                    real[index] = Some(n);
                }
            }
        }

        for index in (0..PORTS).filter(|&i| auto(i)) {
            let dsu = live.dsu.iter().find(|route| {
                route.live
                    && route.target_for(kind) == Some(port(index))
                    && !claimed_dsu.contains(&(route.server, route.slot))
            });
            let feed = resolved.port_mut(port(index));
            feed.main = real[index]
                .map(Feed::RealRemote)
                .or_else(|| {
                    dsu.map(|route| Feed::Dsu {
                        server: route.server,
                        slot: route.slot,
                        target: port(index),
                    })
                })
                .or_else(|| paired[index].map(Feed::Gamepad));
            feed.keyboard = index == 0 && live.keyboard && !keyboard_claimed;
            if kind == Kind::Remote && live.phones[index] && !claimed_phone[index] {
                feed.phone = Some(index);
            }
        }
    }
    resolved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pad(name: &str) -> Option<Gamepad> {
        Some(Gamepad {
            name: name.into(),
            guid: format!("guid-{name}"),
            motion: true,
        })
    }

    fn live(pads: &[Option<Gamepad>]) -> Live {
        Live {
            gamepads: pads.to_vec(),
            keyboard: true,
            ..Live::default()
        }
    }

    #[test]
    fn auto_pairs_controllers_by_position_and_the_keyboard_joins_port_one() {
        let live = live(&[pad("DualSense"), pad("Pro")]);
        let resolved = resolve(&Ports::default(), &live);
        assert_eq!(resolved.remote[0].main, Some(Feed::Gamepad(0)));
        assert!(resolved.remote[0].keyboard && resolved.gamecube[0].keyboard);
        assert_eq!(resolved.gamecube[1].main, Some(Feed::Gamepad(1)));
        assert!(resolved.remote[2].is_idle());
    }

    #[test]
    fn the_owners_mix_dualsense_dsu_and_a_real_remote() {
        let mut ports = Ports::default();
        ports.set(
            Port::remote(0),
            Source::Gamepad {
                name: "DualSense".into(),
                nth: 0,
            },
        );
        ports.set(Port::remote(1), Source::Dsu { server: 0, slot: 0 });
        ports.set(Port::remote(2), Source::RealRemote(0));
        let mut live = live(&[pad("DualSense")]);
        live.real_remotes[0] = true;
        live.dsu.push(DsuRoute {
            server: 0,
            slot: 0,
            target: Some(Port::remote(1)),
            both: false,
            live: true,
        });
        let resolved = resolve(&ports, &live);
        assert_eq!(resolved.remote[0].main, Some(Feed::Gamepad(0)));
        assert_eq!(
            resolved.remote[1].main,
            Some(Feed::Dsu {
                server: 0,
                slot: 0,
                target: Port::remote(1)
            })
        );
        assert_eq!(resolved.remote[2].main, Some(Feed::RealRemote(0)));
        // Explicit ports keep the keyboard off; the GameCube side stays Auto.
        assert!(!resolved.remote[0].keyboard);
        assert_eq!(resolved.gamecube[0].main, Some(Feed::Gamepad(0)));
    }

    #[test]
    fn a_missing_source_idles_its_port_without_moving_others() {
        let mut ports = Ports::default();
        ports.set(
            Port::remote(0),
            Source::Gamepad {
                name: "Pro".into(),
                nth: 0,
            },
        );
        let resolved = resolve(&ports, &live(&[pad("DualSense")]));
        assert!(resolved.remote[0].main.is_none());
        // The DualSense keeps its own position's Auto pairing elsewhere: Remote 2.
        assert_eq!(resolved.remote[1].main, Some(Feed::Gamepad(0)));
        // A stale DSU slot leaves the Remote to the gamepad (Auto), with no reshuffle.
        let mut live = live(&[pad("DualSense"), pad("Pro")]);
        live.dsu.push(DsuRoute {
            server: 0,
            slot: 1,
            target: Some(Port::remote(1)),
            both: false,
            live: false,
        });
        let resolved = resolve(&Ports::default(), &live);
        assert_eq!(resolved.remote[1].main, Some(Feed::Gamepad(1)));
        live.dsu[0].live = true;
        let resolved = resolve(&Ports::default(), &live);
        assert!(matches!(resolved.remote[1].main, Some(Feed::Dsu { .. })));
        assert_eq!(resolved.remote[0].main, Some(Feed::Gamepad(0)));
    }

    #[test]
    fn identical_controllers_are_told_apart() {
        let live = live(&[pad("DualSense"), None, pad("DualSense")]);
        assert_eq!(live.find_gamepad("dualsense", 1), Some(2));
        assert_eq!(
            live.gamepad_source(2),
            Some(Source::Gamepad {
                name: "DualSense".into(),
                nth: 1
            })
        );
    }

    #[test]
    fn a_source_plays_one_port_per_kind() {
        let mut ports = Ports::default();
        ports.set(Port::remote(0), Source::Keyboard);
        ports.set(Port::remote(2), Source::Keyboard);
        ports.set(Port::gamecube(0), Source::Keyboard);
        assert_eq!(ports.remote[0], Source::Auto);
        assert_eq!(ports.remote[2], Source::Keyboard);
        assert_eq!(ports.gamecube[0], Source::Keyboard);
        ports.set(Port::gamecube(1), Source::RealRemote(0));
        assert_eq!(ports.gamecube[1], Source::Auto);
    }

    #[test]
    fn saved_ports_round_trip_and_migrate_controller_slots() {
        let old = json!({"controller_slots": ["", "DualSense Wireless Controller"]});
        let ports = Ports::read(&old);
        assert_eq!(ports.motion_plus, [false; PORTS]);
        let pad = Source::Gamepad {
            name: "DualSense Wireless Controller".into(),
            nth: 0,
        };
        assert_eq!((&ports.remote[1], &ports.gamecube[1]), (&pad, &pad));
        let mut config = old.as_object().unwrap().clone();
        let mut ports = ports;
        ports.set(Port::remote(0), Source::Dsu { server: 1, slot: 3 });
        ports.set(Port::remote(3), Source::Phone(3));
        ports.extension[0] = Extension::Nunchuk;
        ports.motion_plus[0] = true;
        ports.own_accessory[2] = true;
        ports.write(&mut config);
        assert!(!config.contains_key("controller_slots"));
        let back = Ports::read(&Value::Object(config.clone()));
        assert_eq!(back, ports);
        Ports::default().write(&mut config);
        assert!(config.is_empty());
    }

    #[test]
    fn motion_plus_is_a_per_remote_choice_even_without_an_extension() {
        let mut ports = Ports::read(&json!({
            "controller_ports": {"motion_plus": [null, true, 1, "on", true]}
        }));
        assert_eq!(ports.motion_plus, [false, true, false, false]);
        let mut config = Map::new();
        ports.write(&mut config);
        assert_eq!(Ports::read(&Value::Object(config.clone())), ports);
        ports.set(Port::remote(1), Source::Keyboard);
        assert!(ports.motion_plus[1]);
        ports.motion_plus[1] = false;
        ports.write(&mut config);
        assert!(config[STORAGE_KEY].get("motion_plus").is_none());
    }

    /// The vectors the browser's mirror (`gamepads.mjs`) checks too.
    #[test]
    fn shared_vectors_resolve_the_same() {
        let text = include_str!("../tests/ports-vectors.json");
        let vectors: Value = serde_json::from_str(text).unwrap();
        for case in vectors.as_array().unwrap() {
            let name = case["name"].as_str().unwrap();
            let ports = Ports::read(&json!({ STORAGE_KEY: case["ports"] }));
            let live = &case["live"];
            let live = Live {
                gamepads: live["gamepads"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|pad| {
                        pad.as_str().map(|name| Gamepad {
                            name: name.into(),
                            guid: String::new(),
                            motion: false,
                        })
                    })
                    .collect(),
                keyboard: live["keyboard"].as_bool().unwrap_or(false),
                real_remotes: std::array::from_fn(|n| live["real_remotes"][n] == true),
                phones: std::array::from_fn(|n| live["phones"][n] == true),
                dsu: live["dsu"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or_default()
                    .iter()
                    .map(|route| DsuRoute {
                        server: route["server"].as_u64().unwrap() as u8,
                        slot: route["slot"].as_u64().unwrap() as u8,
                        target: route["target"].as_str().map(|t| {
                            let index = t[1..].parse::<usize>().unwrap() - 1;
                            if t.starts_with('g') {
                                Port::gamecube(index)
                            } else {
                                Port::remote(index)
                            }
                        }),
                        // "a1" plays player 1 on both consoles.
                        both: route["target"]
                            .as_str()
                            .is_some_and(|target| target.starts_with('a')),
                        live: route["live"] == true,
                    })
                    .collect(),
            };
            let resolved = resolve(&ports, &live);
            let shown = |feed: &PortFeed| {
                let main = match feed.main {
                    None => Value::Null,
                    Some(Feed::Gamepad(n)) => json!(format!("pad{n}")),
                    Some(Feed::Dsu { server, slot, .. }) => json!(format!("dsu{server}.{slot}")),
                    Some(Feed::RealRemote(n)) => json!(format!("real{n}")),
                };
                json!({"main": main, "keyboard": feed.keyboard, "phone": feed.phone})
            };
            let got = json!({
                "remote": resolved.remote.iter().map(shown).collect::<Vec<_>>(),
                "gamecube": resolved.gamecube.iter().map(shown).collect::<Vec<_>>(),
            });
            assert_eq!(got, case["expect"], "{name}");
        }
    }
}
