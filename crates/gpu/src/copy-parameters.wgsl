struct CopyParameters {
    rect: vec4<u32>,
    geometry: vec4<u32>,
    weights: vec4<u32>,
    formats: vec4<u32>,
}

override dynamic_copy: bool = false;
override wide_copy: bool = false;
// The copy's parameters that shape its arithmetic, fixed per pipeline so the compiler folds
// them: the EFB scale, the half-size step, the vertical scale (256 = none), the EFB pixel format,
// the copy's format (16 for a frame copy), the copy control bits 0, 1, 7, 8 (gamma) and 15, and
// whether the vertical filter gives the rows above and below any weight. The uniform block keeps
// carrying them in `geometry` and `formats.xy`, unread. A filter without those rows reads one
// EFB pixel instead of three, and a gamma of 1.0 skips its power, which cannot change a value.
override efb_scale: u32 = 1u;
override copy_step: u32 = 1u;
override frame_scale: u32 = 256u;
override source_format: u32 = 0u;
override copy_format: u32 = 16u;
override copy_control: u32 = 0u;
override copy_filter: bool = true;

@group(0) @binding(1) var depth: texture_depth_2d;
@group(0) @binding(2) var<uniform> p: CopyParameters;
