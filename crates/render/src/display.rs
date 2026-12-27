//! Host-only display options and fitting. The guest renderers never use these values.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Filter {
    Nearest,
    Bilinear,
    #[default]
    SharpBilinear,
    Spatial,
}

/// How large the picture shows in its window.
#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Fit {
    /// As large as fits.
    #[default]
    Fill,
    /// The largest whole multiple of the picture's lines that fits, with bars around it.
    Whole,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Options {
    pub filter: Filter,
    pub sharpness: f32,
    pub fit: Fit,
}

pub const DEFAULT_SHARPNESS: f32 = 0.5;

impl Default for Options {
    fn default() -> Self {
        Self {
            filter: Filter::default(),
            sharpness: DEFAULT_SHARPNESS,
            fit: Fit::default(),
        }
    }
}

/// Finds a centered fitting rectangle in physical pixels, rounding the two extents
/// independently. The explicit aspect describes the picture after anamorphic correction.
/// `lines` is the picture's height, which `Fit::Whole` multiplies.
pub fn fit(
    [width, height]: [u32; 2],
    [aspect_x, aspect_y]: [u32; 2],
    lines: u32,
    fit: Fit,
) -> [u32; 4] {
    if [width, height, aspect_x, aspect_y, lines].contains(&0) {
        return [0; 4];
    }
    let round = |size, numerator, denominator| {
        let denominator = u64::from(denominator);
        (u64::from(size) * u64::from(numerator) + denominator / 2) / denominator
    };
    let mut w = round(height, aspect_x, aspect_y).clamp(1, u64::from(width)) as u32;
    let mut h = round(width, aspect_y, aspect_x).clamp(1, u64::from(height)) as u32;
    if fit == Fit::Whole && h >= lines {
        h -= h % lines;
        w = round(h, aspect_x, aspect_y).clamp(1, u64::from(width)) as u32;
    }
    [(width - w) / 2, (height - h) / 2, w, h]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_fill_the_window_unless_whole_sizes_are_asked_for() {
        // A 608x456 game drawn at 2x, in a window that fits 1.88 of it.
        let window = [2190, 1718];
        assert_eq!(fit(window, [4, 3], 912, Fit::Fill), [0, 37, 2190, 1643]);
        assert_eq!(fit(window, [4, 3], 912, Fit::Whole), [487, 403, 1216, 912]);
        // Whole sizes keep the picture's shape when its pixels aren't square.
        assert_eq!(
            fit([1920, 1080], [16, 9], 480, Fit::Whole),
            [106, 60, 1707, 960]
        );
        // Too small for one: fill.
        assert_eq!(fit([320, 240], [4, 3], 480, Fit::Whole), [0, 0, 320, 240]);
    }
}
