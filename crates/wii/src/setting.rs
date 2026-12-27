use crate::{ConsoleSettings, SettingsError};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Region {
    Usa,
    Eur,
    Jpn,
    Kor,
}

impl Region {
    pub fn from_game_code(code: &[u8]) -> Self {
        match code.get(3) {
            Some(b'J') => Self::Jpn,
            Some(b'K') => Self::Kor,
            Some(b'D' | b'F' | b'I' | b'P' | b'S' | b'U' | b'X' | b'Y' | b'Z') => Self::Eur,
            _ => Self::Usa,
        }
    }

    pub fn settings(self, language: Option<u8>) -> (ConsoleInfo, ConsoleSettings) {
        let (area, code, video, game, lng, country) = match self {
            Self::Usa => ("USA", "LU", "NTSC", "US", 1, 49),
            Self::Eur => ("EUR", "LEH", "PAL", "EU", 1, 110),
            Self::Jpn => ("JPN", "LJF", "NTSC", "JP", 0, 1),
            Self::Kor => ("KOR", "LKM", "NTSC", "KR", 9, 136),
        };
        (
            ConsoleInfo {
                area: area.into(),
                model: format!("RVL-001({area})"),
                code: code.into(),
                video: video.into(),
                game: game.into(),
                ..ConsoleInfo::default()
            },
            ConsoleSettings {
                country,
                language: language.unwrap_or(lng),
                ..ConsoleSettings::default()
            },
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleInfo {
    pub area: String,
    pub model: String,
    pub dvd: String,
    pub mpch: String,
    pub code: String,
    pub serial: String,
    pub video: String,
    pub game: String,
}

impl Default for ConsoleInfo {
    fn default() -> Self {
        Self {
            area: "USA".to_owned(),
            model: "RVL-001(USA)".to_owned(),
            dvd: "0".to_owned(),
            mpch: "0x7FFE".to_owned(),
            code: "LU".to_owned(),
            serial: "000000000".to_owned(),
            video: "NTSC".to_owned(),
            game: "US".to_owned(),
        }
    }
}

impl ConsoleInfo {
    fn values(&self) -> [&str; 8] {
        [
            &self.area,
            &self.model,
            &self.dvd,
            &self.mpch,
            &self.code,
            &self.serial,
            &self.video,
            &self.game,
        ]
    }
}

fn scramble(mut bytes: [u8; 256]) -> [u8; 256] {
    let mut key = 0x73B5_DBFA_u32;
    for byte in &mut bytes {
        *byte ^= key as u8;
        key = key.rotate_left(1);
    }
    bytes
}

pub fn setting_txt(info: &ConsoleInfo) -> Result<[u8; 256], SettingsError> {
    if info
        .values()
        .iter()
        .flat_map(|value| value.bytes())
        .any(|byte| !(0x20..=0x7E).contains(&byte) || byte == b'=')
    {
        return Err(SettingsError::InvalidText);
    }

    let text = format!(
        "AREA={}\r\nMODEL={}\r\nDVD={}\r\nMPCH={}\r\nCODE={}\r\nSERNO={}\r\nVIDEO={}\r\nGAME={}\r\n",
        info.area, info.model, info.dvd, info.mpch, info.code, info.serial, info.video, info.game
    );
    if text.len() > 255 {
        return Err(SettingsError::TooLong);
    }

    let mut bytes = [0; 256];
    bytes[..text.len()].copy_from_slice(text.as_bytes());
    Ok(scramble(bytes))
}

pub fn decode_setting_txt(bytes: &[u8; 256]) -> Result<String, SettingsError> {
    let plain = scramble(*bytes);
    let Some(end) = plain.iter().position(|byte| *byte == 0) else {
        return Err(SettingsError::Malformed);
    };
    if plain[..end]
        .iter()
        .any(|byte| !matches!(*byte, 0x20..=0x7E | b'\r' | b'\n'))
    {
        return Err(SettingsError::InvalidText);
    }
    String::from_utf8(plain[..end].to_vec()).map_err(|_| SettingsError::InvalidText)
}

/// The region the settings name (spec 03h section 1.4).
pub fn region_of_setting_txt(bytes: &[u8; 256]) -> Option<Region> {
    let text = decode_setting_txt(bytes).ok()?;
    let area = text.lines().find_map(|line| line.strip_prefix("AREA="))?;
    [Region::Usa, Region::Eur, Region::Jpn, Region::Kor]
        .into_iter()
        .find(|region| region.settings(None).0.area == area)
}

/// The settings with a serial number that is nobody's (spec 03h section 2.6).
pub fn without_serial(bytes: &[u8; 256]) -> Result<[u8; 256], SettingsError> {
    let mut plain = [0; 256];
    let mut end = 0;
    for line in decode_setting_txt(bytes)?.lines() {
        let line = if line.starts_with("SERNO=") {
            "SERNO=000000000"
        } else {
            line
        };
        for part in [line.as_bytes(), b"\r\n"] {
            plain
                .get_mut(end..end + part.len())
                .ok_or(SettingsError::TooLong)?
                .copy_from_slice(part);
            end += part.len();
        }
    }
    // It ends with a zero.
    if end == plain.len() {
        return Err(SettingsError::TooLong);
    }
    Ok(scramble(plain))
}

/// The settings with the lines that name the region changed to `region`, and the others as they
/// are (spec 03h section 1.4).
pub fn set_region(bytes: &[u8; 256], region: Region) -> Result<[u8; 256], SettingsError> {
    let (info, _) = region.settings(None);
    let mut text = String::new();
    for line in decode_setting_txt(bytes)?.lines() {
        let value = match line.split_once('=').map(|(name, _)| name) {
            Some("AREA") => &info.area,
            Some("MODEL") => &info.model,
            Some("CODE") => &info.code,
            Some("VIDEO") => &info.video,
            Some("GAME") => &info.game,
            _ => {
                text.extend([line, "\r\n"]);
                continue;
            }
        };
        let name = line.split('=').next().unwrap_or_default();
        text.extend([name, "=", value, "\r\n"]);
    }
    if text.len() > 255 {
        return Err(SettingsError::TooLong);
    }
    let mut plain = [0; 256];
    plain[..text.len()].copy_from_slice(text.as_bytes());
    Ok(scramble(plain))
}
