//! How "Connect a phone" looks in the settings' frame.

use super::{Ask, BLOCKED};
use crate::controllers::Field;
use crate::frame::{Act, Frame, Knob, knob, place};
use crate::host::dsu::{DEFAULT_PORT, DsuPose};
use crate::settings::view::{Block, Group, INSET, Layout, button, line, pills, setting};
use crate::settings::{Host, Settings, with};
use crate::tokens::{self as ui, label};
use rune::{Color as C, El, Tx, el};
use std::rc::Rc;

fn ask<H: Host>(ask: Ask) -> impl Fn(&mut H) + 'static {
    with(move |t| t.phone.ask = Some(ask))
}

pub(crate) fn page<'a, H: Host>(
    s: &'a H,
    settings: &'a Settings,
    f: Frame,
    out: &mut Layout<'a, H>,
) {
    let phone = &settings.phone;
    let mut group = Group::tray(f.tall);
    group.gap = 14.;
    let again = if let Some((server, slot)) = settings.phone_row() {
        let status = settings.status.get(server);
        let receiving = status.is_some_and(|status| status.receiving);
        let headline = if receiving {
            "Connected — press a button on your phone"
        } else {
            "Waiting for your phone. Keep the app open."
        };
        group
            .blocks
            .push(line(f, headline, ui::BODY, "phone-status"));
        let active = status
            .map(|status| status.slots[slot].activity)
            .unwrap_or_default();
        group.blocks.push(Block::new(56., move |f, y| {
            let gap = 12.;
            let width = ((f.width - 2. * INSET - 2. * gap) / 3.).min(220.);
            let left = (f.width - 3. * width - 2. * gap) / 2.;
            [
                ("Buttons", "phone-buttons", active.buttons),
                ("Sticks", "phone-sticks", active.sticks),
                ("Motion", "phone-motion", active.motion),
            ]
            .into_iter()
            .enumerate()
            .map(|(n, (name, key, on))| {
                let rect = f.rect(left + n as f32 * (width + gap), y, width, 56.);
                light(name, on && receiving, rect, f.u).key(key)
            })
            .collect()
        }));
        let player = settings.dsu[server].slots[slot].target.player;
        let plays = format!("It is player {player}, in Wii and GameCube games.");
        group.blocks.push(line(f, &plays, 20., "phone-player"));
        let (value, other) = match phone.pose {
            DsuPose::Pointing => ("Pointing at the screen", DsuPose::Sideways),
            DsuPose::Sideways => ("Sideways", DsuPose::Pointing),
        };
        let letters = if settings.dsu[server].slots[slot].a_at_bottom() {
            "Like a Wii Remote"
        } else {
            "B below, A right"
        };
        for (key, name, value, help, turns, does) in [
            (
                "phone-pose",
                "How you hold it",
                value,
                "Pointing: its far edge toward the screen. Sideways: like a Remote held in both \
                 hands.",
                true,
                Ask::Pose(other),
            ),
            (
                "phone-level",
                "Tilts the wrong way?",
                "Lay it flat and press",
                "Lay the phone flat with its screen up, then press.",
                false,
                Ask::Level,
            ),
            (
                "phone-buttons-swap",
                "Its A and B buttons",
                letters,
                "Change this if A and B do each other's job.",
                true,
                Ask::SwapButtons,
            ),
        ] {
            group.blocks.push(setting(f, name, "", move |u, rect| {
                let k = Knob {
                    key,
                    name,
                    value,
                    size: 20.,
                    help: Some(help),
                    ..Knob::default()
                };
                let act: Act<H> = if turns {
                    Act::Turn(Rc::new(move |s, _| ask(does)(s)))
                } else {
                    Act::Press(Rc::new(move |s, _: &mut Tx| ask(does)(s)))
                };
                knob(s, u, &k, rect, act)
            }));
        }
        "Another phone"
    } else {
        let found = &phone.seen.found;
        group.blocks.push(line(
            f,
            "Open the DSU controller app on your phone.",
            ui::NOTE,
            "phone-step-0",
        ));
        group.blocks.push(line(
            f,
            "Keep the phone on the same Wi-Fi as this computer.",
            ui::NOTE,
            "phone-step-1",
        ));
        let status = match (found.len(), phone.seen.finished) {
            (1, _) => "Found your phone. Press it to connect.",
            (2.., _) => "Press your phone to connect it.",
            (0, false) => "Looking for phones…",
            (0, true) if phone.seen.blocked => BLOCKED,
            (0, true) => "No phone found. Check the app and the Wi-Fi, then scan again.",
        };
        group.blocks.push(line(f, status, ui::BODY, "phone-status"));
        // One phone in the middle, more in two columns.
        let list = found
            .iter()
            .enumerate()
            .take(6)
            .map(|(n, phone)| {
                let address = match phone.port {
                    DEFAULT_PORT => phone.host.clone(),
                    port => format!("{}:{port}", phone.host),
                };
                button(
                    format!("phone-found-{n}"),
                    format!("Connect   ·   {address}"),
                    ask(Ask::Connect(n)),
                )
            })
            .collect::<Vec<_>>();
        let columns = if f.tall || list.len() == 1 { 1 } else { 2 };
        group.blocks.extend(pills(s, f, INSET, columns, list));
        let typing = settings
            .typing
            .is_some_and(|(_, field)| field == Field::Phone);
        let shown = match (typing, phone.address.is_empty()) {
            (true, _) => format!("{}|", phone.address),
            (false, true) => "192.168.…".into(),
            (false, false) => phone.address.clone(),
        };
        let name = "Or type the address the app shows";
        group.blocks.push(setting(f, name, "", move |u, rect| {
            let k = Knob {
                key: "phone-address",
                name: "The address the app shows",
                value: &shown,
                size: ui::NOTE,
                pending: typing,
                ..Knob::default()
            };
            let start = |s: &mut H, _: &mut Tx| with(|t| t.typing = Some((0, Field::Phone)))(s);
            knob(s, u, &k, rect, Act::Press(Rc::new(start)))
        }));
        if !phone.address.is_empty() {
            out.right = Some(button("phone-connect", "Connect", ask(Ask::Address)));
        }
        "Scan again"
    };
    out.groups.push(group);
    out.middle = Some(button("phone-scan", again, ask(Ask::Scan)));
}

impl Settings {
    /// What the page last did, or why it couldn't.
    pub(crate) fn phone_note(&self) -> Option<String> {
        self.phone.note.clone()
    }
}

/// A light that is on while `name` arrives; its mark shows it without the colour.
fn light(name: &str, on: bool, rect: [f32; 4], u: f32) -> El {
    let p = ui::palette();
    let radius = rect[3] / 2.;
    let face = if on {
        ui::chosen(el(), rect[3], u)
    } else {
        ui::sunk(el(), p.field, u).border(ui::RIM * u, ui::rim())
    };
    let text = format!("{} {name}", if on { "●" } else { "○" });
    let words = if on {
        ui::chosen_label(text, 20. * u)
    } else {
        label(text, 20. * u).color(C::srgb(p.muted))
    };
    place(face, rect).radius(radius).center().child(words)
}
