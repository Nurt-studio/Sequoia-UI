#![forbid(unsafe_code)]

/// Version of the vertex/fragment ABI defined by the WGSL sources in this crate.
///
/// Bump it whenever the vertex inputs, the [`WGSL_PRELUDE`] `ShaderVarying`
/// members, or the uniform block layout change: the sources here and the
/// renderer's bind group layouts must be updated together, and shaders authored
/// against an older ABI would otherwise silently read the wrong inputs.
/// Bumped to 2 when the renderer's user-shader prelude started using this
/// crate's `ShaderVarying` (which carries `rect_size` at `@location(6)`).
pub const ABI_VERSION: u32 = 2;

/// Maximum size of one shader's uniform payload, in bytes.
pub const MAX_UNIFORM_BYTES: usize = 256;

/// Maximum number of texture inputs a shader may declare.
pub const MAX_TEXTURES: usize = 6;

/// WGSL module implementing the renderer's built-in quad, glyph, blit, and
/// gradient pipelines.
///
/// Every render backend compiles this one source so the two backends cannot
/// drift apart in coverage math or colour handling.
pub const WGSL_RENDER: &str = include_str!("../wgsl/render.wgsl");

pub const WGSL_PRELUDE: &str = include_str!("../wgsl/prelude.wgsl");
pub const WGSL_ARRAY_UNIFORMS: &str = include_str!("../wgsl/array_uniforms.wgsl");
pub const WGSL_EPILOGUE: &str = include_str!("../wgsl/epilogue.wgsl");
pub const WGSL_STD: &str = include_str!("../wgsl/std.wgsl");

pub const WGSL_APPLY_MASK: &str = concat!(
    include_str!("../wgsl/prelude.wgsl"),
    r#"
@group(1) @binding(0) var mask: texture_2d<f32>;
@group(1) @binding(1) var mask_sampler: sampler;
@group(2) @binding(0) var layer: texture_2d<f32>;
@group(2) @binding(1) var layer_sampler: sampler;

fn fs_user(frag: ShaderVarying) -> vec4<f32> {
    let m = textureSample(mask, mask_sampler, frag.uv).a;
    let l = textureSample(layer, layer_sampler, frag.uv);
    return vec4<f32>(l.rgb, l.a * m);
}
"#,
    include_str!("../wgsl/epilogue.wgsl"),
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_constants_match_the_engine_contract() {
        // Keep in sync with sequoia-shader's ENGINE limits test.
        assert_eq!(ABI_VERSION, 2);
        assert_eq!(MAX_UNIFORM_BYTES, 256);
        assert_eq!(MAX_TEXTURES, 6);
    }

    #[test]
    fn wgsl_sources_define_the_expected_entry_points() {
        assert!(WGSL_PRELUDE.contains("struct ShaderVarying"));
        assert!(WGSL_PRELUDE.contains("@vertex"));
        assert!(WGSL_PRELUDE.contains("fn vs_main"));
        assert!(WGSL_RENDER.contains("fn vs_quad"));
        assert!(WGSL_RENDER.contains("fn fs_quad"));
        assert!(WGSL_RENDER.contains("fn vs_glyph"));
        assert!(WGSL_EPILOGUE.contains("fn fs_main"));
        assert!(WGSL_APPLY_MASK.contains("fn fs_user"));
        for source in [
            WGSL_RENDER,
            WGSL_PRELUDE,
            WGSL_ARRAY_UNIFORMS,
            WGSL_EPILOGUE,
            WGSL_STD,
            WGSL_APPLY_MASK,
        ] {
            assert!(!source.trim().is_empty());
        }
    }
}
