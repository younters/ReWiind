//! The SD card page, shared by the desktop and browser home menus.

use super::{Action, Cue, El, Kind, Screen, State, Tx, cue, el, ui, wheel};
use crate::frame;
use crate::glyph::Glyph;
use rune::{Color, Pixels};
use std::path::PathBuf;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Platform {
    #[default]
    Wii,
    GameCube,
}

pub struct Icon {
    width: u32,
    height: u32,
    pixels: Pixels,
}

impl Icon {
    pub fn new(width: u32, height: u32, rgba: Vec<u8>) -> Self {
        Self {
            width,
            height,
            pixels: Pixels::from_rgba(width, height, rgba),
        }
    }
}

pub struct Entry {
    pub id: String,
    pub platform: Platform,
    pub name: String,
    pub game: String,
    pub icon: Option<Icon>,
    pub size: u64,
    pub changed: Option<u64>,
    pub detail: Option<String>,
    pub has_states: bool,
}

#[derive(Default)]
pub struct List {
    pub entries: Vec<Entry>,
    pub free_blocks: Option<u16>,
    pub card_notice: Option<String>,
    pub has_states: bool,
}

pub struct EarlierCopy {
    pub path: PathBuf,
    pub changed: Option<u64>,
}

struct TargetSave {
    id: String,
    name: String,
    game: String,
    has_states: bool,
}

enum Restore {
    File(PathBuf),
    Browser,
    Single(TargetSave, PathBuf),
    Delete(TargetSave),
}

#[derive(Default)]
pub(super) struct Page {
    list: Option<List>,
    tab: Platform,
    selected: Option<String>,
    restore: Option<Restore>,
    message: String,
    undo: bool,
    earlier: Option<Vec<EarlierCopy>>,
}

pub(super) const ROWS: usize = 5;

const SAVING: &str = "The last game is still saving. One moment…";

impl Page {
    fn rows(&self) -> impl Iterator<Item = &Entry> {
        self.list
            .iter()
            .flat_map(|list| &list.entries)
            .filter(|entry| entry.platform == self.tab)
    }

    fn selected(&self) -> Option<&Entry> {
        self.rows()
            .find(|entry| self.selected.as_deref() == Some(&entry.id))
    }
}

impl State {
    pub(super) fn open_saves(&mut self) {
        self.saves = Page::default();
        self.refresh_saves();
        self.show(Screen::SaveData);
    }

    /// The last game has written everything: what it saved shows, and can be changed.
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn saves_written(&mut self) {
        self.saves.message.clear();
        self.refresh_saves();
    }

    fn refresh_saves(&mut self) {
        if self.saving {
            self.saves.message = SAVING.into();
            return;
        }
        match self.menu.save_list() {
            Ok(list) => self.saves.list = list,
            Err(error) => self.saves.message = error,
        }
        if self.saves.selected().is_none() {
            self.saves.selected = None;
        }
        self.listed = self
            .listed
            .min(self.saves.rows().count().saturating_sub(ROWS));
    }

    pub(super) fn back_from_saves(&mut self) {
        if self.saves.restore.take().is_some()
            || self.saves.earlier.take().is_some()
            || self.saves.selected.take().is_some()
        {
            cue::play(Cue::Back);
        } else {
            self.show(Screen::Home);
        }
    }

    pub(super) fn scroll_saves(&mut self, lines: i32) {
        if self.saves.selected.is_none()
            && self.saves.restore.is_none()
            && self.saves.earlier.is_none()
        {
            self.listed = self
                .listed
                .saturating_add_signed(-lines as isize)
                .min(self.saves.rows().count().saturating_sub(ROWS));
        }
    }

    pub(super) fn scroll_from_save_row(&mut self, step: crate::host::Navigate) -> bool {
        use crate::host::Navigate::{Down, Up};
        let Some(row) = self
            .focus
            .focused()
            .as_deref()
            .and_then(|key| key.strip_prefix("save-row-"))
            .and_then(|row| row.parse::<usize>().ok())
        else {
            return false;
        };
        let lines = match step {
            Down if row == ROWS - 1 => -1,
            Up if row == 0 => 1,
            _ => return false,
        };
        let previous = self.listed;
        self.scroll_saves(lines);
        self.listed != previous
    }

    fn save_data_ready(&mut self) -> bool {
        if self.running || self.playing {
            self.saves.message = "Close the game first.".into();
            return false;
        }
        if self.saving {
            self.saves.message = SAVING.into();
            return false;
        }
        self.saves.message.clear();
        true
    }

    fn choose_restore(&mut self, tx: &mut Tx) {
        if !self.save_data_ready() {
            return;
        }
        if !self.menu.storage_dialog() {
            self.saves.restore = Some(Restore::Browser);
            cue::play(Cue::Dialog);
            return;
        }
        let options = rune::FileDialogOptions {
            title: "Choose a save data backup".into(),
            ..Default::default()
        }
        .filter("Alchemii backup", &["alchemii-backup"]);
        tx.open_file(options, |s: &mut State, result, _| match result {
            Ok(Some(path)) => s.selected_restore_file(path),
            Ok(None) => {}
            Err(error) => s.saves.message = error.to_string(),
        });
    }

    fn selected_restore_file(&mut self, path: PathBuf) {
        self.saves.restore = Some(Restore::File(path));
        cue::play(Cue::Dialog);
    }

    fn restore_saves(&mut self, _: &mut Tx) {
        let Some(restore) = self.saves.restore.take() else {
            return;
        };
        if !self.save_data_ready() {
            return;
        }
        self.saves.message = match restore {
            Restore::File(path) => match self.menu.storage_file(true, &path) {
                Ok(()) => {
                    crate::theme::reload();
                    self.saves.undo = false;
                    self.saves.earlier = None;
                    self.refresh_saves();
                    "Save data restored.".into()
                }
                Err(error) => error,
            },
            Restore::Browser => self
                .menu
                .panel_action(Kind::Storage, Action::Import)
                .unwrap_or_else(|error| error),
            Restore::Single(save, path) => {
                let result = self.menu.restore_save(&save.id, &path);
                self.finish_individual(result, "Save data restored.")
            }
            Restore::Delete(save) => {
                let result = self.menu.delete_save(&save.id);
                self.finish_individual(result, "Save data deleted.")
            }
        };
    }

    fn finish_individual(&mut self, result: Result<(), String>, message: &str) -> String {
        match result {
            Ok(()) => {
                self.saves.undo = true;
                self.refresh_saves();
                message.to_owned()
            }
            Err(error) => error,
        }
    }

    fn selected_target(&self) -> Option<TargetSave> {
        self.saves.selected().map(|entry| TargetSave {
            id: entry.id.clone(),
            name: entry.name.clone(),
            game: entry.game.clone(),
            has_states: entry.has_states,
        })
    }

    fn choose_single_restore(&mut self, tx: &mut Tx) {
        if !self.save_data_ready() {
            return;
        }
        let Some(save) = self.selected_target() else {
            return;
        };
        let options = rune::FileDialogOptions {
            title: "Choose a backup for this save".into(),
            ..Default::default()
        }
        .filter("Alchemii save", &["alchemii-save"]);
        tx.open_file(options, move |s: &mut State, result, _| match result {
            Ok(Some(path)) => {
                s.saves.restore = Some(Restore::Single(save, path));
                cue::play(Cue::Dialog);
            }
            Ok(None) => {}
            Err(error) => s.saves.message = error.to_string(),
        });
    }

    fn ask_delete(&mut self, _: &mut Tx) {
        if self.save_data_ready()
            && let Some(save) = self.selected_target()
        {
            self.saves.restore = Some(Restore::Delete(save));
            cue::play(Cue::Dialog);
        }
    }

    fn undo_save_change(&mut self, _: &mut Tx) {
        if !self.save_data_ready() {
            return;
        }
        self.saves.message = match self.menu.undo_save() {
            Ok(()) => {
                self.saves.undo = false;
                self.refresh_saves();
                "Change undone.".into()
            }
            Err(error) => error,
        };
    }

    fn open_earlier_copies(&mut self, _: &mut Tx) {
        if !self.save_data_ready() {
            return;
        }
        match self.menu.earlier_saves() {
            Ok(copies) => {
                self.saves.earlier = Some(copies);
                cue::play(Cue::Screen);
            }
            Err(error) => self.saves.message = error,
        }
    }

    fn back_up_saves(&mut self, tx: &mut Tx, whole: bool) {
        if !self.save_data_ready() {
            return;
        }
        if !self.menu.storage_dialog() {
            self.saves.message = self
                .menu
                .panel_action(Kind::Storage, Action::Export)
                .unwrap_or_else(|error| error);
            return;
        }
        let id = if whole {
            None
        } else {
            self.saves.selected.clone()
        };
        let extension = if whole {
            "alchemii-backup"
        } else {
            "alchemii-save"
        };
        let options = rune::FileDialogOptions {
            file_name: Some(format!("Alchemii.{extension}")),
            title: "Back up save data".into(),
            ..Default::default()
        }
        .filter("Alchemii backup", &[extension]);
        tx.save_file(options, move |s: &mut State, answer, _| {
            let result = match answer {
                Ok(Some(path)) => match id.as_deref() {
                    Some(id) => s.menu.backup_save(id, &path),
                    None => s.menu.storage_file(false, &path),
                },
                Ok(None) => return,
                Err(error) => Err(error.to_string()),
            };
            s.saves.message = result.map_or_else(|error| error, |()| "Backup saved.".into());
        });
    }
}

fn size(entry: &Entry) -> String {
    if entry.platform == Platform::GameCube {
        let blocks = entry.size / 8192;
        return format!("{blocks} {}", if blocks == 1 { "block" } else { "blocks" });
    }
    format!("{} KB", entry.size.saturating_add(512) / 1024)
}

fn date(entry: &Entry) -> String {
    entry
        .changed
        .map_or_else(|| "Unknown".into(), crate::clock::stamp)
}

fn icon(entry: &Entry, rect @ [x, y, w, h]: [f32; 4], u: f32) -> El {
    if let Some(icon) = &entry.icon {
        let scale = (w / icon.width as f32).min(h / icon.height as f32);
        let (iw, ih) = (icon.width as f32 * scale, icon.height as f32 * scale);
        return frame::place(el(), [x + (w - iw) / 2., y + (h - ih) / 2., iw, ih])
            .clip_rounded(8. * u)
            .child(el().size(iw, ih).pixels(&icon.pixels));
    }
    frame::place(ui::sunk(el(), ui::palette().field, u), rect)
        .radius(8. * u)
        .center()
        .child(crate::glyph::view(
            Glyph::Save,
            h * 0.5,
            Color::srgb(ui::palette().muted),
            Color::TRANSPARENT,
        ))
}

fn save_row(s: &State, entry: &Entry, slot: usize, rect: [f32; 4], u: f32) -> El {
    let mut description = size(entry);
    if let Some(detail) = &entry.detail {
        description.push_str(&format!("   ·   {detail}"));
    }
    if let Some(changed) = entry.changed {
        description.push_str(&format!("   ·   {}", crate::clock::stamp(changed)));
    }
    let (w, h) = (rect[2] / u, rect[3] / u);
    let room = (w - 120. - 52.) * u;
    let face = ui::tray(el(), u)
        .radius(ui::CARD_RADIUS * u)
        .child(icon(entry, [18. * u, 8. * u, 88. * u, (h - 16.) * u], u))
        .child(
            frame::ink(&entry.name, 23., u)
                .max_w(room)
                .truncate()
                .absolute(120. * u, (h / 2. - 27.) * u),
        )
        .child(
            frame::muted(description, 17., u)
                .max_w(room)
                .truncate()
                .absolute(120. * u, (h / 2. + 3.) * u),
        )
        .child(frame::muted("›", 30., u).absolute((w - 36.) * u, (h / 2. - 19.) * u));
    let id = entry.id.clone();
    frame::press(
        s,
        face,
        rect,
        ui::CARD_RADIUS * u,
        u,
        (&format!("save-row-{slot}"), &entry.name),
        move |s: &mut State, _| {
            s.saves.selected = Some(id.clone());
            s.saves.message.clear();
            cue::play(Cue::Screen);
        },
    )
}

/// A save's card is this many units tall.
const DETAILS: f32 = 316.;

/// What a button does.
type Press = fn(&mut State, &mut Tx);

fn details(s: &State, entry: &Entry, [x, y, w, h]: [f32; 4], u: f32) -> El {
    let when = if entry.platform == Platform::GameCube {
        "Card updated"
    } else {
        "Last changed"
    };
    // The picture, and the text beside it.
    let narrow = w < 600. * u;
    let picture = if narrow { [150., 112.] } else { [192., 144.] };
    let left = 34. + picture[0] + 28.;
    let room = w / u - left - 28.;
    let mut card = frame::place(ui::tray(el(), u), [x, y, w, h])
        .radius(frame::TILE_RADIUS * u)
        .child(icon(
            entry,
            [34. * u, 34. * u, picture[0] * u, picture[1] * u],
            u,
        ))
        .child(
            frame::ink(&entry.name, ui::fitting(&entry.name, 31., room), u)
                .max_w(room * u)
                .truncate()
                .absolute(left * u, 32. * u),
        );
    for (i, (label, value)) in [
        ("Game", entry.game.clone()),
        ("Size", size(entry)),
        (when, date(entry)),
    ]
    .into_iter()
    .enumerate()
    {
        let top = (86. + i as f32 * 34.) * u;
        card = card
            .child(frame::muted(label, 17., u).absolute(left * u, top + 1.5 * u))
            .child(
                frame::ink(&value, ui::fitting(&value, 19., room - 124.), u)
                    .max_w((room - 120.) * u)
                    .truncate()
                    .absolute((left + 120.) * u, top),
            );
    }
    let mut list: Vec<(&str, &str, Press)> =
        vec![("save-backup", "Back up", |s, tx| s.back_up_saves(tx, false))];
    if s.menu.storage_dialog() {
        list.push(("save-restore-one", "Restore", State::choose_single_restore));
        list.push(("save-delete", "Delete", State::ask_delete));
    }
    // Focus and pointer geometry are in window coordinates. The buttons sit over the card.
    let n = list.len() as f32;
    let width = ((w / u - 68. - 14. * (n - 1.)) / n).min(ui::PILL_W);
    let from = x + (w - (n * (width + 14.) - 14.) * u) / 2.;
    let mut all = el().w_full().h_full().child(card);
    for (i, (key, name, does)) in list.into_iter().enumerate() {
        let rect = [
            from + i as f32 * (width + 14.) * u,
            y + h - (58. + 28.) * u,
            width * u,
            58. * u,
        ];
        all = all.child(frame::pill(s, rect, u, key, name, does));
    }
    all
}

impl State {
    /// Whether saves can be backed up and restored here.
    fn keeps_backups(&self) -> bool {
        self.menu.storage_dialog() || self.menu.offers(Kind::Storage)
    }

    /// The buttons under the page: Menu or Back, and what is done with all the saves.
    fn save_actions(&self) -> Vec<(&'static str, &'static str, Press)> {
        let back: Press = |s, _| s.back_from_saves();
        let inside = self.saves.selected().is_some() || self.saves.earlier.is_some();
        let mut list = vec![("save-back", if inside { "Back" } else { "Wii Menu" }, back)];
        if self.keeps_backups() && !inside {
            list.push(("save-all-backup", "Back up everything", |s, tx| {
                s.back_up_saves(tx, true)
            }));
            list.push((
                "save-all-restore",
                "Restore everything",
                State::choose_restore,
            ));
        }
        if self.menu.storage_dialog() && !inside {
            list.push(("save-earlier", "Earlier copies", State::open_earlier_copies));
        }
        if self.saves.undo {
            list.push(("save-undo", "Undo", State::undo_save_change));
        }
        list
    }

    pub(super) fn save_buttons(&self) -> usize {
        self.save_actions().len()
    }
}

/// The question before saves are replaced or deleted: its title, what happens, and the answer
/// that goes on.
fn ask(s: &State, restore: &Restore) -> (String, String, &'static str) {
    let file = |path: &PathBuf| {
        let name = path.file_name().unwrap_or(path.as_os_str());
        name.to_string_lossy().into_owned()
    };
    let resumed = |has_states: bool| {
        if has_states {
            " A slot you load, or a GameCube game you resume, still uses the saves from that moment."
        } else {
            ""
        }
    };
    match restore {
        Restore::File(path) => (
            "Restore everything?".into(),
            format!(
                "Your saves, Miis and settings are replaced with the ones in {}. Alchemii keeps \
                 a copy of what you have now.{}",
                file(path),
                resumed(s.saves.list.as_ref().is_some_and(|list| list.has_states))
            ),
            "Restore",
        ),
        Restore::Browser => (
            "Restore everything?".into(),
            "Your save data in this browser is replaced with the backup you choose next.".into(),
            "Restore",
        ),
        Restore::Single(save, path) => (
            format!("Restore {}?", save.name),
            format!(
                "It is replaced with the save in {}. You can undo this.{}",
                file(path),
                resumed(save.has_states)
            ),
            "Restore",
        ),
        Restore::Delete(save) => (
            if save.name == save.game {
                format!("Delete {}?", save.name)
            } else {
                format!("Delete {} from {}?", save.name, save.game)
            },
            format!("You can undo this.{}", resumed(save.has_states)),
            "Delete",
        ),
    }
}

pub(super) fn view(s: &State, root: El, w: f32, h: f32) -> El {
    let sheet = s.sheet(w, h);
    let u = sheet.u;
    const HEAD: f32 = ui::TITLE * 1.35 + 18.;
    const TABS: f32 = 51.;
    const ROW: f32 = 66.;
    const STEP: f32 = ROW + 8.;
    let width = sheet.list();
    let title = |top, text: &str| frame::centered(&[text.to_owned()], ui::TITLE, w, top, u);
    let mut root = sheet.strip(root);
    for (i, (key, name, does)) in s.save_actions().into_iter().enumerate() {
        root = root.child(frame::pill(s, sheet.button(i), u, key, name, does));
    }
    // What the last action came to, between the content and the line.
    const NOTE: f32 = 34.;
    if !s.saves.message.is_empty() {
        let lines = frame::lines(&s.saves.message, ui::NOTE, sheet.width(760.));
        let top = sheet.line() - (lines.len() as f32 * ui::NOTE * 1.35 + 12.) * u;
        root = root.child(frame::centered(&lines, ui::NOTE, w, top, u));
    }
    if let Some(copies) = &s.saves.earlier {
        const COPY: f32 = ui::PILL_H + 14.;
        let top = sheet.top(HEAD + 3. * COPY);
        root = root.child(title(top, "Earlier copies"));
        if copies.is_empty() {
            root = root.children(frame::nothing(
                &sheet,
                Glyph::Save,
                "An earlier copy appears after you restore everything.",
                top + HEAD * u,
            ));
        }
        for (i, copy) in copies.iter().enumerate() {
            let path = copy.path.clone();
            let order = match (i, copies.len()) {
                (0, _) => "Most recent",
                (1, 3) => "Previous",
                _ => "Oldest",
            };
            let name = copy.changed.map_or_else(
                || order.to_owned(),
                |time| format!("{order}   ·   {}", crate::clock::stamp(time)),
            );
            let y = top + (HEAD + i as f32 * COPY) * u;
            root = root.child(frame::pill(
                s,
                sheet.rect(-250., y, 500., ui::PILL_H),
                u,
                &format!("save-history-{i}"),
                &name,
                move |s, _| s.selected_restore_file(path.clone()),
            ));
        }
    } else if let Some(entry) = s.saves.selected() {
        let top = sheet.top(HEAD + DETAILS);
        root = root.child(title(top, "Save data")).child(details(
            s,
            entry,
            sheet.rect(-width / 2., top + HEAD * u, width, DETAILS),
            u,
        ));
    } else if let Some(list) = &s.saves.list {
        // A tall window has the free space and the scroll buttons in rows of their own.
        let free = if sheet.tall { 32. } else { 0. };
        let foot = if sheet.tall { 62. } else { 0. };
        let rows_h = ROWS as f32 * STEP - 8.;
        let top = sheet.top(HEAD + TABS + free + 14. + rows_h + foot + NOTE);
        root = root.child(title(top, "Save data"));
        let tabs = top + HEAD * u;
        let choices = [
            (
                Platform::Wii,
                "save-wii",
                "Wii",
                s.saves.tab == Platform::Wii,
            ),
            (
                Platform::GameCube,
                "save-gamecube",
                "GameCube",
                s.saves.tab == Platform::GameCube,
            ),
        ];
        let across = if sheet.tall { width } else { 380. };
        root = root.children(frame::segments(
            s,
            sheet.rect(-across / 2., tabs, across, TABS),
            u,
            &choices,
            |s: &mut State, tab| {
                s.saves.tab = tab;
                s.listed = 0;
            },
        ));
        let mut notice = None;
        if s.saves.tab == Platform::GameCube {
            if let Some(free) = list.free_blocks {
                let room = if sheet.tall {
                    sheet.rect(-width / 2., tabs + TABS * u, width, 34.)
                } else {
                    sheet.rect(across / 2., tabs, (width - across) / 2., TABS)
                };
                let text = frame::muted(format!("{free} blocks free"), 18., u);
                let place = frame::place(rune::row(), room).items_center();
                root = root.child(if sheet.tall {
                    place.justify_center().child(text)
                } else {
                    place.justify_end().child(text)
                });
            }
            notice = list.card_notice.as_deref();
        }
        let first = tabs + (TABS + free + 14.) * u;
        let mut rows = s.saves.rows().skip(s.listed).take(ROWS).peekable();
        if rows.peek().is_none() {
            root = root.children(frame::nothing(
                &sheet,
                Glyph::Save,
                notice.unwrap_or("No saves yet. They show up here after a game saves."),
                first,
            ));
        }
        for (i, entry) in rows.enumerate() {
            let y = first + i as f32 * STEP * u;
            root = root.child(save_row(
                s,
                entry,
                i,
                sheet.rect(-width / 2., y, width, ROW),
                u,
            ));
        }
        root = root.children(frame::scrollers(
            s,
            u,
            super::scroll_spots(&sheet, width, first, rows_h),
            [s.listed > 0, s.listed + ROWS < s.saves.rows().count()],
            State::scroll_saves,
        ));
    } else {
        let top = sheet.top(HEAD + 420.);
        root = root.child(title(top, "Save data"));
        if s.keeps_backups() {
            root = root.children(frame::nothing(
                &sheet,
                Glyph::Save,
                "Keep all the saves in this browser in a file, or bring them back from one.",
                top + HEAD * u,
            ));
        }
    }
    if let Some(restore) = &s.saves.restore {
        let (heading, text, yes) = ask(s, restore);
        root = root.child(frame::question(
            s,
            [w, h],
            u,
            (
                if yes == "Delete" {
                    Glyph::Cross
                } else {
                    Glyph::Save
                },
                &heading,
                &text,
            ),
            [
                (
                    "save-cancel".into(),
                    "Cancel",
                    Box::new(|s: &mut State, _| s.back_from_saves()),
                ),
                ("save-confirm".into(), yes, Box::new(State::restore_saves)),
            ],
        ));
    }
    wheel::lines(root, |s: &mut State, lines, _| s.scroll_saves(lines))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) mod tests;
