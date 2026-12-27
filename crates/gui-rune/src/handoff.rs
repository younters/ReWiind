//! The two native windows exchange placement through the launcher's private session directory.
use crate::main_screen::MainScreen;
use crate::tokens::{self as ui, motion};
use rune::{App, El, Tx, WindowGeometry, WindowHandle, WindowPlacement, el};
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub use alchemii_runtime::desktop::ending::DIRECTORY_ENV;
pub const FRAME_ENV: &str = "ALCHEMII_RUNE_WINDOW_FRAME";
/// Beside a picture that does not fill its window.
pub(crate) const BACKDROP: rune::Color = rune::Color::BLACK;

/// What covers a window while a game and the menu change places: the menu's own background,
/// the same in both windows, with `note` once the player has to wait.
pub(crate) fn cover(w: f32, h: f32, opacity: f32, note: Option<&str>) -> El {
    let colors = ui::channel_palette();
    let cover = ui::backdrop(el().key("launch-fade"), colors)
        .absolute(0., 0.)
        .size(w, h)
        .opacity(opacity);
    let Some(note) = note else {
        return cover;
    };
    let u = ui::Sheet::new(w, h, 1, 172.).u;
    let dots = ui::dots(1.6 * u).key("cover-dots");
    cover.child(
        rune::col()
            .size(w, h)
            .center()
            .gap(18. * u)
            .child(motion::spinner(dots))
            .child(crate::frame::ink(note, ui::BODY, u)),
    )
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub struct WindowFrame {
    position: Option<(i32, i32)>,
    content_position: Option<(i32, i32)>,
    size: (u32, u32),
    scale: f64,
    fullscreen: bool,
    maximized: bool,
    restore: Option<((i32, i32), (u32, u32))>,
}

impl WindowFrame {
    pub(crate) fn from_geometry(geometry: WindowGeometry) -> Self {
        Self {
            position: None,
            content_position: None,
            size: geometry.physical_size,
            scale: geometry.scale_factor,
            fullscreen: geometry.full_screen,
            maximized: geometry.maximized,
            restore: None,
        }
    }

    pub(crate) fn sample(window: Option<&WindowHandle>, fallback: Option<Self>) -> Option<Self> {
        let frame = window
            .and_then(WindowHandle::placement)
            .map(|placement| Self {
                position: Some(placement.position),
                content_position: Some(placement.content_position),
                size: placement.content_size,
                scale: placement.scale,
                fullscreen: placement.full_screen,
                maximized: placement.maximized,
                restore: placement.restore,
            })
            .or(fallback)?;
        (frame.size.0 > 0 && frame.size.1 > 0 && frame.scale.is_finite() && frame.scale > 0.)
            .then_some(frame)
    }

    pub(crate) fn launch<S: 'static>(self, app: App<S>) -> App<S> {
        if let Some(position) = self.position {
            app.window_placement(WindowPlacement {
                position,
                content_size: self.size,
                scale: self.scale,
                full_screen: self.fullscreen,
                maximized: self.maximized,
                restore: self.restore,
                ..Default::default()
            })
        } else {
            // Wayland tells a window its scale only once it is open: until then pixels count as
            // points, and a scale of 3 would open the window three times too large. There the app
            // has `logical_size` as its own.
            let options = rune::WindowOptions::default();
            app.window_options(if cfg!(target_os = "linux") {
                options
            } else {
                options.physical_size(self.size)
            })
            .maximized(self.maximized)
            .full_screen(self.fullscreen)
        }
    }

    /// The size in points, the same at any scale.
    pub(crate) fn logical_size(self) -> (f32, f32) {
        let points = |pixels| (f64::from(pixels) / self.scale) as f32;
        (points(self.size.0), points(self.size.1))
    }

    /// Returns false while the receiving window changes its fullscreen state.
    pub(crate) fn restore(self, tx: &mut Tx, previous: Option<Self>) -> bool {
        if previous == Some(self) {
            return true;
        }
        if previous.is_some_and(|frame| frame.fullscreen) != self.fullscreen {
            tx.set_full_screen(self.fullscreen);
            return false;
        }
        if !self.fullscreen {
            let size = self.logical_size();
            if let Some((x, y)) = self.content_position {
                tx.instant();
                tx.set_window_frame([
                    (f64::from(x) / self.scale) as f32,
                    (f64::from(y) / self.scale) as f32,
                    size.0,
                    size.1,
                ]);
            } else {
                tx.resize_window_instant(size);
            }
        }
        true
    }
}

/// A fresh set of messages for each child. The menu owns the directory and removes the messages
/// before starting another child. Each published message is written at most once per launch.
pub struct Handoff(PathBuf);

impl Handoff {
    pub fn new(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn directory(&self) -> &Path {
        &self.0
    }

    pub(crate) fn inherited() -> Option<Self> {
        std::env::var_os(DIRECTORY_ENV).map(|path| Self::new(path.into()))
    }

    fn publish(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        // These are transient messages. Rename prevents a reader seeing a partial frame record.
        let temporary = self.0.join(format!("{name}.tmp"));
        fs::write(&temporary, bytes)?;
        fs::rename(temporary, self.0.join(name))
    }

    pub(crate) fn present_game(&self, frame: Option<WindowFrame>) -> io::Result<()> {
        self.publish("game-presented", &serde_json::to_vec(&frame)?)
    }

    pub fn game_presented(&self) -> bool {
        self.0.join("game-presented").is_file()
    }

    /// The game was refused memory while this menu still had its window.
    pub fn starved(&self) -> bool {
        self.0
            .join(alchemii_runtime::desktop::ending::STARVED)
            .is_file()
    }

    /// `switching`: another game comes next, so the menu only keeps the window covered.
    pub(crate) fn return_to_menu(
        &self,
        frame: Option<WindowFrame>,
        switching: bool,
    ) -> io::Result<()> {
        if switching {
            self.publish("switching", b"")?;
        }
        self.publish("return-to-menu", &serde_json::to_vec(&frame)?)
    }

    pub fn returning(&self) -> Option<Option<WindowFrame>> {
        serde_json::from_slice(&fs::read(self.0.join("return-to-menu")).ok()?).ok()
    }

    pub fn switching(&self) -> bool {
        self.0.join("switching").is_file()
    }

    /// The main screen the player chose in the title's window, for when it ends. Said before
    /// [`Handoff::return_to_menu`].
    pub(crate) fn choose_main(&self, main: MainScreen) -> io::Result<()> {
        self.publish("main-screen", &serde_json::to_vec(&main)?)
    }

    pub fn main_chosen(&self) -> Option<MainScreen> {
        serde_json::from_slice(&fs::read(self.0.join("main-screen")).ok()?).ok()
    }

    /// The disc the player put in the Wii Menu's drive, by its place in the list of discs.
    pub(crate) fn choose_disc(&self, disc: usize) -> io::Result<()> {
        self.publish("disc", &serde_json::to_vec(&disc)?)
    }

    pub fn disc_chosen(&self) -> Option<usize> {
        serde_json::from_slice(&fs::read(self.0.join("disc")).ok()?).ok()
    }

    pub fn present_menu(&self) -> io::Result<()> {
        self.publish("menu-presented", b"")
    }

    pub(crate) fn menu_presented(&self) -> bool {
        self.0.join("menu-presented").is_file()
    }

    pub fn clear(&self) -> io::Result<()> {
        for name in [
            "game-presented",
            "return-to-menu",
            "menu-presented",
            "switching",
            "trouble",
            alchemii_runtime::desktop::ending::STARVED,
            "main-screen",
            "main-screen.tmp",
            "disc",
            "disc.tmp",
            "switching.tmp",
            "game-presented.tmp",
            "return-to-menu.tmp",
            "menu-presented.tmp",
        ] {
            if let Err(error) = fs::remove_file(self.0.join(name))
                && error.kind() != io::ErrorKind::NotFound
            {
                return Err(error);
            }
        }
        Ok(())
    }
}

pub(crate) fn log(event: &str, frame: Option<WindowFrame>) {
    alchemii_runtime::desktop::trace_handoff(format_args!("{event}: {frame:?}"));
}
