// TRX64 GPU presentation — two passes, one fullscreen triangle each.
//
//   1. palette: R8Uint index texture (the VIC's canvas) + 16-entry palette → RGBA8
//      "source" texture at native resolution. This texture is the one input any later
//      effect chain (slang shaders) starts from.
//   2. scale:   source → swapchain, inside the letterboxed viewport the CPU computed.
//      mode 0 = nearest, 1 = sharp-bilinear (crisp pixels, no shimmer at non-integer
//      scales: bilinear only across the one output pixel that straddles a texel edge).

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_fullscreen(@builtin(vertex_index) i: u32) -> VsOut {
    // Covers the viewport with one triangle: (-1,-1) (3,-1) (-1,3).
    let x = f32((i << 1u) & 2u);
    let y = f32(i & 2u);
    var o: VsOut;
    o.pos = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0);
    o.uv = vec2<f32>(x, y);
    return o;
}

// ── pass 1: palette expansion ────────────────────────────────────────────────

struct Palette {
    colours: array<vec4<f32>, 16>,
};

@group(0) @binding(0) var indices: texture_2d<u32>;
@group(0) @binding(1) var<uniform> palette: Palette;

@fragment
fn fs_palette(in: VsOut) -> @location(0) vec4<f32> {
    let p = vec2<i32>(in.pos.xy);
    let idx = textureLoad(indices, p, 0).r & 15u;
    return palette.colours[idx];
}

// ── pass 2: scale to the window ──────────────────────────────────────────────

struct ScaleParams {
    // Source size in texels, and the viewport size in output pixels.
    src_size: vec2<f32>,
    out_size: vec2<f32>,
    mode: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
};

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var samp_nearest: sampler;
@group(0) @binding(2) var samp_linear: sampler;
@group(0) @binding(3) var<uniform> sp: ScaleParams;

@fragment
fn fs_scale(in: VsOut) -> @location(0) vec4<f32> {
    if (sp.mode == 0u) {
        return textureSampleLevel(source, samp_nearest, in.uv, 0.0);
    }
    // Sharp-bilinear (the RetroArch `sharp-bilinear` idea): prescale by the integer part
    // of the scale, then bilinear only inside the last fraction of each texel.
    let texel = in.uv * sp.src_size;
    let scale = max(floor(sp.out_size / sp.src_size), vec2<f32>(1.0));
    let region = 0.5 - 0.5 / scale;
    let centre_dist = fract(texel) - 0.5;
    let f = (centre_dist - clamp(centre_dist, -region, region)) * scale + 0.5;
    let uv = (floor(texel) + f) / sp.src_size;
    return textureSampleLevel(source, samp_linear, uv, 0.0);
}
