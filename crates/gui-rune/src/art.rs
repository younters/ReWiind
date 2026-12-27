//! Original channel artwork and the shared native and web pointer.

use crate::{
    theme::{self, Accent},
    tokens,
};
use rune::{Cursor, Image, ImageCache, Pixels};
use std::cell::Cell;

#[derive(Clone, Copy)]
pub(crate) enum Picture {
    Dock,
    Mail,
    Options,
    Disc,
    Twin,
    Arrow,
    Sd,
    Lines,
    House,
    #[cfg(target_os = "macos")]
    Hand,
    #[cfg(target_os = "macos")]
    HandSelect,
    #[cfg(target_os = "macos")]
    HandPress,
}

const PICTURES: &[&[u8]] = &[
    include_bytes!("../art/dock.png"),
    include_bytes!("../art/mail.png"),
    include_bytes!("../art/options.png"),
    include_bytes!("../art/disc.png"),
    include_bytes!("../art/twin.png"),
    include_bytes!("../art/arrow.png"),
    include_bytes!("../art/sd.png"),
    include_bytes!("../art/lines.png"),
    include_bytes!("../art/house.png"),
    #[cfg(target_os = "macos")]
    include_bytes!("../art/pointer.png"),
    #[cfg(target_os = "macos")]
    include_bytes!("../art/select.png"),
    #[cfg(target_os = "macos")]
    include_bytes!("../art/pressed.png"),
];

pub(crate) struct Art {
    images: Vec<Artwork>,
}

impl Art {
    pub fn load(cache: &ImageCache) -> Self {
        let art = Art {
            images: PICTURES
                .iter()
                .enumerate()
                .map(|(i, bytes)| Artwork {
                    source: cache.load(*bytes),
                    surface: match i {
                        i if i == Picture::Dock as usize => Surface::Dock,
                        i if i == Picture::Disc as usize => Surface::Disc,
                        i if i <= Picture::Options as usize => Surface::Button,
                        _ => Surface::Icon,
                    },
                    pixels: Pixels::new(),
                    look: Cell::new(None),
                })
                .collect(),
        };
        #[cfg(all(test, not(target_arch = "wasm32")))]
        if std::env::var_os("REWIIND_DESIGN").is_some() {
            for image in &art.images {
                image.source.wait().expect("decode design artwork");
            }
        }
        art
    }

    /// Waits for the pictures, which take a few milliseconds to decode, so that the first frame
    /// has them all.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn finish(&self) {
        for image in &self.images {
            if let Err(error) = image.source.wait() {
                eprintln!("menu artwork: {error}");
            }
        }
    }

    pub fn image(&self, picture: Picture) -> &Artwork {
        &self.images[picture as usize]
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Surface {
    Dock,
    Disc,
    Button,
    Icon,
}

/// The pictures are drawn for the light surfaces in blue. Another accent turns their blue
/// parts to its hue. In the dark the silver surfaces are shaded again from their own outlines:
/// the same light from above on a dark material.
pub(crate) struct Artwork {
    source: Image,
    surface: Surface,
    pixels: Pixels,
    look: Cell<Option<(bool, Accent)>>,
}

impl Artwork {
    pub fn pixels(&self) -> &Pixels {
        let look = (theme::dark(), theme::accent());
        // Rune draws a decoded picture over 512 pixels only once a worker has uploaded it, and
        // forgets it whenever it is off screen: after a game the menu came back without its
        // dock. A copy of our own goes up with the frame that draws it.
        if look == (false, Accent::Blue) && self.surface != Surface::Dock {
            return self.source.pixels();
        }
        if self.look.get() != Some(look) {
            // Wait for the image cache's asynchronous decode. Keep one recoloured
            // copy, independent of how many times the user switches themes.
            let Some((w, h, mut bytes)) = self.source.pixels().to_rgba() else {
                return self.source.pixels();
            };
            match self.surface {
                _ if look == (false, Accent::Blue) => {}
                Surface::Dock if look.0 => dark_dock(w as usize, &mut bytes),
                Surface::Disc if look.0 => dark_disc(w as usize, &mut bytes),
                Surface::Button if look.0 => dark_button(w as usize, h as usize, &mut bytes),
                _ => recolour(&mut bytes),
            }
            self.pixels.set(w, h, bytes);
            self.look.set(Some(look));
        }
        &self.pixels
    }
}

type Rgb = [f32; 3];

fn rgb(hex: u32) -> Rgb {
    let [_, r, g, b] = hex.to_be_bytes();
    [r, g, b].map(|c| f32::from(c) / 255.)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let t = t.clamp(0., 1.);
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

const BLACK: Rgb = [0.; 3];

/// 0 below `from`, 1 above `to`, eased between them.
fn smooth(from: f32, to: f32, v: f32) -> f32 {
    let t = ((v - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn unpack(px: &[u8; 4]) -> Rgb {
    [px[0], px[1], px[2]].map(|c| f32::from(c) / 255.)
}

/// Writes `color`, dithered so that a long dark ramp shows no steps.
fn put(px: &mut [u8; 4], color: Rgb, x: usize, y: usize) {
    let noise = (52.982_918 * (0.067_110_56 * x as f32 + 0.005_837_15 * y as f32).fract()).fract();
    for (out, c) in px.iter_mut().zip(color) {
        *out = (c.clamp(0., 1.) * 255. + noise) as u8;
    }
}

/// How much of a pixel is the artwork's blue: 0 for its slightly blue greys.
fn blueness(c: Rgb) -> f32 {
    smooth(0.14, 0.24, c[2] - c[0])
}

/// The blue `c` in the accent's hue, as light and as pale as it was.
fn tinted(c: Rgb) -> Rgb {
    let hsv = |[r, g, b]: Rgb| {
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let span = max - min;
        let hue = if span <= 0. {
            0.
        } else if max == r {
            ((g - b) / span).rem_euclid(6.)
        } else if max == g {
            (b - r) / span + 2.
        } else {
            (r - g) / span + 4.
        };
        [hue, if max > 0. { span / max } else { 0. }, max]
    };
    let [hue, strength, _] = hsv(rgb(tokens::palette().accent));
    let [_, s, v] = hsv(c);
    // A greyer accent keeps its greyness; the vivid ones keep the picture's own strength.
    let s = s * (strength / 0.75).min(1.);
    let part = |n: f32| {
        let k = (n + hue).rem_euclid(6.);
        v - v * s * k.min(4. - k).clamp(0., 1.)
    };
    [part(5.), part(3.), part(1.)]
}

fn recolour(bytes: &mut [u8]) {
    if theme::accent() == Accent::Blue {
        return;
    }
    for px in bytes.as_chunks_mut::<4>().0 {
        let c = unpack(px);
        let blue = blueness(c);
        if px[3] > 0 && blue > 0. {
            for (out, c) in px.iter_mut().zip(mix(c, tinted(c), blue)) {
                *out = (c * 255. + 0.5) as u8;
            }
        }
    }
}

/// A light surface's pixel with the lights turned down. Its blue parts keep their light.
fn dimmed(c: Rgb, gain: f32) -> Rgb {
    let v = tokens::dusk(c[0] * 0.3 + c[1] * 0.59 + c[2] * 0.11) * gain;
    mix([v * 0.98, v, v * 1.05], tinted(c), blueness(c))
}

/// The dock as it was drawn, on a dark material.
fn dark_dock(w: usize, bytes: &mut [u8]) {
    for (i, px) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        if px[3] > 0 {
            put(px, dimmed(unpack(px), 1.05), i % w, i / w);
        }
    }
}

/// A round button as it was drawn, on a dark material. Its symbol is the one thing that turns
/// from dark to light, and its shadow stays one.
fn dark_button(w: usize, h: usize, bytes: &mut [u8]) {
    let px = bytes.as_chunks_mut::<4>().0;
    let ring = |i: usize| px[i][3] > 200 && blueness(unpack(&px[i])) > 0.5;
    let (mut min, mut max) = ([w, h], [0, 0]);
    for i in (0..w * h).filter(|&i| ring(i)) {
        let at = [i % w, i / w];
        for n in 0..2 {
            min[n] = min[n].min(at[n]);
            max[n] = max[n].max(at[n]);
        }
    }
    let r = (max[0] - min[0] + 1) as f32 / 2.;
    let center = [0, 1].map(|n| (min[n] + max[n]) as f32 / 2.);
    let ink = rgb(0xd9dce0);
    for (i, px) in px.iter_mut().enumerate() {
        if px[3] == 0 {
            continue;
        }
        let (x, y) = (i % w, i / w);
        let c = unpack(px);
        let from = (x as f32 - center[0]).hypot(y as f32 - center[1]);
        let symbol = if from < r * 0.8 && blueness(c) == 0. {
            smooth(0.82, 0.62, c[0])
        } else {
            0.
        };
        let face = mix(dimmed(c, 1.25), BLACK, smooth(r, r + 1.5, from));
        put(px, mix(face, ink, symbol), x, y);
    }
}

/// The disc over a dark face, with its reflection.
fn dark_disc(w: usize, bytes: &mut [u8]) {
    let top = rgb(tokens::palette().face);
    let base = rgb(tokens::channel_palette().base);
    let h = bytes.len() / 4 / w;
    for (i, px) in bytes.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (i % w, i / w);
        let light = unpack(px)[0];
        let from = |cy: f32| 101. - (x as f32 - 252.).hypot(y as f32 - cy);
        let (disc, mirror) = (from(129.5), from(349.5));
        let fall = y as f32 / h as f32;
        let mut face = mix(top, base, fall);
        // The shadow the disc stands in.
        face = mix(face, BLACK, 0.45 * smooth(-34., 0., from(136.)));
        let silver = mix(rgb(0x4d5056), rgb(0xd9dce1), smooth(0.68, 1., light));
        let hole = smooth(24., 26., 101. - disc);
        face = mix(face, silver, smooth(-0.7, 0.7, disc) * hole);
        face = mix(face, silver, 0.16 * smooth(-0.7, 0.7, mirror));
        put(px, face, x, y);
    }
}

// AppKit owns the content view's cursor rectangle. The hand is drawn by
// the window itself on macOS, including during a drag across its boundary.
#[cfg(target_os = "macos")]
pub(crate) const NORMAL: Cursor = Cursor::Hidden;
#[cfg(target_os = "macos")]
pub(crate) const SELECT: Cursor = Cursor::Hidden;
#[cfg(all(target_os = "macos", test))]
pub(crate) const PRESSED: Cursor = Cursor::Hidden;

#[cfg(not(target_os = "macos"))]
const fn hand(bytes: &'static [u8], hot: [f32; 2]) -> Cursor {
    Cursor::Image(rune::CursorImage::png(bytes, hot))
}

#[cfg(not(target_os = "macos"))]
pub(crate) const NORMAL: Cursor = hand(include_bytes!("../art/pointer.png"), [16., 3.]);
#[cfg(not(target_os = "macos"))]
pub(crate) const SELECT: Cursor =
    // The system draws this cursor, so its lift (`motion::LIFT`) is in the picture.
    hand(include_bytes!("../art/select-lifted.png"), [17.9, 3.4]);
#[cfg(not(target_os = "macos"))]
pub(crate) const PRESSED: Cursor = hand(include_bytes!("../art/pressed.png"), [16., 3.]);

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;

    /// Every picture is there for the first frame, the dock as pixels of our own, which are
    /// uploaded with the frame and not some time after it.
    #[test]
    fn the_menus_artwork_is_ready_at_once() {
        let art = Art::load(&ImageCache::new(std::sync::Arc::new(|| {})));
        art.finish();
        assert!(art.images.iter().all(|image| image.source.is_ready()));
        theme::choose(Default::default(), Accent::Blue).unwrap();
        let dock = art.image(Picture::Dock);
        assert!(!std::ptr::eq(dock.pixels(), dock.source.pixels()));
        assert_eq!(dock.pixels().to_rgba().unwrap().0, 2560);
    }
}
