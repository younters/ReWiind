//! The texts in the titles' banners, in the menu's own font (spec 07, tile contents). The
//! console's fonts, which the banners ask for, are its own.
use alchemii_disc::icon::{Lettering, Line};
use rune_font::{FontRef, GlyphScratch, OutlineSink};
use rune_text_fonts::default_fonts::native_inter_bytes;

/// The menu's font, of its middle weight.
pub struct Letters;

const MEDIUM: usize = 1;
/// No line is wider, in pixels.
const WIDEST: f32 = 4096.;
/// Empty pixels at both ends: the edges of round letters.
const EDGE: usize = 1;

impl Lettering for Letters {
    fn line(&self, text: &str, height: f32, spacing: f32) -> Option<Line> {
        let font = FontRef::from_data(native_inter_bytes(MEDIUM)).ok()?;
        let (hhea, hmtx, cmap) = (font.hhea().ok()?, font.hmtx().ok()?, font.cmap().ok()?);
        let (up, down) = (f32::from(hhea.ascender), f32::from(hhea.descender));
        // A row holds the font from its highest to its lowest.
        let scale = height / (up - down);
        let mut glyphs = Vec::new();
        let mut across = 0.;
        for glyph in text.chars().filter_map(|char| cmap.map(char)) {
            glyphs.push((glyph, across));
            across += f32::from(hmtx.advance(glyph)?) * scale + spacing;
        }
        let width = across - spacing;
        if glyphs.is_empty()
            || !(1. ..=WIDEST).contains(&width)
            || !(1. ..=WIDEST).contains(&height)
        {
            return None;
        }
        let size = [width.ceil() as usize + 2 * EDGE, height.ceil() as usize];
        let mut area = Area::new(size);
        let mut scratch = GlyphScratch::default();
        for (glyph, across) in glyphs {
            area.start = [across + EDGE as f32, up * scale];
            font.outline_glyph_scaled(glyph, &[], scale, &mut scratch, &mut area)
                .ok()?;
        }
        Some(Line {
            size,
            cover: area.cover(),
        })
    }
}

/// How much of each pixel is inside the outlines drawn: an edge adds what lies to its right,
/// as the change from the pixel before.
struct Area {
    size: [usize; 2],
    change: Vec<f32>,
    /// Where the glyph's origin is, from the top left.
    start: [f32; 2],
    first: [f32; 2],
    at: [f32; 2],
}

impl Area {
    fn new(size: [usize; 2]) -> Self {
        Area {
            size,
            change: vec![0.; size[0] * size[1]],
            start: [0.; 2],
            first: [0.; 2],
            at: [0.; 2],
        }
    }

    fn place(&self, x: f32, y: f32) -> [f32; 2] {
        [self.start[0] + x, self.start[1] - y]
    }

    fn line(&mut self, to: [f32; 2]) {
        let from = std::mem::replace(&mut self.at, to);
        let (sign, [x0, y0], [x1, y1]) = if from[1] <= to[1] {
            (1., from, to)
        } else {
            (-1., to, from)
        };
        if y1 <= y0 {
            return;
        }
        let slope = (x1 - x0) / (y1 - y0);
        let last = self.size[0] - 1;
        // The casts saturate.
        for row in y0.max(0.) as usize..(y1.ceil() as usize).min(self.size[1]) {
            let (top, bottom) = (y0.max(row as f32), y1.min(row as f32 + 1.));
            let tall = bottom - top;
            if tall <= 0. {
                continue;
            }
            let ends = [top, bottom].map(|y| (x0 + (y - y0) * slope).clamp(0., last as f32));
            let (left, right) = (ends[0].min(ends[1]), ends[0].max(ends[1]));
            let start = row * self.size[0];
            // What lies right of the edge, up to each pixel's right side.
            let mut before = 0.;
            for x in left as usize..=(right as usize).min(last) {
                let side = x as f32 + 1.;
                let share = if right - left < 1e-4 {
                    side - left
                } else {
                    let (a, b) = (left.max(side - 1.), right.min(side));
                    // The part of the edge within the pixel, then the part before it.
                    ((b - a) * (side - (a + b) / 2.) + (a - left)) / (right - left)
                };
                let share = share.clamp(0., 1.);
                self.change[start + x] += sign * tall * (share - before);
                before = share;
            }
            let next = right as usize + 1;
            if next <= last {
                self.change[start + next] += sign * tall * (1. - before);
            }
        }
    }

    fn cover(&self) -> Vec<u8> {
        let rows = self.change.chunks_exact(self.size[0]);
        rows.flat_map(|row| {
            row.iter().scan(0., |sum: &mut f32, change| {
                *sum += change;
                Some((sum.abs().min(1.) * 255.).round() as u8)
            })
        })
        .collect()
    }
}

/// Straight pieces for each curve.
const PIECES: u8 = 8;

impl OutlineSink for Area {
    fn move_to(&mut self, x: f32, y: f32) {
        self.at = self.place(x, y);
        self.first = self.at;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.line(self.place(x, y));
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (a, b, c) = (self.at, self.place(cx, cy), self.place(x, y));
        for n in 1..=PIECES {
            let t = f32::from(n) / f32::from(PIECES);
            let (p, q, r) = ((1. - t) * (1. - t), 2. * t * (1. - t), t * t);
            self.line([0, 1].map(|n| a[n] * p + b[n] * q + c[n] * r));
        }
    }

    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        let start = self.at;
        let (a, b, end) = (self.place(ax, ay), self.place(bx, by), self.place(x, y));
        for n in 1..=PIECES {
            let t = f32::from(n) / f32::from(PIECES);
            let s = 1. - t;
            let parts = [s * s * s, 3. * s * s * t, 3. * s * t * t, t * t * t];
            self.line([0, 1].map(|n| {
                start[n] * parts[0] + a[n] * parts[1] + b[n] * parts[2] + end[n] * parts[3]
            }));
        }
    }

    fn close(&mut self) {
        self.line(self.first);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str) -> Option<Line> {
        Letters.line(text, 40., 0.)
    }

    /// Columns with anything in them.
    fn filled(line: &Line) -> Vec<bool> {
        let [w, h] = line.size;
        (0..w)
            .map(|x| (0..h).any(|y| line.cover[y * w + x] > 100))
            .collect()
    }

    #[test]
    fn letters_are_solid_where_they_should_be() {
        // An upright bar, in the middle of its row.
        let bar = line("l").unwrap();
        let [w, h] = bar.size;
        assert_eq!((h, bar.cover.len()), (40, w * h));
        let across = &bar.cover[h / 2 * w..][..w];
        assert_eq!(across.iter().max(), Some(&255));
        assert_eq!((across[0], across[w - 1]), (0, 0));
        assert!(bar.cover[..w].iter().all(|&cover| cover == 0));
        // A ring is open in its middle.
        let ring = line("o").unwrap();
        let [w, _] = ring.size;
        // Halfway up a small letter.
        let row = (0..40).rev().map(|y| &ring.cover[y * w..][..w]);
        let widest = row.max_by_key(|row| row.iter().filter(|&&c| c > 0).count());
        assert!(widest.is_some());
        let inside = (0..40).any(|y| {
            let row = &ring.cover[y * w..][..w];
            row[w / 2] == 0 && row[..w / 2].contains(&255) && row[w / 2..].contains(&255)
        });
        assert!(inside);
    }

    #[test]
    fn languages_have_their_letters_and_others_leave_a_gap_out() {
        for word in [
            "Chaîne",
            "Año",
            "Española",
            "Publié",
            "Größe",
            "“Où ça ?”",
            "œuvre",
        ] {
            let all = word.chars().map(|char| {
                let alone = line(&char.to_string());
                alone.is_some_and(|line| char == ' ' || filled(&line).contains(&true))
            });
            assert!(all.into_iter().all(|there| there), "{word}");
        }
        assert!(line("インターネット").is_none());
        assert!(line("").is_none());
        // What is known of a line stays.
        assert_eq!(
            line("Wii チャンネル").unwrap().size,
            line("Wii ").unwrap().size
        );
    }

    #[test]
    fn spacing_moves_letters_apart_and_absurd_sizes_are_refused() {
        let wide = |spacing| Letters.line("abc", 40., spacing).unwrap().size[0];
        assert_eq!(wide(5.), wide(0.) + 10);
        for (height, spacing) in [
            (0., 0.),
            (f32::NAN, 0.),
            (40., -1e9),
            (1e9, 0.),
            (40., f32::INFINITY),
        ] {
            assert!(Letters.line("abc", height, spacing).is_none());
        }
    }
}
