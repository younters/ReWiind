//! The shader a back end compiles: WGSL as the renderer has always written it, lane A's MSL
//! modules for a Metal back end, or its SPIR-V modules for a Vulkan back end
//! (`zig/gpu/shader_source.zig`). Utility modules are one per kind; their pipeline constants
//! have the same names in every dialect.

use alchemii_gfx::{Backend, Language, Shader, ShaderCode};
use alchemii_shader::{EfbOutput, Key, Utility, utility_msl, utility_spirv};

/// Whether the back end takes one of the emitted native dialects (MSL or SPIR-V).
pub(crate) fn native<B: Backend>() -> bool {
    B::KIND.language != Language::Wgsl
}

/// The entry points of a utility module.
pub(crate) fn utility_entries<B: Backend>() -> (&'static str, &'static str) {
    if native::<B>() {
        ("vs_main", "fs_main")
    } else {
        ("vertex", "fragment")
    }
}

/// A utility module: `wgsl` on a WGSL back end, else the emitted module of `kind`.
pub(crate) fn utility<B: Backend>(gfx: &B, kind: Utility, wgsl: impl FnOnce() -> String) -> Shader {
    match B::KIND.language {
        Language::Msl => gfx.create_shader(ShaderCode::Text(&utility_msl(kind))),
        Language::Spirv => gfx.create_shader(ShaderCode::SpirV(&utility_spirv(kind))),
        Language::Wgsl => gfx.create_shader(ShaderCode::Text(&wgsl())),
    }
}

/// The general (interpreter) GX module.
pub(crate) fn general<B: Backend>(gfx: &B, multisampled: bool) -> Shader {
    match B::KIND.language {
        Language::Msl => gfx.create_shader(ShaderCode::Text(&alchemii_shader::general_msl(
            multisampled,
        ))),
        Language::Spirv => gfx.create_shader(ShaderCode::SpirV(&alchemii_shader::general_spirv(
            multisampled,
        ))),
        Language::Wgsl => gfx.create_shader(ShaderCode::Text(&alchemii_shader::general_wgsl(
            multisampled,
        ))),
    }
}

/// A specialised GX module: the trimmed EFB variant of `key`.
pub(crate) fn trimmed<B: Backend>(
    gfx: &B,
    key: &Key,
    output: EfbOutput,
    anisotropy: (u8, u8),
    multisampled: bool,
    replacements: bool,
) -> Shader {
    let (level, maps) = anisotropy;
    match B::KIND.language {
        Language::Msl => gfx.create_shader(ShaderCode::Text(&alchemii_shader::trimmed_efb_msl(
            key,
            output,
            level,
            maps,
            multisampled,
            replacements,
        ))),
        Language::Spirv => {
            gfx.create_shader(ShaderCode::SpirV(&alchemii_shader::trimmed_efb_spirv(
                key,
                output,
                level,
                maps,
                multisampled,
                replacements,
            )))
        }
        Language::Wgsl => gfx.create_shader(ShaderCode::Text(&alchemii_shader::trimmed_efb_wgsl(
            key,
            output,
            level,
            maps,
            multisampled,
            replacements,
        ))),
    }
}
