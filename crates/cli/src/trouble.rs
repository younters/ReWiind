//! What the home screen says when a game could not start or go on: a plain sentence with what to
//! do, and the technical detail apart from it (spec 07 section 3).

use alchemii_gui_rune::menu::Notice;
use alchemii_runtime::{
    desktop::{
        HANDOVER_STATUS,
        ending::{Cause, Trouble},
    },
    game_library::Refused,
};
use std::{path::Path, process::ExitStatus};

/// A game that ran, as far as its end needs it.
pub(crate) struct Ran<'a> {
    pub name: &'a str,
    pub source: &'a Path,
    /// It got as far as a picture.
    pub shown: bool,
    /// It ran for a few seconds only.
    pub brief: bool,
}

/// What to say about a game that ended with `status`. Nothing when it ended as it should.
pub(crate) fn explain(
    ran: &Ran<'_>,
    status: ExitStatus,
    trouble: Option<Trouble>,
) -> Option<Notice> {
    let name = ran.name;
    let code = status.code().and_then(|code| u8::try_from(code).ok());
    let cause = trouble.as_ref().map(|trouble| trouble.cause);
    let refused = status.code().and_then(Refused::from_status);
    let again = refused.is_none() && cause == Some(Cause::OutOfMemory);
    let text = match (refused, cause) {
        _ if asked_to_end(status) || code == Some(HANDOVER_STATUS) => return None,
        (Some(refused), _) => outdated(name, &refused),
        // A game may switch the console off once it is played.
        (None, Some(Cause::Finished)) if status.success() && (ran.brief || !ran.shown) => format!(
            "{name} ended by itself right after it started. Choose Start fresh on its page. If \
             it ends again, choose Rebuild there."
        ),
        (None, Some(Cause::FormatRefused)) => {
            "Alchemii does not format the Wii’s storage. You can \
                                                delete single saves under Save data."
                .into()
        }
        _ if status.success() => return None,
        (None, Some(Cause::SourceMissing)) => missing(name),
        (None, Some(Cause::SourceUnreadable)) => format!(
            "The game file of {name} can’t be read. It may be damaged or only partly copied. Copy \
             it again, then start the game."
        ),
        (None, Some(Cause::SourceChanged)) => format!(
            "The game file of {name} is not the one this game was built from. Put the old file \
             back, or choose Rebuild on the game’s page."
        ),
        (None, Some(Cause::StorageInUse)) => format!(
            "Another game is open or still saving, so {name} did not start. Close that game or \
             wait a moment, then try again."
        ),
        (None, Some(Cause::OutOfMemory)) => format!(
            "There is not enough free memory for {name} right now. Close other apps, then try \
             again. What you saved in the game is kept."
        ),
        // Before its first picture the game was not played yet.
        _ if !ran.shown => format!(
            "{name} could not start. Try it again. If that doesn’t help, choose Rebuild on its \
             page."
        ),
        _ => format!(
            "{name} had a problem and stopped. What you saved in the game is kept. Start it again \
             to go on."
        ),
    };
    let mut details = Vec::new();
    if let Some(trouble) = &trouble {
        details.push(trouble.detail.clone());
    }
    details.push(format!("Game file: {}", ran.source.display()));
    details.push(format!("The game’s process ended with {status}."));
    Some(Notice {
        again,
        ..notice(text, details)
    })
}

/// The game file is not there.
pub(crate) fn missing(name: &str) -> String {
    format!(
        "The game file of {name} is not where it was. Connect the drive it is on or put it back, \
         then start the game again."
    )
}

/// This app cannot play the build, and makes a new one.
pub(crate) fn outdated(name: &str, refused: &Refused) -> String {
    let what = match refused {
        Refused::Older => "was built for an older Alchemii",
        Refused::Newer => "was built by a newer Alchemii",
        Refused::Broken(_) => "has damaged files",
        // Not the build's fault, so it stays.
        Refused::NoRoom => return format!("{name} could not start. {refused}"),
    };
    format!("{name} {what}. It is being built again now. Start it when its tile is ready.")
}

/// A notice with its details wrapped for the page that shows them.
pub(crate) fn notice(text: String, details: Vec<String>) -> Notice {
    Notice {
        text,
        details: details
            .iter()
            .flat_map(|text| text.lines())
            .flat_map(crate::rune_home::wrapped)
            .collect(),
        again: false,
    }
}

/// Ended by SIGINT or SIGTERM, whether the game closed itself for it or not.
fn asked_to_end(status: ExitStatus) -> bool {
    #[cfg(unix)]
    let signal = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let signal = None;
    matches!(
        status.code().map(|code| code - 128).or(signal),
        Some(2 | 15)
    )
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt as _;

    #[test]
    fn a_game_that_stops_says_why_and_one_that_was_closed_says_nothing() {
        let source = Path::new("/games/a.wad");
        let say = |shown, status, cause: Option<Cause>| {
            let ran = Ran {
                name: "Test Game",
                source,
                shown,
                brief: !shown,
            };
            let trouble = cause.map(|cause| Trouble {
                cause,
                detail: "why".into(),
            });
            explain(&ran, ExitStatus::from_raw(status), trouble)
        };
        let exit = |code: u8| i32::from(code) << 8;
        // Closed, back to the menu, switched off after play, asked to end in either way.
        assert_eq!(say(true, exit(0), None), None);
        assert_eq!(say(true, exit(HANDOVER_STATUS), None), None);
        assert_eq!(say(true, exit(0), Some(Cause::Finished)), None);
        assert_eq!(say(true, exit(143), Some(Cause::Crashed)), None);
        assert_eq!(say(false, 15, None), None);

        let missing = say(false, exit(1), Some(Cause::SourceMissing)).unwrap();
        assert!(missing.text.contains("Connect the drive"), "{missing:?}");
        assert_eq!(missing.details[0], "why");
        assert!(missing.details[1].contains("/games/a.wad"));
        for (status, cause, part) in [
            (exit(1), Some(Cause::SourceUnreadable), "can’t be read"),
            (exit(1), Some(Cause::SourceChanged), "not the one"),
            (exit(1), Some(Cause::StorageInUse), "still saving"),
            (exit(0), Some(Cause::Finished), "ended by itself"),
            (exit(1), Some(Cause::OutOfMemory), "enough free memory"),
            (exit(Refused::OLDER_STATUS), None, "older Alchemii"),
            (exit(Refused::BROKEN_STATUS), Some(Cause::Other), "damaged"),
            (exit(Refused::NO_ROOM_STATUS), None, "8 GB of addresses"),
            // A build from before causes were written down, and a crash.
            (exit(1), None, "could not start"),
            (11, None, "could not start"),
        ] {
            let notice = say(false, status, cause).unwrap();
            assert!(notice.text.contains(part), "{notice:?}");
            assert!(!notice.details.is_empty());
            assert_eq!(notice.again, cause == Some(Cause::OutOfMemory));
        }
        let brief = Ran {
            name: "Test Game",
            source,
            shown: true,
            brief: true,
        };
        let finished = Trouble {
            cause: Cause::Finished,
            detail: String::new(),
        };
        assert!(explain(&brief, ExitStatus::from_raw(0), Some(finished)).is_some());
        // The player closed it at once.
        assert_eq!(explain(&brief, ExitStatus::from_raw(0), None), None);

        let later = say(true, exit(1), Some(Cause::Failed)).unwrap();
        assert!(later.text.contains("is kept"), "{later:?}");
    }
}
