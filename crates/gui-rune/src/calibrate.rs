//! The pointer calibration screen over the running game (the session's `CalibrationState`):
//! the reticle where the guest cursor tip should be, the still picture while the tip is
//! marked, and a panel with the stage's prompt and buttons. Clicks on the picture outside the
//! panel reach the game element and so the session, which takes them as the samples.

use crate::home_screen::Shell;
use crate::menu::control;
use crate::tokens::{self as ui, label};
use alchemii_gui::calibration::{CalibrationAction, CalibrationScreen, CalibrationStage};
use rune::{Color as C, El, Pixels, el};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::Arc;

/// How far one press of an arrow moves the reticle, as a share of the picture.
const NUDGE: f64 = 0.02;

/// The mark picture as Rune pixels, kept while the session shows the same picture.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) type MarkPixels = Option<(Arc<alchemii_gui::calibration::MarkPicture>, Pixels)>;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn mark_pixels(current: &mut MarkPixels, screen: Option<&CalibrationScreen>) {
    let wanted = screen.and_then(|screen| screen.mark.clone());
    match (&wanted, &*current) {
        (Some(mark), Some((shown, _))) if Arc::ptr_eq(mark, shown) => {}
        (Some(mark), _) => {
            let pixels = Pixels::from_rgba(mark.size[0], mark.size[1], mark.rgba.clone());
            *current = Some((mark.clone(), pixels));
        }
        (None, _) => *current = None,
    }
}

/// The step Escape takes on an open screen.
pub(crate) fn escape(screen: &CalibrationScreen) -> CalibrationAction {
    match screen.stage {
        CalibrationStage::Marking | CalibrationStage::MarkReady => CalibrationAction::MarkCancel,
        _ => CalibrationAction::Cancel,
    }
}

/// Whether the host cursor hides, so only the guest's cursor is seen.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn hides_cursor(screen: &CalibrationScreen) -> bool {
    matches!(
        screen.stage,
        CalibrationStage::Sampling
            | CalibrationStage::Probing
            | CalibrationStage::Marking
            | CalibrationStage::MarkReady
    )
}

pub(crate) fn view<S: Shell>(
    screen: &CalibrationScreen,
    mark: Option<&Pixels>,
    scale: Option<f32>,
    w: f32,
    h: f32,
) -> El {
    let tall = ui::tall(w, h);
    let u = if tall {
        w / 560.
    } else {
        (w / 1056.).min(h / 795.)
    };
    let colors = ui::palette();
    let [px, py, pw, ph] = screen.picture.map(|v| v / scale.unwrap_or(1.).max(0.25));
    let mut root = el().key("calibration").absolute(0., 0.).size(w, h);
    if screen.stage == CalibrationStage::MarkReady
        && let Some(pixels) = mark
    {
        root = root.child(
            el().key("calibration-mark")
                .pixels(pixels)
                .absolute(px, py)
                .size(pw, ph),
        );
    }
    if let Some([tx, ty]) = screen.target
        && scale.is_some()
    {
        let (cx, cy) = (px + tx as f32 * pw, py + ty as f32 * ph);
        for (width, color) in [(4., C::BLACK), (2., C::WHITE)] {
            let long = 20. + width;
            root = root
                .child(
                    el().absolute(cx - long / 2., cy - width / 2.)
                        .size(long, width)
                        .fill(color),
                )
                .child(
                    el().absolute(cx - width / 2., cy - long / 2.)
                        .size(width, long)
                        .fill(color),
                );
        }
    }
    // The panel stays clear of the reticle: at the top unless the target is in the top half.
    let top = screen.target.is_none_or(|[_, y]| y > 0.5);
    let wide = screen.automatic && screen.stage == CalibrationStage::Preview;
    // The buttons go on in a new row where the panel is full.
    let mut buttons = Vec::new();
    // Automatic calibration finds the target itself.
    if screen.stage == CalibrationStage::Sampling
        && !screen.automatic
        && let Some([tx, ty]) = screen.target
    {
        let nudge = |dx: f64, dy: f64| {
            CalibrationAction::Target([(tx + dx).clamp(0.05, 0.95), (ty + dy).clamp(0.05, 0.95)])
        };
        for (key, name, action) in [
            ("calibration-left", "◀", nudge(-NUDGE, 0.)),
            ("calibration-right", "▶", nudge(NUDGE, 0.)),
            ("calibration-up", "▲", nudge(0., -NUDGE)),
            ("calibration-down", "▼", nudge(0., NUDGE)),
        ] {
            buttons.push((key.to_owned(), name, 64., action));
        }
    }
    for (action, name) in screen.actions() {
        let width = (name.chars().count() as f32 * 12. + 56.).max(128.);
        let key = format!("calibration-{}", name.to_lowercase().replace(' ', "-"));
        buttons.push((key, name, width, action));
    }
    // The preview's many buttons widen the panel; a few leave it small.
    let row: f32 = buttons.iter().map(|(_, _, width, _)| width + 12.).sum();
    let units = if tall {
        528.
    } else if wide {
        (row + 36.).clamp(720., 1024.)
    } else {
        720.
    };
    let (mut x, mut row) = (24., 120.);
    let buttons: Vec<_> = buttons
        .into_iter()
        .map(|(key, name, width, action)| {
            if x + width > units - 24. {
                (x, row) = (24., row + 68.);
            }
            let spot = [x, row];
            x += width + 12.;
            (key, name, width, action, spot)
        })
        .collect();
    let panel_w = units * u;
    let panel_h = (row + 76.) * u;
    let y = if top { 16. * u } else { h - panel_h - 16. * u };
    let mut panel = el()
        .key("calibration-panel")
        .absolute(16. * u, y)
        .size(panel_w, panel_h)
        .radius(24. * u)
        .fill(C::srgb(colors.paper).alpha(0.94))
        .border(ui::BORDER * u, C::srgb(colors.accent))
        .shadow(4. * u, 12. * u, C::srgba(0x14243246))
        .cursor(if cfg!(target_os = "macos") {
            rune::Cursor::Default
        } else {
            crate::art::NORMAL
        })
        .hit()
        .child(
            label(screen.prompt.clone(), ui::BODY * u)
                .color(C::srgb(colors.ink))
                .absolute(24. * u, 18. * u)
                .max_w(panel_w - 48. * u)
                .wrap(),
        );
    if !screen.status.is_empty() {
        panel = panel.child(
            label(screen.status.clone(), ui::NOTE * u)
                .color(C::srgb(colors.muted))
                .absolute(24. * u, 84. * u)
                .max_w(panel_w - 48. * u)
                .truncate(),
        );
    }
    for (key, name, width, action, [x, y]) in buttons {
        let pill = ui::interactive(ui::pill(name, width, 56., ui::ACTION, u))
            .key(key)
            .absolute(x * u, y * u);
        let button = control(pill, name, move |s: &mut S| s.calibration_action(action));
        #[cfg(target_os = "macos")]
        let button = button.cursor(rune::Cursor::Pointer);
        panel = panel.child(button);
    }
    root.child(panel)
}
