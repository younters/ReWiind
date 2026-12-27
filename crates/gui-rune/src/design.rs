//! Design captures: `ALCHEMII_DESIGN=<dir> cargo test -p alchemii-gui-rune -- --ignored design`
//! renders each screen through Rune's CPU painter into `<dir>/<name>.png`, for looking at the
//! views while styling them. Not a gate.

use crate::theme::{Accent, Appearance};
use rune::Runtime;
use std::path::PathBuf;

/// Where captures go, when asked for.
pub(crate) fn dir() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("ALCHEMII_DESIGN")?);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// Art is already decoded in capture runs. Advance Rune’s animation clock without sleeping.
pub(crate) fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
}

/// Writes the window (the element keyed `window`) to `<dir>/<name>.png`.
pub(crate) fn capture<S: 'static>(rt: &mut Runtime<S>, dir: &std::path::Path, name: &str) {
    settle(rt);
    frame(rt, dir, name);
}

/// Sample real Rune presentation frames without waiting for wall time.
pub(crate) fn sequence<S: 'static>(rt: &mut Runtime<S>, dir: &std::path::Path, name: &str) {
    for i in 0..6 {
        for _ in 0..if i == 0 { 1 } else { 7 } {
            rt.frame(1. / 120.);
        }
        frame(rt, dir, &format!("{name}-{i}"));
    }
    settle(rt);
}

fn frame<S: 'static>(rt: &mut Runtime<S>, dir: &std::path::Path, name: &str) {
    let pixels = rt.capture_subtree_pixels("window").expect("capture");
    let (w, h, rgba) = pixels.to_rgba().expect("pixels");
    let file = std::fs::File::create(dir.join(format!("{name}.png"))).expect("png file");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    encoder.set_compression(png::Compression::Fast);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .and_then(|mut writer| writer.write_image_data(&rgba))
        .expect("png");
}

/// Looks to capture besides the light blue: name, appearance and accent.
pub(crate) const LOOKS: [(&str, (Appearance, Accent)); 4] = [
    ("dark", (Appearance::Dark, Accent::Blue)),
    ("dark-red", (Appearance::Dark, Accent::Red)),
    ("dark-green", (Appearance::Dark, Accent::Green)),
    ("light-orange", (Appearance::Light, Accent::Orange)),
];

/// Every window shape the menu must hold: name, width, height.
pub(crate) const SHAPES: [(&str, f32, f32); 10] = [
    ("4x3", 1024., 768.),
    ("16x10", 1280., 800.),
    ("16x9", 1280., 720.),
    ("21x9", 1720., 720.),
    ("32x9", 2560., 720.),
    ("small", 640., 400.),
    ("vga", 640., 480.),
    ("square", 800., 800.),
    ("tablet", 768., 1024.),
    ("phone", 390., 844.),
];

/// Every button on the screen lies inside the window and off every other button.
pub(crate) fn buttons_fit<S: 'static>(rt: &Runtime<S>, w: f32, h: f32, what: &str) {
    let all = rt.elements();
    let up = |from: usize| std::iter::successors(Some(from), |&i| all[i].parent);
    let layer = crate::screens::layer(&all);
    let buttons: Vec<_> = (0..all.len())
        .filter(|&i| layer.is_none_or(|layer| up(i).any(|i| i == layer)))
        .map(|i| &all[i])
        .filter(|e| e.role == "button" && !e.exiting)
        .collect();
    assert!(!buttons.is_empty(), "{what}: no buttons");
    for (n, a) in buttons.iter().enumerate() {
        let [x, y, aw, ah] = a.rect;
        assert!(
            x >= -0.6 && y >= -0.6 && x + aw <= w + 0.6 && y + ah <= h + 0.6,
            "{what}: {:?} leaves the window: {:?}",
            a.key,
            a.rect
        );
        for b in &buttons[n + 1..] {
            let [bx, by, bw, bh] = b.rect;
            let apart =
                x + aw <= bx + 1. || bx + bw <= x + 1. || y + ah <= by + 1. || by + bh <= y + 1.;
            assert!(apart, "{what}: {:?} and {:?} overlap", a.key, b.key);
        }
    }
}
