//! The in-game menu's entries: the desktop menu draws them and the browser
//! page lists them.

/// What the in-game menu asks the shell to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum MenuAction {
    Resume,
    Reset,
    Home,
    Settings,
    ToggleSpeed,
    SaveRecording,
    CalibratePointer,
    AutoCalibratePointer,
    ClearAutomaticCalibration,
    ResetPointerCalibration,
    RecenterDsuPointer,
    Quit,
}

/// Which optional entries the in-game menu offers.
#[derive(Clone, Copy, Debug, Default)]
pub struct MenuItems {
    /// Whether this shell has a home screen to return to.
    pub home: bool,
    pub mouse_picture_pointer: bool,
    pub auto_pointer_calibration: bool,
    pub automatic_mapping: bool,
    pub dsu_pointer: bool,
}

const MENU_ITEMS: [(&str, MenuAction); 12] = [
    ("Resume", MenuAction::Resume),
    ("Reset", MenuAction::Reset),
    ("Return to home screen", MenuAction::Home),
    ("Settings", MenuAction::Settings),
    ("Speed figures", MenuAction::ToggleSpeed),
    ("Save input recording", MenuAction::SaveRecording),
    ("Calibrate pointer", MenuAction::CalibratePointer),
    ("Auto-calibrate pointer", MenuAction::AutoCalibratePointer),
    (
        "Clear automatic calibration",
        MenuAction::ClearAutomaticCalibration,
    ),
    (
        "Reset pointer calibration",
        MenuAction::ResetPointerCalibration,
    ),
    ("Recenter DSU pointer", MenuAction::RecenterDsuPointer),
    ("Quit", MenuAction::Quit),
];

impl MenuItems {
    /// The entries shown, in order.
    pub fn items(&self) -> Vec<(&'static str, MenuAction)> {
        MENU_ITEMS
            .into_iter()
            .filter(|(_, action)| self.home || *action != MenuAction::Home)
            .filter(|(_, action)| {
                self.mouse_picture_pointer
                    || !matches!(
                        action,
                        MenuAction::CalibratePointer | MenuAction::ResetPointerCalibration
                    )
            })
            .filter(|(_, action)| match action {
                MenuAction::AutoCalibratePointer => {
                    self.mouse_picture_pointer && self.auto_pointer_calibration
                }
                MenuAction::ClearAutomaticCalibration => {
                    self.mouse_picture_pointer && self.automatic_mapping
                }
                MenuAction::RecenterDsuPointer => self.dsu_pointer,
                _ => true,
            })
            .collect()
    }
}
