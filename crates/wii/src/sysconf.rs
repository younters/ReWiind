use crate::SettingsError;
use crate::bluetooth::{REMOTE_NAME, remote_address};
use std::collections::BTreeSet;

const FILE_SIZE: usize = 0x4000;
const LOOKUP_START: usize = 0x3FAE;
const END_MAGIC: usize = 0x3FFC;
const LOOKUP_WORDS: usize = 39;
const PROGRESSIVE: &str = "IPL.PGS";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ConsoleSettings {
    pub widescreen: bool,
    pub progressive: bool,
    pub country: u8,
    pub language: u8,
}

impl Default for ConsoleSettings {
    fn default() -> Self {
        Self {
            widescreen: true,
            progressive: false,
            country: 49,
            language: 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    LargeArray(Vec<u8>),
    SmallArray(Vec<u8>),
    Byte(u8),
    Short(u16),
    Long(u32),
    LongLong(u64),
    Bool(bool),
}

impl Value {
    fn type_code(&self) -> u8 {
        match self {
            Self::LargeArray(_) => 1,
            Self::SmallArray(_) => 2,
            Self::Byte(_) => 3,
            Self::Short(_) => 4,
            Self::Long(_) => 5,
            Self::LongLong(_) => 6,
            Self::Bool(_) => 7,
        }
    }
}

struct Item {
    name: &'static str,
    lookup: usize,
    value: Value,
}

fn item(name: &'static str, lookup: usize, value: Value) -> Item {
    Item {
        name,
        lookup,
        value,
    }
}

fn default_items(settings: &ConsoleSettings) -> Vec<Item> {
    let mut country = vec![0; 0x1008];
    country[0] = settings.country;

    let mut product_code = vec![0; 0x4A];
    product_code[2] = 0x14;

    let mut nickname = vec![0; 0x16];
    let name = b"ReWiind";
    for (i, &byte) in name.iter().enumerate() {
        nickname[2 * i + 1] = byte;
    }
    nickname[0x14..].copy_from_slice(&(name.len() as u16).to_be_bytes());

    let mut remotes = vec![0; 1 + 16 * 70];
    remotes[0] = 4;
    for (index, entry) in remotes[1..].as_chunks_mut::<70>().0[..4]
        .iter_mut()
        .enumerate()
    {
        entry[..6].copy_from_slice(&remote_address(index as u8 + 1));
        entry[6..6 + REMOTE_NAME.len()].copy_from_slice(REMOTE_NAME);
    }

    vec![
        item("BT.BAR", 0x3FB8, Value::Byte(0)),
        item("BT.MOT", 0x3FBA, Value::Byte(1)),
        item("BT.SPKV", 0x3FBC, Value::Byte(88)),
        item("BT.SENS", 0x3FBE, Value::Long(3)),
        item("BT.CDIF", 0x3FC0, Value::LargeArray(vec![0; 0x205])),
        item("BT.DINF", 0x3FC2, Value::LargeArray(remotes)),
        item("NET.CTPC", 0x3FD2, Value::Long(0)),
        item("NET.WCFG", 0x3FCC, Value::Long(0)),
        item("IPL.SND", 0x3FD8, Value::Byte(1)),
        item("IPL.SADR", 0x3FDA, Value::LargeArray(country)),
        item("IPL.SSV", 0x3FDC, Value::Byte(0)),
        item(
            PROGRESSIVE,
            0x3FDE,
            Value::Byte(u8::from(settings.progressive)),
        ),
        item("IPL.PC", 0x3FE0, Value::SmallArray(product_code)),
        item("IPL.NIK", 0x3FE2, Value::SmallArray(nickname)),
        item("IPL.LNG", 0x3FE4, Value::Byte(settings.language)),
        item("IPL.INC", 0x3FE6, Value::Long(8)),
        item("IPL.IDL", 0x3FE8, Value::SmallArray(vec![0; 2])),
        item("IPL.FRC", 0x3FEA, Value::Long(40)),
        item("IPL.EULA", 0x3FEC, Value::Bool(true)),
        item("IPL.E60", 0x3FEE, Value::Byte(1)),
        item("IPL.DH", 0x3FF0, Value::Byte(0)),
        item("IPL.CD2", 0x3FF2, Value::Bool(true)),
        item("IPL.CD", 0x3FF4, Value::Bool(true)),
        item("IPL.AR", 0x3FF8, Value::Byte(u8::from(settings.widescreen))),
        item("IPL.CB", 0x3FFA, Value::Long(0)),
        item("MPLS.MOVIE", 0x3FB2, Value::Bool(true)),
    ]
}

fn write_word(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
}

fn encode_item(item: &Item) -> Vec<u8> {
    let mut encoded = Vec::new();
    encoded.push((item.value.type_code() << 5) | (item.name.len() as u8 - 1));
    encoded.extend_from_slice(item.name.as_bytes());
    match &item.value {
        Value::LargeArray(data) => {
            encoded.extend_from_slice(&(data.len() as u16 - 1).to_be_bytes());
            encoded.extend_from_slice(data);
        }
        Value::SmallArray(data) => {
            encoded.push(data.len() as u8 - 1);
            encoded.extend_from_slice(data);
        }
        Value::Byte(value) => encoded.push(*value),
        Value::Short(value) => encoded.extend_from_slice(&value.to_be_bytes()),
        Value::Long(value) => encoded.extend_from_slice(&value.to_be_bytes()),
        Value::LongLong(value) => encoded.extend_from_slice(&value.to_be_bytes()),
        Value::Bool(value) => encoded.push(u8::from(*value)),
    }
    encoded
}

pub fn sysconf(settings: &ConsoleSettings) -> Vec<u8> {
    let items = default_items(settings);
    let mut bytes = vec![0; FILE_SIZE];
    bytes[..4].copy_from_slice(b"SCv0");
    write_word(&mut bytes, 4, items.len() as u16);

    let mut item_offset = 6 + 2 * (items.len() + 1);
    for (index, item) in items.iter().enumerate() {
        write_word(&mut bytes, 6 + 2 * index, item_offset as u16);
        write_word(&mut bytes, item.lookup, (6 + 2 * index) as u16);
        let encoded = encode_item(item);
        bytes[item_offset..item_offset + encoded.len()].copy_from_slice(&encoded);
        item_offset += encoded.len();
    }
    write_word(&mut bytes, 6 + 2 * items.len(), item_offset as u16);
    bytes[END_MAGIC..].copy_from_slice(b"SCed");
    bytes
}

/// `old` with the first-time setup marked as done when it says it is not, or says nothing
/// (spec 03h section 1.5). Every other item stays as it is. None when nothing has to change, or
/// `old` can't be read.
pub(crate) fn setup_done(old: &[u8]) -> Option<Vec<u8>> {
    const ITEMS: [(&str, usize); 2] = [("IPL.CD2", 0x3FF2), ("IPL.CD", 0x3FF4)];
    let config = Sysconf::parse(old).ok()?;
    let is_set = |name| matches!(config.get(name), Some(Value::Bool(true) | Value::Byte(1..)));
    if ITEMS.iter().any(|(name, _)| is_set(name)) {
        return None;
    }
    let count = config.len();
    let offset = |index: usize| read_word(old, 6 + 2 * index).map(usize::from);
    let mut items = (0..count)
        .map(|index| Some(old.get(offset(index)?..offset(index + 1)?)?.to_vec()))
        .collect::<Option<Vec<_>>>()?;
    let mut new = vec![0; FILE_SIZE];
    new[..4].copy_from_slice(b"SCv0");
    new[LOOKUP_START..].copy_from_slice(&old[LOOKUP_START..]);
    for (name, lookup) in ITEMS {
        let encoded = encode_item(&item(name, lookup, Value::Bool(true)));
        match config.items.iter().position(|(old, _)| old == name) {
            Some(index) => items[index] = encoded,
            None => {
                write_word(&mut new, lookup, (6 + 2 * items.len()) as u16);
                items.push(encoded);
            }
        }
    }
    write_word(&mut new, 4, items.len() as u16);
    let mut offset = 6 + 2 * (items.len() + 1);
    for (index, item) in items.iter().enumerate() {
        write_word(&mut new, 6 + 2 * index, offset as u16);
        new.get_mut(offset..offset + item.len())
            .filter(|_| offset + item.len() <= LOOKUP_START)?
            .copy_from_slice(item);
        offset += item.len();
    }
    write_word(&mut new, 6 + 2 * items.len(), offset as u16);
    Some(new)
}

/// The settings of a console's backup for use here (spec 03h section 2.6): what can hold the
/// owner's network password is zero, and its remotes are the ones there are here. None for a
/// console that was never set up, whose settings say nothing.
pub fn sysconf_from_backup(old: &[u8]) -> Result<Option<Vec<u8>>, SettingsError> {
    const PRIVATE: [&str; 6] = [
        "NET.CNF", "NET.PROF", "NET.WCFG", "NET.CTPC", "BT.DINF", "BT.CDIF",
    ];
    let config = Sysconf::parse(old)?;
    let is_zero = |name| matches!(config.get(name), Some(Value::Bool(false) | Value::Byte(0)));
    if is_zero("IPL.CD") && is_zero("IPL.CD2") {
        return Ok(None);
    }
    let remotes = default_items(&ConsoleSettings::default())
        .into_iter()
        .find(|item| item.name == "BT.DINF")
        .map(|item| encode_item(&item));
    let mut new = old.to_vec();
    for (index, (name, value)) in config.items.iter().enumerate() {
        if !PRIVATE.contains(&name.as_str()) {
            continue;
        }
        let offset = |index: usize| read_word(old, 6 + 2 * index).map_or(FILE_SIZE, usize::from);
        // What stands before the value: its kind, its name, and the length of an array.
        let before = 1
            + name.len()
            + match value {
                Value::LargeArray(_) => 2,
                Value::SmallArray(_) => 1,
                _ => 0,
            };
        let item = new
            .get_mut(offset(index)..offset(index + 1))
            .ok_or(SettingsError::Malformed)?;
        match &remotes {
            Some(own) if name == "BT.DINF" && own.len() == item.len() => item.copy_from_slice(own),
            _ => item
                .get_mut(before..)
                .ok_or(SettingsError::Malformed)?
                .fill(0),
        }
    }
    Ok(Some(new))
}

fn read_word(bytes: &[u8], offset: usize) -> Option<u16> {
    let end = offset.checked_add(2)?;
    Some(u16::from_be_bytes(bytes.get(offset..end)?.try_into().ok()?))
}

fn take(bytes: &[u8], offset: usize, length: usize, limit: usize) -> Option<(usize, &[u8])> {
    let end = offset.checked_add(length)?;
    if end > limit {
        return None;
    }
    Some((end, bytes.get(offset..end)?))
}

fn parse_item(bytes: &[u8], offset: usize, limit: usize) -> Option<(String, Value, usize)> {
    let (name_offset, header) = take(bytes, offset, 1, limit)?;
    let type_code = header[0] >> 5;
    if type_code == 0 {
        return None;
    }

    let name_length = usize::from(header[0] & 0x1F) + 1;
    let (data_offset, name_bytes) = take(bytes, name_offset, name_length, limit)?;
    if name_bytes.iter().any(|byte| !(0x21..=0x7E).contains(byte)) {
        return None;
    }
    let name = std::str::from_utf8(name_bytes).ok()?.to_owned();

    let (end, value) = match type_code {
        1 => {
            let (data_start, length) = take(bytes, data_offset, 2, limit)?;
            let length = usize::from(u16::from_be_bytes(length.try_into().ok()?)) + 1;
            let (end, data) = take(bytes, data_start, length, limit)?;
            (end, Value::LargeArray(data.to_vec()))
        }
        2 => {
            let (data_start, length) = take(bytes, data_offset, 1, limit)?;
            let length = usize::from(length[0]) + 1;
            let (end, data) = take(bytes, data_start, length, limit)?;
            (end, Value::SmallArray(data.to_vec()))
        }
        3 => {
            let (end, data) = take(bytes, data_offset, 1, limit)?;
            (end, Value::Byte(data[0]))
        }
        4 => {
            let (end, data) = take(bytes, data_offset, 2, limit)?;
            (end, Value::Short(u16::from_be_bytes(data.try_into().ok()?)))
        }
        5 => {
            let (end, data) = take(bytes, data_offset, 4, limit)?;
            (end, Value::Long(u32::from_be_bytes(data.try_into().ok()?)))
        }
        6 => {
            let (end, data) = take(bytes, data_offset, 8, limit)?;
            (
                end,
                Value::LongLong(u64::from_be_bytes(data.try_into().ok()?)),
            )
        }
        7 => {
            let (end, data) = take(bytes, data_offset, 1, limit)?;
            (end, Value::Bool(data[0] != 0))
        }
        _ => return None,
    };
    Some((name, value, end))
}

pub struct Sysconf {
    items: Vec<(String, Value)>,
    progressive_offset: Option<usize>,
}

impl Sysconf {
    pub const FILE_SIZE: usize = FILE_SIZE;

    pub(crate) fn progressive_offset(&self) -> Option<usize> {
        self.progressive_offset
    }

    pub(crate) fn byte_switch(&self, name: &str) -> Option<bool> {
        match self.get(name)? {
            Value::Byte(0) => Some(false),
            Value::Byte(1) => Some(true),
            _ => None,
        }
    }

    pub fn parse(bytes: &[u8]) -> Result<Sysconf, SettingsError> {
        if bytes.len() != FILE_SIZE
            || bytes.get(..4) != Some(&b"SCv0"[..])
            || bytes.get(END_MAGIC..) != Some(&b"SCed"[..])
        {
            return Err(SettingsError::Malformed);
        }

        let count = usize::from(read_word(bytes, 4).ok_or(SettingsError::Malformed)?);
        let list_end = count
            .checked_mul(2)
            .and_then(|size| size.checked_add(8))
            .filter(|end| *end <= LOOKUP_START)
            .ok_or(SettingsError::Malformed)?;
        let past_end =
            usize::from(read_word(bytes, 6 + 2 * count).ok_or(SettingsError::Malformed)?);
        if past_end > LOOKUP_START || (count == 0 && past_end != list_end) {
            return Err(SettingsError::Malformed);
        }

        let mut offsets = Vec::with_capacity(count);
        for index in 0..count {
            let offset =
                usize::from(read_word(bytes, 6 + 2 * index).ok_or(SettingsError::Malformed)?);
            if offset < list_end || offset >= past_end {
                return Err(SettingsError::Malformed);
            }
            if offsets.last().is_some_and(|previous| offset <= *previous) {
                return Err(SettingsError::Malformed);
            }
            offsets.push(offset);
        }

        let mut items = Vec::with_capacity(count);
        let mut names = BTreeSet::new();
        let mut progressive_offset = None;
        for (index, offset) in offsets.iter().copied().enumerate() {
            let limit = offsets.get(index + 1).copied().unwrap_or(past_end);
            let (name, value, end) =
                parse_item(bytes, offset, limit).ok_or(SettingsError::Malformed)?;
            if (index + 1 == count && end != past_end) || !names.insert(name.clone()) {
                return Err(SettingsError::Malformed);
            }
            if name == PROGRESSIVE && matches!(value, Value::Byte(_) | Value::Bool(_)) {
                progressive_offset = Some(end - 1);
            }
            items.push((name, value));
        }

        let entries_end = 6 + 2 * count;
        for index in 0..LOOKUP_WORDS {
            let word = usize::from(
                read_word(bytes, LOOKUP_START + 2 * index).ok_or(SettingsError::Malformed)?,
            );
            if word != 0 && (word < 6 || word >= entries_end || (word - 6) % 2 != 0) {
                return Err(SettingsError::Malformed);
            }
        }

        Ok(Sysconf {
            items,
            progressive_offset,
        })
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn names(&self) -> Vec<&str> {
        self.items.iter().map(|(name, _)| name.as_str()).collect()
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.items
            .iter()
            .find(|(candidate, _)| candidate == name)
            .map(|(_, value)| value)
    }
}

#[cfg(test)]
mod setup_tests {
    use super::*;

    /// The default settings with other values for the two setup items, or without them.
    fn settings(setup: Option<bool>) -> Vec<u8> {
        let mut bytes = sysconf(&ConsoleSettings::default());
        let config = Sysconf::parse(&bytes).unwrap();
        let count = config.len();
        for (index, (name, _)) in config.items.iter().enumerate() {
            if !name.starts_with("IPL.CD") {
                continue;
            }
            let start = usize::from(read_word(&bytes, 6 + 2 * index).unwrap());
            match setup {
                Some(value) => bytes[start + 1 + name.len()] = u8::from(value),
                // Another item of the same size, which this code does not know.
                None => bytes[start + 1..start + 4].copy_from_slice(b"XYZ"),
            }
        }
        assert_eq!(Sysconf::parse(&bytes).unwrap().len(), count);
        bytes
    }

    #[test]
    fn a_backups_settings_lose_the_network_and_its_remotes() {
        let mut old = sysconf(&ConsoleSettings::default());
        let expected = old.clone();
        for (name, length) in [
            ("BT.DINF", 1 + 16 * 70),
            ("BT.CDIF", 0x205),
            ("NET.WCFG", 4),
        ] {
            let mut windows = old.windows(name.len());
            let at = windows.position(|part| part == name.as_bytes()).unwrap() + name.len();
            let at = at + if length == 4 { 0 } else { 2 };
            old[at..at + length].fill(0x77);
        }
        assert_ne!(old, expected);
        assert!(sysconf_from_backup(&old).unwrap() == Some(expected));
        assert_eq!(sysconf_from_backup(&settings(Some(false))).unwrap(), None);
        assert!(sysconf_from_backup(b"SCv0").is_err());
    }

    #[test]
    fn a_console_that_was_never_set_up_counts_as_set_up() {
        assert_eq!(setup_done(&settings(Some(true))), None);
        assert_eq!(setup_done(b"SCv0"), None);
        for old in [settings(Some(false)), settings(None)] {
            let new = setup_done(&old).unwrap();
            let (old, new) = (Sysconf::parse(&old).unwrap(), Sysconf::parse(&new).unwrap());
            for name in ["IPL.CD", "IPL.CD2"] {
                assert_eq!(new.get(name), Some(&Value::Bool(true)));
            }
            for (name, value) in &old.items {
                if !name.starts_with("IPL.CD") {
                    assert_eq!(new.get(name), Some(value), "{name}");
                }
            }
        }
    }
}
