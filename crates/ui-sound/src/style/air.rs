//! Style 3, "Air": soft-edged synth tones that swell and glide; nothing is struck.

use crate::{
    cue::{Cue, Take},
    music::{EVERY, FIRST, Line, SECOND, Score},
    synth::{Instrument, SILENT},
};

/// A wide slow pad.
const PAD: Instrument = Instrument {
    partials: &[
        (1.0, 1.0, 0.0),
        (2.0, 0.42, 0.0),
        (3.0, 0.2, 0.0),
        (5.0, 0.05, 0.0),
    ],
    attack: 2.2,
    release: 1.4,
    spread: 14.0,
    send: 0.5,
    ..SILENT
};
/// A rounded pulse for the moving line.
const PULSE: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.42), (3.0, 0.11, 0.2), (5.0, 0.03, 0.1)],
    attack: 0.028,
    spread: 6.0,
    send: 0.55,
    ..SILENT
};
/// A hollow lead, between a flute and a hum.
const LEAD: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.0), (3.0, 0.12, 0.0), (2.0, 0.05, 0.0)],
    attack: 0.22,
    release: 0.4,
    spread: 7.0,
    vibrato: 6.0,
    knock: (0.03, 1500.0, 0.25),
    send: 0.65,
};
const SUB: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.0), (2.0, 0.3, 0.0), (3.0, 0.06, 0.0)],
    attack: 0.35,
    release: 0.5,
    send: 0.08,
    ..SILENT
};

/// A soft round tone that is over at once.
const PUFF: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.05), (3.0, 0.07, 0.02)],
    attack: 0.006,
    send: 0.3,
    ..SILENT
};
/// The same with a longer tail, for glides.
const HUM: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.16), (2.0, 0.1, 0.1), (3.0, 0.06, 0.06)],
    attack: 0.008,
    spread: 5.0,
    send: 0.4,
    ..SILENT
};
/// A tone that swells and lets go.
const SWELL: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.0), (2.0, 0.22, 0.0), (3.0, 0.1, 0.0)],
    attack: 0.13,
    release: 0.16,
    spread: 10.0,
    send: 0.5,
    ..SILENT
};

pub fn effect(cue: Cue, variation: usize, take: &mut Take) {
    match cue {
        Cue::Hover => {
            let key = ["A4", "B4", "D5"][variation % 3];
            take.bend(&PUFF, 0.0, key, 1.0, 0.0, -1.0);
        }
        Cue::Tick => {
            take.note(&PUFF, 0.0, "F#4", 1.0, 0.0);
            take.air((900.0, 700.0), (0.0, 0.0), 0.05, 0.25, 0.0);
        }
        // One tone sliding up into place.
        Cue::Select => {
            take.slide(&HUM, 0.0, "A4", 1.0, -7.0, 0.018);
            take.slide(&HUM, 0.0, "E5", 0.35, -7.0, 0.018);
            take.air((600.0, 1200.0), (0.0, 0.0), 0.12, 0.12, 0.0);
        }
        Cue::Back => {
            take.slide(&HUM, 0.0, "D4", 1.0, 7.0, 0.025);
            take.slide(&HUM, 0.0, "A4", 0.3, 7.0, 0.025);
        }
        Cue::ToggleOn => take.slide(&HUM, 0.0, "B4", 1.0, -9.0, 0.045),
        Cue::ToggleOff => take.slide(&HUM, 0.0, "D4", 1.0, 9.0, 0.045),
        // Wind only.
        Cue::PageRight => {
            take.air((300.0, 1300.0), (-0.8, 0.8), 0.42, 1.0, 0.0);
            take.air((600.0, 1900.0), (-0.6, 0.9), 0.34, 0.35, 0.08);
        }
        Cue::PageLeft => {
            take.air((1300.0, 300.0), (0.8, -0.8), 0.42, 1.0, 0.0);
            take.air((1900.0, 600.0), (0.9, -0.6), 0.34, 0.35, 0.0);
        }
        Cue::Edge => {
            take.slide(&HUM, 0.0, "B2", 1.0, 5.0, 0.03);
            take.air((300.0, 200.0), (0.0, 0.0), 0.16, 0.5, 0.0);
        }
        Cue::Preview => {
            take.hold(&SWELL, 0.0, "D4", 0.6, 0.25);
            take.hold(&SWELL, 0.05, "A4", 0.55, 0.28);
            take.hold(&SWELL, 0.12, "E5", 0.45, 0.3);
            take.air((400.0, 1100.0), (-0.2, 0.2), 0.4, 0.15, 0.0);
        }
        Cue::Start => {
            take.air((250.0, 1700.0), (-0.5, 0.5), 1.15, 0.5, 0.0);
            take.hold(&SWELL, 0.0, "D3", 0.35, 0.9);
            take.hold(&SWELL, 0.0, "A3", 0.4, 0.9);
            take.hold(&SWELL, 0.22, "E4", 0.4, 0.75);
            take.hold(&SWELL, 0.4, "B4", 0.38, 0.6);
            take.hold(&SWELL, 0.56, "F#5", 0.3, 0.5);
            take.slide(&HUM, 0.6, "A5", 0.25, -12.0, 0.07);
        }
        Cue::Return => {
            take.air((1500.0, 280.0), (0.4, -0.4), 0.85, 0.4, 0.0);
            take.hold(&SWELL, 0.0, "F#5", 0.28, 0.15);
            take.hold(&SWELL, 0.12, "B4", 0.35, 0.25);
            take.hold(&SWELL, 0.26, "E4", 0.42, 0.4);
            take.hold(&SWELL, 0.26, "A3", 0.42, 0.5);
        }
        Cue::HomeOpen => {
            take.air((300.0, 1000.0), (0.0, 0.0), 0.4, 0.5, 0.0);
            take.slide(&HUM, 0.0, "E4", 0.7, -5.0, 0.05);
            take.hold(&SWELL, 0.03, "B4", 0.5, 0.22);
            take.hold(&SWELL, 0.1, "F#5", 0.3, 0.2);
        }
        Cue::HomeClose => {
            take.air((1000.0, 300.0), (0.0, 0.0), 0.4, 0.5, 0.0);
            take.slide(&HUM, 0.0, "B3", 0.7, 5.0, 0.05);
            take.hold(&SWELL, 0.0, "F#5", 0.3, 0.08);
            take.hold(&SWELL, 0.05, "E4", 0.5, 0.18);
        }
        Cue::Dialog => {
            take.hold(&SWELL, 0.0, "A4", 0.6, 0.1);
            take.hold(&SWELL, 0.15, "D5", 0.6, 0.18);
            take.hold(&SWELL, 0.15, "E5", 0.35, 0.18);
        }
        // Two tones too close together, twice.
        Cue::Error => {
            for at in [0.0, 0.17] {
                take.slide(&HUM, at, "A3", 0.8, 1.0, 0.04);
                take.slide(&HUM, at, "B3", 0.5, 1.0, 0.04);
            }
        }
        Cue::BuildDone => {
            take.hold(&SWELL, 0.0, "D4", 0.4, 0.6);
            take.hold(&SWELL, 0.0, "A4", 0.5, 0.2);
            take.hold(&SWELL, 0.18, "E5", 0.5, 0.2);
            take.hold(&SWELL, 0.36, "B5", 0.4, 0.3);
            take.hold(&SWELL, 0.36, "F#5", 0.35, 0.35);
        }
        Cue::PadOn => {
            take.slide(&HUM, 0.0, "D4", 0.8, -5.0, 0.04);
            take.slide(&HUM, 0.13, "A4", 0.8, -5.0, 0.04);
            take.hold(&SWELL, 0.13, "E5", 0.3, 0.12);
        }
        Cue::PadOff => {
            take.slide(&HUM, 0.0, "A4", 0.8, 5.0, 0.04);
            take.slide(&HUM, 0.13, "D4", 0.8, 5.0, 0.04);
        }
    }
}

/// "High Windows": slow pads, a soft pulse and a hollow lead, 84 beats a minute.
pub static MENU: Score = Score {
    bar: 8,
    tempo: 84.0,
    gain: -6.0,
    lines: &[
        Line {
            voice: &PAD,
            level: 0.085,
            pan: 0.0,
            passes: EVERY,
            text: "[E3 B3 F#4]/16 | [E3 B3 G4]/16 | [G3 D4 F#4]/16 | [G3 D4 A4]/16 |
                   [F#3 D4 A4]/16 | [A3 D4 E4]/16 | [E3 B3 F#4]/16 | [G3 B3 A4]/16 |
                   [B3 D4 F#4]/16 | [A3 C#4 F#4]/16 | [G3 D4 F#4]/16 | [F#3 D4 E4]/16 |
                   [E3 B3 G4]/16 | [F#3 C#4 E4]/16 | [B3 D4 C#5]/16 | [G3 D4 A4]/16 |
                   [A3 C#4 E4]/16 | [A3 D4 E4]/16",
        },
        Line {
            voice: &SUB,
            level: 0.13,
            pan: 0.0,
            passes: EVERY,
            text: "_/32 | G2/14 _/2 | G2/14 _/2 | F#2/14 _/2 | A2/14 _/2 | E2/14 _/2 | G2/14 _/2 |
                   B2/14 _/2 | A2/14 _/2 | G2/14 _/2 | F#2/14 _/2 | _/16 | F#2/14 _/2 |
                   B2/14 _/2 | G2/14 _/2 | A2/14 _/2 | A2/8 _/8",
        },
        Line {
            voice: &PULSE,
            level: 0.1,
            pan: -0.25,
            passes: EVERY,
            text: "_/32 | D4/2 B4/3 F#4/2 D5/1' | _/2 A4/3 F#4/3' | D4/2 B4/3 F#4/2 D5/1' | _/2 A4/6' |
                   F#4/2 A4/3 E4/2 D5/1' | _/2 A4/3 F#4/3' | E4/2 A4/3 D4/2 B4/1' | _/2 A4/3 E4/3' |
                   E4/2 B4/3 F#4/2 D5/1' | _/2 B4/3 G4/3' | D4/2 B4/3 F#4/2 D5/1' | _/2 A4/3 F#4/3' |
                   F#4/2 B4/3 D4/2 C#5/1' | _/2 A4/3 F#4/3' | E4/2 C#5/3 F#4/2 B4/1' | _/2 A4/3 E4/3' |
                   D4/2 B4/3 F#4/2 D5/1' | _/2 A4/3 F#4/3' | F#4/2 A4/3 E4/2 D5/1' | _/8 |
                   _/16 |
                   E4/2 C#5/3 F#4/2 A4/1' | _/2 C#5/3 E4/3' | F#4/2 B4/3 D4/2 C#5/1' | _/2 A4/3 F#4/3' |
                   D4/2 B4/3 F#4/2 D5/1' | _/2 A4/3 F#4/3' | E4/2 C#5/3 F#4/2 B4/1' | _/2 A4/3 E4/3' |
                   E4/2 A4/3 D4/2 B4/1' | _/8",
        },
        // The pulse again, higher and far to the other side.
        Line {
            voice: &PULSE,
            level: 0.035,
            pan: 0.7,
            passes: EVERY,
            text: "_/32 | _/3 B5/5' | _/3 A5/5' | _/8 | _/3 D5/2 A5/3' | _/8 | _/3 A5/5' | _/8 | _/8 |
                   _/3 B5/5' | _/8 | _/3 F#5/2 B5/3' | _/8 | _/8 | _/3 A5/5' | _/3 E5/2 C#6/3' | _/8 |
                   _/8 | _/3 F#5/5' | _/8 | _/8 | _/16 |
                   _/3 C#6/5' | _/8 | _/8 | _/3 F#5/2 A5/3' | _/3 B5/5' | _/8 | _/3 E5/2 A5/3' | _/8 | _/16",
        },
        Line {
            voice: &LEAD,
            level: 0.075,
            pan: 0.15,
            passes: EVERY,
            text: "_/96 | _/2 B4/6 | E5/6 F#5/2' | D5/8 | _/8 | F#5/5 E5/3' | C#5/6 _/2 | B4/8 | _/8 |
                   _/16 | _/16 | _/16 | C#5/4 E5/4' | A5/7 _/1 | F#5/8' | _/8 |
                   _/4 D5/4 | B4/5 A4/3' | C#5/8 | _/8 | _/16",
        },
        Line {
            voice: &LEAD,
            level: 0.04,
            pan: -0.35,
            passes: SECOND,
            text: "_/32 | _/8 | _/4 F#4/4 | A4/8' | _/8 | _/32 | _/128 |
                   _/2 E5/6 | D5/8' | _/48",
        },
        Line {
            voice: &LEAD,
            level: 0.022,
            pan: 0.5,
            passes: FIRST,
            text: "_/4 B5/12' | _/8 | F#5/8' | _/160 | _/4 B5/8' _/4 | _/80",
        },
    ],
};

/// "Thin Cloud": the pad and, now and then, a breath of the lead.
pub static SETTINGS: Score = Score {
    bar: 8,
    tempo: 56.0,
    gain: -6.3,
    lines: &[
        Line {
            voice: &PAD,
            level: 0.085,
            pan: 0.0,
            passes: EVERY,
            text: "[D3 A3 E4]/16 | [G3 D4 F#4]/16 | [B3 F#4 A4]/16 | [A3 E4 B4]/16 |
                   [E3 B3 G4]/16 | [F#3 C#4 A4]/16 | [G3 B3 F#4]/16 | [A3 D4 E4]/16",
        },
        Line {
            voice: &LEAD,
            level: 0.035,
            pan: 0.2,
            passes: FIRST,
            text: "_/16 | _/4 A4/4 | B4/8' | _/16 | _/2 E5/6 | _/8 | _/16 | _/4 C#5/4' | E5/7 _/1 | _/32",
        },
        Line {
            voice: &LEAD,
            level: 0.035,
            pan: -0.2,
            passes: SECOND,
            text: "_/4 F#4/12' | _/16 | _/8 | _/2 D5/6 | C#5/8' | _/8 | _/16 | _/16 | B4/6 D5/2' | A4/8' | _/16",
        },
    ],
};
