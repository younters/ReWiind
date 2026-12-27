mod di;
mod es;
mod fs;
mod mail;
mod menu;

pub use fs::request_paths as fs_request_paths;
pub use menu::{Asked, Guard, disc_for_menu, show_changed};

use crate::remote::PictureSettings;
use crate::storage::{Attributes, Change, Handle, Storage, StorageError};
use crate::{ConsoleInfo, ConsoleSettings, SettingsError, Sysconf, setting_txt, sysconf};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const PATHS: [(&str, Service); 9] = [
    ("/dev/fs", Service::Fs),
    ("/dev/es", Service::Es),
    ("/dev/di", Service::Di),
    ("/dev/stm/immediate", Service::Stm),
    ("/dev/stm/eventhook", Service::Event),
    ("/dev/net/kd/request", Service::Kd),
    ("/dev/net/kd/time", Service::Time),
    ("/dev/net/ncd/manage", Service::Ncd),
    (CARD_SLOT, Service::Card),
];

/// The SD card slot, which only the Wii Menu gets (spec 03h section 4.6).
pub const CARD_SLOT: &str = "/dev/sdio/slot0";

/// Wii Menu title identifier (spec 07 section 2).
pub const WII_MENU_TITLE: u64 = 0x0000_0001_0000_0002;

const SYSCONF_PATH: &str = "/shared2/sys/SYSCONF";

#[derive(Clone, Copy)]
pub enum Service {
    Fs,
    Es,
    Di,
    Stm,
    Event,
    Kd,
    Time,
    Ncd,
    Card,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Buffer {
    pub address: u32,
    pub length: u32,
}

pub trait Memory {
    fn read(&self, address: u32, size: usize) -> Option<&[u8]>;
}

pub struct Control<'a> {
    pub number: u32,
    pub vectored: bool,
    pub inputs: &'a [Buffer],
    pub outputs: &'a [Buffer],
}

impl Control<'_> {
    fn shape(&self, inputs: usize, outputs: usize) -> bool {
        self.inputs.len() == inputs && self.outputs.len() == outputs
    }
}

#[derive(Serialize, Deserialize)]
pub struct Write {
    pub address: u32,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum DiscSource {
    Raw,
    Partition(u64),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscRead {
    pub source: DiscSource,
    pub offset: u64,
    pub address: u32,
    pub size: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StmAction {
    HotReset,
    HotResetForPowerDown,
    Shutdown,
    Idle,
    Wake,
}

#[derive(Clone, Copy)]
pub enum Button {
    Reset,
    Power,
}

impl Button {
    pub fn event(self) -> u32 {
        match self {
            Self::Reset => 0x0002_0000,
            Self::Power => 0x0000_0800,
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum Effect {
    None,
    Read(DiscRead),
    Event(u32),
    Release,
    WaitCover,
    /// No reply until the descriptor is closed, then this response's result before the close
    /// itself.
    UntilClose,
    Stop(StmAction, u32),
    /// Start another title without returning to the caller (spec 07 section 2).
    Launch(u64),
    /// The Wii Menu starts the disc in the drive, with this game code (spec 03h section 5.3).
    LaunchDisc([u8; 4]),
    /// Reload the running title's system software in place: the request is acknowledged but
    /// gets no reply, and every descriptor closes (03b section 4).
    ReloadIos,
    /// The Wii Menu began to format the console, at this path. It is not carried out and the
    /// machine stops (spec 03h section 6.2).
    FormatRefused(String),
    TransferFailed,
    DriveError(u32),
}

#[derive(Serialize, Deserialize)]
pub struct Response {
    pub result: i32,
    pub delay: u64,
    pub writes: Vec<Write>,
    pub effect: Effect,
    pub unsupported: bool,
}

impl Response {
    pub fn result(result: i32) -> Self {
        Self {
            result,
            delay: 0,
            writes: Vec::new(),
            effect: Effect::None,
            unsupported: false,
        }
    }

    pub fn unsupported(result: i32) -> Self {
        Self {
            unsupported: true,
            ..Self::result(result)
        }
    }

    fn write(mut self, buffer: Buffer, data: impl Into<Vec<u8>>) -> Self {
        self.writes.push(Write {
            address: buffer.address,
            data: data.into(),
        });
        self
    }

    pub fn effect(mut self, effect: Effect) -> Self {
        self.effect = effect;
        self
    }
}

pub struct Partition {
    pub size: u64,
    /// Where its data begins, from its own start.
    pub data_offset: u64,
    pub metadata: Vec<u8>,
}

pub struct DiscInfo {
    pub installed_title: Option<u64>,
    pub raw_size: u64,
    /// When the disc goes into the drive, in milliseconds after the start. The Wii Menu reads
    /// only a disc it saw going in (spec 03h section 4.5).
    pub inserted_ms: u32,
    pub identifier: [u8; 32],
    pub game_partition: u64,
    pub partitions: BTreeMap<u64, Partition>,
    pub ticket: Option<(u8, Vec<u8>)>,
    /// What the running title reads in place of the disc's own bytes: [`disc_for_menu`].
    pub changed: Vec<(u64, Vec<u8>)>,
}

impl DiscInfo {
    /// Whether the running title is the real Wii Menu.
    pub fn is_menu(&self) -> bool {
        self.installed_title == Some(WII_MENU_TITLE)
    }

    pub fn extracted(identifier: [u8; 32], size: u64, ios: u16) -> Self {
        let mut metadata = vec![0; 0x1e4];
        metadata[0x184..0x18c].copy_from_slice(&(0x1_0000_0000 | u64::from(ios)).to_be_bytes());
        metadata[0x18c..0x190].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        metadata[0x190..0x194].copy_from_slice(&identifier[..4]);
        Self {
            installed_title: None,
            identifier,
            raw_size: size,
            inserted_ms: 0,
            game_partition: 0,
            partitions: BTreeMap::from([(
                0,
                Partition {
                    size,
                    data_offset: 0,
                    metadata,
                },
            )]),
            ticket: None,
            changed: Vec::new(),
        }
    }

    pub fn channel(title: u64) -> Self {
        Self {
            installed_title: Some(title),
            raw_size: 0,
            inserted_ms: 0,
            identifier: [0; 32],
            game_partition: 0,
            partitions: BTreeMap::new(),
            ticket: None,
            changed: Vec::new(),
        }
    }

    fn metadata(&self) -> &[u8] {
        self.partitions
            .get(&self.game_partition)
            .map_or(&[], |part| &part.metadata)
    }

    pub fn title(&self) -> u64 {
        if let Some(title) = self.installed_title {
            return title;
        }
        self.metadata()
            .get(0x18c..0x194)
            .map(|bytes| u64::from_be_bytes(bytes.try_into().expect("fixed-width slice")))
            .unwrap_or_else(|| 0x0001_0000_0000_0000 | u64::from(word(&self.identifier)))
    }
}

#[derive(Clone)]
pub struct BootFiles {
    pub directories: Vec<String>,
    pub empty_at_boot: &'static str,
    pub files: [(&'static str, Vec<u8>); 2],
    pub mail_files: Vec<Change>,
    /// The Wii Menu starts: a console it takes for new it would set up again, without asking
    /// (spec 03h section 1.5).
    pub setup_done: bool,
}

impl BootFiles {
    pub fn new(
        title: u64,
        info: &ConsoleInfo,
        settings: &ConsoleSettings,
    ) -> Result<Self, SettingsError> {
        let hi = title >> 32;
        let lo = title as u32;
        let mut directories: Vec<_> = [
            "/tmp",
            "/meta",
            "/import",
            "/shared1",
            "/shared2",
            "/shared2/sys",
            "/shared2/title",
            "/shared2/menu",
            "/shared2/wc24",
            "/shared2/wc24/mbox",
            "/title",
            "/ticket",
            "/sys",
            "/title/00000001",
            "/title/00000001/00000002",
            "/title/00000001/00000002/data",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        directories.extend((0x0001_0000..=0x0001_0008).map(|kind| format!("/title/{kind:08x}")));
        for path in [
            format!("/title/{hi:08x}"),
            format!("/title/{hi:08x}/{lo:08x}"),
            data_directory(title),
            format!("/title/{hi:08x}/{lo:08x}/content"),
        ] {
            if !directories.contains(&path) {
                directories.push(path);
            }
        }
        Ok(Self {
            directories,
            empty_at_boot: "/tmp",
            mail_files: mail::files(),
            setup_done: title == WII_MENU_TITLE,
            files: [
                (SYSCONF_PATH, sysconf(settings)),
                (
                    "/title/00000001/00000002/data/setting.txt",
                    setting_txt(info)?.to_vec(),
                ),
            ],
        })
    }
}

pub fn data_directory(title: u64) -> String {
    format!("{}/data", title_directory(title))
}

fn title_directory(title: u64) -> String {
    format!("/title/{:08x}/{:08x}", title >> 32, title as u32)
}

fn ticket_path(title: u64) -> String {
    format!("/ticket/{:08x}/{:08x}.tik", title >> 32, title as u32)
}

pub struct Environment {
    pub disc: DiscInfo,
    pub device_id: u32,
    pub bytes_per_second: u32,
    pub seek_us: u32,
}

pub struct RequestContext<'a> {
    pub memory: &'a dyn Memory,
    pub environment: &'a Environment,
    pub time: u64,
    pub hz: u32,
    pub disc_present: bool,
}

impl RequestContext<'_> {
    fn valid(&self, buffer: Buffer) -> bool {
        buffer.length == 0
            || self
                .memory
                .read(buffer.address, buffer.length as usize)
                .is_some()
    }

    fn micros(&self, us: u32) -> u64 {
        (u64::from(us) * u64::from(self.hz)).div_ceil(1_000_000)
    }
}

#[derive(Serialize, Deserialize)]
pub struct State {
    disc: di::Drive,
    time: Option<(u64, u64)>,
    /// A state keeps it apart, as a [`crate::storage::Saved`].
    #[serde(default, skip_serializing)]
    pub storage: Storage,
    #[serde(default)]
    pub fs_shutdown: bool,
    #[serde(default)]
    owner: Option<u64>,
    #[serde(default)]
    es_contents: [Option<Handle>; 16],
    /// Titles whose saves the host copied before the Wii Menu changed them.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    kept: BTreeSet<u64>,
}

impl State {
    /// Forget everything open across a system-software reload: open title contents and the
    /// drive's opened partition (the restarted drive service starts with none, 03b section 4).
    pub fn reload_ios(&mut self) {
        self.disc = di::Drive::new(None);
        for handle in self.es_contents.iter_mut().filter_map(Option::take) {
            let _ = self.storage.close(handle);
        }
    }

    pub fn new(disc: &DiscInfo) -> Self {
        Self {
            disc: di::Drive::new(
                disc.installed_title
                    .is_none()
                    .then_some(disc.game_partition),
            ),
            time: None,
            storage: Storage::new(),
            fs_shutdown: false,
            owner: None,
            es_contents: [None; 16],
            kept: BTreeSet::new(),
        }
    }

    pub fn boot_storage(
        &mut self,
        initial: Vec<Change>,
        files: &BootFiles,
    ) -> Result<(), StorageError> {
        for entry in initial {
            self.storage.import(entry)?;
        }
        match self.storage.read_directory(files.empty_at_boot) {
            Ok(names) => {
                for name in names {
                    self.storage
                        .delete(&format!("{}/{name}", files.empty_at_boot))?;
                }
            }
            Err(StorageError::NotFound) => {}
            Err(error) => return Err(error),
        }
        for dir in &files.directories {
            if self.storage.attributes(dir) == Err(StorageError::NotFound) {
                self.storage.create_directory(dir, Attributes::default())?;
            }
        }
        for (path, contents) in &files.files {
            if self.storage.attributes(path) == Err(StorageError::NotFound) {
                self.storage.import(Change::File {
                    path: (*path).into(),
                    attributes: Attributes::default(),
                    contents: contents.clone(),
                })?;
                self.storage.record_file(path)?;
            }
        }
        if files.setup_done
            && let Some(contents) = self
                .storage
                .file_contents(SYSCONF_PATH)
                .and_then(|old| crate::sysconf::setup_done(&old))
        {
            let attributes = self.storage.attributes(SYSCONF_PATH)?;
            self.storage.import(Change::File {
                path: SYSCONF_PATH.into(),
                attributes,
                contents,
            })?;
            self.storage.record_file(SYSCONF_PATH)?;
        }
        for change in &files.mail_files {
            let path = match change {
                Change::File { path, .. } | Change::SparseFile { path, .. } => path,
                _ => continue,
            };
            if self.storage.attributes(path) == Err(StorageError::NotFound) {
                self.storage.import(change.clone())?;
                self.storage.record_file(path)?;
            }
        }
        Ok(())
    }

    fn sysconf(&self) -> Option<Sysconf> {
        if self.storage.file_size(SYSCONF_PATH)? != Sysconf::FILE_SIZE {
            return None;
        }
        Sysconf::parse(&self.storage.file_contents(SYSCONF_PATH)?).ok()
    }

    pub fn widescreen_preference(&self) -> Option<bool> {
        self.sysconf()?.byte_switch("IPL.AR")
    }

    pub fn boot_progressive(&mut self, progressive: bool) -> Option<u8> {
        let offset = self.sysconf()?.progressive_offset()?;
        let value = u8::from(progressive);
        self.storage.override_read_byte(SYSCONF_PATH, offset, value);
        Some(value)
    }

    pub fn picture_settings(&self, defaults: PictureSettings) -> PictureSettings {
        let config = self.sysconf();
        let setting = |name| config.as_ref().and_then(|config| config.byte_switch(name));
        PictureSettings {
            bar_above: setting("BT.BAR").unwrap_or(defaults.bar_above),
            widescreen: setting("IPL.AR").unwrap_or(defaults.widescreen),
        }
    }

    pub fn install_channel<'a>(
        &mut self,
        title: u64,
        metadata: &[u8],
        ticket: &[u8],
        contents: impl IntoIterator<Item = (u32, &'a [u8])>,
    ) -> Result<(), StorageError> {
        let ticket_dir = format!("/ticket/{:08x}", title >> 32);
        if self.storage.attributes(&ticket_dir) == Err(StorageError::NotFound) {
            self.storage
                .create_directory(&ticket_dir, Attributes::default())?;
        }
        let content_dir = format!("{}/content", title_directory(title));
        self.install_file(format!("{content_dir}/title.tmd"), metadata)?;
        for (id, bytes) in contents {
            self.install_file(format!("{content_dir}/{id:08x}.app"), bytes)?;
        }
        self.install_file(ticket_path(title), ticket)
    }

    fn install_file(&mut self, path: String, bytes: &[u8]) -> Result<(), StorageError> {
        if self.storage.attributes(&path) == Err(StorageError::NotFound) {
            self.storage.import(Change::File {
                path: path.clone(),
                attributes: Attributes::default(),
                contents: bytes.to_vec(),
            })?;
            self.storage.record_file(&path)?;
        }
        Ok(())
    }

    pub fn transferred(&mut self, read: &DiscRead, ok: bool) {
        self.disc.transferred(read, ok);
    }

    pub fn failed_transfer(&mut self) {
        self.disc.failed_transfer();
    }

    pub fn drive_error(&mut self, error: u32) {
        self.disc.error = error;
    }

    pub fn control(
        &mut self,
        service: Service,
        call: Control<'_>,
        cx: &RequestContext<'_>,
    ) -> Response {
        if matches!(service, Service::Fs) {
            return fs::control(self, &call, cx);
        }
        if matches!(service, Service::Ncd) {
            return network_configuration(&call, cx);
        }
        if call.vectored != matches!(service, Service::Es) && !matches!(service, Service::Di) {
            return Response::unsupported(-4);
        }
        if matches!(service, Service::Es | Service::Di) {
            return match service {
                Service::Es => es::control(self, &call, cx),
                _ => self.disc.control(&call, cx),
            };
        }
        let [input] = call.inputs else {
            return Response::result(-4);
        };
        let [output] = call.outputs else {
            return Response::result(-4);
        };
        let (input, output) = (*input, *output);
        if !cx.valid(input) || !cx.valid(output) {
            return Response::result(-4);
        }
        let number = call.number;
        match service {
            Service::Stm => match number {
                0x2001..=0x2005 => {
                    let action = [
                        StmAction::HotReset,
                        StmAction::HotResetForPowerDown,
                        StmAction::Shutdown,
                        StmAction::Idle,
                        StmAction::Wake,
                    ][(number - 0x2001) as usize];
                    let argument = match input.length {
                        0 => 0,
                        1..=3 => return Response::result(-4),
                        _ => word(
                            cx.memory
                                .read(input.address, 4)
                                .expect("validated command word"),
                        ),
                    };
                    Response::result(0).effect(Effect::Stop(action, argument))
                }
                0x3001 | 0x7001 => zeroes(output, 4),
                0x3002 => Response::result(0).effect(Effect::Release),
                0x5001 => zeroes(output, 0x20),
                0x6001 | 0x6002 => Response::result(0),
                _ => Response::unsupported(-4),
            },
            Service::Event => match number {
                0x1000 if output.length >= 4 => {
                    Response::result(0).effect(Effect::Event(output.address))
                }
                0x1000 => Response::result(-4),
                _ => Response::unsupported(-4),
            },
            Service::Kd => match number {
                1..=3 | 5 | 9..=0x0d | 0x1e..=0x22 | 0x28 => {
                    if output.length < 4 {
                        Response::result(0)
                    } else {
                        zeroes(output, output.length.min(0x20))
                    }
                }
                4 => zeroes(output, 12),
                6..=8 => zeroes(output, 8),
                0x0e..=0x10 if output.length >= 4 => {
                    Response::result(0).write(output, (-33i32).to_be_bytes())
                }
                0x0e..=0x10 => Response::result(-4),
                _ => Response::unsupported(-4),
            },
            // No card is inserted.
            Service::Card => match number {
                0x0b if output.length >= 4 => Response::result(0).write(output, 2u32.to_be_bytes()),
                1 | 6 => Response::result(0),
                2 | 4 | 0x0c => zeroes(output, 4),
                7 if input.length >= 0x24 => {
                    let command = cx.memory.read(input.address, 4).map(word);
                    let response = Response::result(-4);
                    if command == Some(0x40) {
                        response.effect(Effect::UntilClose)
                    } else {
                        response
                    }
                }
                7 | 0x0b => Response::result(-4),
                _ => Response::unsupported(-4),
            },
            Service::Time => self.clock(number, input, output, cx),
            _ => unreachable!(),
        }
    }

    fn clock(
        &mut self,
        number: u32,
        input: Buffer,
        output: Buffer,
        cx: &RequestContext<'_>,
    ) -> Response {
        if [input, output]
            .into_iter()
            .any(|buffer| buffer.length != 0 && buffer.address % 4 != 0)
        {
            return Response::result(-4);
        }
        match number {
            0x14 if output.length >= 12 => {
                let (result, seconds) = self.time.map_or((-30i32, 0), |(seconds, set_at)| {
                    (
                        0,
                        seconds.saturating_add(cx.time.saturating_sub(set_at) / u64::from(cx.hz)),
                    )
                });
                let mut bytes = Vec::from(result.to_be_bytes());
                bytes.extend(seconds.to_be_bytes());
                Response::result(0).write(output, bytes)
            }
            0x15 if input.length >= 12 && output.length >= 4 => {
                let seconds = u64::from_be_bytes(
                    cx.memory
                        .read(input.address, 8)
                        .expect("validated time input")
                        .try_into()
                        .expect("eight-byte timestamp"),
                );
                let result: i32 = if (0x30df_3b00..=0xdfae_f080).contains(&seconds) {
                    self.time = Some((seconds, cx.time));
                    0
                } else {
                    -3
                };
                Response::result(0).write(output, result.to_be_bytes())
            }
            0x16 => Response::result(-9),
            0x17 => zeroes(output, 4),
            0x18 => zeroes(output, 8),
            0x14 | 0x15 => Response::result(-4),
            _ => Response::unsupported(-4),
        }
    }
}

fn zeroes(output: Buffer, count: u32) -> Response {
    if output.length < count {
        Response::result(-4)
    } else {
        Response::result(0).write(output, vec![0; count as usize])
    }
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_be_bytes(bytes[..4].try_into().expect("fixed-width slice"))
}

/// Hardware address a channel reads from `/dev/net/ncd/manage` (spec 03e section 4; project
/// defined, locally administered).
pub const NETWORK_ADDRESS: [u8; 6] = [0x02, 0x00, 0x50, 0x52, 0x50, 0x53];

/// `/dev/net/ncd/manage` for a channel (spec 03e section 4): vectored request 8 with two outputs
/// writes a zero result word into the larger one and the hardware address into the 6-byte one.
fn network_configuration(call: &Control<'_>, cx: &RequestContext<'_>) -> Response {
    if call.vectored && cx.environment.disc.is_menu() && matches!(call.number, 1..=7) {
        // No connection is set up, and none is kept (spec 03h section 4.6).
        if !call.outputs.iter().all(|&output| cx.valid(output)) {
            return Response::result(-4);
        }
        if call.number == 7
            && let [state] = call.outputs
            && state.length >= 8
        {
            // The one state that ends the menu's wait for the network.
            let mut bytes = vec![0; state.length as usize];
            bytes[4..8].copy_from_slice(&3u32.to_be_bytes());
            return Response::result(0).write(*state, bytes);
        }
        return call
            .outputs
            .iter()
            .fold(Response::result(0), |response, output| {
                response.write(*output, vec![0; output.length as usize])
            });
    }
    if !call.vectored || call.number != 8 {
        return Response::unsupported(-4);
    }
    let [first, second] = call.outputs else {
        return Response::result(-4);
    };
    let (status, address) = if second.length == 6 {
        (*first, *second)
    } else if first.length == 6 {
        (*second, *first)
    } else {
        return Response::result(-4);
    };
    if !call.inputs.is_empty() || status.length < 4 || !cx.valid(status) || !cx.valid(address) {
        return Response::result(-4);
    }
    zeroes(status, status.length.min(0x20)).write(address, NETWORK_ADDRESS.to_vec())
}
