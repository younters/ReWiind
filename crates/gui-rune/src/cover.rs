//! A tile's picture from a scanned game cover (spec 07, tile contents), for a game whose disc
//! has none.

/// The picture's size: the shape of a tile's face, and small enough that Rune draws it on the
/// first frame.
pub const SIZE: [usize; 2] = [504, 272];
/// Space above and below the cover.
const MARGIN: usize = 12;
/// The backdrop's colours, across and down.
const SPOTS: [usize; 2] = [12, 7];

/// Turns a PNG of a full cover (back, spine and front side by side) into RGBA pixels of [`SIZE`]:
/// the whole front over a soft enlargement of its middle.
pub fn face(png: &[u8]) -> Result<Vec<u8>, String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png));
    decoder.set_transformations(
        png::Transformations::normalize_to_color8() | png::Transformations::ALPHA,
    );
    let mut reader = decoder.read_info().map_err(|error| error.to_string())?;
    let mut bytes = vec![
        0;
        reader
            .output_buffer_size()
            .ok_or("the cover is too large")?
    ];
    let info = reader
        .next_frame(&mut bytes)
        .map_err(|error| error.to_string())?;
    let picture = Picture {
        bytes: &bytes,
        width: info.width as usize,
        channels: info.color_type.samples(),
    };
    let height = info.height as usize;
    // The front starts right of the spine, in the same place on every cover.
    let left = picture.width * 539 / 1024;
    let front = picture.width - left;
    if front < SPOTS[0] || height < 2 * SPOTS[1] || front >= height {
        return Err("not a full cover".into());
    }

    let [w, h] = SIZE;
    // The part of the front that has a tile's shape.
    let band = (front * h / w).min(height);
    let spots: Vec<[f32; 3]> = (0..SPOTS[0] * SPOTS[1])
        .map(|i| {
            let (x, y) = (i % SPOTS[0], i / SPOTS[0]);
            let top = (height - band) / 2;
            picture.mean(
                [left + x * front / SPOTS[0], top + y * band / SPOTS[1]],
                [
                    left + (x + 1) * front / SPOTS[0],
                    top + (y + 1) * band / SPOTS[1],
                ],
            )
        })
        .collect();
    let tall = h - 2 * MARGIN;
    let wide = tall * front / height;
    let inset = (w - wide) / 2;
    let mut face = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let color = if (inset..inset + wide).contains(&x) && (MARGIN..h - MARGIN).contains(&y) {
                let (x, y) = (x - inset, y - MARGIN);
                picture.mean(
                    [left + x * front / wide, y * height / tall],
                    [left + (x + 1) * front / wide, (y + 1) * height / tall],
                )
            } else {
                soft(&spots, x, y)
            };
            face.extend(color.map(|c| c.round() as u8));
            face.push(255);
        }
    }
    Ok(face)
}

struct Picture<'a> {
    bytes: &'a [u8],
    width: usize,
    /// Two (grey and alpha) or four.
    channels: usize,
}

impl Picture<'_> {
    /// The mean colour of the pixels between two corners, at least one.
    fn mean(&self, [x, y]: [usize; 2], [right, bottom]: [usize; 2]) -> [f32; 3] {
        let (right, bottom) = (right.max(x + 1), bottom.max(y + 1));
        let mut sum = [0u32; 3];
        for row in y..bottom {
            for column in x..right {
                let pixel = &self.bytes[(row * self.width + column) * self.channels..];
                for (c, sum) in sum.iter_mut().enumerate() {
                    *sum += u32::from(pixel[if self.channels == 4 { c } else { 0 }]);
                }
            }
        }
        sum.map(|sum| sum as f32 / ((right - x) * (bottom - y)) as f32)
    }
}

/// The backdrop at a pixel: a quadratic spline over the spots, so no edge shows.
fn soft(spots: &[[f32; 3]], x: usize, y: usize) -> [f32; 3] {
    let weigh = |at: usize, size: usize, count: usize| {
        let at = (at as f32 + 0.5) / size as f32 * count as f32;
        let t = at.fract();
        let weights = [(1. - t) * (1. - t) / 2., 0.5 + t * (1. - t), t * t / 2.];
        let middle = at as usize;
        [
            middle.saturating_sub(1),
            middle,
            (middle + 1).min(count - 1),
        ]
        .into_iter()
        .zip(weights)
    };
    let mut color = [0.; 3];
    for (row, down) in weigh(y, SIZE[1], SPOTS[1]) {
        for (column, across) in weigh(x, SIZE[0], SPOTS[0]) {
            for (color, spot) in color.iter_mut().zip(spots[row * SPOTS[0] + column]) {
                *color += spot * down * across;
            }
        }
    }
    color
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_face_shows_the_whole_front_over_its_own_colours() {
        // Blue back and spine; the front red with a green foot.
        let (w, h) = (1024, 680);
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.extend(match (x < 539, y < 600) {
                    (true, _) => [0, 0, 255],
                    (false, true) => [255, 0, 0],
                    (false, false) => [0, 255, 0],
                });
            }
        }
        let png = |pixels: &[u8], w, h| {
            let mut bytes = Vec::new();
            let mut encoder = png::Encoder::new(&mut bytes, w, h);
            encoder.set_color(png::ColorType::Rgb);
            encoder
                .write_header()
                .unwrap()
                .write_image_data(pixels)
                .unwrap();
            bytes
        };
        let face = face(&png(&pixels, w, h)).unwrap();
        assert_eq!(face.len(), SIZE[0] * SIZE[1] * 4);
        let at = |x: usize, y: usize| &face[(y * SIZE[0] + x) * 4..][..4];
        assert_eq!(at(0, 0), [255, 0, 0, 255], "the backdrop");
        assert_eq!(at(252, MARGIN), [255, 0, 0, 255]);
        assert_eq!(at(252, SIZE[1] - MARGIN - 1), [0, 255, 0, 255]);
        assert!(super::face(&png(&pixels[..30], 10, 1)).is_err());
        assert!(super::face(b"<html>").is_err());
    }
}
