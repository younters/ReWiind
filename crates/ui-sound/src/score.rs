//! The score notation: a line of tokens, each `pitch/length` with lengths in eighth notes.
//!
//! `D5/2` is a note, `[D4 A4]/8` a chord, `_/4` a rest, `|` a bar line. A trailing `'` plays
//! softly. `( ... )*4` repeats. The tests check that every bar is full.

/// A note at a time in eighths from the start of the piece.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Event {
    pub at: u32,
    pub length: u32,
    pub key: u8,
    /// The note's place in its chord, from the bottom.
    pub order: u8,
    pub soft: bool,
}

/// A MIDI key number from a name such as `F#4`.
pub fn key(name: &str) -> Option<u8> {
    let (letter, rest) = name.split_at_checked(1)?;
    let step = match letter {
        "C" => 0,
        "D" => 2,
        "E" => 4,
        "F" => 5,
        "G" => 7,
        "A" => 9,
        "B" => 11,
        _ => return None,
    };
    let (sharp, octave) = match rest.strip_prefix('#') {
        Some(octave) => (1, octave),
        None => (0, rest),
    };
    Some((octave.parse::<u8>().ok()? + 1) * 12 + step + sharp)
}

/// Reads a line. Returns its events and its length in eighths.
pub fn parse(text: &str, bar: u32) -> Result<(Vec<Event>, u32), String> {
    let mut events = Vec::new();
    let mut at = 0;
    let mut group: Option<(usize, u32)> = None;
    let mut chord: Option<Vec<u8>> = None;
    for token in text.split_whitespace() {
        let fail = |what: &str| Err(format!("{what} at `{token}`, eighth {at}"));
        if token == "|" {
            if at % bar != 0 {
                return fail("uneven bar");
            }
        } else if token == "(" {
            group = Some((events.len(), at));
        } else if let Some(count) = token.strip_prefix(")*") {
            let (Some((first, from)), Ok(count)) = (group.take(), count.parse::<u32>()) else {
                return fail("bad repeat");
            };
            let once: Vec<Event> = events[first..].to_vec();
            let span = at - from;
            for n in 1..count {
                events.extend(once.iter().map(|&e| Event {
                    at: e.at + n * span,
                    ..e
                }));
            }
            at = from + span * count;
        } else {
            let (name, length) = match token.split_once('/') {
                Some((name, length)) => (name, Some(length)),
                None => (token, None),
            };
            let opened = name.strip_prefix('[');
            if opened.is_some() {
                chord = Some(Vec::new());
            }
            let name = opened.unwrap_or(name).trim_end_matches(']');
            let mut keys = chord.take().unwrap_or_default();
            if name != "_" {
                let Some(key) = key(name) else {
                    return fail("bad pitch");
                };
                keys.push(key);
            }
            let Some(length) = length else {
                chord = Some(keys);
                continue;
            };
            let soft = length.ends_with('\'');
            let Ok(length) = length.trim_end_matches('\'').parse::<u32>() else {
                return fail("bad length");
            };
            events.extend(keys.iter().enumerate().map(|(order, &key)| Event {
                at,
                length,
                key,
                order: order as u8,
                soft,
            }));
            at += length;
        }
    }
    if at % bar != 0 {
        return Err(format!("the last bar is uneven, at eighth {at}"));
    }
    Ok((events, at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_notes_chords_rests_and_repeats() {
        let (events, length) = parse("D5/2 _/1 [D4 F#4]/1' | ( A4/2 )*2", 4).unwrap();
        assert_eq!(length, 8);
        let short: Vec<_> = events
            .iter()
            .map(|e| (e.at, e.length, e.key, e.soft))
            .collect();
        assert_eq!(
            short,
            [
                (0, 2, 74, false),
                (3, 1, 62, true),
                (3, 1, 66, true),
                (4, 2, 69, false),
                (6, 2, 69, false)
            ]
        );
        assert!(parse("D5/3 |", 4).is_err());
        assert!(parse("H5/4", 4).is_err());
    }
}
