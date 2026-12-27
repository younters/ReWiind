//! Where the home menu puts things at every window shape.
//!
//! Lengths are in the menu's own units: `u` points each, on a canvas 1280 wide at 4:3 and
//! wider, and 800 wide in portrait so a phone's text stays readable. The number of columns and
//! rows follows the window. Beside the tiles there is a gutter for the page arrow and then a
//! slice of the neighbouring page, always wide enough to read as a tile and never under the
//! arrow.

use super::ui;

const DOCK_H: f32 = 200.;
const GUTTER: f32 = 64.;
/// The narrowest slice of the next page.
const SLICE: f32 = 66.;
/// The least room above and below the tiles.
const PAD: f32 = 40.;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Grid {
    pub cols: usize,
    pub rows: usize,
    /// Points per unit of the dock, clock and arrows.
    pub u: f32,
    /// Points per unit of a tile.
    pub tile: f32,
    pub left: f32,
    pub top: f32,
    /// The top of the dock.
    pub dock: f32,
    /// From one page to the next.
    pub stride: f32,
    /// The visible width of the neighbouring page.
    pub slice: f32,
}

/// The width of the canvas in units: 800 in portrait, 1280 from 4:3 up.
pub(crate) fn canvas(w: f32, h: f32) -> f32 {
    let wide = ((w / h - 0.8) / (4. / 3. - 0.8)).clamp(0., 1.);
    800. + 480. * wide
}

pub(crate) fn unit(w: f32, h: f32) -> f32 {
    (w / canvas(w, h)).min(h / 720.)
}

fn across(cols: usize) -> f32 {
    cols as f32 * (ui::TILE_W + ui::TILE_GAP) - ui::TILE_GAP
}

fn down(rows: usize) -> f32 {
    rows as f32 * (ui::TILE_H + ui::TILE_ROW_GAP) - ui::TILE_ROW_GAP
}

impl Grid {
    /// `head` points at the top stay free for the title bar.
    pub fn new(w: f32, h: f32, head: f32) -> Self {
        let u = unit(w, h);
        let head = head / u;
        // The canvas in units.
        let (cw, dock) = (w / u, h / u - DOCK_H);
        let gutter = GUTTER * (canvas(w, h) / 1280.).max(0.75);
        let room = cw - 2. * (gutter + SLICE);
        // As many columns as fit without tiles shrinking noticeably.
        let cols = ((room / 0.9 + ui::TILE_GAP) / (ui::TILE_W + ui::TILE_GAP))
            .floor()
            .max(1.) as usize;
        let tall = dock - head - 2. * PAD;
        let rows = ((tall / 0.95 + ui::TILE_ROW_GAP) / (ui::TILE_H + ui::TILE_ROW_GAP))
            .floor()
            .max(1.) as usize;
        let tile = (room / across(cols)).min(tall / down(rows)).min(1.12);
        let side = (cw - across(cols) * tile) / 2.;
        let slice = side - gutter;
        Grid {
            cols,
            rows,
            u,
            tile: tile * u,
            left: side * u,
            top: (head + (dock - head - down(rows) * tile) / 2.) * u,
            dock: dock * u,
            stride: ((across(cols) * tile + gutter) * u).round(),
            slice: slice * u,
        }
    }

    pub fn per_page(&self) -> usize {
        self.cols * self.rows
    }

    /// The rectangle of the page's `at`th tile, the page at rest.
    pub fn slot(&self, at: usize) -> [f32; 4] {
        let step = [
            (ui::TILE_W + ui::TILE_GAP) * self.tile,
            (ui::TILE_H + ui::TILE_ROW_GAP) * self.tile,
        ];
        // Whole points keep every tile's outline equally crisp.
        [
            (self.left + (at % self.cols) as f32 * step[0]).round(),
            (self.top + (at / self.cols) as f32 * step[1]).round(),
            (ui::TILE_W * self.tile).round(),
            (ui::TILE_H * self.tile).round(),
        ]
    }

    pub fn bottom(&self) -> f32 {
        self.top + down(self.rows) * self.tile
    }

    /// The middle of the arrow's gutter on the left.
    pub fn arrow(&self) -> f32 {
        (self.left + self.slice) / 2.
    }
}
