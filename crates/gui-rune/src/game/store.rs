//! The running game's settings store. For the controller pages, the controller settings come from
//! the file the session reads them from, the live sources and DSU status from what the
//! session publishes ([`HostLink::controllers`]), and saving asks the session to apply the
//! saved settings ([`HostCommand::ReloadControllers`]).

use crate::controllers::DsuData;
use crate::host::dsu::{self, DsuServerConfig, DsuServerStatus};
use crate::overlay::{self, Overlay};
use crate::ports::Sources;
use crate::settings::{Data, Disc, Offered, RunningSettings, Sound, Store};
use alchemii_gui::controls::Controls;
use alchemii_gui::display::{Capabilities, Edits, Preferences, Values};
use alchemii_runtime::desktop::host::{
    ControllerStatus, DsuCalibration, HostCommand, HostLink, SettingsContext,
};
use alchemii_runtime::desktop::{edit_settings_file, read_settings_file};
use std::sync::Arc;

/// What HOME says until the session has published its controllers.
const NOT_YET: &str = "The game is still starting its controllers.";

/// What HOME says when the session has no per-user settings file.
const NO_SETTINGS: &str = "This game has no settings file for its DSU servers.";

/// The pages HOME shows from the running game: the controller pages only.
const OFFERED: Offered = Offered {
    display: false,
    sound: false,
    overlay: false,
    dsu: true,
    disc: false,
    phone: true,
    pacing: false,
};

pub(crate) struct GameStore {
    link: Arc<HostLink>,
    /// Something was saved since the last [`GameStore::take_saved`].
    saved: bool,
    /// Where tests look for phones, never on the real network.
    #[cfg(test)]
    pub(crate) plan: dsu::scan::Plan,
}

impl GameStore {
    pub(crate) fn new(link: Arc<HostLink>) -> Self {
        GameStore {
            link,
            saved: false,
            #[cfg(test)]
            plan: Default::default(),
        }
    }

    fn context(&self) -> Result<&SettingsContext, String> {
        self.link
            .settings_context()
            .ok_or_else(|| "Game settings are unavailable.".into())
    }

    fn status(&self) -> Result<ControllerStatus, String> {
        self.link.controllers().ok_or_else(|| NOT_YET.to_owned())
    }

    /// Whether a save happened since the last call; the caller then asks the session to
    /// apply it, once for the controls and the DSU servers together.
    pub(crate) fn take_saved(&mut self) -> bool {
        std::mem::take(&mut self.saved)
    }

    /// Asks the session to read and apply the saved controller settings.
    pub(crate) fn apply(&self) {
        self.link.command(HostCommand::ReloadControllers);
    }
}

impl Store for GameStore {
    fn settings(&mut self) -> Result<Data, String> {
        let status = self.status()?;
        let path = status.user_settings.ok_or(NO_SETTINGS)?;
        let loaded = dsu::load_preferences_at(&path, status.explicit_config.as_deref())?;
        let mut problems: Vec<String> = loaded
            .diagnostics
            .iter()
            .map(|row| match row.slot {
                Some(slot) => format!(
                    "Server {} slot {}: {}",
                    row.server + 1,
                    slot + 1,
                    row.message
                ),
                None => format!("Server {}: {}", row.server + 1, row.message),
            })
            .collect();
        if !loaded.conflicts.is_empty() {
            problems.push(
                dsu::ApplyError {
                    diagnostics: Vec::new(),
                    conflicts: loaded.conflicts.clone(),
                }
                .to_string(),
            );
        }
        let context = self.link.settings_context();
        let config = context
            .map(|context| read_settings_file(&context.config))
            .transpose()?
            .unwrap_or_default();
        let display = context
            .map(SettingsContext::display)
            .transpose()?
            .unwrap_or_else(|| Preferences {
                global: Values::new(),
                config: Values::new(),
                disc: Values::new(),
                flags: Values::new(),
                per_disc: false,
            });
        let mut sound = Sound::read(&config);
        let mut packs = Vec::new();
        if let Some(context) = context {
            sound.volume = context.volume_override.unwrap_or(sound.volume);
            sound.mute |= context.mute_override;
            packs.extend(
                std::fs::read_dir(context.storage.join("texture-packs"))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|entry| entry.path().is_dir())
                    .filter_map(|entry| entry.file_name().into_string().ok()),
            );
            packs.sort();
        }
        Ok(Data {
            display,
            capabilities: context.map_or_else(Capabilities::default, |context| {
                context.capabilities.clone()
            }),
            packs,
            sound,
            overlay: Overlay::from_value(read_settings_file(&path)?.get(overlay::SETTING)),
            dsu: DsuData {
                servers: loaded.servers,
                problems,
                overridden: loaded.overridden_by_config,
            },
            disc: Disc::read(&config),
            offered: context.map_or(OFFERED, |_| Offered::DESKTOP),
        })
    }

    fn running_settings(&self) -> Option<RunningSettings> {
        Some(RunningSettings {
            picture: self.link.picture_size(),
            shown: self.link.shown(),
            vsync_restart: true,
            is_wii: self
                .link
                .settings_context()
                .is_some_and(|context| context.is_wii),
            disc_memory_locked: self
                .link
                .settings_context()
                .is_some_and(|context| context.disc_memory_override),
            sound_locked: self.link.settings_context().map_or([false; 2], |context| {
                [context.volume_override.is_some(), context.mute_override]
            }),
        })
    }

    fn save_display(&mut self, edits: &Edits) -> Result<(), String> {
        self.save_display_for(edits, false)
    }

    fn save_display_for(&mut self, edits: &Edits, all_games: bool) -> Result<(), String> {
        self.context()?.save_display(edits, all_games)?;
        self.link.command(HostCommand::ReloadSettings);
        Ok(())
    }

    fn save_sound(&mut self, sound: Sound) -> Result<(), String> {
        let context = self.context()?;
        edit_settings_file(&context.config, |config| {
            sound.write(
                config,
                [context.volume_override.is_some(), context.mute_override],
            )
        })?;
        self.link.command(HostCommand::ReloadSettings);
        Ok(())
    }

    fn save_overlay(&mut self, overlay: &Overlay) -> Result<(), String> {
        edit_settings_file(&self.context()?.user, |config| {
            config.insert(overlay::SETTING.into(), overlay.to_value());
        })
    }

    fn save_disc(&mut self, disc: Disc) -> Result<(), String> {
        let context = self.context()?;
        edit_settings_file(&context.config, |config| {
            disc.write(config, context.disc_memory_override)
        })?;
        self.link.command(HostCommand::ReloadSettings);
        Ok(())
    }

    fn save_dsu(&mut self, servers: &[DsuServerConfig]) -> Result<(), String> {
        let path = self.status()?.user_settings.ok_or(NO_SETTINGS)?;
        dsu::save_preferences_at(&path, servers).map_err(|error| error.to_string())?;
        self.saved = true;
        Ok(())
    }

    fn controls(&mut self) -> Result<Controls, String> {
        let path = self
            .status()?
            .config
            .ok_or("This game has no settings file for its controllers.")?;
        Ok(Controls::read(
            &alchemii_runtime::desktop::read_settings_file(&path)?,
        ))
    }

    fn save_controls(&mut self, controls: &Controls) -> Result<(), String> {
        let path = self
            .status()?
            .config
            .ok_or("This game has no settings file for its controllers.")?;
        alchemii_runtime::desktop::edit_settings_file(&path, |config| controls.write(config))?;
        self.saved = true;
        Ok(())
    }

    fn sources(&mut self) -> Sources {
        let Some(status) = self.link.controllers() else {
            return Sources::default();
        };
        Sources {
            gamepads: status.gamepads,
            keyboard: true,
            real_remotes: status.real_remotes,
            real_remote_support: true,
            phones: None,
            extensions: status.extensions,
            motion_plus_override: status.motion_plus_override,
        }
    }

    fn dsu_status(&mut self) -> Vec<DsuServerStatus> {
        self.link
            .controllers()
            .map(|status| status.dsu)
            .unwrap_or_default()
    }

    /// The session saves what reconnecting changed, so the file is current.
    fn dsu_servers(&mut self) -> Option<Vec<DsuServerConfig>> {
        let status = self.status().ok()?;
        dsu::load_preferences_at(&status.user_settings?, status.explicit_config.as_deref())
            .ok()
            .map(|loaded| loaded.servers)
    }

    #[cfg(not(test))]
    fn phone_plan(&mut self, servers: &[DsuServerConfig]) -> dsu::scan::Plan {
        crate::phone::plan(servers)
    }

    #[cfg(test)]
    fn phone_plan(&mut self, _: &[DsuServerConfig]) -> dsu::scan::Plan {
        self.plan.clone()
    }

    /// The session answers with a status line.
    fn level_phone(&mut self, server: usize, slot: usize) -> Result<String, String> {
        self.link.command(HostCommand::DsuCalibrate {
            server: server as u8,
            slot: slot as u8,
            action: DsuCalibration::MotionSign,
        });
        Ok(String::new())
    }

    fn pose(&mut self, player: u8) -> Option<dsu::DsuPose> {
        let status = self.link.controllers()?;
        *status.poses.get(usize::from(player).checked_sub(1)?)?
    }

    fn set_pose(&mut self, player: u8, pose: dsu::DsuPose) -> bool {
        self.link.command(HostCommand::SetPose {
            player: player.saturating_sub(1),
            pose,
        });
        true
    }
}
