//! Text panes. Their fonts are the console's own, which nobody else has: whoever shows the
//! layout brings the letters.

use super::{Color, Texture, byte_color, floats, u8_at, u16_at, u32_at};
use std::collections::BTreeMap;

/// A font to write a title's texts with.
pub trait Lettering {
    /// A line in a row `height` pixels tall, with `spacing` more between its characters.
    /// Characters that the font lacks are left out; none when nothing remains.
    fn line(&self, text: &str, height: f32, spacing: f32) -> Option<Line>;
}

/// How much of each pixel a line covers, rows from the top.
pub struct Line {
    pub size: [usize; 2],
    pub cover: Vec<u8>,
}

/// Pixels for each unit of a layout.
const DETAIL: f32 = 2.;
/// The most that is read of one pane.
const MOST_BYTES: usize = 4096;
const MOST_LINES: usize = 32;
const TALLEST: f32 = 200.;

/// What a pane says.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Text {
    lines: Vec<String>,
    /// Of a row.
    height: f32,
    /// Between characters and between rows.
    spacing: [f32; 2],
}

/// A line of a pane, in the layout's units.
#[derive(Clone, Copy)]
pub(super) struct Row {
    pub texture: usize,
    pub size: [f32; 2],
    /// From the top of the first.
    pub down: f32,
}

/// The pane's text.
pub(super) fn read(bytes: &[u8]) -> Option<Text> {
    let at = u32_at(bytes, 88)?;
    let size = u16_at(bytes, 78)?.min(MOST_BYTES);
    let units = (0..size / 2)
        .map(|n| Some(u16_at(bytes, at.checked_add(2 * n)?)? as u16))
        .take_while(|unit| *unit != Some(0))
        .collect::<Option<Vec<_>>>()?;
    let [_, height, across, down] = floats(bytes, 100)?;
    let text = String::from_utf16_lossy(&units);
    let shown = |line: &str| line.chars().filter(|char| !char.is_control()).collect();
    Some(Text {
        lines: text.split('\n').take(MOST_LINES).map(shown).collect(),
        height,
        spacing: [across, down],
    })
}

/// The colours of the pane's corners: a row fades from its top to its bottom.
pub(super) fn colors(bytes: &[u8]) -> Option<[Color; 4]> {
    let (top, bottom) = (byte_color(bytes, 92)?, byte_color(bytes, 96)?);
    Some([top, top, bottom, bottom])
}

/// Where the text stands in its pane, across and down: 0, 0.5 or 1.
pub(super) fn align(bytes: &[u8]) -> Option<[f32; 2]> {
    let align = u8_at(bytes, 84)?.min(8);
    Some([align % 3, align / 3].map(|part| f32::from(part) / 2.))
}

/// A line with the height and the spacing of its letters.
type Key = (String, [u32; 2]);
/// Its texture and size.
type Drawn = Option<(usize, [f32; 2])>;

/// Writes texts, each line that appears more than once a single time.
#[derive(Default)]
pub(super) struct Writer {
    written: BTreeMap<Key, Drawn>,
}

impl Writer {
    /// The rows of `text`, and how tall they are together.
    pub fn write(
        &mut self,
        text: &Text,
        font: &dyn Lettering,
        textures: &mut Vec<Texture>,
    ) -> Option<(Vec<Row>, f32)> {
        let [across, step] = [text.spacing[0], text.height + text.spacing[1]];
        if !(1. ..=TALLEST).contains(&text.height) || across.abs() > TALLEST || step.abs() > 1e4 {
            return None;
        }
        let mut rows = Vec::new();
        for (n, line) in text.lines.iter().enumerate() {
            let key = (line.clone(), [text.height, across].map(f32::to_bits));
            let written = self.written.entry(key).or_insert_with(|| {
                let line = font.line(line, text.height * DETAIL, across * DETAIL)?;
                let [w, h] = line.size;
                if w == 0 || h == 0 || line.cover.len() != w * h {
                    return None;
                }
                textures.push(Texture {
                    size: line.size,
                    pixels: line.cover.iter().flat_map(|&cover| [cover; 4]).collect(),
                });
                Some((textures.len() - 1, [w as f32 / DETAIL, h as f32 / DETAIL]))
            });
            if let Some((texture, size)) = *written {
                rows.push(Row {
                    texture,
                    size,
                    down: n as f32 * step,
                });
            }
        }
        let tall = (text.lines.len() - 1) as f32 * step + text.height;
        (!rows.is_empty()).then_some((rows, tall))
    }
}
