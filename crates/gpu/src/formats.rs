//! Which 24-bit pixel format wrote the colours in each part of the EFB (04a section 3). The
//! EFB keeps bits, not channels: a logic operation of an RGB8 draw on RGBA6 pixels changes
//! their channels' bits where the word holds them.

use alchemii_render::{Draw, Rect};

use crate::geometry;

/// Rectangles kept beside the base format; more merge into the base.
const PATCHES: usize = 8;

/// Guest rectangles, later ones over earlier ones, on a base for the rest of the EFB.
#[derive(Default)]
pub struct Formats {
    base: Option<u8>,
    patches: Vec<(Rect, Option<u8>)>,
}

/// RGB8 (0) or RGBA6 (1), or `None` for a format with other bits.
pub fn word_format(control: u32) -> Option<u8> {
    match control & 7 {
        1 => Some(1),
        2 | 3 => None,
        _ => Some(0),
    }
}

/// The logic operation of blend mode `mode` if its result depends on source and destination.
pub fn bitwise_logic(mode: u32) -> Option<u8> {
    let operation = (mode >> 12 & 15) as u8;
    (mode & 3 == 2 && !matches!(operation, 0 | 3 | 5 | 10 | 12 | 15)).then_some(operation)
}

/// Whether blend mode `mode` writes colours: its mask is set and it is not the no-op.
pub fn writes_colour(mode: u32) -> bool {
    mode & 8 != 0 && mode & 0xf003 != 0x5002
}

fn covers(outer: Rect, inner: Rect) -> bool {
    outer.x <= inner.x
        && outer.y <= inner.y
        && outer.x + outer.width >= inner.x + inner.width
        && outer.y + outer.height >= inner.y + inner.height
}

fn overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height
}

impl Formats {
    /// Colours of `format` were written somewhere in `rect`.
    pub fn wrote(&mut self, rect: Rect, format: Option<u8>) {
        if self.patches.is_empty() && self.base == format {
            return;
        }
        let whole = Rect {
            x: 0,
            y: 0,
            width: crate::WIDTH,
            height: crate::HEIGHT,
        };
        self.patches.retain(|&(patch, _)| !covers(rect, patch));
        if covers(rect, whole) {
            self.base = format;
            return;
        }
        if self.patches.len() == PATCHES {
            self.patches.remove(0);
        }
        self.patches.push((rect, format));
        // Patches of the base's format at the bottom hide nothing.
        let hiding = |&(_, format): &(Rect, Option<u8>)| format != self.base;
        let first = self.patches.iter().position(hiding);
        self.patches.drain(..first.unwrap_or(self.patches.len()));
    }

    /// The format of the colours `draw` covers, if they all have the same one.
    pub fn under(&self, draw: &Draw) -> Option<u8> {
        if self.patches.is_empty() {
            return self.base;
        }
        let rect = geometry::covered(draw)?;
        let mut found = None;
        for &(patch, format) in self.patches.iter().rev() {
            if overlap(patch, rect) {
                if *found.get_or_insert(format) != format {
                    return None;
                }
                if covers(patch, rect) {
                    return format;
                }
            }
        }
        (*found.get_or_insert(self.base) == self.base)
            .then_some(self.base)
            .flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fast_tests::state;

    fn rect(x: u32, y: u32, width: u32, height: u32) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    /// A draw of a rectangle, in guest pixels.
    fn draw(area: Rect) -> Draw {
        let corners = [[0, 0], [1, 0], [1, 1], [0, 1]].map(|[right, low]| {
            let x = (area.x + right * area.width) as f32 / 320.0 - 1.0;
            let y = 1.0 - (area.y + low * area.height) as f32 / 264.0;
            alchemii_gx::Vertex {
                position: [x, y, -0.5],
                ..Default::default()
            }
        });
        let bits = f32::to_bits;
        Draw {
            state: state(
                &[],
                &[
                    (0, bits(1.0)),
                    (5, bits(1.0)),
                    (10, bits(1.0)),
                    (0x101a, bits(320.0)),
                    (0x101b, bits(-264.0)),
                    (0x101c, bits(16_777_215.0)),
                    (0x101d, bits(342.0 + 320.0)),
                    (0x101e, bits(342.0 + 264.0)),
                    (0x101f, bits(16_777_215.0)),
                    (0x1020, bits(1.0)),
                    (0x1022, bits(1.0)),
                    (0x1024, bits(1.0)),
                    (0x1026, 1),
                ],
                &[
                    (0x20, 342 << 12 | 342),
                    (0x21, 981 << 12 | 869),
                    (0x59, 171 << 10 | 171),
                ],
            ),
            primitive: alchemii_gx::Primitive::Quads,
            vertices: corners.to_vec(),
            colours: [[0; 4]; 4],
            constants: [[0; 4]; 4],
            images: Default::default(),
            copy_dependencies: Vec::new(),
        }
    }

    #[test]
    fn a_draw_finds_the_format_that_wrote_its_pixels_last() {
        let whole = rect(0, 0, 640, 528);
        let corner = draw(rect(0, 0, 304, 228));
        let beside = draw(rect(340, 310, 100, 100));
        let across = draw(rect(200, 200, 300, 300));
        let mut formats = Formats::default();
        assert_eq!(formats.under(&corner), None);
        formats.wrote(whole, Some(1));
        formats.wrote(rect(336, 300, 304, 228), Some(0));
        assert_eq!(formats.under(&corner), Some(1));
        assert_eq!(formats.under(&beside), Some(0));
        assert_eq!(formats.under(&across), None);
        // The base's format again, over the patch: nothing is left to remember.
        formats.wrote(rect(336, 300, 304, 228), Some(1));
        assert!(formats.patches.is_empty());
        assert_eq!(formats.under(&across), Some(1));
        for i in 0..20 {
            formats.wrote(rect(i * 10, 0, 10, 10), Some((i % 2) as u8));
        }
        assert!(formats.patches.len() <= PATCHES);
        formats.wrote(whole, None);
        assert_eq!(formats.under(&corner), None);
    }
}
