#![cfg_attr(test, allow(clippy::unwrap_used))]

pub mod bluetooth;
pub mod disc_timing;
pub mod remote;
pub mod services;
mod setting;
pub mod storage;
mod sysconf;

pub use setting::{
    ConsoleInfo, Region, decode_setting_txt, region_of_setting_txt, set_region, setting_txt,
    without_serial,
};
pub use sysconf::{ConsoleSettings, Sysconf, Value, sysconf, sysconf_from_backup};

use std::fmt;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsError {
    TooLong,
    InvalidText,
    Malformed,
}

impl fmt::Display for SettingsError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::TooLong => "setting.txt text is longer than 255 bytes",
            Self::InvalidText => "setting.txt contains invalid text",
            Self::Malformed => "settings data is malformed",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for SettingsError {}

#[cfg(test)]
mod tests;
