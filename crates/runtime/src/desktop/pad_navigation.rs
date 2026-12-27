//! Gamepad navigation for the shell's menus: the shared `alchemii_gui::pads` navigation, fed
//! this shell's controller samples.

use super::host::Navigate as PadStep;
use super::pads::PadSample;
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;

/// The shared menu navigation (`alchemii_gui::pads`), fed this shell's controller samples.
#[derive(Default)]
pub(super) struct PadNavigation {
    shared: alchemii_gui::pads::PadNavigation,
    epoch: Option<Instant>,
}

impl PadNavigation {
    /// The navigation inputs for this sample of every connected controller.
    pub fn step(&mut self, samples: &[Option<PadSample>], now: Instant) -> Vec<PadStep> {
        let epoch = *self.epoch.get_or_insert(now);
        self.shared
            .step(
                samples.iter().flatten().map(|sample| &sample.values[..]),
                now.saturating_duration_since(epoch),
            )
            .into_iter()
            .map(navigate)
            .collect()
    }
}

/// The shared step as the link's.
pub(super) fn navigate(step: alchemii_gui::pads::Navigate) -> PadStep {
    use alchemii_gui::pads::Navigate as Shared;
    match step {
        Shared::Left => PadStep::Left,
        Shared::Right => PadStep::Right,
        Shared::Up => PadStep::Up,
        Shared::Down => PadStep::Down,
        Shared::Select => PadStep::Select,
        Shared::Back => PadStep::Back,
        Shared::Menu => PadStep::Menu,
        Shared::PageLeft => PadStep::PageLeft,
        Shared::PageRight => PadStep::PageRight,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn controller_navigation_repeats_after_a_delay_and_starts_once() {
        let mut navigation = PadNavigation::default();
        let start = Instant::now();
        let mut right = PadSample::default();
        right.values[6] = 1.0;
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(navigation.step(&[Some(right)], at(0)), [PadStep::Right]);
        assert!(navigation.step(&[Some(right)], at(300)).is_empty());
        assert_eq!(navigation.step(&[Some(right)], at(400)), [PadStep::Right]);
        assert_eq!(navigation.step(&[Some(right)], at(520)), [PadStep::Right]);
        assert!(navigation.step(&[None], at(530)).is_empty());
        let mut a = PadSample::default();
        a.values[0] = 1.0;
        assert_eq!(navigation.step(&[Some(a)], at(600)), [PadStep::Select]);
        assert!(navigation.step(&[Some(a)], at(2000)).is_empty());
        let mut b = PadSample::default();
        b.values[1] = 1.0;
        assert_eq!(navigation.step(&[Some(b)], at(2100)), [PadStep::Back]);
        assert!(navigation.step(&[Some(b)], at(3000)).is_empty());
    }
}
