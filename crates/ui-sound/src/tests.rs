use super::{style::Style, *};
use std::sync::Arc;

/// Steps of the octave, from C: D major, and its five-note scale for the effects.
const MUSIC: [u8; 7] = [2, 4, 6, 7, 9, 11, 1];

fn every<T: Copy + Send + 'static>(items: &[T], f: impl Fn(T) + Copy + Send + Sync) {
    std::thread::scope(|scope| {
        for &item in items {
            scope.spawn(move || f(item));
        }
    });
}

const PIECES: [(Piece, Style); 6] = [
    (Piece::Menu, Style::Glass),
    (Piece::Settings, Style::Glass),
    (Piece::Menu, Style::Wood),
    (Piece::Settings, Style::Wood),
    (Piece::Menu, Style::Air),
    (Piece::Settings, Style::Air),
];

fn peak(frames: &[[f32; 2]]) -> f32 {
    frames.iter().flatten().fold(0.0, |a, b| a.max(b.abs()))
}

fn step(frames: &[[f32; 2]]) -> f32 {
    frames
        .windows(2)
        .flat_map(|w| [(w[1][0] - w[0][0]).abs(), (w[1][1] - w[0][1]).abs()])
        .fold(0.0, f32::max)
}

#[test]
fn scores_read_and_keep_to_the_scale() {
    for (piece, style) in PIECES {
        let score = style.score(piece);
        let mut lengths = Vec::new();
        for line in score.lines {
            let (events, length) = score::parse(line.text, score.bar)
                .unwrap_or_else(|error| panic!("{piece:?} {style:?}: {error}"));
            assert!(!events.is_empty());
            for event in events {
                assert!(
                    MUSIC.contains(&(event.key % 12)),
                    "{piece:?} {style:?} {event:?}"
                );
            }
            lengths.push(length);
        }
        // Every line runs the length of the piece.
        assert!(
            lengths.iter().all(|n| *n == lengths[0]),
            "{piece:?} {style:?} {lengths:?}"
        );
        let seconds = f64::from(lengths[0]) * 30.0 / score.tempo;
        let least = if piece == Piece::Menu { 90.0 } else { 60.0 };
        assert!(seconds >= least, "{piece:?} {style:?} {seconds}");
    }
}

/// Every note named in an effect is one of D E F# A B.
#[test]
fn effects_keep_to_five_notes() {
    for source in [
        include_str!("style/glass.rs"),
        include_str!("style/wood.rs"),
        include_str!("style/air.rs"),
    ] {
        let from = source.find("pub fn effect").unwrap();
        let effects = &source[from..];
        let effects = &effects[..effects.find("\n}\n").unwrap()];
        let notes: Vec<_> = effects.split('"').skip(1).step_by(2).collect();
        assert!(notes.len() > 30);
        for note in notes {
            let key = score::key(note).unwrap();
            assert!([2, 4, 6, 9, 11].contains(&(key % 12)), "{note}");
        }
    }
}

/// The end of a pass runs into the next without a jump, a gap or a change of level.
#[test]
fn music_has_no_seam() {
    every(&PIECES, |(piece, style)| {
        let mut player = piece.player(style);
        let length = player.length() as usize;
        let mut out = vec![[0.0; 2]; length * 2 + RATE as usize];
        player.render(&mut out);
        for seam in [length, length * 2] {
            let near = step(&out[seam - 480..seam + 480]);
            assert!(near <= step(&out).max(1e-4), "{piece:?} {style:?} {near}");
            assert!(near < 0.012, "{piece:?} {style:?} {near}");
        }
        let loudest = peak(&out);
        assert!(
            (0.03..0.5).contains(&loudest),
            "{piece:?} {style:?} {loudest}"
        );
        for side in 0..2 {
            let mean = out.iter().map(|f| f64::from(f[side])).sum::<f64>() / out.len() as f64;
            assert!(mean.abs() < 1e-4, "{piece:?} {style:?} {mean}");
        }
    });
}

#[test]
fn block_size_does_not_change_the_music() {
    let mut whole = vec![[0.0; 2]; 40_000];
    Piece::Menu.player(Style::Wood).render(&mut whole);
    let mut player = Piece::Menu.player(Style::Wood);
    let mut parts = vec![[0.0; 2]; 40_000];
    for part in parts.chunks_mut(37) {
        player.render(part);
    }
    assert!(whole == parts);
}

#[test]
fn effects_start_and_end_in_silence_below_their_peak() {
    every(&Style::ALL, |style| {
        for cue in Cue::ALL {
            let sound = cue.render(style, 0);
            let at = format!("{style:?} {cue:?}");
            assert!(sound[0].iter().all(|s| s.abs() < 1e-3), "{at}");
            assert!(sound.last().unwrap().iter().all(|s| *s == 0.0), "{at}");
            let level = 20.0 * peak(&sound).log10();
            assert!((f64::from(level) - cue.peak()).abs() < 0.1, "{at} {level}");
            assert!(level <= -12.0, "{at}");
            assert!(sound.len() < RATE as usize * 4, "{at}");
        }
    });
}

fn clip(cue: Cue) -> Arc<Clip> {
    Arc::new(Clip {
        frames: cue.render(Style::Glass, 0),
        ducks: cue.ducks(),
    })
}

#[test]
fn many_cues_over_music_at_full_volume_never_clip() {
    let mut mixer = Mixer::default();
    mixer.apply(Command::Volume {
        music: 100,
        effects: 100,
    });
    mixer.apply(Command::Music {
        player: Some(Box::new(Piece::Menu.player(Style::Glass))),
        seconds: 0.1,
    });
    let clip = clip(Cue::Start);
    let mut out = vec![[0.0; 2]; RATE as usize];
    // More than can sound at once, all on the same sample.
    for _ in 0..30 {
        mixer.apply(Command::Play {
            clip: clip.clone(),
            wait: 0,
        });
    }
    mixer.mix(&mut out);
    let loudest = peak(&out);
    assert!((0.6..0.96).contains(&loudest), "{loudest}");
}

#[test]
fn volume_zero_is_silent_and_changes_do_not_click() {
    let mut mixer = Mixer::default();
    mixer.apply(Command::Music {
        player: Some(Box::new(Piece::Menu.player(Style::Wood))),
        seconds: 0.05,
    });
    let mut out = vec![[0.0; 2]; RATE as usize];
    mixer.mix(&mut out);
    let usual = step(&out);
    mixer.apply(Command::Volume {
        music: 0,
        effects: 0,
    });
    mixer.apply(Command::Play {
        clip: clip(Cue::Select),
        wait: 0,
    });
    let mut out = vec![[0.0; 2]; RATE as usize];
    mixer.mix(&mut out);
    assert!(step(&out) < usual * 2.0);
    let mut out = vec![[0.0; 2]; RATE as usize];
    mixer.mix(&mut out);
    assert_eq!(peak(&out), 0.0);
}

#[test]
fn music_crossfades_and_ends() {
    let mut mixer = Mixer::default();
    for style in [Some(Style::Glass), Some(Style::Air), None] {
        mixer.apply(Command::Music {
            player: style.map(|style| Box::new(Piece::Settings.player(style))),
            seconds: 0.3,
        });
        let mut out = vec![[0.0; 2]; RATE as usize];
        mixer.mix(&mut out);
    }
    assert!(mixer.silent());
}

#[test]
fn hush_stops_a_sample_softly() {
    let mut mixer = Mixer::default();
    mixer.apply(Command::Play {
        clip: clip(Cue::Dialog),
        wait: 0,
    });
    mixer.apply(Command::Play {
        clip: clip(Cue::Dialog),
        wait: RATE,
    });
    let mut out = vec![[0.0; 2]; 2400];
    mixer.mix(&mut out);
    let usual = step(&out);
    mixer.apply(Command::Hush);
    let mut out = vec![[0.0; 2]; 2400];
    mixer.mix(&mut out);
    assert!(step(&out) <= usual * 1.1);
    assert!(mixer.silent());
}

#[test]
fn quick_hovers_are_thinned_out() {
    let mut limiter = Limiter::default();
    // A sweep over the grid: a new tile every 10 ms for a second.
    let heard = (0..100)
        .filter(|i| limiter.allow(Cue::Hover, f64::from(*i) * 0.01))
        .count();
    assert!((8..=14).contains(&heard), "{heard}");
    // Another kind of sound is unaffected.
    assert!(limiter.allow(Cue::Select, 0.995));
}

#[test]
fn the_desk_plays_the_chosen_style() {
    let mut levels = Levels::default();
    levels.choices.set(Slot::Page, Style::Air);
    levels.choices.set(Slot::MenuMusic, Style::Wood);
    let mut desk = Desk::new(levels);
    let mut out = Vec::new();
    desk.handle(Request::Play(Cue::PageLeft), &mut |c| out.push(c));
    let Some(Command::Play { clip, wait: 0 }) = out.pop() else {
        panic!()
    };
    assert!(clip.frames == Cue::PageLeft.render(Style::Air, 0));
    // A pair plays one after the other.
    desk.handle(Request::Sample(Slot::Home, Style::Wood), &mut |c| {
        out.push(c)
    });
    let waits: Vec<_> = out
        .iter()
        .filter_map(|c| match c {
            Command::Play { wait, .. } => Some(*wait),
            _ => None,
        })
        .collect();
    assert!(matches!(out[0], Command::Hush));
    assert!(waits.len() == 2 && waits[0] == 0 && waits[1] > RATE / 4);
    out.clear();
    desk.handle(Request::Scene(Some(Piece::Menu), 1.0), &mut |c| out.push(c));
    desk.handle(Request::Scene(Some(Piece::Menu), 1.0), &mut |c| out.push(c));
    assert_eq!(out.len(), 1, "the same place keeps its music playing");
    // Another style for this music swaps it live; one for other music doesn't.
    levels.choices.set(Slot::SettingsMusic, Style::Air);
    desk.handle(Request::Settings(levels), &mut |c| out.push(c));
    assert_eq!(out.len(), 2);
    levels.choices.set(Slot::MenuMusic, Style::Air);
    desk.handle(Request::Settings(levels), &mut |c| out.push(c));
    assert!(matches!(
        out.last(),
        Some(Command::Music {
            player: Some(_),
            ..
        })
    ));
    out.clear();
    levels.effects = 0;
    desk.handle(Request::Settings(levels), &mut |c| out.push(c));
    out.clear();
    desk.handle(Request::Play(Cue::Select), &mut |c| out.push(c));
    assert!(out.is_empty());
    while desk.prepare() {}
}

/// A second of a slow wave at 24 kHz.
fn recording(repeats: Option<usize>) -> Arc<Recording> {
    let wave = |n: i32| [(n % 240 * 100) as i16, 8_000];
    Arc::new(Recording {
        rate: 24_000,
        frames: (0..24_000).map(wave).collect(),
        repeats,
    })
}

#[test]
fn a_recording_takes_the_musics_place_and_ends_or_repeats() {
    for repeats in [None, Some(12_000)] {
        let mut mixer = Mixer::default();
        mixer.apply(Command::Music {
            player: Some(Box::new(Piece::Menu.player(Style::Glass))),
            seconds: 0.05,
        });
        mixer.mix(&mut vec![[0.0; 2]; 4_800]);
        mixer.apply(Command::Recording {
            recording: recording(repeats),
            seconds: 0.2,
        });
        // At its own speed: still there after nine tenths of its second.
        mixer.mix(&mut vec![[0.0; 2]; RATE as usize * 9 / 10]);
        let mut out = vec![[0.0; 2]; 480];
        mixer.mix(&mut out);
        let right = out[240][1];
        assert!(
            out.iter().all(|frame| (frame[1] - right).abs() < 1e-3) && right > 0.05,
            "only the recording is left"
        );
        mixer.mix(&mut vec![[0.0; 2]; RATE as usize / 5]);
        assert_eq!(mixer.silent(), repeats.is_none());
        let mut out = vec![[0.0; 2]; RATE as usize];
        mixer.mix(&mut out);
        assert_eq!(peak(&out) > 0.05, repeats.is_some());
        // Odd ones do no harm.
        for (rate, frames, repeats) in [(0, 1, Some(0)), (48_000, 0, Some(0)), (9, 2, Some(7))] {
            mixer.apply(Command::Recording {
                recording: Arc::new(Recording {
                    rate,
                    frames: vec![[1; 2]; frames],
                    repeats,
                }),
                seconds: 0.,
            });
            mixer.mix(&mut out);
        }
    }
}

#[test]
fn a_title_is_heard_once_then_the_music_comes_back() {
    let mut desk = Desk::new(Levels::default());
    let mut out = Vec::new();
    let mut ask = |desk: &mut Desk, request| {
        out.clear();
        desk.handle(request, &mut |c| out.push(c));
        match out.as_slice() {
            [] => "same",
            [Command::Recording { .. }] => "title",
            [Command::Music { player, .. }] => {
                if player.is_some() {
                    "music"
                } else {
                    "nothing"
                }
            }
            _ => "?",
        }
    };
    let menu = || Request::Scene(Some(Piece::Menu), 1.0);
    assert_eq!(ask(&mut desk, menu()), "music");
    let title = Request::Title(Some(recording(None)));
    assert_eq!(ask(&mut desk, title.clone()), "title");
    assert_eq!(ask(&mut desk, menu()), "same");
    // Leaving the window cuts it off for good; one that repeats goes on.
    assert_eq!(ask(&mut desk, Request::Scene(None, 1.0)), "nothing");
    assert_eq!(ask(&mut desk, menu()), "same");
    assert_eq!(ask(&mut desk, Request::Title(None)), "music");
    let title = Request::Title(Some(recording(Some(0))));
    assert_eq!(ask(&mut desk, title), "title");
    assert_eq!(ask(&mut desk, Request::Scene(None, 1.0)), "nothing");
    assert_eq!(ask(&mut desk, menu()), "title");
}
