#![cfg_attr(test, allow(clippy::unwrap_used))]

mod common;

use common::Random;
use alchemii_shader::{
    EfbOutput, Key, ModuleOptions, NativeFeatures, UNIFORM_SIZE, VertexInputs, enhanced_efb_wgsl,
    trimmed_efb_wgsl, uniforms, wgsl, writes_frag_depth,
};

/// A text-level check of a generated module: the shape every program has. Full WGSL
/// validation happens where the text is compiled (the browser's WebGPU; the native back ends
/// compile the MSL and SPIR-V emitted from the same key, see `msl_compiles` and
/// `spirv_validates`).
fn validate(source: &str) {
    assert!(source.contains("@fragment"), "{source}");
    assert_eq!(
        source.matches('{').count(),
        source.matches('}').count(),
        "unbalanced braces:\n{source}"
    );
}

fn program(bp: &[u32; 256], numtex: u32) -> String {
    wgsl(&Key::new(&|address| bp[usize::from(address)], numtex))
}

#[test]
fn random_modules() {
    let mut random = Random(0x8a0b_f7da);
    for _ in 0..1000 {
        let bp = std::array::from_fn(|_| random.next());
        validate(&program(&bp, random.next() % 12));
    }
}

#[test]
fn trimmed_modules_read_only_their_vertex_inputs() {
    let mut random = Random(0x51d3_0e27);
    let mut trimmed_any = false;
    for _ in 0..1000 {
        let bp: [u32; 256] = std::array::from_fn(|_| random.next());
        let key = Key::new(&|address| bp[usize::from(address)], random.next() % 12);
        // The validator here has no multisampled-shading capability, as for `random_modules`.
        let text = trimmed_efb_wgsl(&key, EfbOutput::default(), 1, 0, false, false);
        validate(&text);
        let inputs = VertexInputs::of(&key);
        trimmed_any |= inputs != VertexInputs::ALL;
        for index in 0..2 {
            let used = inputs.rasters & (1 << index) != 0;
            assert_eq!(text.contains(&format!("in.raster{index}")), used);
        }
        for index in 0..8 {
            let used = inputs.coords & (1 << index) != 0;
            assert_eq!(text.contains(&format!("in.stq{index}")), used);
        }
        if inputs == VertexInputs::ALL {
            let full = enhanced_efb_wgsl(&key, EfbOutput::default(), 1, 0, false, false);
            assert_eq!(text, full);
        }
    }
    assert!(trimmed_any);
}

#[test]
fn frag_depth_predicate_matches_the_generated_text() {
    let mut random = Random(0x3c6e_f372);
    let (mut with, mut without) = (0, 0);
    for round in 0..400 {
        let mut bp: [u32; 256] = std::array::from_fn(|_| random.next());
        // Half the keys have no z-texture, so the output flags alone decide some of them.
        if round % 2 == 0 {
            bp[0xf5] = 0;
        }
        let key = Key::new(&|address| bp[usize::from(address)], random.next() % 12);
        let bits = random.next();
        let efb = EfbOutput {
            truncate_depth: bits & 1 != 0,
            colour_from_depth: bits & 2 != 0,
            ..EfbOutput::default()
        };
        let writes = writes_frag_depth(&key, efb);
        let text = trimmed_efb_wgsl(&key, efb, 1, 0, false, false);
        assert_eq!(text.contains("frag_depth"), writes, "{key:?} {efb:?}");
        if writes {
            with += 1;
        } else {
            without += 1;
        }
    }
    assert!(with > 0 && without > 0);
}

#[test]
fn feature_modules() {
    let mut bp = [0; 256];
    bp[0] = (1 << 10) | (4 << 16);
    bp[0x28] = (5 << 7) | (7 << 3) | (6 << 19) | (1 << 18) | (3 << 12);
    bp[0x27] = (2 | (6 << 3)) << 18;
    bp[0x26] = (3 | (4 << 4)) << 8;
    bp[0xc0] = 0xabed | (1 << 22);
    bp[0xc1] = (5 << 4) | (3 << 16) | (1 << 20);
    bp[0xc2] = 0x981e | (3 << 16) | (2 << 20);
    bp[0xc3] = (4 << 4) | (3 << 16) | (3 << 20) | (2 << 22);
    bp[0xf6] = (19 << 4) | (12 << 14) | 4;
    bp[0xf7] = 14;
    bp[0xf3] = (1 << 16) | (6 << 19) | (2 << 22);
    for wrap in 0..=7 {
        let kind = wrap % 4;
        bp[0x10] = 3 | ((wrap % 4) << 2) | (3 << 7) | (3 << 9) | (kind << 11);
        bp[0x11] = bp[0x10] | (7 << 4) | (wrap << 13) | ((7 - wrap) << 16) | (1 << 20);
        bp[0xf1] = (wrap << 21) | ((wrap & 1) << 20);
        bp[0xf5] = (wrap % 3) | (1 + wrap % 2) << 2;
        let text = program(&bp, 8);
        validate(&text);
        assert!(text.contains("@builtin(frag_depth)"));
        assert!(text.contains("coord += coord0;"));
        assert!(text.contains("vec2<u32>(3u, 4u)"));
        assert!(text.contains("let bump"));
    }

    bp[0x43] = 1 << 6;
    bp[0xf3] = 0;
    let fail = program(&bp, 0);
    validate(&fail);
    assert!(!fail.contains("frag_depth"));
    assert!(fail.contains("if (true) { discard; }"));
    bp[0xf3] = (7 << 16) | (1 << 22);
    let pass = program(&bp, 0);
    validate(&pass);
    assert!(!pass.contains("discard;"));
}

#[test]
fn key_tracks_generated_text() {
    let mut bp = [0; 256];
    bp[0] = (1 << 10) | (1 << 16);
    bp[0x28] = (1 << 6) | (3 << 3) | 4;
    bp[0xc0] = 0x8abe;
    bp[0xc1] = (2 << 2) | (1 << 0) | (6 << 4);
    bp[0x10] = (1 << 9) | (1 << 4);
    bp[0x27] = (1 << 3) | 2;
    bp[0xf3] = (2 << 16) | (3 << 19);
    bp[0xf1] = 2 << 21;
    bp[0xf5] = 1 << 2;
    let key = |bp: &[u32; 256], count| Key::new(&|address| bp[usize::from(address)], count);
    let base = key(&bp, 8);
    let text = wgsl(&base);
    for (addr, mask, changes) in [
        (0, 1 << 10, true),      // Stage count.
        (0, 1 << 16, true),      // Disables referenced indirect stage.
        (0, 2 << 16, false),     // Enables an unused indirect stage.
        (0xc0, 1, true),         // Colour selector.
        (0xc1, 1 << 4, true),    // Alpha selector.
        (0xc0, 1 << 19, true),   // Clamp.
        (0xc1, 1 << 20, true),   // Shift.
        (0xc4, u32::MAX, false), // Stage past NTEV.
        (0x12, u32::MAX, false), // Indirect command past NTEV.
        (0x28, 1 << 6, true),    // Texture enable.
        (0x28, 1 << 7, true),    // Raster channel.
        (0x28, 1 << 3, true),    // Used coordinate index.
        (0x28, 1, true),         // Used map index.
        (0x28, 7 << 12, false),  // Disabled map.
        (0x28, 7 << 15, false),  // Disabled coordinate.
        (0x10, 1 << 2, true),    // Indirect format.
        (0x10, 1 << 4, true),    // Indirect bias.
        (0x10, 1 << 9, true),    // Indirect matrix selection.
        (0x10, 1 << 13, true),   // Indirect wrap.
        (0x10, 1 << 19, false),  // LB, regular coordinate gradients.
        (0x25, 1, true),         // Used indirect shift.
        (0x25, 1 << 8, false),   // Unused indirect shift.
        (0x27, 1, true),         // Used indirect map.
        (0x27, 1 << 3, true),    // Used indirect coordinate.
        (0x27, 1 << 6, false),   // Unused indirect map.
        (0xf6, 1 << 4, true),    // Used KCSEL.
        (0xf6, 1 << 9, true),    // Used KASEL.
        (0xf6, 1 << 14, false),  // Unused KCSEL.
        (0xf6, 1, false),        // Unused swap table.
        (0xf8, 1, true),         // Used raster swap table.
        (0xfa, 8, true),         // Used texture swap table.
        (0xf3, 1 << 16, true),   // Alpha operator.
        (0xf3, 1 << 22, true),   // Alpha logic.
        (0xf3, 0xffff, false),   // Alpha references.
        (0x06, u32::MAX, false), // Matrix data.
        (0xe0, u32::MAX, false), // Colours and constants.
        (0x30, u32::MAX, false), // Coordinate scale.
        (0xee, u32::MAX, false), // Fog A.
        (0xef, u32::MAX, false), // Fog B magnitude.
        (0xf0, u32::MAX, false), // Fog B shift.
        (0xf2, u32::MAX, false), // Fog colour.
        (0xf1, 0xfffff, false),  // Fog C.
        (0xf1, 1 << 20, true),   // Fog projection.
        (0xf1, 1 << 22, true),   // Fog type.
        (0xf4, u32::MAX, false), // Z offset.
        (0xf5, 1, true),         // Z type.
        (0xf5, 3 << 2, true),    // Z operation.
        (0x43, 1 << 6, true),    // Early Z disables Z texture.
        (0x41, u32::MAX, false), // GPU blending and masks.
    ] {
        let mut changed = bp;
        changed[addr] ^= mask;
        let changed = key(&changed, 8);
        assert_eq!(changed != base, changes, "BP {addr:#x} mask {mask:#x}");
        assert_eq!(
            wgsl(&changed) != text,
            changes,
            "BP {addr:#x} mask {mask:#x}"
        );
    }
    assert_eq!(key(&bp, 4), base);
    assert_eq!(wgsl(&key(&bp, 4)), text);
    assert_ne!(key(&bp, 3), base);
    assert_ne!(wgsl(&key(&bp, 3)), text);

    // The same resolved table and constant alpha outcome generate the same text.
    let mut equivalent = bp;
    equivalent[0xc1] ^= 3 << 2;
    assert_eq!(key(&equivalent, 8), base);
    equivalent[0xf3] = 7 << 16 | 7 << 19;
    bp[0xf3] = 7 << 19 | 1 << 22;
    assert_eq!(key(&equivalent, 8), key(&bp, 8));
}

#[test]
fn indirect_key_tracks_previous_coordinate_and_bump_mask() {
    let mut bp = [0; 256];
    bp[0] = (1 << 10) | (1 << 16);
    bp[0x28] = (5 << 7) | (1 << 18);
    bp[0xc0] = 0xfffa;
    bp[0x10] = 1 << 7;
    let pair = |bp: &[u32; 256]| {
        let key = Key::new(&|address| bp[usize::from(address)], 8);
        let text = wgsl(&key);
        (key, text)
    };
    let same = pair(&bp);
    bp[0x10] |= 3 << 2;
    assert_eq!(pair(&bp), same);
    bp[0x10] ^= 1 << 2;
    let different = pair(&bp);
    assert_ne!(different.0, same.0);
    assert_ne!(different.1, same.1);
    bp[0x11] = 1 << 20;
    let previous = pair(&bp);
    assert_ne!(previous.0, different.0);
    assert_ne!(previous.1, different.1);
    assert!(previous.1.contains("coord += coord0;"));
    bp[0x28] |= 3 << 3;
    let different_source = pair(&bp);
    assert_ne!(different_source.0, previous.0);
    assert_ne!(different_source.1, previous.1);
}

#[test]
fn uniform_bytes_and_wgsl_layout() {
    let colours = [
        [-1, 2, -3, 4],
        [5, -6, 7, -8],
        [9, 10, 11, -12],
        [-13, 14, 15, -16],
    ];
    let constants = [
        [17, 18, 19, 20],
        [21, 22, 23, 24],
        [25, 26, 27, 28],
        [29, 30, 31, 255],
    ];
    let sizes = [
        [0, 0],
        [2, 4],
        [4, 8],
        [8, 16],
        [16, 32],
        [32, 64],
        [64, 128],
        [128, 256],
    ];
    let bp = |address| match address {
        0x06 => 0x400ffe,
        0x07 => 0x803003,
        0x08 => 0xc04ffc,
        0x09 => 0x0083ff,
        0x0a => 0x00fc00,
        0x0b => 0x000006,
        0x0c => 0xc04807,
        0x0d => 0xc05809,
        0x0e => 0xc0680b,
        0x30..=0x3f => 0x10000 | (u32::from(address) - 0x30),
        0xee => 0x0003f900,
        0xef => 0xff123456,
        0xf0 => 0xe9,
        0xf1 => 0x005bf000,
        0xf2 => 0xff789abc,
        0xf3 => 0xabcd2468,
        0xf4 => 0xffc0ffee,
        _ => 0,
    };
    let mut actual = [0xff; UNIFORM_SIZE];
    uniforms(&bp, colours, constants, sizes, 2.5, &mut actual);
    let signed = [
        [-1, 2, -3, 4],
        [5, -6, 7, -8],
        [9, 10, 11, -12],
        [-13, 14, 15, -16],
        [17, 18, 19, 20],
        [21, 22, 23, 24],
        [25, 26, 27, 28],
        [29, 30, 31, 255],
        [-2, 3, -4, 40],
        [1, 6, 9, 0],
        [1023, -1024, 6, -17],
        [16, 31, 0, 0],
        [7, 9, 11, 46],
        [9, 11, 13, 0],
    ];
    let floats: [[f32; 4]; 16] = [
        [1., 2., 0., 0.],
        [3., 4., 0., 0.],
        [5., 6., 0., 0.],
        [7., 8., 0., 0.],
        [9., 10., 0., 0.],
        [11., 12., 0., 0.],
        [13., 14., 0., 0.],
        [15., 16., 0., 0.],
        [1., 1., 1., 1.],
        [2., 4., 0.5, 0.25],
        [4., 8., 0.25, 0.125],
        [8., 16., 0.125, 0.0625],
        [16., 32., 0.0625, 0.03125],
        [32., 64., 0.03125, 0.015625],
        [64., 128., 0.015625, 0.0078125],
        [128., 256., 0.0078125, 0.00390625],
    ];
    let tail: [[u32; 4]; 5] = [
        [0x68, 0x24, 0, 0],
        [0x3f900000, 0xbf000000, 0x40200000, 0],
        [0x123456, 9, 0, 0],
        [0x78, 0x9a, 0xbc, 0],
        [0xc0ffee, 0, 0, 0],
    ];
    let expected: Vec<_> = signed
        .map(|v| v.map(|n| n as u32))
        .into_iter()
        .chain(floats.map(|v| v.map(f32::to_bits)))
        .chain(tail)
        .flatten()
        .flat_map(u32::to_le_bytes)
        .collect();
    assert_eq!(UNIFORM_SIZE, 560);
    assert_eq!(&actual[..], expected);

    validate(&wgsl(&Key::new(&bp, 0)));
}

#[test]
fn two_stage_example() {
    let mut bp = [0; 256];
    bp[0] = 1 << 10;
    bp[0xc0] = 0xfffa | (1 << 19);
    bp[0xc1] = (7 << 13) | (7 << 10) | (7 << 7) | (5 << 4) | (1 << 19);
    bp[0xc2] = 0x0cef | (1 << 19);
    bp[0xc3] = (7 << 13) | (7 << 10) | (7 << 7) | (1 << 19);
    bp[0xf6] = 4 | (4 << 14);
    bp[0xf7] = 14;
    bp[0xf3] = 7 << 16 | 7 << 19;
    let text = program(&bp, 0);
    validate(&text);
    println!("{text}");
}

#[test]
fn general_modules() {
    for multisampled in [false, true] {
        let text = alchemii_shader::general_wgsl(multisampled);
        validate(&text);
        assert!(text.contains("struct Uniforms"), "{text}");
    }
}

#[test]
fn native_feature_guards() {
    let key = Key::new(&|_address| 0, 0);
    let options = ModuleOptions {
        efb: EfbOutput::default(),
        anisotropy: 1,
        anisotropic_maps: 0,
        multisampled: false,
        replacements: false,
        inputs: VertexInputs::ALL,
    };
    let dual = NativeFeatures {
        dual_source: true,
        ..NativeFeatures::default()
    };
    assert!(
        std::panic::catch_unwind(|| alchemii_shader::wgsl_with_features(&key, options, dual))
            .is_err()
    );
    let early = NativeFeatures {
        early_tests: true,
        ..NativeFeatures::default()
    };
    assert!(
        std::panic::catch_unwind(|| alchemii_shader::wgsl_with_features(&key, options, early))
            .is_err()
    );
    assert!(
        alchemii_shader::msl_with_features(&key, options, early)
            .contains("[[early_fragment_tests]]")
    );
    assert!(!alchemii_shader::spirv_with_features(&key, options, early).is_empty());
    let depth_options = ModuleOptions {
        efb: EfbOutput {
            truncate_depth: true,
            ..EfbOutput::default()
        },
        ..options
    };
    assert!(
        std::panic::catch_unwind(|| alchemii_shader::msl_with_features(&key, depth_options, early))
            .is_err()
    );
    assert!(
        std::panic::catch_unwind(|| alchemii_shader::spirv_with_features(
            &key,
            depth_options,
            early
        ))
        .is_err()
    );
}
