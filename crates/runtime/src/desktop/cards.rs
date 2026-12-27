use super::{Arguments, save_writer, session::SessionMachine};
use alchemii_card::{Diverged, Merged, Slot, flash_identifier, format, megabits};
use std::{
    ffi::OsStr,
    fs, io,
    path::PathBuf,
    time::{Duration, Instant},
};

enum Target {
    None,
    Memory,
    File(PathBuf),
}

struct SlotFile {
    target: Target,
    megabits: u32,
    fresh: bool,
    last_write: Option<Instant>,
    /// A save state was loaded whose card is not what the file has (spec 06e section 6).
    diverged: Option<Diverged>,
}

pub(super) struct Cards {
    slots: [SlotFile; 2],
    /// Something the player should read.
    notice: Option<String>,
}

pub(super) fn parse_blocks(value: &OsStr) -> Result<u32, String> {
    let blocks = super::number(value)?;
    megabits(blocks).ok_or_else(|| "card blocks must be 59, 123, 251, 507, 1019 or 2043".into())
}

impl Cards {
    pub(super) fn new(args: &Arguments, default_a: Option<PathBuf>) -> Self {
        let paths = [
            args.card_paths[0].clone().or(default_a),
            args.card_paths[1].clone(),
        ];
        let mut sizes = args.card_blocks.into_iter();
        let slots = paths.map(|path| SlotFile {
            target: match path {
                None => Target::None,
                Some(path) if path.as_os_str() == "none" => Target::None,
                Some(path) if path.as_os_str() == "memory" => Target::Memory,
                Some(path) => Target::File(path),
            },
            megabits: sizes.next().flatten().unwrap_or(16),
            fresh: false,
            last_write: None,
            diverged: None,
        });
        Self {
            slots,
            notice: None,
        }
    }

    /// A save state replaced the cards of `machine`. From now on a card file that is not the same
    /// gets only the saves the guest changes, so those made after the state survive.
    pub(super) fn loaded_state(&mut self, machine: &mut impl SessionMachine) -> Result<(), String> {
        save_writer::flush()?;
        for (slot, settings) in self.slots.iter_mut().enumerate() {
            settings.diverged = None;
            let Target::File(path) = &settings.target else {
                continue;
            };
            let Some(guest) = machine.card_image(slot) else {
                continue;
            };
            match fs::read(path) {
                Ok(file) => settings.diverged = Diverged::new(&guest, &file),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("card {}: {error}", path.display())),
            }
        }
        Ok(())
    }

    #[cfg(feature = "window-shell")]
    pub(super) fn take_notice(&mut self) -> Option<String> {
        self.notice.take()
    }

    /// The next save writes the cards, as when the guest changed them.
    #[cfg(test)]
    pub(super) fn written_for_test(&mut self) {
        for slot in &mut self.slots {
            slot.fresh = true;
        }
    }

    pub(super) fn attach(
        &mut self,
        machine: &mut impl SessionMachine,
        mut previous: Option<&mut impl SessionMachine>,
    ) -> Result<(), String> {
        // Read back the latest saved image, not the file before it.
        save_writer::flush()?;
        for (index, (slot, settings)) in [Slot::A, Slot::B]
            .into_iter()
            .zip(&mut self.slots)
            .enumerate()
        {
            settings.diverged = None;
            let fresh = || {
                format(
                    &flash_identifier(slot, settings.megabits),
                    settings.megabits,
                )
                .expect("supported flash card capacity")
            };
            let image = match &settings.target {
                Target::None => continue,
                Target::Memory => previous
                    .as_deref_mut()
                    .and_then(|previous| previous.card_image(index))
                    .unwrap_or_else(fresh),
                Target::File(path) => match fs::read(path) {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        settings.fresh = true;
                        fresh()
                    }
                    Err(error) => return Err(format!("card {}: {error}", path.display())),
                },
            };
            machine.insert_memory_card(slot, image)?;
        }
        Ok(())
    }

    pub(super) fn persist(
        &mut self,
        machine: &mut impl SessionMachine,
        exit: bool,
    ) -> Result<(), String> {
        let span = super::io_trace::start();
        let mut written = 0;
        for (slot, settings) in self.slots.iter_mut().enumerate() {
            let Target::File(path) = &settings.target else {
                continue;
            };
            let Some(changed) = machine.card_changed(slot) else {
                continue;
            };
            if !(settings.fresh || changed)
                || (!exit
                    && settings
                        .last_write
                        .is_some_and(|at| at.elapsed() < Duration::from_secs(1)))
            {
                continue;
            }
            let Some(image) = machine.card_image(slot) else {
                continue;
            };
            settings.last_write = Some(Instant::now());
            written += image.len() as u64;
            let beside = |suffix: &str| {
                let mut name = path.clone().into_os_string();
                name.push(suffix);
                PathBuf::from(name)
            };
            let context = format!("card {}", path.display());
            let merged = match &mut settings.diverged {
                None => Merged::File {
                    image,
                    replaced: false,
                },
                Some(diverged) => match diverged.update(&image) {
                    Merged::Unfinished if !exit => continue,
                    Merged::File { image, replaced } => Merged::File { image, replaced },
                    problem => {
                        let reason = match problem {
                            Merged::Impossible(reason) => reason,
                            _ => "The game was still saving.",
                        };
                        // The guest's card, for a rescue. The file stays as it is.
                        eprintln!("{context}: not saved: {reason}");
                        self.notice = Some(format!("This save isn't on the memory card. {reason}"));
                        save_writer::submit(
                            beside(".unsaved"),
                            save_writer::Job::Write(vec![image]),
                            context,
                        );
                        machine.card_saved(slot);
                        continue;
                    }
                },
            };
            let Merged::File { image, replaced } = merged else {
                continue;
            };
            if replaced {
                save_writer::flush()?;
                fs::copy(path, beside(".before-load"))
                    .map_err(|error| format!("card {}: {error}", path.display()))?;
                self.notice = Some(super::states::NEWER_KEPT.into());
            }
            save_writer::submit(path.clone(), save_writer::Job::Write(vec![image]), context);
            settings.fresh = false;
            machine.card_saved(slot);
        }
        // The final save waits for the file; otherwise any error surfaces at the next save.
        let outcome = if exit {
            save_writer::flush()
        } else {
            save_writer::check()
        };
        span.end(super::io_trace::Kind::Card, 0, written);
        outcome
    }
}
