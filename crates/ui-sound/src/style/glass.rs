//! Style 1, "Glass": small bells, metal bars and a dark tine piano.

use crate::{
    cue::{Cue, Take},
    music::{EVERY, FIRST, Line, SECOND, Score},
    synth::{Instrument, SILENT},
};

/// A soft-headed metal bar.
const BAR: Instrument = Instrument {
    partials: &[(1.0, 1.0, 1.1), (4.0, 0.13, 0.28), (9.8, 0.018, 0.06)],
    attack: 0.004,
    knock: (0.05, 900.0, 0.006),
    send: 0.38,
    ..SILENT
};
/// A dark tine piano for chords.
const KEYS: Instrument = Instrument {
    partials: &[
        (1.0, 1.0, 1.5),
        (2.0, 0.22, 0.7),
        (3.0, 0.07, 0.35),
        (7.02, 0.02, 0.09),
    ],
    attack: 0.007,
    release: 0.45,
    spread: 4.0,
    send: 0.25,
    ..SILENT
};
/// A small high bell.
const BELL: Instrument = Instrument {
    partials: &[
        (1.0, 1.0, 0.95),
        (2.0, 0.16, 0.5),
        (2.76, 0.12, 0.25),
        (5.4, 0.03, 0.08),
    ],
    attack: 0.005,
    send: 0.6,
    ..SILENT
};
/// A light pluck.
const PLUCK: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.5), (2.01, 0.1, 0.2), (5.8, 0.05, 0.035)],
    attack: 0.003,
    send: 0.28,
    ..SILENT
};
/// Slow warm sines.
const PAD: Instrument = Instrument {
    partials: &[
        (1.0, 1.0, 0.0),
        (2.0, 0.3, 0.0),
        (3.0, 0.1, 0.0),
        (4.0, 0.03, 0.0),
    ],
    attack: 1.6,
    release: 0.9,
    spread: 9.0,
    send: 0.35,
    ..SILENT
};
/// A round low note, with enough octave to be heard on small speakers.
const BASS: Instrument = Instrument {
    partials: &[(1.0, 1.0, 1.3), (2.0, 0.35, 0.6), (3.0, 0.08, 0.25)],
    attack: 0.012,
    release: 0.25,
    send: 0.06,
    ..SILENT
};

// The effects use damped versions, over soon.

/// A drop of water on glass.
const DROP: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.13), (2.76, 0.16, 0.06), (5.4, 0.05, 0.02)],
    attack: 0.003,
    send: 0.25,
    ..SILENT
};
/// The smallest drop, for hover and slider steps.
const DOT: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.035), (2.76, 0.12, 0.014)],
    attack: 0.002,
    send: 0.15,
    ..SILENT
};
const CHIME: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.24), (4.0, 0.12, 0.1), (9.8, 0.015, 0.03)],
    send: 0.3,
    ..BAR
};
const GLINT: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.26), (2.0, 0.16, 0.16), (2.76, 0.1, 0.09)],
    send: 0.4,
    ..BELL
};
/// A bar under a hand.
const MUTED: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.09), (2.0, 0.3, 0.05), (3.0, 0.08, 0.025)],
    attack: 0.004,
    knock: (0.12, 350.0, 0.012),
    send: 0.12,
    ..SILENT
};
/// A quick swell under the longer effects.
const BLOOM: Instrument = Instrument {
    partials: &[(1.0, 1.0, 0.0), (2.0, 0.25, 0.0), (3.0, 0.06, 0.0)],
    attack: 0.3,
    release: 0.28,
    spread: 8.0,
    send: 0.45,
    ..SILENT
};

pub fn effect(cue: Cue, variation: usize, take: &mut Take) {
    match cue {
        Cue::Hover => {
            let key = ["F#5", "A5", "B5"][variation % 3];
            take.note(&DOT, 0.0, key, 1.0, 0.0);
        }
        Cue::Tick => take.note(&DOT, 0.0, "E5", 1.0, 0.0),
        Cue::Select => {
            take.bend(&DROP, 0.0, "D5", 0.8, -0.05, -2.0);
            take.note(&DROP, 0.045, "A5", 1.0, 0.05);
            take.note(&GLINT, 0.045, "A5", 0.22, 0.1);
        }
        Cue::Back => {
            take.note(&DROP, 0.0, "E5", 0.8, 0.05);
            take.bend(&DROP, 0.06, "B4", 0.9, -0.05, 1.5);
        }
        Cue::ToggleOn => {
            take.note(&DROP, 0.0, "E5", 0.6, -0.08);
            take.note(&GLINT, 0.055, "B5", 0.7, 0.08);
        }
        Cue::ToggleOff => {
            take.note(&DROP, 0.0, "B4", 0.7, 0.08);
            take.note(&MUTED, 0.055, "E4", 0.8, -0.08);
        }
        Cue::PageRight => {
            take.air((420.0, 1500.0), (-0.65, 0.65), 0.34, 1.0, 0.0);
            take.note(&DROP, 0.05, "D5", 0.12, -0.2);
            take.note(&DROP, 0.13, "F#5", 0.12, 0.2);
        }
        Cue::PageLeft => {
            take.air((1500.0, 420.0), (0.65, -0.65), 0.34, 1.0, 0.0);
            take.note(&DROP, 0.05, "F#5", 0.12, 0.2);
            take.note(&DROP, 0.13, "D5", 0.12, -0.2);
        }
        Cue::Edge => {
            take.bend(&MUTED, 0.0, "D3", 1.0, 0.0, 3.0);
            take.air((260.0, 160.0), (0.0, 0.0), 0.09, 0.4, 0.0);
        }
        Cue::Preview => {
            take.note(&BLOOM, 0.0, "D4", 0.2, 0.0);
            take.note(&BLOOM, 0.0, "A4", 0.16, 0.0);
            take.note(&CHIME, 0.0, "E5", 0.55, -0.15);
            take.note(&CHIME, 0.085, "D5", 0.5, 0.0);
            take.note(&CHIME, 0.17, "A5", 0.7, 0.15);
        }
        Cue::Start => {
            take.air((380.0, 2100.0), (-0.3, 0.3), 0.9, 0.35, 0.0);
            for (at, key, level) in [(0.0, "D4", 0.24), (0.08, "A4", 0.2), (0.16, "E5", 0.13)] {
                take.hold(&BLOOM, at, key, level, 0.75);
            }
            for (i, key) in ["A4", "B4", "E5", "D5", "A5", "F#5", "B5"]
                .iter()
                .enumerate()
            {
                let x = i as f32 / 6.0;
                // The notes gather speed as they climb.
                let at = 0.62 * x * (1.35 - 0.35 * x);
                take.note(&CHIME, at, key, 0.35 + 0.3 * x, x - 0.5);
            }
            take.note(&GLINT, 0.74, "E6", 0.3, 0.2);
        }
        Cue::Return => {
            take.air((1500.0, 420.0), (0.2, -0.2), 0.6, 0.25, 0.0);
            take.hold(&BLOOM, 0.0, "A3", 0.22, 0.5);
            take.hold(&BLOOM, 0.05, "E4", 0.2, 0.5);
            take.note(&CHIME, 0.0, "B5", 0.35, 0.3);
            take.note(&CHIME, 0.11, "F#5", 0.45, 0.1);
            take.note(&CHIME, 0.25, "A4", 0.6, -0.1);
        }
        Cue::HomeOpen => {
            take.air((350.0, 1100.0), (0.0, 0.0), 0.32, 0.4, 0.0);
            take.note(&BLOOM, 0.0, "B3", 0.25, 0.0);
            take.note(&CHIME, 0.0, "B4", 0.6, -0.2);
            take.note(&CHIME, 0.02, "E5", 0.45, -0.1);
            take.note(&CHIME, 0.13, "A5", 0.6, 0.2);
        }
        Cue::HomeClose => {
            take.air((1100.0, 350.0), (0.0, 0.0), 0.32, 0.4, 0.0);
            take.note(&BLOOM, 0.0, "A3", 0.2, 0.0);
            take.note(&CHIME, 0.0, "A5", 0.5, 0.2);
            take.note(&CHIME, 0.11, "E5", 0.45, -0.1);
            take.note(&CHIME, 0.13, "B4", 0.6, -0.2);
        }
        Cue::Dialog => {
            take.note(&CHIME, 0.0, "F#5", 0.5, 0.0);
            take.note(&GLINT, 0.0, "B4", 0.5, 0.0);
            take.note(&GLINT, 0.14, "F#5", 0.35, 0.1);
        }
        Cue::Error => {
            take.note(&MUTED, 0.0, "E4", 0.9, 0.0);
            take.note(&MUTED, 0.0, "D4", 0.45, 0.0);
            take.bend(&MUTED, 0.13, "B3", 1.0, 0.0, 0.7);
        }
        Cue::BuildDone => {
            take.hold(&BLOOM, 0.0, "D4", 0.16, 0.5);
            take.hold(&BLOOM, 0.0, "F#4", 0.13, 0.5);
            take.note(&CHIME, 0.0, "F#5", 0.5, -0.2);
            take.note(&CHIME, 0.12, "D5", 0.4, 0.0);
            take.note(&CHIME, 0.3, "B5", 0.55, 0.2);
            take.note(&GLINT, 0.3, "B5", 0.18, 0.2);
            take.note(&GLINT, 0.46, "D6", 0.3, -0.1);
        }
        Cue::PadOn => {
            take.note(&GLINT, 0.0, "A4", 0.6, -0.15);
            take.note(&GLINT, 0.08, "B4", 0.6, 0.0);
            take.note(&CHIME, 0.16, "F#5", 0.6, 0.15);
        }
        Cue::PadOff => {
            take.note(&GLINT, 0.0, "F#5", 0.5, 0.15);
            take.note(&GLINT, 0.08, "B4", 0.55, 0.0);
            take.note(&MUTED, 0.18, "A4", 0.7, -0.15);
        }
    }
}

/// "Slow Harbour": bars and tine piano over a warm pad, 72 beats a minute.
pub static MENU: Score = Score {
    bar: 8,
    tempo: 72.0,
    gain: -8.0,
    lines: &[
        Line {
            voice: &PAD,
            level: 0.11,
            pan: 0.0,
            passes: EVERY,
            text: "[D3 A3 E4]/8 | [D3 A3 F#4]/8 | [G3 B3 F#4]/8 | [G3 B3 E4]/8 |
                   [F#3 C#4 E4]/8 | [G3 B3 D4]/8 | [E3 B3 G4]/8 | [E3 A3 D4]/8 |
                   [F#3 A3 E4]/8 | [G3 B3 D4]/8 | [A3 C#4 E4]/8 | [B3 D4 F#4]/8 |
                   [E3 B3 G4]/8 | [F#3 A3 E4]/8 | [G3 B3 F#4]/8 | [G3 D4 A4]/8 |
                   [B3 F#4 C#5]/16 | [E3 B3 A4]/16 | [G3 B3 F#4]/16 | [A3 D4 E4]/16 |
                   [D3 A3 F#4]/8 | [F#3 C#4 E4]/8 | [B3 D4 A4]/8 | [A3 C#4 E4]/8 |
                   [G3 B3 F#4]/8 | [E3 B3 G4]/8 | [A3 D4 E4]/8 | [A3 B3 E4]/8",
        },
        Line {
            voice: &KEYS,
            level: 0.17,
            pan: -0.12,
            passes: EVERY,
            text: "[A3 E4 F#4]/8 | [A3 D4 E4]/5' [F#4]/3' | [B3 F#4 A4]/8 | _/2 [B3 E4]/6' |
                   [A3 C#4 E4]/8 | [B3 D4 F#4]/8 | [G3 B3 F#4]/8 | [G3 B3 E4]/8' |
                   [A3 E4 F#4]/6 [D4]/2' | [B3 D4 A4]/8 | [A3 C#4 E4]/5 [B3]/3' | [A3 D4 F#4]/8 |
                   [G3 D4 F#4]/8 | [A3 C#4 E4]/8 | [B3 D4 F#4]/5 [A4]/3' | _/8 |
                   _/64 |
                   [A3 E4 F#4]/8 | [A3 C#4 E4]/8 | [A3 D4 F#4]/5 [E4]/3' | [B3 C#4 E4]/8 |
                   [B3 D4 F#4]/8 | [G3 B3 F#4]/5 [D4]/3' | [G3 B3 E4]/8 | _/8",
        },
        Line {
            voice: &BASS,
            level: 0.24,
            pan: 0.0,
            passes: EVERY,
            text: "D2/7 _/1 | _/8 | G2/7 _/1 | _/5 D2/3' | F#2/7 _/1 | G2/7 _/1 | E2/7 _/1 | A2/6' _/2 |
                   F#2/6 _/2 | G2/7 _/1 | A2/6 _/2 | B2/5 F#2/3' | E2/7 _/1 | F#2/7 _/1 | G2/8 | _/8 |
                   _/64 |
                   D2/7 _/1 | F#2/7 _/1 | B2/7 _/1 | A2/5 E2/3' | G2/7 _/1 | E2/7 _/1 | A2/8' | _/8",
        },
        // The tune, and a reply that opens the second pass instead.
        Line {
            voice: &BAR,
            level: 0.17,
            pan: 0.16,
            passes: FIRST,
            text: "_/4 F#5/1 A5/1 E5/2 | _/8 | _/2 D5/1 E5/1 B4/4 | _/8 |
                   _/4 E5/1 A5/1 C#6/2' | B5/3 F#5/5 | _/8 | _/6 B4/1' D5/1' | _/192",
        },
        Line {
            voice: &BAR,
            level: 0.17,
            pan: 0.16,
            passes: SECOND,
            text: "_/8 | _/2 A5/3 D5/3' | _/8 | _/4 B4/2 F#5/2 | _/2 E5/6 | _/8 |
                   G5/2 B5/1' F#5/5 | _/6 B4/1' D5/1' | _/192",
        },
        Line {
            voice: &BAR,
            level: 0.17,
            pan: 0.16,
            passes: EVERY,
            text: "_/64 | E5/3 F#5/1 _/4 | _/2 A5/1 F#5/1 D5/4 | _/4 E5/2 C#5/2' | D5/3 B4/5 |
                   _/2 G5/1 F#5/1 E5/2 B4/2' | A4/2 C#5/2 E5/4 | F#5/3 D5/5' | _/8 |
                   _/64 |
                   F#5/2 A5/1 E5/5 | _/4 C#5/1 E5/1 A5/2 | B5/3 A5/1' F#5/4 | _/2 E5/2 C#5/4' |
                   D5/2 F#5/1 B5/5 | _/2 G5/1 B5/1' F#5/4 | E5/4 D5/1' B4/3' | _/8",
        },
        // Light plucks give the tune a floor to stand on.
        Line {
            voice: &PLUCK,
            level: 0.075,
            pan: -0.42,
            passes: EVERY,
            text: "_/64 | _/1 A4/2 D5/3 E4/2' | _/3 B4/2 D5/3' | _/1 C#5/2 A4/3 E4/2' | _/3 F#4/2 D5/3' |
                   _/1 B4/2 G4/3 D5/2' | _/3 A4/2 E4/3' | _/1 D5/2 A4/3 B4/2' | _/5 A4/3' |
                   _/64 |
                   _/3 D5/2 A4/3' | _/1 A4/2 C#5/3 E4/2' | _/3 F#4/2 D5/3' | _/1 B4/2 A4/3 E4/2' |
                   _/3 D5/2 B4/3' | _/1 B4/2 G4/3 D5/2' | _/8 | _/8",
        },
        // The middle clears out to bells.
        Line {
            voice: &BELL,
            level: 0.055,
            pan: 0.35,
            passes: EVERY,
            text: "_/128 | _/2 F#6/6 | _/4 C#6/4' | _/2 B5/2 E6/4 | _/8 | _/2 C#6/2 F#6/4 | _/4 D6/4' |
                   _/2 E6/2 B5/4 | _/4 A5/1' B5/1' D6/2 | _/64",
        },
        Line {
            voice: &BELL,
            level: 0.04,
            pan: -0.45,
            passes: SECOND,
            text: "_/128 | _/8 | _/6 A5/2 | _/8 | _/3 G5/5 | _/8 | _/7 A5/1 | _/8 | _/8 |
                   _/8 | _/7 C#6/9 | _/8 | _/8 | _/6 D6/2 | _/8 | _/8",
        },
        Line {
            voice: &KEYS,
            level: 0.1,
            pan: 0.1,
            passes: SECOND,
            text: "_/128 | _/4 F#4/2 D5/2' | _/8 | _/4 G4/2 B4/2' | _/8 | _/4 D5/2 A4/2' | _/8 |
                   _/4 E4/2 D4/2' | _/8 | _/64",
        },
    ],
};

/// "Lamplight": a few chords and a far bell.
pub static SETTINGS: Score = Score {
    bar: 8,
    tempo: 60.0,
    gain: -8.4,
    lines: &[
        Line {
            voice: &PAD,
            level: 0.11,
            pan: 0.0,
            passes: EVERY,
            text: "[G3 D4 A4]/16 | [F#3 D4 A4]/16 | [E3 B3 F#4]/16 | [B3 D4 A4]/16 |
                   [G3 B3 F#4]/16 | [F#3 C#4 E4]/16 | [E3 B3 G4]/16 | [A3 D4 E4]/16",
        },
        Line {
            voice: &KEYS,
            level: 0.13,
            pan: -0.1,
            passes: EVERY,
            text: "_/2 [B3 F#4]/6 | _/8 | _/2 [A3 E4]/4 F#4/2' | _/8 | _/2 [G3 D4]/6 | _/4 B4/4' |
                   _/2 [F#3 C#4]/6 | _/8 | _/2 [B3 A4]/6 | _/8 | _/2 [A3 E4]/4 C#4/2' | _/8 |
                   _/2 [G3 D4]/6 | _/4 F#4/4' | _/2 [B3 E4]/6 | _/8",
        },
        Line {
            voice: &BELL,
            level: 0.05,
            pan: 0.3,
            passes: FIRST,
            text: "_/8 | _/3 A5/5 | _/8 | _/8 | _/6 D6/2' | _/8 | _/8 | _/2 F#5/1' C#6/5 |
                   _/8 | _/8 | _/5 E6/3' | _/8 | _/8 | _/1 B5/7 | _/8 | _/8",
        },
        Line {
            voice: &BELL,
            level: 0.05,
            pan: 0.3,
            passes: SECOND,
            text: "_/8 | _/8 | _/4 D6/4 | _/8 | _/8 | _/2 F#5/6 | _/8 | _/8 |
                   _/6 B5/1' D6/1 | _/8 | _/8 | _/3 A5/5' | _/8 | _/8 | _/2 E6/6' | _/8",
        },
    ],
};
