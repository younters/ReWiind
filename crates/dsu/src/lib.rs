//! Shared DSU (cemuhook) UDP controller client, wire codec, configuration validation, and
//! GameCube/Wii Remote input mapping (spec 06c).
//!
//! No UI code and no wasm dependency. Both the native desktop runtime and the loopback
//! `alchemii serve` web relay use this crate. `scan` finds phones on the local network.
#![forbid(unsafe_code)]
#![cfg_attr(test, allow(clippy::unwrap_used))]

/// What the player reads once the flat pose is learned.
pub const LEVEL_SAVED: &str = "Saved: this is flat.";

pub mod client;
pub mod config;
pub mod mapping;
pub mod protocol;
pub mod scan;

pub use client::{
    Activity, AddressPolicy, DsuClient, EndpointSpec, EndpointStatus, SlotConnectionState,
    SlotSnapshot, SlotStatus,
};
pub use config::{
    ApplyError, Conflict, DsuExtension, DsuMotionConfig, DsuPhone, DsuPointerConfig,
    DsuPointerMode, DsuPose, DsuServerConfig, DsuSlotConfig, DsuTarget, DsuTargetKind, MAX_SERVERS,
    RowDiagnostic, SLOTS_PER_SERVER, STORAGE_KEY, SlotRef, TouchBounds, ValidatedConfig,
    is_local_or_loopback, parse_host_port, validate_for_apply, validate_saved,
};
pub use mapping::{
    MappedGameCube, MappedRemote, PointerState, calibrate_motion_sign, map_acceleration,
    map_gamecube, map_remote, recenter_held, stick_axis,
};
pub use protocol::{
    Battery, CLIENT_MAGIC, DEFAULT_PORT, HEADER_BYTES, MSG_PAD_DATA, MSG_PORT_INFO, MSG_VERSION,
    PAD_BODY_BYTES, PAD_PACKET_BYTES, PORT_INFO_BODY_BYTES, PORT_INFO_PACKET_BYTES, PadReport,
    SERVER_MAGIC, ServerMessage, ServerPacket, SlotMetadata, TouchPoint, VERSION_BODY_BYTES,
    VERSION_PACKET_BYTES, WIRE_VERSION, crc32, encode_pad_data_request, encode_port_info_request,
    encode_version_request, is_newer_counter, parse_server_message,
};
