//! Save-state slot files (spec 06e section 2): a header naming the game, an optional
//! thumbnail and the machine state of [`crate::Machine::save_state`]. Shared by every host.

use serde::{Deserialize, Serialize};

const MAGIC: &[u8; 8] = b"PPSLOT\x00\x01";
const FORMAT: u32 = 1;
/// The newest machine-state version this build reads (the byte after `PPSTATE`).
const MACHINE_VERSION: u8 = crate::snapshot::VERSION;

/// The game a state belongs to: what the build checks its disc or channel against.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct GameIdentity {
    pub identifier: String,
    pub number: u8,
    pub revision: u8,
    /// SHA-256 of the main executable, hexadecimal.
    pub dol_hash: String,
}

impl GameIdentity {
    pub fn new(identifier: &str, number: u8, revision: u8, dol_hash: &[u8; 32]) -> Self {
        Self {
            identifier: identifier.to_owned(),
            number,
            revision,
            dol_hash: dol_hash.iter().map(|byte| format!("{byte:02x}")).collect(),
        }
    }

    /// The directory name of this game's states (spec 06e section 3).
    pub fn directory(&self) -> String {
        let name: String = self
            .identifier
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        match self.number {
            0 => name,
            n => format!("{name}-{}", u32::from(n) + 1),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Header {
    pub format: u32,
    pub game: GameIdentity,
    /// Run options that change what the guest sees; informational.
    #[serde(default)]
    pub options: serde_json::Value,
    /// `native`, `wasm` or `web`; informational.
    #[serde(default)]
    pub host: String,
    /// A free-form build label; informational.
    #[serde(default)]
    pub build: String,
    /// Unix time in milliseconds.
    pub created: u64,
    /// Fields since boot.
    pub field: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub play_seconds: Option<f64>,
}

impl Header {
    pub fn new(game: GameIdentity, host: &str, created: u64, field: u64) -> Self {
        Self {
            format: FORMAT,
            game,
            options: serde_json::Value::Null,
            host: host.to_owned(),
            build: env!("CARGO_PKG_VERSION").to_owned(),
            created,
            field,
            play_seconds: None,
        }
    }
}

/// A decoded slot file, borrowing its bytes.
#[derive(Debug)]
pub struct Slot<'a> {
    pub header: Header,
    pub thumbnail: &'a [u8],
    pub state: &'a [u8],
}

pub fn encode(header: &Header, thumbnail: &[u8], state: &[u8]) -> Result<Vec<u8>, String> {
    let json = serde_json::to_vec(header).map_err(|error| error.to_string())?;
    let header_len = u32::try_from(json.len()).map_err(|_| "state header too large")?;
    let thumbnail_len = u32::try_from(thumbnail.len()).map_err(|_| "thumbnail too large")?;
    let mut bytes = Vec::with_capacity(16 + json.len() + thumbnail.len() + state.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(&header_len.to_be_bytes());
    bytes.extend_from_slice(&json);
    bytes.extend_from_slice(&thumbnail_len.to_be_bytes());
    bytes.extend_from_slice(thumbnail);
    bytes.extend_from_slice(state);
    Ok(bytes)
}

fn take<'a>(bytes: &mut &'a [u8], len: usize) -> Result<&'a [u8], String> {
    if bytes.len() < len {
        return Err("the state file is cut short".into());
    }
    let (head, rest) = bytes.split_at(len);
    *bytes = rest;
    Ok(head)
}

fn take_len(bytes: &mut &[u8]) -> Result<usize, String> {
    let word = take(bytes, 4)?;
    Ok(u32::from_be_bytes(word.try_into().expect("four bytes")) as usize)
}

/// Splits a slot file into its header, the rest after the header, and checks the format.
fn split(bytes: &[u8]) -> Result<(Header, &[u8]), String> {
    let mut rest = bytes;
    if take(&mut rest, 8)? != MAGIC {
        return Err("not a Alchemii state file".into());
    }
    let len = take_len(&mut rest)?;
    let header: Header =
        serde_json::from_slice(take(&mut rest, len)?).map_err(|error| error.to_string())?;
    if header.format != FORMAT {
        return Err("made by a newer Alchemii".into());
    }
    Ok((header, rest))
}

/// Reads only the header and the machine-state version, for lists of states.
pub fn peek(path: &std::path::Path) -> Result<(Header, u8), String> {
    use std::io::{Read as _, Seek as _, SeekFrom};
    let read = || -> std::io::Result<(Vec<u8>, [u8; 8])> {
        let mut file = std::fs::File::open(path)?;
        let mut start = [0; 12];
        file.read_exact(&mut start)?;
        let length = u64::from(u32::from_be_bytes(
            start[8..].try_into().expect("four bytes"),
        ));
        let mut bytes = start.to_vec();
        (&mut file).take(length + 4).read_to_end(&mut bytes)?;
        let thumbnail = bytes
            .last_chunk()
            .map_or(0, |word| u32::from_be_bytes(*word));
        file.seek(SeekFrom::Current(thumbnail.into()))?;
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        Ok((bytes, magic))
    };
    let (bytes, magic) = read().map_err(|error| format!("{}: {error}", path.display()))?;
    Ok((split(&bytes)?.0, magic[7]))
}

/// Decodes a slot file and checks it belongs to `game` and has a machine state this build
/// reads (spec 06e section 2). The machine's own checks come later, in `restore_state`.
pub fn decode<'a>(bytes: &'a [u8], game: &GameIdentity) -> Result<Slot<'a>, String> {
    let (header, mut rest) = split(bytes)?;
    let thumbnail_len = take_len(&mut rest)?;
    let thumbnail = take(&mut rest, thumbnail_len)?;
    if header.game != *game {
        return Err(format!(
            "a state of another game ({} disc {} revision {})",
            header.game.identifier,
            u32::from(header.game.number) + 1,
            header.game.revision
        ));
    }
    match rest.get(..8) {
        Some(magic) if magic.starts_with(b"PPSTATE") && magic[7] <= MACHINE_VERSION => {}
        Some(magic) if magic.starts_with(b"PPSTATE") => {
            return Err("made by a newer Alchemii".into());
        }
        _ => return Err("the state file is damaged".into()),
    }
    Ok(Slot {
        header,
        thumbnail,
        state: rest,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn game() -> GameIdentity {
        GameIdentity::new("GALE01", 0, 2, &[7; 32])
    }

    fn state() -> Vec<u8> {
        let mut state = b"PPSTATE".to_vec();
        state.push(MACHINE_VERSION);
        state.extend_from_slice(&[1, 2, 3]);
        state
    }

    #[test]
    fn slot_round_trips_and_checks_the_game() {
        let header = Header::new(game(), "native", 5, 600);
        let bytes = encode(&header, b"png", &state()).unwrap();
        let slot = decode(&bytes, &game()).unwrap();
        assert_eq!(slot.thumbnail, b"png");
        assert_eq!(slot.state, state());
        assert_eq!(slot.header.field, 600);
        let path = std::env::temp_dir().join(format!("alchemii-peek-{}", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let (peeked, version) = peek(&path).unwrap();
        assert_eq!((peeked.created, version), (5, state()[7]));
        std::fs::write(&path, &bytes[..40]).unwrap();
        assert!(peek(&path).is_err());
        std::fs::remove_file(&path).unwrap();

        let other = GameIdentity::new("RSPE01", 0, 0, &[7; 32]);
        assert!(decode(&bytes, &other).unwrap_err().contains("another game"));
        for len in [0, 7, 20, bytes.len() - state().len() - 1] {
            assert!(decode(&bytes[..len], &game()).is_err(), "{len}");
        }
    }

    #[test]
    fn newer_machine_states_are_refused() {
        let mut newer = state();
        newer[7] = MACHINE_VERSION + 1;
        let bytes = encode(&Header::new(game(), "web", 0, 0), &[], &newer).unwrap();
        assert!(decode(&bytes, &game()).unwrap_err().contains("newer"));
    }

    #[test]
    fn second_disc_directory_is_numbered() {
        assert_eq!(game().directory(), "GALE01");
        let disc2 = GameIdentity::new("GXXE01", 1, 0, &[0; 32]);
        assert_eq!(disc2.directory(), "GXXE01-2");
    }
}
