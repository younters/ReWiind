//! Durations in seconds. Rune owns interpolation and stops scheduling frames
//! at rest. The only repeating tracks belong to visible, active indicators.
use rune::{Color, Curve, Easing, El, LoopSpec, Spring, Transition, el};

#[cfg(not(target_arch = "wasm32"))]
pub const HANDOFF: f64 = 0.20;
pub const GLIDE: Curve = Curve::tween(0.29, Easing::EASE_IN_OUT);
pub const RISE: Curve = Curve::tween(0.22, Easing::EASE_OUT);
pub const FADE: Curve = Curve::tween(0.15, Easing::EASE_OUT);
pub const TAP: Curve = Curve::tween(0.075, Easing::EASE_OUT);
pub const RELEASE: Spring = Spring::new(0.24, 0.20);
/// A control or balloon popping up: quick, with a light spring.
pub const POP: Spring = Spring::new(0.26, 0.26);
/// A page sliding to rest with a gentle settle.
pub const PAGE: Spring = Spring::new(0.42, 0.12);
/// The page under a dragging finger: tight enough to feel attached.
pub const TRACK: Spring = Spring::new(0.06, 0.);
/// The HOME bars. No overshoot, or the screen's edge would show behind them.
pub const SHEET: Spring = Spring::new(0.34, 0.);
/// How much the hand grows over something selectable.
#[cfg(target_os = "macos")]
pub const LIFT: f32 = 1.12;
/// Between one tile and the next when the menu first shows them, in seconds.
pub const STAGGER: f32 = 0.022;
/// How strongly the neighbouring page's slice shows, at rest and when pointed at.
pub const PEEK: f32 = 0.5;
pub const NEAR: f32 = 0.8;
/// How long a page leans past the edge before it springs back.
pub const LEAN: std::time::Duration = std::time::Duration::from_millis(70);
pub const CUT: Curve = Curve::tween(0., Easing::EASE_OUT);

pub fn reduced() -> bool {
    crate::theme::reduced()
}

pub fn respect_preference(e: El) -> El {
    if reduced() { e.instant_changes() } else { e }
}

pub fn enter(e: El, effect: Transition, curve: Curve) -> El {
    if reduced() {
        return e.transition(Transition::none());
    }
    e.transition(Transition::asymmetric(effect, Transition::identity()))
        .transition_motion(curve, CUT)
}

pub fn page(e: El, u: f32) -> El {
    enter(
        e,
        Transition::opacity().combined(Transition::offset(0., 14. * u)),
        RISE,
    )
}

pub fn bar(e: El, y: f32) -> El {
    if reduced() {
        return e.transition(Transition::none());
    }
    e.transition(Transition::offset(0., y))
        .transition_motion(SHEET, RISE)
}

pub fn interactive(e: El) -> El {
    let e = e
        .hover_border(Color::srgb(super::palette().glow))
        .hover_brightness(1.045);
    if reduced() {
        return e.hover_motion(CUT, CUT);
    }
    e.hover_scale(1.045)
        .hover_motion(POP, FADE)
        .press_scale(0.955)
        .press_motion(TAP, RELEASE)
}

/// A tile under the pointer: it answers at once and grows a little more than a button.
pub fn tile(e: El) -> El {
    if reduced() {
        e
    } else {
        e.hover_scale(1.06).hover_motion(POP, FADE)
    }
}

/// A dialog's card, or a balloon label, growing into place.
pub fn dialog(e: El) -> El {
    enter(
        e,
        Transition::opacity().combined(Transition::scale(0.9)),
        POP.into(),
    )
}

/// A page's buttons coming up together.
pub fn buttons(e: El) -> El {
    if reduced() {
        return e.transition(Transition::none());
    }
    e.transition(Transition::asymmetric(
        Transition::opacity().combined(Transition::scale(0.95)),
        Transition::opacity(),
    ))
    .transition_motion(POP, FADE)
}

/// The curve pages move on: tight while a finger holds them.
pub fn pages(held: bool) -> Curve {
    if reduced() {
        CUT
    } else if held {
        Curve::Spring(TRACK)
    } else {
        Curve::Spring(PAGE)
    }
}

/// A single pulse when entering the arrow. No resting loop.
pub fn arrow(e: El) -> El {
    if reduced() {
        e
    } else {
        e.hover_scale(1.14).hover_motion(POP, FADE)
    }
}

pub fn glow(e: El, [w, h]: [f32; 2], radius: f32, u: f32) -> El {
    let color = Color::srgb(super::palette().glow);
    let ring = el()
        .key("glow")
        .absolute(0., 0.)
        .size(w, h)
        .radius(radius)
        .border(2.5 * u, color)
        .shadow_outside()
        .shadow(0., 10. * u, color.alpha(0.75))
        .group_opacity(0., 1.);
    e.hover_group_pointer().child(ring)
}

pub fn zoom(e: El, slot: usize) -> El {
    if reduced() {
        return e.transition(Transition::none());
    }
    e.matched(format!("channel-{slot}")).matched_motion(GLIDE)
}

pub fn spinner(e: El) -> El {
    if reduced() {
        e
    } else {
        e.looping(LoopSpec::rotation(0.86))
    }
}

pub fn adjust() -> Curve {
    if reduced() { CUT } else { FADE }
}
pub fn round(e: El, u: f32) -> El {
    let ring = el()
        .key("dock-glow")
        .absolute(5. * u, 5. * u)
        .size(114. * u, 114. * u)
        .radius(57. * u)
        .shadow_outside()
        .shadow(0., 14. * u, Color::srgb(super::palette().glow))
        .group_opacity(0., 1.);
    e.hover_group_pointer().child(ring)
}

pub fn overlay(e: El) -> El {
    if reduced() {
        return e.transition(Transition::none());
    }
    e.transition(Transition::opacity())
        .transition_motion(FADE, FADE)
}

#[cfg(target_os = "macos")]
pub const TILT: Spring = Spring::new(0.13, 0.12);

#[cfg(target_arch = "wasm32")]
pub fn canvas(e: El) -> El {
    if reduced() {
        return e.transition(Transition::none());
    }
    e.transition(Transition::asymmetric(
        Transition::identity(),
        Transition::scale(1.18).combined(Transition::opacity()),
    ))
    .transition_motion(CUT, FADE)
}
