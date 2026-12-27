use crate::{AudioBlock, Controller};
use alchemii_wii::remote::{self, ClassicButtons};
use std::{
    fmt::Write as _,
    fs::File,
    io::{self, Write as _},
    path::PathBuf,
};

/// Fields between two check lines, about a second.
const CHECK_FIELDS: u64 = 60;

/// The start of a check line, which a replay reads as a comment.
const CHECK: &str = "# at";

pub(super) const CONTROLLER_BUTTONS: [&str; 12] = [
    "A", "B", "X", "Y", "Start", "Left", "Right", "Down", "Up", "Z", "R", "L",
];

pub(super) const REMOTE_BUTTONS: [(&str, u16); 11] = [
    ("A", remote::Buttons::A),
    ("B", remote::Buttons::B),
    ("One", remote::Buttons::ONE),
    ("Two", remote::Buttons::TWO),
    ("Plus", remote::Buttons::PLUS),
    ("Minus", remote::Buttons::MINUS),
    ("Home", remote::Buttons::HOME),
    ("Left", remote::Buttons::LEFT),
    ("Right", remote::Buttons::RIGHT),
    ("Up", remote::Buttons::UP),
    ("Down", remote::Buttons::DOWN),
];

pub(super) const CLASSIC_BUTTONS: [(&str, u16); 15] = [
    ("A", ClassicButtons::A),
    ("B", ClassicButtons::B),
    ("X", ClassicButtons::X),
    ("Y", ClassicButtons::Y),
    ("Plus", ClassicButtons::PLUS),
    ("Minus", ClassicButtons::MINUS),
    ("Home", ClassicButtons::HOME),
    ("Left", ClassicButtons::LEFT),
    ("Right", ClassicButtons::RIGHT),
    ("Up", ClassicButtons::UP),
    ("Down", ClassicButtons::DOWN),
    ("ZL", ClassicButtons::ZL),
    ("ZR", ClassicButtons::ZR),
    ("LClick", ClassicButtons::LEFT_CLICK),
    ("RClick", ClassicButtons::RIGHT_CLICK),
];

/// Records host-supplied GameCube controller and Wii Remote states per field into a
/// deterministic replay script compatible with `--input`.
///
/// With a path, the lines go to the file about once a second, so a crash loses little. Each
/// time a check line, `# at <field> <cycles> <hash>`, says how far the run came and what it
/// has sounded like: a replay that records its input too must write the same check lines.
pub struct InputRecorder {
    path: Option<PathBuf>,
    file: Option<File>,
    /// How many of `lines` are in the file.
    written: usize,
    error: Option<String>,
    next_check: u64,
    /// The last check's field and guest time.
    checked: Option<(u64, u64)>,
    sound: u64,
    lines: Vec<String>,
    last_controllers: [Option<Controller>; 4],
    last_remotes: [Option<remote::Input>; 4],
    /// `remote-extension N kind` lines for the boot topology, written before the field lines.
    boot: [Option<remote::ExtensionKind>; 4],
    last_extensions: [Option<remote::ExtensionKind>; 4],
    last_motion_plus: [Option<bool>; 4],
}

impl Default for InputRecorder {
    fn default() -> Self {
        Self::in_memory()
    }
}

impl InputRecorder {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            ..Self::in_memory()
        }
    }

    pub fn in_memory() -> Self {
        Self {
            path: None,
            file: None,
            written: 0,
            error: None,
            next_check: CHECK_FIELDS,
            checked: None,
            sound: 0xcbf2_9ce4_8422_2325,
            lines: Vec::new(),
            // Matches Script::controller defaults: port 0 starts connected & centered, 1..3 absent.
            last_controllers: [Some(Controller::default()), None, None, None],
            // Matches Script::remote defaults: remotes 1..4 start absent.
            last_remotes: [None; 4],
            boot: [None; 4],
            last_extensions: [None; 4],
            last_motion_plus: [None; 4],
        }
    }

    /// Adds a sound block to the running hash (FNV-1a over words) of a recording to a file.
    pub fn audio(&mut self, block: &AudioBlock) {
        if self.path.is_none() {
            return;
        }
        let mut add = |word: u64| {
            self.sound = (self.sound ^ word).wrapping_mul(0x0000_0100_0000_01b3);
        };
        add(block.time);
        for [left, right] in block.samples {
            add(u64::from(left as u16) << 16 | u64::from(right as u16));
        }
    }

    /// Called with a field's first input poll, before its input is recorded.
    pub fn field(&mut self, field: u64, time: u64) {
        if self.path.is_none() || field < self.next_check {
            return;
        }
        self.next_check = field + CHECK_FIELDS;
        self.checked = Some((field, time));
        self.lines
            .push(format!("{CHECK} {field} {time} {:016x}", self.sound));
        if self.error.is_none()
            && let Err(error) = self.flush()
        {
            self.error = Some(error);
        }
    }

    /// How far the file goes: the last check's field and guest time.
    #[cfg_attr(not(feature = "window-shell"), allow(dead_code))]
    pub fn checked(&self) -> Option<(u64, u64)> {
        self.checked
    }

    /// The file could not be written.
    #[cfg_attr(not(feature = "window-shell"), allow(dead_code))]
    pub fn failed(&self) -> bool {
        self.error.is_some()
    }

    /// Appends the lines the file does not have yet, in one write of whole lines.
    fn flush(&mut self) -> Result<(), String> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let written = (|| -> io::Result<()> {
            let mut text = String::new();
            let file = match &mut self.file {
                Some(file) => file,
                None => {
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    text = boot_lines(&self.boot);
                    self.file.insert(File::create(path)?)
                }
            };
            for line in &self.lines[self.written..] {
                text.push_str(line);
                text.push('\n');
            }
            file.write_all(text.as_bytes())
        })();
        self.written = self.lines.len();
        written.map_err(|error| format!("{}: {error}", path.display()))
    }

    /// Ends the recording to the file. What follows is only kept in memory.
    pub fn end(&mut self) -> Result<(), String> {
        let outcome = self.finish();
        self.path = None;
        self.file = None;
        outcome
    }

    /// Writes the numbered form when a Remote's MotionPlus is put on or taken off.
    #[cfg_attr(not(feature = "window-shell"), allow(dead_code))]
    pub fn record_motion_plus(&mut self, index: usize, field: u64, on: bool) {
        if index >= 4 || self.last_motion_plus[index] == Some(on) {
            return;
        }
        self.last_motion_plus[index] = Some(on);
        let on = if on { "on" } else { "off" };
        self.lines
            .push(format!("{field} remote-motion-plus {} {on}", index + 1));
    }

    /// Writes the boot form for every Remote (spec 03d section 4).
    pub fn boot_extensions(&mut self, kinds: [remote::ExtensionKind; 4]) {
        self.boot = kinds.map(Some);
        self.last_extensions = self.boot;
    }

    /// MotionPlus has only a numbered script form (03d §4). Record a selected attachment
    /// at field zero, even if it never changes during play.
    pub(super) fn boot_remotes(&mut self, remotes: [super::RemoteExtension; 4]) {
        self.boot_extensions(remotes.map(|slot| slot.kind));
        for (index, slot) in remotes.into_iter().enumerate() {
            if slot.motion_plus {
                self.record_motion_plus(index, 0, true);
            }
        }
    }

    /// Writes the numbered form when a Remote's wanted extension changes.
    pub fn record_extension(&mut self, index: usize, field: u64, kind: remote::ExtensionKind) {
        if index >= 4 || self.last_extensions[index] == Some(kind) {
            return;
        }
        self.last_extensions[index] = Some(kind);
        self.lines.push(format!(
            "{field} remote-extension {} {}",
            index + 1,
            extension_name(kind)
        ));
    }

    pub fn record_controller(&mut self, port: usize, field: u64, state: Option<Controller>) {
        if port >= 4 || self.last_controllers[port] == state {
            return;
        }
        self.last_controllers[port] = state;
        self.lines.push(format_controller_line(field, port, state));
    }

    pub fn record_remote(&mut self, index: usize, field: u64, state: Option<remote::Input>) {
        if index >= 4 {
            return;
        }
        let normalized = state.map(normalize_remote);
        if self.last_remotes[index] == normalized {
            return;
        }
        self.last_remotes[index] = normalized;
        self.lines
            .push(format_remote_line(field, index + 1, normalized));
    }

    #[cfg(any(test, feature = "window-shell", target_arch = "wasm32"))]
    pub fn to_script(&self) -> String {
        let mut out = boot_lines(&self.boot);
        for line in &self.lines {
            out.push_str(line);
            out.push('\n');
        }
        out
    }

    #[cfg(feature = "window-shell")]
    pub fn write_to(&self, path: &std::path::Path) -> Result<(), String> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        std::fs::write(path, self.to_script())
            .map_err(|error| format!("{}: {error}", path.display()))
    }

    /// Writes what is left, and reports any error so far.
    pub fn finish(&mut self) -> Result<(), String> {
        match self.error.take() {
            Some(error) => Err(error),
            None => self.flush(),
        }
    }

    #[cfg(any(test, feature = "window-shell"))]
    pub fn reset(&mut self) {
        *self = Self {
            path: self.path.take(),
            boot: self.boot,
            last_extensions: self.boot,
            ..Self::in_memory()
        };
    }
}

fn boot_lines(boot: &[Option<remote::ExtensionKind>; 4]) -> String {
    let mut out = String::new();
    for (number, kind) in (1..).zip(boot) {
        if let Some(kind) = kind {
            writeln!(out, "remote-extension {number} {}", extension_name(*kind))
                .expect("writing to a String cannot fail");
        }
    }
    out
}

fn extension_name(kind: remote::ExtensionKind) -> &'static str {
    match kind {
        remote::ExtensionKind::None => "none",
        remote::ExtensionKind::Nunchuk => "nunchuk",
        remote::ExtensionKind::Classic => "classic",
    }
}

fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() { v } else { fallback }
}

fn normalize_remote(mut input: remote::Input) -> remote::Input {
    input.buttons.0 &= 0x1F9F;
    input.pointer = input.pointer.and_then(|pointer| match pointer {
        remote::Pointer::Plain([x, y]) => Some(remote::Pointer::Plain([
            finite_or(x, 0.5).clamp(0.0, 1.0),
            finite_or(y, 0.5).clamp(0.0, 1.0),
        ])),
        remote::Pointer::Picture { coordinates } => remote::Pointer::picture(coordinates),
        remote::Pointer::ExtendedPicture {
            extended_coordinates,
        } => remote::Pointer::extended_picture(extended_coordinates),
    });
    input.acceleration = [
        finite_or(input.acceleration[0], 0.0),
        finite_or(input.acceleration[1], 0.0),
        finite_or(input.acceleration[2], 1.0),
    ];
    input.extension.stick = input
        .extension
        .stick
        .map(|v| finite_or(v, 0.0).clamp(-1.0, 1.0));
    input.extension.acceleration = [
        finite_or(input.extension.acceleration[0], 0.0),
        finite_or(input.extension.acceleration[1], 0.0),
        finite_or(input.extension.acceleration[2], 1.0),
    ];
    input.extension.nunchuk_buttons &= 0x03;
    input.extension.left = input
        .extension
        .left
        .map(|v| finite_or(v, 0.0).clamp(-1.0, 1.0));
    input.extension.right = input
        .extension
        .right
        .map(|v| finite_or(v, 0.0).clamp(-1.0, 1.0));
    input.extension.triggers = input
        .extension
        .triggers
        .map(|v| finite_or(v, 0.0).clamp(0.0, 1.0));
    input.extension.classic_buttons &= 0xFEFF;
    input.extension.rates = input.extension.rates.map(|v| finite_or(v, 0.0));
    input
}

fn format_controller_line(field: u64, port: usize, state: Option<Controller>) -> String {
    let Some(c) = state else {
        return format!("{field} {port} none");
    };
    let mut buttons = String::new();
    for (bit, name) in CONTROLLER_BUTTONS.iter().enumerate() {
        if c.buttons & (1 << bit) != 0 {
            if !buttons.is_empty() {
                buttons.push('+');
            }
            buttons.push_str(name);
        }
    }
    if buttons.is_empty() {
        buttons.push('-');
    }
    let mut line = format!(
        "{field} {port} {buttons} {} {} {} {} {} {}",
        c.stick[0], c.stick[1], c.c_stick[0], c.c_stick[1], c.triggers[0], c.triggers[1]
    );
    if c.analog_buttons != [0, 0] {
        write!(line, " {} {}", c.analog_buttons[0], c.analog_buttons[1])
            .expect("writing to a String cannot fail");
    }
    line
}

fn format_remote_line(field: u64, number: usize, state: Option<remote::Input>) -> String {
    let Some(r) = state else {
        return format!("{field} remote {number} none");
    };
    let mut buttons = String::new();
    for &(name, bit) in &REMOTE_BUTTONS {
        if r.buttons.0 & bit != 0 {
            if !buttons.is_empty() {
                buttons.push('+');
            }
            buttons.push_str(name);
        }
    }
    if buttons.is_empty() {
        buttons.push('-');
    }
    let mut line = format!("{field} remote {number} {buttons}");
    match r.pointer {
        Some(remote::Pointer::Plain([x, y]))
        | Some(remote::Pointer::Picture {
            coordinates: [x, y],
        })
        | Some(remote::Pointer::ExtendedPicture {
            extended_coordinates: [x, y],
        }) => {
            write!(line, " {x} {y}").expect("writing to a String cannot fail");
        }
        None => line.push_str(" -"),
    }
    write!(
        line,
        " {} {} {}",
        r.acceleration[0], r.acceleration[1], r.acceleration[2]
    )
    .expect("writing to a String cannot fail");
    match r.pointer {
        Some(remote::Pointer::Picture { .. }) => line.push_str(" picture"),
        Some(remote::Pointer::ExtendedPicture {
            extended_coordinates,
        }) => {
            line.push_str(
                if remote::Pointer::picture(extended_coordinates).is_some() {
                    " picture"
                } else {
                    " picture-extended"
                },
            );
        }
        _ => {}
    }

    let ext = r.extension;
    if ext.stick != [0.0, 0.0] || ext.nunchuk_buttons != 0 {
        let mut nbtns = String::new();
        if ext.nunchuk_buttons & 2 != 0 {
            nbtns.push('C');
        }
        if ext.nunchuk_buttons & 1 != 0 {
            if !nbtns.is_empty() {
                nbtns.push('+');
            }
            nbtns.push('Z');
        }
        if nbtns.is_empty() {
            nbtns.push('-');
        }
        write!(line, " nunchuk {} {} {nbtns}", ext.stick[0], ext.stick[1])
            .expect("writing to a String cannot fail");
    }
    if ext.acceleration != [0.0, 0.0, 1.0] {
        write!(
            line,
            " nunchuk-accel {} {} {}",
            ext.acceleration[0], ext.acceleration[1], ext.acceleration[2]
        )
        .expect("writing to a String cannot fail");
    }
    if ext.left != [0.0, 0.0]
        || ext.right != [0.0, 0.0]
        || ext.triggers != [0.0, 0.0]
        || ext.classic_buttons != 0
    {
        let mut cbtns = String::new();
        for &(name, bit) in &CLASSIC_BUTTONS {
            if ext.classic_buttons & bit != 0 {
                if !cbtns.is_empty() {
                    cbtns.push('+');
                }
                cbtns.push_str(name);
            }
        }
        if cbtns.is_empty() {
            cbtns.push('-');
        }
        write!(
            line,
            " classic {} {} {} {} {} {} {cbtns}",
            ext.left[0], ext.left[1], ext.right[0], ext.right[1], ext.triggers[0], ext.triggers[1]
        )
        .expect("writing to a String cannot fail");
    }
    if ext.rates != [0.0, 0.0, 0.0] {
        write!(
            line,
            " rates {} {} {}",
            ext.rates[0], ext.rates[1], ext.rates[2]
        )
        .expect("writing to a String cannot fail");
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::capture::parse_script;

    #[test]
    fn recorder_round_trips_all_controller_and_remote_fields() {
        let mut rec = InputRecorder::in_memory();

        let gc = Controller {
            buttons: 0x0503,
            stick: [200, 50],
            c_stick: [100, 220],
            triggers: [120, 255],
            analog_buttons: [80, 160],
        };
        rec.record_controller(0, 0, Some(gc));
        // Duplicate at next field is elided.
        rec.record_controller(0, 1, Some(gc));
        rec.record_controller(0, 4, None);

        let r1 = remote::Input {
            buttons: remote::Buttons(remote::Buttons::A | remote::Buttons::HOME),
            acceleration: [-0.75, 0.25, 1.5],
            pointer: Some(remote::Pointer::Plain([0.25, 0.75])),
            battery: 200,
            extension: remote::ExtensionInput {
                stick: [-0.5, 0.875],
                acceleration: [0.125, -0.5, 0.875],
                nunchuk_buttons: 3,
                left: [0.25, -0.75],
                right: [-0.125, 0.5],
                triggers: [0.25, 1.0],
                classic_buttons: ClassicButtons::A
                    | ClassicButtons::ZL
                    | ClassicButtons::L_CLICK_CHECK
                    | ClassicButtons::HOME,
                rates: [120.5, -45.25, 880.0],
            },
        };
        rec.record_remote(0, 0, Some(r1));
        let picture = remote::Input {
            pointer: remote::Pointer::picture([0.25, 0.75]),
            ..r1
        };
        rec.record_remote(0, 2, Some(picture));
        rec.record_remote(0, 3, None);
        use remote::ExtensionKind::{None as Empty, Nunchuk};
        rec.boot_extensions([Nunchuk; 4]);
        for (field, kind) in [(1, Empty), (2, Nunchuk), (3, Nunchuk), (4, Empty)] {
            rec.record_extension(0, field, kind);
        }

        let text = rec.to_script();
        assert_eq!(text.lines().count(), 12);
        assert_eq!(
            text.lines()
                .filter(|line| line.contains(" picture"))
                .count(),
            1
        );
        let script = parse_script(&text).expect("recorded script must parse");
        assert_eq!(script.controller(0, 0), Some(gc));
        assert_eq!(script.controller(0, 3), Some(gc));
        assert_eq!(script.controller(0, 4), None);
        assert_eq!(script.remote(0, 0), Some(r1));
        assert_eq!(script.remote(0, 1), Some(r1));
        assert_eq!(script.remote(0, 2), Some(picture));
        assert_eq!(script.remote(0, 3), None);
        let extensions = (0..=4).map(|field| script.remote_extension(0, field));
        assert!(extensions.eq([None, Some(Empty), Some(Nunchuk), Some(Nunchuk), Some(Empty)]));

        rec.reset();
        assert_eq!(rec.to_script().lines().count(), 4);
    }

    #[test]
    fn a_recording_is_on_disk_every_second_and_its_checks_follow_the_sound() {
        let path = std::env::temp_dir().join(format!("alchemii-input-{}.txt", std::process::id()));
        let record = |sample: i16| {
            let mut rec = InputRecorder::new(path.clone());
            rec.boot_extensions([remote::ExtensionKind::Nunchuk; 4]);
            for field in 0..150 {
                rec.audio(&AudioBlock {
                    time: field * 100,
                    rate: 48_000,
                    samples: [[sample, 0]; 8],
                });
                rec.field(field, field * 100);
                rec.record_controller(
                    0,
                    field,
                    Some(Controller {
                        buttons: (field % 2) as u16,
                        ..Controller::default()
                    }),
                );
            }
            rec.record_motion_plus(1, 150, true);
            // Neither finished nor dropped yet, as after a crash.
            (rec, std::fs::read_to_string(&path).unwrap())
        };
        let (mut rec, text) = record(5);
        assert_eq!(rec.checked(), Some((120, 12_000)));
        assert!(text.starts_with("remote-extension 1 nunchuk\n"));
        assert!(text.lines().last().unwrap().starts_with("# at 120 12000 "));
        assert!(
            parse_script(&text)
                .unwrap()
                .controller(0, 119)
                .unwrap()
                .buttons
                == 1
        );
        let checks = |text: &str| -> Vec<String> {
            let checks = text.lines().filter(|line| line.starts_with(CHECK));
            checks.map(str::to_owned).collect()
        };
        assert_eq!(checks(&text), checks(&record(5).1));
        assert_ne!(checks(&text), checks(&record(6).1));

        rec.path = Some(path.clone());
        rec.end().unwrap();
        rec.record_controller(0, 151, None);
        rec.finish().unwrap();
        let ended = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(ended.ends_with("150 remote-motion-plus 2 on\n"));
        let script = parse_script(&ended).unwrap();
        assert_eq!(script.remote_motion_plus(1, 149), None);
        assert_eq!(script.remote_motion_plus(1, 150), Some(true));
    }

    trait ClassicCheck {
        const L_CLICK_CHECK: u16;
    }
    impl ClassicCheck for ClassicButtons {
        const L_CLICK_CHECK: u16 = ClassicButtons::LEFT_CLICK;
    }
}
