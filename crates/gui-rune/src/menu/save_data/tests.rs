use super::*;
use crate::design::{self, SHAPES};
use crate::menu::{Menu, Poll, Tile, app, navigate};
use rune::{Env, Key, KeyEvent, Runtime};
use std::path::PathBuf;

struct Sample {
    many: bool,
    deleted: bool,
}

impl Menu for Sample {
    fn tiles(&mut self) -> Vec<Tile> {
        Vec::new()
    }
    fn play(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn add(&mut self, _: Vec<PathBuf>) -> Result<(), String> {
        Ok(())
    }
    fn remove(&mut self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn extensions(&self) -> &'static [&'static str] {
        &[]
    }
    fn folders(&self) -> Vec<String> {
        vec!["/sample/games".into()]
    }
    fn poll(&mut self) -> Poll {
        Poll::default()
    }
    fn storage_dialog(&self) -> bool {
        true
    }

    fn settings(&mut self) -> Result<crate::settings::Data, String> {
        use alchemii_gui::display::{Preferences, Values};
        Ok(crate::settings::Data {
            display: Preferences::read(
                &serde_json::json!({}),
                Values::new(),
                Values::new(),
                None,
                |_| {},
            ),
            capabilities: crate::settings::tests::metal_like(),
            packs: Vec::new(),
            sound: Default::default(),
            overlay: Default::default(),
            dsu: Default::default(),
            disc: Default::default(),
            offered: Default::default(),
        })
    }
    fn save_display(&mut self, _: &alchemii_gui::display::Edits) -> Result<(), String> {
        Ok(())
    }
    fn save_sound(&mut self, _: crate::settings::Sound) -> Result<(), String> {
        Ok(())
    }
    fn save_overlay(&mut self, _: &crate::overlay::Overlay) -> Result<(), String> {
        Ok(())
    }
    fn save_disc(&mut self, _: crate::settings::Disc) -> Result<(), String> {
        Ok(())
    }
    fn save_dsu(&mut self, _: &[crate::host::dsu::DsuServerConfig]) -> Result<(), String> {
        Ok(())
    }

    fn delete_save(&mut self, _: &str) -> Result<(), String> {
        self.deleted = true;
        Ok(())
    }

    fn undo_save(&mut self) -> Result<(), String> {
        self.deleted = false;
        Ok(())
    }

    fn earlier_saves(&mut self) -> Result<Vec<EarlierCopy>, String> {
        Ok([1_797_120_000, 1_797_033_600]
            .into_iter()
            .enumerate()
            .map(|(i, changed)| EarlierCopy {
                path: PathBuf::from(format!("/sample/recovery-{}.alchemii-backup", i + 1)),
                changed: Some(changed),
            })
            .collect())
    }

    fn save_list(&mut self) -> Result<Option<List>, String> {
        let mut entries = Vec::new();
        for (id, name, platform, size, color) in [
            (
                "orbit",
                "Orbit Garden",
                Platform::Wii,
                42_017,
                [39, 145, 208],
            ),
            (
                "ridge",
                "Juniper Ridge",
                Platform::Wii,
                12_288,
                [103, 163, 94],
            ),
            ("miis", "Miis", Platform::Wii, 20_480, [123, 125, 182]),
            (
                "inlet",
                "Silver Inlet",
                Platform::GameCube,
                16_384,
                [49, 149, 163],
            ),
            (
                "paper",
                "Paper Regatta",
                Platform::GameCube,
                8192,
                [204, 142, 67],
            ),
        ] {
            let rgba = (0..48)
                .flat_map(|y| {
                    (0..64).flat_map(move |x| {
                        let shape = (x - 32) * (x - 32) + (y - 24) * (y - 24) < 160;
                        if shape {
                            [244, 247, 229, 255]
                        } else {
                            [color[0], color[1], color[2], 255]
                        }
                    })
                })
                .collect();
            entries.push(Entry {
                id: id.into(),
                platform,
                name: name.into(),
                size,
                game: name.into(),
                icon: Some(Icon::new(64, 48, rgba)),
                changed: Some(1_797_120_000),
                detail: None,
                has_states: id != "miis",
            });
        }
        if self.deleted && !entries.is_empty() {
            entries.remove(0);
        }
        if self.many {
            entries.retain(|entry| entry.platform == Platform::GameCube);
            entries.extend((1..=20).map(|n| Entry {
                id: format!("demo-{n:02}"),
                name: format!("Sample Save {n:02}"),
                game: "Sample Game".into(),
                platform: Platform::Wii,
                icon: None,
                size: 1024 * n,
                changed: None,
                detail: None,
                has_states: false,
            }));
        }
        Ok(Some(List {
            entries,
            free_blocks: Some(248),
            card_notice: None,
            has_states: true,
        }))
    }
}

fn runtime(many: bool) -> Runtime<State> {
    let (app, _) = app(Box::new(Sample {
        many,
        deleted: false,
    }));
    let mut rt = app.headless_runtime((1280., 800.), Env::new(false, 1.));
    design::settle(&mut rt);
    click(&mut rt, "folders");
    rt
}

fn click(rt: &mut Runtime<State>, key: &str) {
    assert!(rt.find(key).is_some(), "missing button {key}");
    rt.click(key);
    design::settle(rt);
}

fn escape(rt: &mut Runtime<State>) {
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Default::default(),
    });
    design::settle(rt);
}

fn choose_backup(rt: &mut Runtime<State>) {
    assert!(rt.find("save-all-restore").is_some());
    // Rune owns the platform picker's UI. Feed the picked file to the same handler.
    rt.update(|s, _| {
        s.selected_restore_file(PathBuf::from("/sample/Family saves.alchemii-backup"))
    });
    design::settle(rt);
}

#[test]
fn save_data_pages_through_twenty_saves() {
    let mut rt = runtime(true);
    for first in [0, 5, 10, 15] {
        rt.update(|s, _| {
            assert_eq!(s.listed, first);
            let names: Vec<_> = s
                .saves
                .rows()
                .skip(s.listed)
                .take(ROWS)
                .map(|entry| entry.name.clone())
                .collect();
            assert_eq!(
                names,
                (first + 1..=first + 5)
                    .map(|n| format!("Sample Save {n:02}"))
                    .collect::<Vec<_>>()
            );
        });
        rt.update(|s, tx| {
            navigate(s, crate::host::Navigate::PageRight, tx);
        });
        design::settle(&mut rt);
    }
    rt.update(|s, _| assert_eq!(s.listed, 15));
    rt.update(|s, tx| {
        navigate(s, crate::host::Navigate::PageLeft, tx);
    });
    design::settle(&mut rt);
    rt.update(|s, _| assert_eq!(s.listed, 10));
    rt.wheel_event(rune::WheelEvent::new(0., 44.).at(600., 330.));
    design::settle(&mut rt);
    rt.update(|s, _| assert_eq!(s.listed, 8));
}

#[test]
fn save_data_navigation() {
    let mut rt = runtime(false);
    click(&mut rt, "save-gamecube");
    click(&mut rt, "save-row-0");
    assert!(rt.find("save-backup").is_some());
    escape(&mut rt);
    click(&mut rt, "save-wii");
    click(&mut rt, "save-row-0");
    click(&mut rt, "save-back");
    choose_backup(&mut rt);
    assert!(rt.find("save-confirm").is_some());
    click(&mut rt, "save-cancel");

    rt.update(|s, tx| {
        navigate(s, crate::host::Navigate::Back, tx);
    });
    design::settle(&mut rt);
    click(&mut rt, "options");
    click(&mut rt, "settings-folders");
    assert!(rt.find("menu-options").is_some());
    escape(&mut rt);
    assert!(rt.find("settings-folders").is_some());
}

#[test]
fn save_data_delete_requires_confirmation_and_offers_undo() {
    let mut rt = runtime(false);
    click(&mut rt, "save-row-0");
    click(&mut rt, "save-delete");
    assert!(rt.find("save-confirm").is_some());
    click(&mut rt, "save-cancel");
    assert!(rt.find("save-backup").is_some());
    click(&mut rt, "save-delete");
    click(&mut rt, "save-confirm");
    assert!(rt.find("save-backup").is_none());
    click(&mut rt, "save-undo");
    assert!(rt.find("save-undo").is_none());
    assert!(rt.find("save-row-0").is_some());
}

#[test]
fn save_data_waits_for_the_last_game_to_save() {
    let mut rt = runtime(false);
    click(&mut rt, "save-row-0");
    rt.update(|s, tx| {
        s.saving = true;
        s.ask_delete(tx);
        assert!(s.saves.restore.is_none() && s.saves.message == SAVING);
        s.choose_restore(tx);
        s.choose_single_restore(tx);
        s.undo_save_change(tx);
        assert!(s.saves.restore.is_none() && s.saves.message == SAVING);
        // A question from just before is not carried out.
        s.saves.restore = s.selected_target().map(Restore::Delete);
        s.restore_saves(tx);
        assert!(s.saves.selected().is_some() && s.saves.message == SAVING);
        // Opened anew it lists nothing that may still change.
        s.open_saves();
        assert!(s.saves.list.is_none() && s.saves.message == SAVING);
        s.saving = false;
        s.saves_written();
        assert!(s.saves.list.is_some() && s.saves.message.is_empty());
    });
    design::settle(&mut rt);
    assert!(rt.find("save-row-0").is_some());
}

#[test]
fn save_data_earlier_copy_opens_confirmation() {
    let mut rt = runtime(false);
    click(&mut rt, "save-earlier");
    click(&mut rt, "save-history-1");
    assert!(rt.find("save-confirm").is_some());
    click(&mut rt, "save-cancel");
    assert!(rt.find("save-history-1").is_some());
}

#[test]
fn save_data_buttons_fit() {
    let mut rt = runtime(false);
    for (name, w, h) in SHAPES {
        rt.set_viewport((w, h), 1.);
        rt.pointer_leave();
        design::settle(&mut rt);
        design::buttons_fit(&rt, w, h, name);
        click(&mut rt, "save-row-0");
        design::buttons_fit(&rt, w, h, name);
        escape(&mut rt);
        choose_backup(&mut rt);
        design::buttons_fit(&rt, w, h, name);
        escape(&mut rt);
    }
}

/// The page's screens, for `screens.rs`.
pub(crate) fn tour(visit: &mut impl crate::screens::Visit) {
    let mut rt = runtime(false);
    visit.see(&mut rt, "saves");
    click(&mut rt, "save-gamecube");
    visit.see(&mut rt, "saves-gamecube");
    click(&mut rt, "save-wii");
    rt.update(|s, _| s.saves.message = "Backup saved.".into());
    visit.see(&mut rt, "saves-message");
    click(&mut rt, "save-row-0");
    visit.see(&mut rt, "save");
    rt.update(|s, _| {
        let save = s.selected_target().unwrap();
        let path = PathBuf::from("/sample/Orbit.alchemii-save");
        s.saves.restore = Some(Restore::Single(save, path));
    });
    visit.see(&mut rt, "save-restore-one");
    escape(&mut rt);
    click(&mut rt, "save-delete");
    visit.see(&mut rt, "save-delete");
    click(&mut rt, "save-confirm");
    visit.see(&mut rt, "saves-undo");
    click(&mut rt, "save-undo");
    click(&mut rt, "save-earlier");
    visit.see(&mut rt, "saves-earlier");
    rt.update(|s, _| s.saves.earlier = Some(Vec::new()));
    visit.see(&mut rt, "saves-earlier-empty");
    escape(&mut rt);
    choose_backup(&mut rt);
    visit.see(&mut rt, "save-restore");
    let mut rt = runtime(true);
    rt.update(|s, _| s.scroll_saves(-3));
    visit.see(&mut rt, "saves-many");
    rt.update(|s, _| {
        s.listed = 0;
        s.saves.list = Some(List::default());
    });
    visit.see(&mut rt, "saves-empty");
}
