//! The HOME screen's icons, drawn as shapes on a 100×100 box so they stay sharp at any size
//! and take the palette's colours. Radii and line widths are in points, so `k` scales them.

use rune::{Color as C, El, LineCap, Path, Shape, canvas};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Glyph {
    /// The home menu's channels.
    Channels,
    Reset,
    /// Into a tray and out again.
    Save,
    Sliders,
    Speaker,
    Muted,
    Frame,
    Pixels,
    /// A picture that isn't there.
    Picture,
    Remote,
    Nunchuk,
    Classic,
    GameCube,
    Pad,
    Phone,
    Keyboard,
    Plus,
    Cross,
    Check,
    Screen,
    /// Bars of figures, for the overlay.
    Stats,
    Disc,
    Camera,
    Drawer,
    /// Where a pointer aims.
    Target,
    /// The message board's.
    Letter,
    /// Recording.
    Record,
    /// The dotted rewind arrows of the ReWiind logo.
    Twin,
    /// The HOME button's house.
    Home,
    /// More opens below.
    Down,
}

/// `glyph` in a square of `size` points. `hole` is the colour behind it, for the parts cut out.
pub(crate) fn view(glyph: Glyph, size: f32, color: C, hole: C) -> El {
    let k = size / 100.;
    let shape = Shape::new().view_box(100., 100.);
    let line = |shape: Shape, d: &str, width: f32, color: C| {
        shape.stroke_path(&Path::from_svg(d), width * k, LineCap::Round, color)
    };
    let dot = |shape: Shape, x: f32, y: f32, r: f32, color: C| {
        shape.rounded_rect([x - r, y - r, 2. * r, 2. * r], r * k, color)
    };
    // A direction cross.
    let cross = |shape: Shape, x: f32, y: f32, r: f32, color: C| {
        let t = r * 0.62;
        shape
            .rounded_rect([x - r, y - t / 2., 2. * r, t], t * 0.25 * k, color)
            .rounded_rect([x - t / 2., y - r, t, 2. * r], t * 0.25 * k, color)
    };
    let shape = match glyph {
        Glyph::Channels => {
            let mut shape = shape;
            for (x, y) in [(12., 20.), (54., 20.), (12., 54.), (54., 54.)] {
                shape = shape.rounded_rect([x, y, 34., 26.], 8. * k, color);
            }
            shape
        }
        Glyph::Down => line(shape, "M14 34 L50 68 L86 34", 16., color),
        // The head sits across the ring's end, pointing on along it.
        Glyph::Reset => line(shape, "M80.9 60.3 A32 32 0 1 1 64 23.2", 12., color)
            .fill_svg("M88.5 37.5 L78 5.5 L55.5 44.5 Z", color),
        Glyph::Save => {
            let shape = line(shape, "M50 14 L50 52", 12., color);
            line(
                shape.fill_svg("M28 44 L72 44 L50 70 Z", color),
                "M14 62 L14 84 L86 84 L86 62",
                11.,
                color,
            )
        }
        Glyph::Target => dot(
            line(
                shape,
                "M50 22 A28 28 0 0 1 50 78 A28 28 0 0 1 50 22 M50 8 L50 26 M50 74 L50 92 M8 50 L26 50 M74 50 L92 50",
                9.,
                color,
            ),
            50.,
            50.,
            9.,
            color,
        ),
        Glyph::Sliders => {
            let mut shape = shape;
            for (y, x) in [(24., 66.), (50., 32.), (76., 60.)] {
                shape = line(shape, &format!("M14 {y} L86 {y}"), 9., color);
                shape = dot(shape, x, y, 15., hole);
                shape = dot(shape, x, y, 11., color);
            }
            shape
        }
        Glyph::Speaker | Glyph::Muted => {
            let shape = shape.fill_svg("M10 36 L28 36 L52 14 L52 86 L28 64 L10 64 Z", color);
            if glyph == Glyph::Muted {
                line(shape, "M66 38 L90 62 M90 38 L66 62", 9., color)
            } else {
                line(
                    shape,
                    "M64 36 A20 20 0 0 1 64 64 M76 22 A38 38 0 0 1 76 78",
                    9.,
                    color,
                )
            }
        }
        Glyph::Frame => line(
            shape,
            "M34 18 L12 18 L12 38 M66 18 L88 18 L88 38 M34 82 L12 82 L12 62 M66 82 L88 82 L88 62",
            10.,
            color,
        )
        .rounded_rect([30., 36., 40., 28.], 5. * k, color),
        // Big pixels, every other one lit.
        Glyph::Pixels => {
            let mut shape = shape;
            for n in 0..9 {
                let (x, y) = (12. + (n % 3) as f32 * 27., 12. + (n / 3) as f32 * 27.);
                let lit = if n % 2 == 0 { 1. } else { 0.32 };
                shape = shape.rounded_rect([x, y, 23., 23.], 3. * k, color.alpha(lit));
            }
            shape
        }
        Glyph::Picture => shape
            .rounded_rect([8., 18., 84., 64.], 10. * k, color)
            .rounded_rect([15., 25., 70., 50.], 5. * k, hole)
            .fill_svg("M18 72 L40 44 L54 60 L64 50 L82 72 Z", color)
            .rounded_rect([60., 32., 14., 14.], 7. * k, color),
        Glyph::Remote => remote(shape, 36., k, color, hole),
        Glyph::Nunchuk => {
            let shape = line(
                remote(shape, 14., k, color, hole),
                "M28 90 C28 100 56 100 62 84",
                5.,
                color,
            );
            let shape = shape.fill_svg(
                "M56 30 C56 16 88 16 88 30 C90 50 82 86 72 86 C62 86 54 50 56 30 Z",
                color,
            );
            dot(dot(shape, 72., 36., 11., hole), 72., 36., 7., color)
        }
        Glyph::Classic => {
            let shape = shape.rounded_rect([4., 28., 92., 46.], 22. * k, color);
            let shape = cross(shape, 23., 45., 9., hole);
            let shape = dot(dot(shape, 38., 62., 6.5, hole), 62., 62., 6.5, hole);
            let shape = dot(dot(shape, 77., 37., 3.6, hole), 77., 53., 3.6, hole);
            dot(dot(shape, 69., 45., 3.6, hole), 85., 45., 3.6, hole)
        }
        Glyph::GameCube => {
            let shape = pad_body(shape, color);
            let shape = dot(dot(shape, 27., 40., 10., hole), 27., 40., 6., color);
            let shape = dot(cross(shape, 39., 58., 7., hole), 61., 59., 6., hole);
            let shape = dot(dot(shape, 73., 40., 7.5, hole), 63., 47., 3.6, hole);
            line(shape, "M66 29 A15 15 0 0 1 78 28", 4., hole)
        }
        Glyph::Pad => {
            let shape = cross(pad_body(shape, color), 26., 40., 9., hole);
            let shape = dot(dot(shape, 39., 57., 6.5, hole), 61., 57., 6.5, hole);
            let shape = dot(dot(shape, 74., 32., 3.8, hole), 74., 48., 3.8, hole);
            dot(dot(shape, 66., 40., 3.8, hole), 82., 40., 3.8, hole)
        }
        Glyph::Phone => shape
            .rounded_rect([28., 6., 44., 88.], 10. * k, color)
            .rounded_rect([33., 16., 34., 62.], 3. * k, hole)
            .rounded_rect([43., 83., 14., 5.], 2.5 * k, hole),
        Glyph::Keyboard => {
            let mut shape = shape.rounded_rect([4., 24., 92., 52.], 10. * k, color);
            for row in 0..2 {
                for n in 0..6 {
                    let (x, y) = (12. + n as f32 * 13., 32. + row as f32 * 13.);
                    shape = shape.rounded_rect([x, y, 9., 9.], 2. * k, hole);
                }
            }
            shape.rounded_rect([26., 59., 48., 9.], 3. * k, hole)
        }
        Glyph::Plus => line(shape, "M50 18 L50 82 M18 50 L82 50", 13., color),
        Glyph::Cross => line(shape, "M20 20 L80 80 M80 20 L20 80", 17., color),
        Glyph::Check => line(shape, "M16 54 L40 78 L84 26", 16., color),
        Glyph::Screen => shape
            .rounded_rect([6., 14., 88., 60.], 9. * k, color)
            .rounded_rect([15., 23., 70., 42.], 3. * k, hole)
            .rounded_rect([42., 72., 16., 12.], 0., color)
            .rounded_rect([28., 82., 44., 8.], 4. * k, color),
        Glyph::Stats => {
            let mut shape = shape;
            for (n, h) in [34., 58., 44., 74.].into_iter().enumerate() {
                let x = 12. + n as f32 * 20.5;
                shape = shape.rounded_rect([x, 88. - h, 14.5, h], 4. * k, color);
            }
            shape
        }
        Glyph::Record => dot(shape, 50., 50., 34., color),
        Glyph::Home => shape.fill_svg(
            "M50 10 L94 50 L81 50 L81 90 L59 90 L59 62 L41 62 L41 90 L19 90 L19 50 L6 50 Z",
            color,
        ),
        Glyph::Twin => {
            let shape = dot(dot(shape, 34.5, 20., 10.5, color), 86., 20., 10.5, color);
            shape.fill_svg(
                concat!(
                    "M5.28 56.47 L35.03 37.47 C39.35 34.71 45 37.82 45 42.94 L45 81.06 C45 86.18 39.35 89.29 35.03 86.53 L5.28 67.53 C1.24 64.95 1.24 59.05 5.28 56.47 Z ",
                    "M56.78 56.47 L86.53 37.47 C90.85 34.71 96.5 37.82 96.5 42.94 L96.5 81.06 C96.5 86.18 90.85 89.29 86.53 86.53 L56.78 67.53 C52.74 64.95 52.74 59.05 56.78 56.47 Z",
                ),
                color,
            )
        }
        Glyph::Disc => {
            let shape = dot(shape, 50., 50., 43., color);
            let shape = dot(dot(shape, 50., 50., 16., hole), 50., 50., 9., color);
            line(shape, "M24 38 A29 29 0 0 1 38 24", 6., hole)
        }
        Glyph::Camera => {
            let shape = shape
                .rounded_rect([6., 26., 88., 58.], 11. * k, color)
                .fill_svg("M32 28 L40 14 L60 14 L68 28 Z", color);
            dot(dot(shape, 50., 55., 20., hole), 50., 55., 12., color)
        }
        Glyph::Drawer => shape
            .rounded_rect([12., 12., 76., 34.], 7. * k, color)
            .rounded_rect([12., 53., 76., 34.], 7. * k, color)
            .rounded_rect([37., 25., 26., 7.], 3.5 * k, hole)
            .rounded_rect([37., 66., 26., 7.], 3.5 * k, hole),
        Glyph::Letter => line(
            shape.rounded_rect([8., 20., 84., 60.], 9. * k, color),
            "M16 30 L50 56 L84 30",
            7.,
            hole,
        ),
    };
    canvas(shape).size(size, size)
}

fn remote(shape: Shape, x: f32, k: f32, color: C, hole: C) -> Shape {
    let mut shape = shape
        .rounded_rect([x, 4., 28., 90.], 8. * k, color)
        .rounded_rect([x + 11.5, 11., 5., 15.], 1.5 * k, hole)
        .rounded_rect([x + 6.5, 16., 15., 5.], 1.5 * k, hole)
        .rounded_rect([x + 8.5, 32., 11., 11.], 5.5 * k, hole);
    for y in [54., 66., 78.] {
        shape = shape.rounded_rect([x + 11., y, 6., 6.], 3. * k, hole);
    }
    shape
}

fn pad_body(shape: Shape, color: C) -> Shape {
    shape.fill_svg(
        "M26 20 C36 20 38 25 50 25 C62 25 64 20 74 20 C88 20 97 52 97 68 C97 82 84 86 76 74 \
         C71 67 66 68 50 68 C34 68 29 67 24 74 C16 86 3 82 3 68 C3 52 12 20 26 20 Z",
        color,
    )
}
