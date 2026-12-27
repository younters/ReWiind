//! Style 2, "Wood": thumb piano, marimba, wood blocks and an ocarina.

use crate::{
    cue::{Cue, Take},
    music::{EVERY, FIRST, Line, SECOND, Score},
    synth::{Instrument, SILENT},
};

/// A thumb piano.
const KALIMBA: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.5), (2.01, 0.1, 0.2), (5.8, 0.05, 0.035)],
    attack: 0.003,
    knock: (0.12, 700.0, 0.007),
    send: 0.28,
    ..SILENT
};
/// Rosewood under a yarn mallet.
const MARIMBA: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.42), (3.93, 0.16, 0.09), (9.2, 0.03, 0.02)],
    attack: 0.004,
    knock: (0.14, 450.0, 0.01),
    send: 0.24,
    ..SILENT
};
const BASS: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.8), (2.0, 0.35, 0.4), (3.0, 0.1, 0.15)],
    attack: 0.01,
    release: 0.2,
    send: 0.06,
    ..SILENT
};
const PAD: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.0), (2.0, 0.2, 0.0), (3.0, 0.08, 0.0)],
    attack: 1.4,
    release: 0.8,
    spread: 8.0,
    send: 0.35,
    ..SILENT
};
/// A small clay ocarina.
const OCARINA: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.0), (2.0, 0.09, 0.0), (3.0, 0.025, 0.0)],
    attack: 0.09,
    release: 0.13,
    vibrato: 9.0,
    knock: (0.05, 1900.0, 0.09),
    send: 0.5,
    ..SILENT
};
/// A brushed shaker; the key is ignored.
const BRUSH: Instrument = Instrument {
    attack: 0.012,
    knock: (1.6, 3600.0, 0.028),
    send: 0.15,
    ..SILENT
};

/// A small wood block.
const BLOCK: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.038), (2.42, 0.35, 0.018), (4.6, 0.1, 0.008)],
    attack: 0.0015,
    knock: (0.35, 1100.0, 0.004),
    send: 0.14,
    ..SILENT
};
/// The thumb piano with a finger resting on it.
const TINE: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.2), (2.01, 0.12, 0.1), (5.8, 0.06, 0.02)],
    ..KALIMBA
};
const MALLET: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.17), (3.93, 0.2, 0.05), (9.2, 0.03, 0.012)],
    send: 0.18,
    ..MARIMBA
};

pub fn effect(cue: Cue, variation: usize, take: &mut Take) {
    match cue {
        Cue::Hover => {
            let key = ["D5", "E5", "F#5"][variation % 3];
            take.note(&BLOCK, 0.0, key, 1.0, 0.0);
        }
        Cue::Tick => take.note(&BLOCK, 0.0, "B4", 1.0, 0.0),
        Cue::Select => {
            take.note(&BLOCK, 0.0, "D5", 0.7, -0.05);
            take.note(&TINE, 0.035, "B4", 1.0, 0.05);
            take.note(&TINE, 0.04, "F#5", 0.45, 0.1);
        }
        Cue::Back => {
            take.note(&MALLET, 0.0, "B4", 0.7, 0.05);
            take.note(&MALLET, 0.07, "A4", 0.45, 0.0);
            take.note(&BLOCK, 0.07, "E4", 0.7, -0.05);
        }
        Cue::ToggleOn => {
            take.note(&BLOCK, 0.0, "A4", 0.8, -0.1);
            take.note(&BLOCK, 0.06, "E5", 0.9, 0.1);
            take.note(&TINE, 0.06, "E5", 0.35, 0.1);
        }
        Cue::ToggleOff => {
            take.note(&BLOCK, 0.0, "E5", 0.7, 0.1);
            take.note(&BLOCK, 0.06, "A4", 0.9, -0.1);
        }
        // A sheet of paper and a few tines going the same way.
        Cue::PageRight => {
            take.air((1300.0, 2900.0), (-0.6, 0.6), 0.2, 1.0, 0.0);
            take.note(&TINE, 0.05, "A4", 0.2, -0.35);
            take.note(&TINE, 0.1, "D5", 0.2, 0.0);
            take.note(&TINE, 0.15, "E5", 0.22, 0.35);
        }
        Cue::PageLeft => {
            take.air((2900.0, 1300.0), (0.6, -0.6), 0.2, 1.0, 0.0);
            take.note(&TINE, 0.05, "E5", 0.2, 0.35);
            take.note(&TINE, 0.1, "D5", 0.2, 0.0);
            take.note(&TINE, 0.15, "A4", 0.22, -0.35);
        }
        Cue::Edge => {
            take.bend(&MALLET, 0.0, "A2", 1.0, 0.0, 2.0);
            take.note(&BLOCK, 0.0, "D4", 0.25, 0.0);
        }
        Cue::Preview => {
            for (i, key) in ["D4", "A4", "E5", "F#5"].iter().enumerate() {
                let i = i as f32;
                take.note(&TINE, 0.045 * i, key, 0.7 - 0.08 * i, 0.2 * i - 0.3);
            }
        }
        // A quick run up the bars, landing on two.
        Cue::Start => {
            for (i, key) in ["D4", "A4", "F#4", "B4", "E5", "A5"].iter().enumerate() {
                let x = i as f32 / 5.0;
                take.note(
                    &MALLET,
                    0.5 * x * (1.4 - 0.4 * x),
                    key,
                    0.45 + 0.25 * x,
                    x - 0.5,
                );
            }
            take.note(&KALIMBA, 0.62, "D5", 0.6, -0.15);
            take.note(&KALIMBA, 0.64, "F#5", 0.5, 0.15);
            take.air((1200.0, 2400.0), (-0.3, 0.3), 0.6, 0.15, 0.0);
        }
        Cue::Return => {
            for (i, key) in ["A5", "E5", "F#5", "B4", "D4"].iter().enumerate() {
                let x = i as f32 / 4.0;
                take.note(
                    &MALLET,
                    0.42 * x * (0.7 + 0.3 * x),
                    key,
                    0.45 + 0.25 * x,
                    0.4 - 0.8 * x,
                );
            }
            take.note(&KALIMBA, 0.44, "A4", 0.4, 0.1);
        }
        Cue::HomeOpen => {
            take.note(&MALLET, 0.0, "D4", 0.7, -0.2);
            take.note(&MALLET, 0.015, "A4", 0.6, -0.1);
            take.note(&TINE, 0.13, "F#5", 0.6, 0.2);
            take.note(&BLOCK, 0.13, "D5", 0.25, 0.2);
        }
        Cue::HomeClose => {
            take.note(&TINE, 0.0, "F#5", 0.6, 0.2);
            take.note(&MALLET, 0.12, "A4", 0.6, -0.1);
            take.note(&MALLET, 0.135, "D4", 0.7, -0.2);
        }
        // Someone at the door.
        Cue::Dialog => {
            take.note(&BLOCK, 0.0, "B4", 0.7, 0.0);
            take.note(&BLOCK, 0.11, "B4", 0.9, 0.0);
            take.note(&TINE, 0.11, "A4", 0.7, 0.1);
            take.note(&TINE, 0.115, "E5", 0.4, -0.1);
        }
        Cue::Error => {
            take.note(&MALLET, 0.0, "E3", 0.9, 0.0);
            take.note(&BLOCK, 0.0, "E4", 0.3, 0.0);
            take.note(&MALLET, 0.14, "D3", 1.0, 0.0);
            take.note(&BLOCK, 0.14, "D4", 0.3, 0.0);
        }
        Cue::BuildDone => {
            take.note(&KALIMBA, 0.0, "E5", 0.6, -0.2);
            take.note(&KALIMBA, 0.13, "A5", 0.55, 0.1);
            take.note(&MALLET, 0.13, "A4", 0.5, 0.0);
            take.note(&KALIMBA, 0.33, "F#5", 0.55, -0.05);
            take.note(&KALIMBA, 0.345, "B5", 0.5, 0.2);
        }
        Cue::PadOn => {
            take.note(&BLOCK, 0.0, "A4", 0.7, -0.15);
            take.note(&TINE, 0.09, "D5", 0.7, 0.0);
            take.note(&TINE, 0.18, "A5", 0.6, 0.15);
        }
        Cue::PadOff => {
            take.note(&TINE, 0.0, "A5", 0.55, 0.15);
            take.note(&TINE, 0.09, "D5", 0.65, 0.0);
            take.note(&BLOCK, 0.18, "A4", 0.8, -0.15);
        }
    }
}

/// "Paper Boats": a lilting thumb piano in three, 104 beats a minute, with an ocarina.
pub static MENU: Score = Score {
    bar: 6,
    tempo: 104.0,
    gain: -5.7,
    lines: &[
        Line {
            voice: &KALIMBA,
            level: 0.2,
            pan: -0.14,
            passes: EVERY,
            text: "( G3/2 D4/1' B4/2 F#4/1' | A4/2 D4/1' B4/3 |
                     G3/2 E4/1' C#5/2 A4/1' | B4/2 E4/1' C#5/3' |
                     E3/2 B3/1' G4/2 F#4/1' | B4/2 D4/1' F#4/3 |
                     F#3/2 D4/1' A4/2 E4/1' | F#4/2 A3/1' D4/3' | )*2
                   B3/2 F#4/1' D5/2 A4/1' | C#5/2 F#4/1' A4/3 |
                   G3/2 D4/1' B4/2 F#4/1' | A4/2 D4/1' B4/3' |
                   A3/2 F#4/1' E4/2 D4/1' | A4/2 E4/1' F#4/3 |
                   A3/2 E4/1' C#5/2 B4/1' | F#4/2 E4/1' B4/3' |
                   G3/2 D4/1' B4/2 F#4/1' | A4/2 D4/1' B4/3 |
                   G3/2 E4/1' C#5/2 A4/1' | B4/2 E4/1' C#5/3' |
                   E3/2 B3/1' G4/2 F#4/1' | B4/2 D4/1' F#4/3 |
                   F#3/2 D4/1' A4/2 E4/1' | F#4/6' |
                   _/48 |
                   B3/2 F#4/1' D5/2 A4/1' | C#5/2 F#4/1' A4/3 |
                   G3/2 D4/1' B4/2 F#4/1' | A4/2 D4/1' B4/3' |
                   A3/2 F#4/1' E4/2 D4/1' | A4/2 E4/1' F#4/3 |
                   A3/2 E4/1' C#5/2 B4/1' | F#4/2 E4/1' B4/3' |
                   G3/2 D4/1' B4/2 F#4/1' | A4/2 D4/1' B4/3 |
                   G3/2 E4/1' C#5/2 A4/1' | B4/6' |
                   G3/2 D4/1' A4/3 | _/3 B4/3' | G3/3' D4/3' | _/6",
        },
        Line {
            voice: &BASS,
            level: 0.2,
            pan: 0.0,
            passes: EVERY,
            text: "_/48 |
                   G2/5 _/1 | _/3 D2/3' | G2/5 _/1 | _/6 | E2/5 _/1 | _/3 B2/3' | F#2/5 _/1 | _/6 |
                   B2/5 _/1 | _/6 | G2/5 _/1 | _/3 D2/3' | A2/5 _/1 | _/6 | A2/5 _/1 | _/3 E2/3' |
                   G2/5 _/1 | _/3 D2/3' | G2/5 _/1 | _/6 | E2/5 _/1 | _/3 B2/3' | F#2/5 _/1 | _/6 |
                   _/48 |
                   B2/5 _/1 | _/6 | G2/5 _/1 | _/3 D2/3' | A2/5 _/1 | _/6 | A2/5 _/1 | _/3 E2/3' |
                   G2/5 _/1 | _/6 | G2/5 _/1 | _/6 | G2/6' | _/18",
        },
        Line {
            voice: &PAD,
            level: 0.06,
            pan: 0.0,
            passes: EVERY,
            text: "_/48 |
                   [B3 D4 F#4]/12 | [A3 C#4 E4]/12 | [B3 D4 G4]/12 | [A3 D4 F#4]/12 |
                   [A3 D4 F#4]/12 | [B3 D4 A4]/12 | [A3 D4 E4]/12 | [A3 C#4 F#4]/12 |
                   [B3 D4 F#4]/12 | [A3 C#4 E4]/12 | [B3 D4 G4]/12 | [A3 D4 F#4]/12 |
                   [E3 B3 G4 D5]/24 | [F#3 C#4 E4 A4]/24 |
                   [A3 D4 F#4]/12 | [B3 D4 A4]/12 | [A3 D4 E4]/12 | [A3 C#4 F#4]/12 |
                   [B3 D4 F#4]/12 | [A3 C#4 E4]/12 | [G3 D4 A4]/18 | _/6",
        },
        Line {
            voice: &OCARINA,
            level: 0.075,
            pan: 0.2,
            passes: EVERY,
            text: "_/48 |
                   B5/4 A5/2 | F#5/5 _/1 | E5/2 A5/2 C#6/2' | B5/5 _/1 |
                   _/2 G5/2 F#5/2 | D5/3 E5/3' | F#5/5 _/1 | _/6 |
                   _/144 |
                   D6/4' C#6/2' | A5/5 _/1 | B5/2 D5/4 | F#5/5 _/1 |
                   _/2 E5/2 F#5/2 | A5/4 E5/2' | C#5/5 _/1 | _/6 | _/48",
        },
        Line {
            voice: &KALIMBA,
            level: 0.06,
            pan: 0.34,
            passes: EVERY,
            text: "_/144 |
                   B5/1 D6/1 A5/4 | _/6 | C#6/3 A5/3' | E5/6 | _/3 B5/1' F#5/2 | G5/6' | _/2 A5/1 E5/3 | D5/6' |
                   _/2 B5/4 | _/6 | F#6/6' | _/6 | _/3 E6/3 | C#6/6' | _/6 | _/3 A5/3 |
                   _/48 | _/12 | _/3 E6/3' | _/6 | _/2 D6/1' A5/3 | _/18",
        },
        // The second pass answers the whistle.
        Line {
            voice: &MARIMBA,
            level: 0.075,
            pan: -0.38,
            passes: SECOND,
            text: "_/12 | _/3 A4/1 E5/2 | _/6 | _/12 | _/2 D5/1 A5/3' | _/6 |
                   _/6 | _/3 D5/1 B5/2 | _/18 | _/6 | _/6 | _/2 A5/1 D5/3 |
                   _/6 | _/3 E5/3 | _/6 | _/2 D5/4 | _/12 | _/3 E5/1 B4/2 | _/6 |
                   _/192",
        },
        Line {
            voice: &BRUSH,
            level: 0.05,
            pan: 0.28,
            passes: EVERY,
            text: "_/96 | ( _/2 A4/1' _/1 A4/1 A4/1' | )*15 _/6 | _/48 | ( _/2 A4/1' _/1 A4/1 A4/1' | )*10 _/36",
        },
    ],
};

/// "Small Shelf": a marimba alone in five, thinking.
pub static SETTINGS: Score = Score {
    bar: 10,
    tempo: 84.0,
    gain: -3.0,
    lines: &[
        Line {
            voice: &MARIMBA,
            level: 0.2,
            pan: -0.1,
            passes: EVERY,
            text: "D3/3 A3/3' E4/4 | _/4 F#4/6' | G3/3 D4/3' A4/4 | _/4 B4/6' |
                   B2/3 F#3/3' D4/4 | _/4 A4/6' | E3/3 B3/3' F#4/4 | _/4 G4/6' |
                   A2/3 E3/3' B3/4 | _/4 D4/6' | G3/3 D4/3' F#4/4 | _/10 |
                   F#3/3 A3/3' E4/4 | _/4 D4/6' | E3/3 B3/3' G4/4 | _/4 F#4/6' |
                   A2/3 E3/3' C#4/4 | _/4 B3/6' | D3/3 A3/3' E4/4 | _/10",
        },
        Line {
            voice: &KALIMBA,
            level: 0.09,
            pan: 0.3,
            passes: FIRST,
            text: "_/20 | _/10 | _/7 D5/3' | C#5/5 A4/5' | _/10 | _/20 | _/10 | _/6 E5/4 | _/10 |
                   _/10 | _/10 | _/7 B4/1' D5/2 | _/20 | _/6 E5/4' | _/10 | _/10 | _/10",
        },
        Line {
            voice: &KALIMBA,
            level: 0.09,
            pan: 0.3,
            passes: SECOND,
            text: "_/10 | _/8 A4/2' | B4/10 | _/10 | _/10 | _/7 F#5/3' | _/10 | _/10 | _/20 |
                   _/3 A4/2' D5/5 | _/10 | _/10 | _/10 | _/6 B4/4 | _/10 | _/20 | _/6 A4/4' | _/10",
        },
        Line {
            voice: &OCARINA,
            level: 0.03,
            pan: 0.0,
            passes: SECOND,
            text: "_/80 | _/10 | _/20 | _/2 A4/8 | F#4/7 _/3 | _/70",
        },
    ],
};
