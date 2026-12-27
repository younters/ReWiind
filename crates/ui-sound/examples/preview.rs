//! Writes the music and effects as WAV files: `cargo run --release -p alchemii-ui-sound
//! --example preview -- <directory>`.

use alchemii_ui_sound::{Cue, HOVERS, Piece, RATE, Style};
use std::{fs, io, path::Path, time::Instant};

fn main() -> io::Result<()> {
    let folder = std::env::args_os().nth(1).unwrap_or_else(|| ".".into());
    let folder = Path::new(&folder);
    fs::create_dir_all(folder)?;
    for (n, style) in Style::ALL.into_iter().enumerate() {
        for (name, piece) in [
            ("menu-music", Piece::Menu),
            ("settings-music", Piece::Settings),
        ] {
            let name = format!("{name}-{}.wav", n + 1);
            let start = Instant::now();
            let mut player = piece.player(style);
            // Both passes, and a few seconds past the return to the start.
            let frames = player.length() as usize * 2 + RATE as usize * 8;
            let mut out = vec![[0.0; 2]; frames];
            player.render(&mut out);
            let took = start.elapsed().as_secs_f64();
            let length = player.length() as f64 / f64::from(RATE);
            let share = took / (frames as f64 / f64::from(RATE)) * 100.0;
            println!("{name}: one pass {length:.2} s, rendering takes {share:.3}% of real time");
            write(&folder.join(&name), &out)?;
        }
        let start = Instant::now();
        let mut out = Vec::new();
        for cue in Cue::ALL {
            for variation in 0..if cue == Cue::Hover { HOVERS } else { 1 } {
                let sound = cue.render(style, variation);
                println!(
                    "{:6.2} s  {cue:?} {:.0} ms",
                    out.len() as f64 / f64::from(RATE),
                    sound.len() as f64 / f64::from(RATE) * 1000.0
                );
                let next = out.len() + (sound.len() + RATE as usize * 2 / 5).max(RATE as usize);
                // Start each on a whole second.
                let next = next.div_ceil(RATE as usize) * RATE as usize;
                out.extend(sound);
                out.resize(next, [0.0; 2]);
            }
        }
        println!(
            "effects-{} rendered in {:.0} ms",
            n + 1,
            start.elapsed().as_secs_f64() * 1e3
        );
        write(&folder.join(format!("effects-{}.wav", n + 1)), &out)?;
    }
    Ok(())
}

fn write(path: &Path, frames: &[[f32; 2]]) -> io::Result<()> {
    let bytes = frames.len() as u32 * 4;
    let mut wav = Vec::with_capacity(44 + bytes as usize);
    wav.extend(b"RIFF");
    wav.extend((36 + bytes).to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(RATE.to_le_bytes());
    wav.extend((RATE * 4).to_le_bytes());
    wav.extend(4u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(bytes.to_le_bytes());
    for sample in frames.iter().flatten() {
        wav.extend(((sample * 32767.0).round() as i16).to_le_bytes());
    }
    fs::write(path, wav)
}
