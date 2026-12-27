//! Pins the SHA-256 of every WGSL module the renderer can ask for, over a fixed set of random
//! BP states, so a rewrite of the emitter (docs/rust-no-wgpu.md stage 1) shows exactly which
//! modules changed. The list is `wgsl-v1.txt`; regenerate it only on purpose with
//! `ALCHEMII_WRITE_WGSL_DIGESTS=1 cargo test -p alchemii-shader --test wgsl_digests`.

mod common;

use common::Random;
use alchemii_shader::{
    EfbOutput, GENERAL_SIZE, Key, UNIFORM_SIZE, efb_wgsl, enhanced_efb_wgsl, general_program,
    general_wgsl, trimmed_efb_wgsl, uniforms, wgsl,
};
use sha2::{Digest, Sha256};

const RANDOM_KEYS: usize = 500;
const COPY_MODULES: [(&str, &str); 3] = [
    ("copy.wgsl", include_str!("../../gpu/src/copy.wgsl")),
    (
        "copy-parameters.wgsl",
        include_str!("../../gpu/src/copy-parameters.wgsl"),
    ),
    (
        "copy-worker.wgsl",
        include_str!("../../gpu/src/copy-worker.wgsl"),
    ),
];

fn hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn efb_output(random: &mut Random) -> EfbOutput {
    let bits = random.next();
    let optional = |value: u32, present: bool| present.then_some(value as u8);
    EfbOutput {
        format: optional(bits & 7, bits & 8 != 0),
        constant_alpha: bits & 16 != 0,
        truncate_depth: bits & 32 != 0,
        colour_from_depth: bits & 64 != 0,
        logic_constant: optional((bits >> 8) & 255, bits & 128 != 0),
        invert_source: bits & (1 << 16) != 0,
        ..EfbOutput::default()
    }
}

fn digest_lines() -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = |label: String, bytes: &[u8]| lines.push(format!("{} {label}", hex(bytes)));
    let mut random = Random(0x2545_f491);
    for index in 0..RANDOM_KEYS {
        let bp: [u32; 256] = std::array::from_fn(|_| random.next());
        let read = |address: u8| bp[usize::from(address)];
        let numtex = random.next() % 12;
        let lod_free = random.next() as u8;
        let key = Key::new(&read, numtex).with_lod_free_maps(lod_free);
        let efb = efb_output(&mut random);
        let settings = random.next();
        let anisotropy = [1, 2, 4, 8, 16][(settings % 5) as usize];
        let anisotropic_maps = (settings >> 8) as u8;
        let (multisampled, replacements) = (settings & 16 != 0, settings & 32 != 0);
        // The digests are older than these two fields, which WGSL has no use for here.
        let output = format!("{efb:?}").replace(", logic: 0, repack: false", "");
        let variant = format!(
            "efb={output} anisotropy={anisotropy} maps={anisotropic_maps:#04x} \
             multisampled={multisampled} replacements={replacements}"
        );
        line(format!("key{index:04} wgsl"), wgsl(&key).as_bytes());
        line(format!("key{index:04} efb"), efb_wgsl(&key, efb).as_bytes());
        let enhanced = enhanced_efb_wgsl(
            &key,
            efb,
            anisotropy,
            anisotropic_maps,
            multisampled,
            replacements,
        );
        line(
            format!("key{index:04} enhanced {variant}"),
            enhanced.as_bytes(),
        );
        let trimmed = trimmed_efb_wgsl(
            &key,
            efb,
            anisotropy,
            anisotropic_maps,
            multisampled,
            replacements,
        );
        line(
            format!("key{index:04} trimmed {variant}"),
            trimmed.as_bytes(),
        );
        let mut program = [0xa5; GENERAL_SIZE];
        general_program(&key, efb, &mut program);
        line(format!("key{index:04} general-program"), &program);
        let colours = std::array::from_fn(|_| std::array::from_fn(|_| random.next() as i32));
        let constants = std::array::from_fn(|_| std::array::from_fn(|_| random.next() as u8));
        let sizes = std::array::from_fn(|_| [random.next() % 1100, random.next() % 1100]);
        let scale = f32::from_bits(random.next() & 0x3fff_ffff);
        let mut block = [0; UNIFORM_SIZE];
        uniforms(&read, colours, constants, sizes, scale, &mut block);
        line(format!("key{index:04} uniforms"), &block);
    }
    for multisampled in [false, true] {
        let label = format!("general multisampled={multisampled}");
        line(label, general_wgsl(multisampled).as_bytes());
    }
    for (name, source) in COPY_MODULES {
        line(format!("copy {name}"), source.as_bytes());
    }
    lines
}

#[test]
fn wgsl_matches_the_v1_digests() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/wgsl-v1.txt");
    let lines = digest_lines();
    if std::env::var_os("ALCHEMII_WRITE_WGSL_DIGESTS").is_some() {
        std::fs::write(path, lines.join("\n") + "\n").expect("write WGSL digests");
        return;
    }
    let expected = std::fs::read_to_string(path).expect("read WGSL digests");
    let expected: Vec<&str> = expected.lines().collect();
    let changed: Vec<String> = lines
        .iter()
        .zip(&expected)
        .filter(|(actual, expected)| actual != expected)
        .map(|(actual, _)| {
            actual
                .split_once(' ')
                .expect("digest line has a name")
                .1
                .to_owned()
        })
        .collect();
    assert_eq!(lines.len(), expected.len(), "module count");
    assert!(
        changed.is_empty(),
        "{} of {} digests changed, first: {:?}",
        changed.len(),
        lines.len(),
        &changed[..changed.len().min(10)]
    );
}
