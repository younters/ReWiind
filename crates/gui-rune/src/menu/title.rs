//! The open game's own banner and sound (spec 07, tile contents): read in the background when its
//! page opens, and let go when that closes.
use super::moving::{self, TilePicture};
use super::{Screen, State};
use crate::theme;
use crate::tokens::{self as ui, motion};
use alchemii_disc::jingle::Sound;
use alchemii_ui_sound::Recording;
use rune::{Color as C, El, Image, Transition, el};
use std::sync::{
    Arc,
    mpsc::{Receiver, TryRecvError},
};

/// The size of a banner's still. Shaped like what shows of a banner above the console's buttons.
pub const SIZE: [usize; 2] = [760, 330];

/// What a title's page shows and plays.
pub struct Title {
    /// Its still is of [`SIZE`].
    pub picture: TilePicture,
    pub sound: Option<Sound>,
}

/// The game page now open.
pub(super) struct Open {
    /// The tile's.
    key: String,
    coming: Option<Receiver<Title>>,
    shown: Option<(Arc<TilePicture>, Image)>,
    sound: Option<Arc<Recording>>,
}

impl Open {
    pub(super) fn picture(&self) -> Option<&Arc<TilePicture>> {
        self.shown.as_ref().map(|(picture, _)| picture)
    }

    pub(super) fn sound(&self) -> Option<&Arc<Recording>> {
        self.sound.as_ref()
    }
}

/// Follows the page that shows. True when its banner came in.
pub(super) fn follow(s: &mut State) -> bool {
    let key = match s.screen {
        Screen::Game(tile) => s.tiles.get(tile).map(|tile| &tile.key),
        _ => None,
    };
    if s.open.as_ref().map(|open| &open.key) != key {
        s.open = key.cloned().map(|key| Open {
            coming: s.menu.title(&key),
            key,
            shown: None,
            sound: None,
        });
    }
    let (Some(open), Some(cache)) = (&mut s.open, &s.cache) else {
        return false;
    };
    match open.coming.as_ref().map(Receiver::try_recv) {
        Some(Ok(title)) => {
            let [w, h] = SIZE;
            let image = cache.rgba(w as u32, h as u32, title.picture.still.clone());
            open.shown = Some((Arc::new(title.picture), image));
            open.sound = title.sound.map(|sound| {
                Arc::new(Recording {
                    rate: sound.rate,
                    frames: sound.frames,
                    repeats: sound.repeats,
                })
            });
            open.coming = None;
            true
        }
        Some(Err(TryRecvError::Disconnected)) => {
            open.coming = None;
            false
        }
        _ => false,
    }
}

/// The banner in its frame, centred `middle` points down a page `width` points wide.
pub(super) fn banner(s: &State, width: f32, middle: f32, u: f32) -> Option<El> {
    let (_, image) = s.open.as_ref()?.shown.as_ref()?;
    let edge = 5. * u;
    let radius = ui::TILE_RADIUS * 2.45 * u;
    let w = (SIZE[0] as f32 * u).min(width - 40. * u);
    let h = w * SIZE[1] as f32 / SIZE[0] as f32;
    let art = el()
        .key("banner")
        .size(w, h)
        .pixels(image.pixels())
        .children(moving::banner_slot(s, [w, h]));
    let art = if motion::reduced() {
        art
    } else {
        motion::enter(art, Transition::opacity(), motion::POP.into())
    };
    let colors = ui::channel_palette();
    let face = el()
        .size(w, h)
        .absolute(edge, edge)
        .clip_rounded(radius - edge)
        .fill(C::srgb(if theme::dark() {
            colors.base
        } else {
            colors.face
        }))
        .child(art);
    Some(
        el().size(w + 2. * edge, h + 2. * edge)
            .radius(radius)
            .fill(C::srgb(colors.frame))
            .child(face)
            .absolute((width - w) / 2. - edge, middle - h / 2. - edge),
    )
}
