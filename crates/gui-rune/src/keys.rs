//! Rune keys under the binding names the desktop mapping uses (the names winit keys get in
//! `alchemii_runtime::desktop::window::key_name`): the unmodified character lowercased, or a
//! special key's name.

use rune::{Key, Modifier};

pub fn name(key: &Key) -> Option<String> {
    Some(match key {
        Key::Text(text) if text == " " => "space".into(),
        Key::Text(text) => text.to_lowercase(),
        Key::Left => "left".into(),
        Key::Right => "right".into(),
        Key::Up => "up".into(),
        Key::Down => "down".into(),
        Key::Tab => "tab".into(),
        Key::Enter => "return".into(),
        Key::Escape => "escape".into(),
        Key::Backspace => "backspace".into(),
        Key::Function(n @ 1..=12) => format!("f{n}"),
        Key::Modifier {
            modifier: Modifier::ShiftLeft,
            ..
        } => "shift_left".into(),
        Key::Modifier {
            modifier: Modifier::ShiftRight,
            ..
        } => "shift_right".into(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_use_the_binding_names() {
        assert_eq!(name(&Key::Text("X".into())).as_deref(), Some("x"));
        assert_eq!(name(&Key::Text(" ".into())).as_deref(), Some("space"));
        assert_eq!(name(&Key::Enter).as_deref(), Some("return"));
        assert_eq!(name(&Key::Function(5)).as_deref(), Some("f5"));
        assert_eq!(name(&Key::Home), None);
        let shift = Key::Modifier {
            modifier: Modifier::ShiftLeft,
            pressed: true,
        };
        assert_eq!(name(&shift).as_deref(), Some("shift_left"));
    }
}
