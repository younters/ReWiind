//! Spec 04d. The decoded key is shared with the specialised emitter. In particular,
//! a missing indirect sample is zero *before* bias, and a disabled map is white.
use crate::{EfbOutput, Key, UNIFORM_SIZE, key::AlphaTest};

/// Two control vectors and one instruction per possible stage, after the usual uniforms.
pub const GENERAL_SIZE: usize = UNIFORM_SIZE + (2 + 16) * 16;

/// Append the interpreter program. The base uniforms, including LOD bias and alpha, are unchanged.
pub fn general_program(key: &Key, output: EfbOutput, out: &mut [u8; GENERAL_SIZE]) {
    let mut words = out[UNIFORM_SIZE..].as_chunks_mut::<4>().0.iter_mut();
    let mut write = |value: u32| *words.next().expect("bounded GX program") = value.to_le_bytes();
    let bits = |v: u8, shift: u32| u32::from(v) << shift;
    write(key.stages.len() as u32 | bits(key.lod_free_maps, 8));
    write(match key.alpha {
        AlphaTest::Pass => 63,
        AlphaTest::Fail => 0,
        AlphaTest::Compare(a, b, op) => bits(a, 0) | bits(b, 3) | bits(op, 6),
    });
    write(
        key.fog
            .map_or(0, |(kind, ortho)| bits(kind, 0) | bits(ortho.into(), 3))
            | key
                .z_texture
                .map_or(0, |(kind, op)| bits(kind, 4) | bits(op, 6)),
    );
    write(
        output.format.map_or(0, |f| u32::from(f) + 1)
            | bits(output.constant_alpha.into(), 4)
            | bits(output.truncate_depth.into(), 5)
            | bits(output.colour_from_depth.into(), 6)
            | bits(output.invert_source.into(), 7)
            | output.logic_constant.map_or(0, |v| 256 | bits(v, 9)),
    );
    for sample in key.indirect {
        write(sample.map_or(0, |s| {
            1 | bits(s.map, 1)
                | bits(s.coord.unwrap_or(8), 4)
                | bits(s.shifts[0], 8)
                | bits(s.shifts[1], 12)
        }));
    }
    for stage in &key.stages {
        let (channel, swap) = stage.raster.unwrap_or((7, 0));
        write(stage.colour | bits(stage.texture_swap.unwrap_or(0xe4), 24));
        write(stage.alpha | bits(swap, 24));
        // Coordinate source (8 = zero), wrap, feedback and optional indirect matrix.
        write(stage.coord.as_ref().map_or(8, |c| {
            bits(c.source.unwrap_or(8), 0)
                | bits(c.wrap[0], 4)
                | bits(c.wrap[1], 7)
                | bits(c.add_previous.into(), 10)
                | c.offset.as_ref().map_or(0, |d| {
                    bits(d.matrix + 1, 11)
                        | bits(d.kind, 13)
                        | bits(d.sample.unwrap_or(4), 15)
                        | bits(d.format, 18)
                        | bits(d.bias, 20)
                })
        }));
        write(
            bits(stage.texture.unwrap_or(8), 0)
                | bits(channel, 4)
                | bits(stage.konst_colour.unwrap_or(8), 7)
                | bits(stage.konst_alpha.unwrap_or(8), 12)
                | stage.bump.map_or(0, |(slot, mask, component)| {
                    bits(slot, 17) | bits(component, 19) | bits(mask, 21)
                }),
        );
    }
    for rest in words {
        *rest = [0; 4];
    }
}
