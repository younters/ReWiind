//! Turns a host HOME press into a shell action or a one-field guest pulse (spec 06d §5a).

use super::{PadSample, SLOTS, UiInput, ports, remote};
use crate::desktop::RemoteExtension;
use std::time::{Duration, Instant};

pub(super) const REMOTE: u8 = 1;
pub(super) const CLASSIC: u8 = 2;
const HOLD: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Action {
    #[default]
    None,
    Menu,
    Guest(u8),
}

#[derive(Default)]
pub(super) struct Press {
    held: bool,
    pending: Option<(Instant, u8)>,
}

impl Press {
    /// An absent sample cancels the gesture. While the Alchemii menu is open, its usual
    /// press-to-close behavior takes priority. A press interrupted by that menu is consumed.
    pub(super) fn step(&mut self, buttons: Option<u8>, guest: bool, now: Instant) -> Action {
        let Some(buttons) = buttons else {
            self.pending = None;
            return Action::None;
        };
        let was_held = std::mem::replace(&mut self.held, buttons != 0);
        if buttons == 0 {
            return match self.pending.take() {
                Some((start, buttons)) if guest => {
                    if now.duration_since(start) >= HOLD {
                        Action::Menu
                    } else {
                        Action::Guest(buttons)
                    }
                }
                _ => Action::None,
            };
        }
        if !guest {
            self.pending = None;
            return if was_held { Action::None } else { Action::Menu };
        }
        if !was_held {
            self.pending = Some((now, buttons));
        } else if let Some((start, pressed)) = &mut self.pending {
            if now.duration_since(*start) >= HOLD {
                self.pending = None;
                return Action::Menu;
            }
            *pressed |= buttons;
        }
        Action::None
    }
}

/// The sources belonging to one routed Remote. A device change cancels a pending press.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Real(ports::PortFeed),
    Mapped(ports::PortFeed, bool),
}

#[derive(Default)]
pub(super) struct Router {
    remote_held: bool,
    remotes: [Press; SLOTS],
    sources: [Option<Source>; SLOTS],
    guides: [Press; SLOTS],
}

pub(super) struct Sample<'a> {
    pub is_wii: bool,
    pub eligible: bool,
    pub menu_open: bool,
    pub pads: &'a [Option<PadSample>; SLOTS],
    pub ports: &'a ports::Resolved,
    pub extensions: &'a [RemoteExtension; SLOTS],
    pub now: Instant,
}

impl Router {
    pub fn sample(&mut self, state: &mut UiInput, sample: Sample<'_>) -> bool {
        let guest_home = sample.is_wii && state.guest_home;
        let to_guest = guest_home && !sample.menu_open;
        if state.paused || !sample.eligible {
            state.home_pulses = [0; SLOTS];
        }

        let mut menu = false;
        let mut held = false;
        for port in 0..SLOTS {
            let extension = state.remote_topology(port, sample.extensions[port]).0;
            let classic_active = sample.is_wii && extension == remote::ExtensionKind::Classic;
            let feed = sample.ports.remote[port];
            let raw_real = state.real_remotes[port].as_mut().map(|remote| {
                take_home(
                    &mut remote.buttons,
                    &mut remote.extension,
                    classic_active,
                    sample.is_wii,
                )
            });
            let raw_mapped = state.players[port].as_mut().map(|player| {
                let raw = take_home(
                    &mut player.remote_buttons,
                    &mut player.extension,
                    classic_active,
                    sample.is_wii,
                );
                let connected = match feed.main {
                    Some(ports::Feed::Gamepad(position)) => sample.pads[position].is_some(),
                    Some(ports::Feed::Dsu { .. }) => player.dsu_owns_remote,
                    _ => false,
                };
                (raw, connected)
            });
            held |= raw_real.unwrap_or(0) != 0 || raw_mapped.is_some_and(|(raw, _)| raw != 0);
            let (raw, source) = match (raw_real, raw_mapped) {
                (Some(raw), mapped) => (
                    Some(raw | mapped.filter(|_| feed.keyboard).map_or(0, |(raw, _)| raw)),
                    Some(Source::Real(feed)),
                ),
                (_, Some((raw, connected))) if connected || feed.keyboard => {
                    (Some(raw), Some(Source::Mapped(feed, connected)))
                }
                _ => (None, None),
            };
            let press = &mut self.remotes[port];
            if std::mem::replace(&mut self.sources[port], source) != source {
                press.step(None, to_guest, sample.now);
            }
            match press.step(raw.filter(|_| sample.eligible), to_guest, sample.now) {
                Action::Menu if guest_home => menu = true,
                Action::Guest(mask) => state.home_pulses[port] |= mask,
                _ => {}
            }
        }
        let was_held = std::mem::replace(&mut self.remote_held, held);
        let legacy_edge = held && !was_held;
        for (position, press) in self.guides.iter_mut().enumerate() {
            let raw = sample.pads[position]
                .filter(|_| sample.eligible)
                .map(|pad| u8::from(pad.values[alchemii_gui::pads::HOME] > 0.5) * REMOTE);
            match press.step(raw, to_guest, sample.now) {
                Action::Menu if guest_home => menu = true,
                Action::Guest(_) => add_guide_pulse(state, &sample, position),
                _ => {}
            }
        }
        let menu = if guest_home { menu } else { legacy_edge };
        if menu {
            state.home_pulses = [0; SLOTS];
        }
        menu
    }
}

/// The bootstrap snapshot runs before the host has begun tracking button gestures.
pub(super) fn clear_initial_input(players: &mut [Option<super::Player>; SLOTS], is_wii: bool) {
    for player in players.iter_mut().flatten() {
        take_home(
            &mut player.remote_buttons,
            &mut player.extension,
            false,
            is_wii,
        );
    }
}

fn take_home(
    buttons: &mut remote::Buttons,
    extension: &mut remote::ExtensionInput,
    classic_active: bool,
    is_wii: bool,
) -> u8 {
    let core = buttons.0 & remote::Buttons::HOME != 0;
    buttons.0 &= !remote::Buttons::HOME;
    let classic = classic_active && extension.classic_buttons & remote::ClassicButtons::HOME != 0;
    if is_wii {
        extension.classic_buttons &= !remote::ClassicButtons::HOME;
    }
    (u8::from(core) * REMOTE) | (u8::from(classic) * CLASSIC)
}

fn add_guide_pulse(state: &mut UiInput, sample: &Sample<'_>, position: usize) {
    let port = (0..SLOTS)
        .find(|&port| sample.ports.remote[port].main == Some(ports::Feed::Gamepad(position)))
        .or_else(|| {
            (0..SLOTS).find(|&port| {
                state.real_remotes[port].is_some()
                    || state.players[port].is_some_and(|player| player.has_remote)
            })
        });
    if let Some(port) = port {
        let extension = state.remote_topology(port, sample.extensions[port]).0;
        state.home_pulses[port] |= if extension == remote::ExtensionKind::Classic {
            CLASSIC
        } else {
            REMOTE
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_remote_classic_and_guide_home_to_the_sampled_port() {
        use super::super::Display;

        let now = Instant::now();
        let mut pads = [None; SLOTS];
        pads[0] = Some(PadSample::default());
        let mut ports = ports::Resolved::default();
        ports.remote[0].keyboard = true;
        ports.remote[1].main = Some(ports::Feed::Gamepad(0));
        ports.remote[3].main = Some(ports::Feed::Dsu {
            server: 0,
            slot: 0,
            target: ports::Port::remote(3),
        });
        let mut extensions = [RemoteExtension::default(); SLOTS];
        extensions[1].kind = remote::ExtensionKind::Classic;

        let mut state = UiInput {
            guest_home: true,
            ..UiInput::default()
        };
        state.players[1] = Some(Default::default());
        let mut router = Router::default();
        let step = |router: &mut Router, state: &mut UiInput, pads: &_, time, is_wii| {
            router.sample(
                state,
                Sample {
                    is_wii,
                    eligible: true,
                    menu_open: false,
                    pads,
                    ports: &ports,
                    extensions: &extensions,
                    now: time,
                },
            )
        };
        let assert_pulse = |state: &mut UiInput, port: usize, core: bool, classic: bool| {
            let mut display = Display::default();
            display.update_input(state);
            display.home_pulses = std::mem::take(&mut state.home_pulses);
            for (field, expected) in [(1, (core, classic)), (2, (false, false))] {
                display.latch_remotes(field, 0, None);
                let remote = display.latched_remotes[port].unwrap();
                assert_eq!(
                    (
                        remote.buttons.0 & remote::Buttons::HOME != 0,
                        remote.extension.classic_buttons & remote::ClassicButtons::HOME != 0
                    ),
                    expected
                );
            }
        };

        // A real Remote uses its own port even while a pad is routed elsewhere.
        let mut real = remote::Input::default();
        real.buttons.0 = remote::Buttons::HOME;
        state.real_remotes[2] = Some(real);
        assert!(!step(&mut router, &mut state, &pads, now, true));
        assert_eq!(state.real_remotes[2].unwrap().buttons.0, 0);
        assert!(!step(&mut router, &mut state, &pads, now, true));
        assert_pulse(&mut state, 2, true, false);

        // A mapped Classic HOME and the Guide button both use the Classic extension.
        state.players[1].as_mut().unwrap().extension.classic_buttons = remote::ClassicButtons::HOME;
        assert!(!step(&mut router, &mut state, &pads, now, true));
        assert_eq!(state.players[1].unwrap().extension.classic_buttons, 0);
        assert!(!step(&mut router, &mut state, &pads, now, true));
        assert_pulse(&mut state, 1, false, true);
        pads[0].as_mut().unwrap().values[alchemii_gui::pads::HOME] = 1.;
        assert!(!step(&mut router, &mut state, &pads, now, true));
        pads[0].as_mut().unwrap().values[alchemii_gui::pads::HOME] = 0.;
        assert!(!step(&mut router, &mut state, &pads, now, true));
        assert_pulse(&mut state, 1, false, true);

        // Keyboard and DSU HOME follow their own routed ports.
        state.players[0].as_mut().unwrap().remote_buttons.0 = remote::Buttons::HOME;
        state.players[3] = Some(super::super::Player {
            remote_buttons: remote::Buttons(remote::Buttons::HOME),
            dsu_owns_remote: true,
            ..Default::default()
        });
        assert!(!step(&mut router, &mut state, &pads, now, true));
        assert!(!step(&mut router, &mut state, &pads, now, true));
        assert_eq!(state.home_pulses, [REMOTE, 0, 0, REMOTE]);
        assert_pulse(&mut state, 0, true, false);

        // A saved Wii preference cannot take over a GameCube session.
        for _ in 0..2 {
            state.players[1].as_mut().unwrap().remote_buttons.0 = remote::Buttons::HOME;
            assert!(step(&mut router, &mut state, &pads, now, false));
            assert!(!step(&mut router, &mut state, &pads, now, false));
            assert_eq!(state.home_pulses, [0; SLOTS]);
        }
    }

    #[test]
    fn short_home_presses_reach_the_guest_and_holds_open_the_shell_once() {
        let now = Instant::now();
        for mask in [REMOTE, CLASSIC, REMOTE | CLASSIC] {
            let mut button = Press::default();
            assert_eq!(button.step(Some(mask), true, now), Action::None);
            assert_eq!(
                button.step(Some(0), true, now + Duration::from_millis(999)),
                Action::Guest(mask)
            );
            assert_eq!(button.step(Some(mask), true, now), Action::None);
            assert_eq!(
                button.step(Some(mask), true, now + Duration::from_millis(999)),
                Action::None
            );
            assert_eq!(button.step(Some(mask), true, now + HOLD), Action::Menu);
            // The session can see another held sample before and after the menu opens.
            assert_eq!(button.step(Some(mask), true, now + HOLD), Action::None);
            assert_eq!(button.step(Some(mask), false, now + HOLD), Action::None);
            assert_eq!(button.step(Some(0), false, now + HOLD), Action::None);
            assert_eq!(button.step(Some(0), true, now + HOLD), Action::None);
            assert_eq!(button.step(Some(mask), false, now + HOLD), Action::Menu);
        }
    }

    #[test]
    fn lost_samples_and_opening_the_shell_consume_a_pending_press() {
        let mut button = Press::default();
        let now = Instant::now();
        assert_eq!(button.step(Some(REMOTE), true, now), Action::None);
        assert_eq!(button.step(None, true, now), Action::None);
        assert_eq!(button.step(Some(REMOTE), true, now), Action::None);
        assert_eq!(button.step(Some(0), true, now), Action::None);

        assert_eq!(button.step(Some(REMOTE), true, now), Action::None);
        assert_eq!(button.step(Some(REMOTE), false, now), Action::None);
        assert_eq!(button.step(Some(0), true, now), Action::None);
        assert_eq!(button.step(Some(REMOTE), false, now), Action::Menu);
        assert_eq!(button.step(Some(0), false, now), Action::None);
    }
}
