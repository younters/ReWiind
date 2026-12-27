//! Pins the canonical gfx lists each frozen v1 stream records (docs/rust-no-wgpu.md, stage 2).
//!
//! Every stream in `tests/graphics/reference/v1` runs through a renderer on the null back end,
//! as the browser worker would run its packets, and the hash over every list it submits is
//! compared with `null_hashes.txt`. A change of a hash shows exactly which streams record
//! differently, before any GPU runs them. Window-image settings (`PREPARE_*`) are left out: the
//! pixel gate covers them. To pin new hashes after an intended change, run with
//! `ALCHEMII_PIN_NULL_HASHES=1`.

use std::{
    fmt::Write as _,
    io::{Cursor, Read},
    path::Path,
};

use flate2::read::GzDecoder;
use alchemii_gfx::null::Null;
use alchemii_render::{Range, WindowField, stream};

use crate::{Options, Renderer};

// The packet kinds of crates/cli/web/graphics-ring.mjs.
const COMMANDS: u32 = 0;
const CAPTURE: u32 = 1;
const PEEK: u32 = 2;
const COPY: u32 = 3;
const RESET: u32 = 4;
const WINDOW_FIELD: u32 = 7;
const CONFIGURE: u32 = 10;
const FIELD: u32 = 11;

const PINNED: &str = include_str!("null_hashes.txt");

fn packets(raw: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    let mut rest = raw;
    std::iter::from_fn(move || {
        let header = rest.get(..8)?;
        let kind = u32::from_le_bytes(header[..4].try_into().expect("four bytes"));
        let length = u32::from_le_bytes(header[4..].try_into().expect("four bytes")) as usize;
        let body = &rest[8..8 + length];
        rest = &rest[(8 + length.next_multiple_of(8)).min(rest.len())..];
        Some((kind, body))
    })
}

/// The hash of every list the renderer submits for one recorded stream.
fn stream_hash(raw: &[u8]) -> u64 {
    let gfx = Null::new();
    let mut renderer = Renderer::new(
        gfx.clone(),
        Options {
            scale: 1,
            efb_readbacks: false,
        },
    )
    .expect("null renderer");
    let mut reader = stream::Reader::for_worker(Cursor::new(Vec::new()));
    let mut metadata = WindowField::default();
    for (kind, body) in packets(raw) {
        match kind {
            COMMANDS | FIELD | CAPTURE | RESET => {
                *reader.inner_mut() = Cursor::new(body.to_vec());
                while let Some(command) = reader
                    .read_with_runs(|draw, counts| {
                        if counts.is_empty() {
                            renderer.draw(draw);
                            true
                        } else {
                            renderer.draw_run(draw, counts)
                        }
                    })
                    .expect("v1 stream decodes")
                {
                    if let Some(picture) = renderer.push_for_window(command, metadata)
                        && kind == CAPTURE
                    {
                        let _ = renderer.capture(picture);
                    }
                }
            }
            CONFIGURE => renderer.set_fast_transform(body.first().is_some_and(|b| b & 2 != 0)),
            WINDOW_FIELD => metadata = serde_json::from_slice(body).expect("window field"),
            PEEK => {
                let _ = renderer.read_efb_wait();
            }
            COPY => {
                let range: Range = serde_json::from_slice(body).expect("copy range");
                let _ = renderer.read_copy_wait(range);
            }
            _ => {}
        }
    }
    renderer.flush();
    gfx.running_hash()
}

#[test]
fn v1_streams_record_the_pinned_lists() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/graphics/reference/v1");
    let manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("manifest.json")).expect("v1 manifest"))
            .expect("v1 manifest parses");
    let blobs = manifest["blobs"].as_array().expect("blob list");
    let mut hashes = String::new();
    for entry in manifest["streams"].as_array().expect("stream list") {
        let name = entry["name"].as_str().expect("stream name");
        let blob = blobs[entry["stream"][1].as_u64().expect("blob index") as usize]
            .as_str()
            .expect("blob name");
        let mut raw = Vec::new();
        GzDecoder::new(
            std::fs::File::open(root.join("blobs").join(format!("{blob}.gz"))).expect("blob"),
        )
        .read_to_end(&mut raw)
        .expect("gzip blob");
        writeln!(hashes, "{name} {:016x}", stream_hash(&raw)).expect("string write");
    }
    if std::env::var_os("ALCHEMII_PIN_NULL_HASHES").is_some() {
        std::fs::write(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/null_hashes.txt"),
            &hashes,
        )
        .expect("write pinned hashes");
        return;
    }
    let changed: Vec<_> = hashes
        .lines()
        .zip(PINNED.lines())
        .filter(|(now, pinned)| now != pinned)
        .map(|(now, _)| now.split(' ').next().unwrap_or_default())
        .collect();
    assert!(
        changed.is_empty() && hashes.lines().count() == PINNED.lines().count(),
        "streams that record different lists: {changed:?}"
    );
}
