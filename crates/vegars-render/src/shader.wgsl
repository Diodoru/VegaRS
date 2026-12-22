// VegaRS compositor shaders. One module, one entry point per pass.
//
// Colour maths mirror the CPU references: `vegars_media::color::yuv_to_rgb`
// for the conversion and `vegars_core::VideoFx::grade` for the grading.
// Intermediate targets hold premultiplied alpha.

struct Params {
    // Layer transform, picture space to frame space (both -1..1, Y down):
    // x' = row0.x * x + row0.y * y + row0.z. row0.w is the content mode:
    // 0 solid colour, 1 RGBA texture, 2 planar YUV 4:2:0, 3 NV12.
    row0: vec4<f32>,
    // Second row of the transform. row1.w is unused.
    row1: vec4<f32>,
    // Solid colour, straight alpha.
    color: vec4<f32>,
    // YUV matrix: r_from_v, g_from_u, g_from_v, b_from_u.
    yuv: vec4<f32>,
    // y_scale, y_offset, c_scale, unused.
    range: vec4<f32>,
    // exposure gain, contrast, saturation, temperature.
    grade: vec4<f32>,
    // tint, amount (gain of an added layer, strength of an adjustment), blur step x, blur step y.
    misc: vec4<f32>,
    // blur sigma in steps, track level, unused, unused.
    extra: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var tex0: texture_2d<f32>;
@group(0) @binding(3) var tex1: texture_2d<f32>;
@group(0) @binding(4) var tex2: texture_2d<f32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

// Two triangles covering -1..1, Y down: (-1, -1) is the top left corner.
fn corner(index: u32) -> vec2<f32> {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(-1.0, 1.0),
        vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
    );
    return corners[index];
}

// A layer: the picture quad placed in the frame by the pan/crop transform.
@vertex
fn vs_layer(@builtin(vertex_index) index: u32) -> VertexOutput {
    let p = corner(index);
    let x = params.row0.x * p.x + params.row0.y * p.y + params.row0.z;
    let y = params.row1.x * p.x + params.row1.y * p.y + params.row1.z;
    var out: VertexOutput;
    out.position = vec4<f32>(x, -y, 0.0, 1.0);
    out.uv = p * 0.5 + vec2<f32>(0.5, 0.5);
    return out;
}

// The whole target.
@vertex
fn vs_full(@builtin(vertex_index) index: u32) -> VertexOutput {
    let p = corner(index);
    var out: VertexOutput;
    out.position = vec4<f32>(p.x, -p.y, 0.0, 1.0);
    out.uv = p * 0.5 + vec2<f32>(0.5, 0.5);
    return out;
}

// Exposure, white balance, contrast, saturation: same order as VideoFx::grade.
fn grade(rgb: vec3<f32>) -> vec3<f32> {
    let balance = vec3<f32>(
        1.0 + 0.3 * params.grade.w,
        1.0 - 0.3 * params.misc.x,
        1.0 - 0.3 * params.grade.w,
    );
    let contrasted = (rgb * params.grade.x * balance - vec3<f32>(0.5)) * (1.0 + params.grade.y) + vec3<f32>(0.5);
    let luma = dot(contrasted, vec3<f32>(0.2126, 0.7152, 0.0722));
    let saturated = vec3<f32>(luma) + (contrasted - vec3<f32>(luma)) * params.grade.z;
    return clamp(saturated, vec3<f32>(0.0), vec3<f32>(1.0));
}

// Content of a layer: solid colour, RGBA picture or YUV frame, graded.
@fragment
fn fs_content(in: VertexOutput) -> @location(0) vec4<f32> {
    let s0 = textureSample(tex0, samp, in.uv);
    let s1 = textureSample(tex1, samp, in.uv);
    let s2 = textureSample(tex2, samp, in.uv);
    let mode = params.row0.w;
    var rgba = params.color;
    if (mode > 0.5 && mode < 1.5) {
        rgba = s0;
    } else if (mode > 1.5) {
        var cb = s1.r;
        var cr = s2.r;
        if (mode > 2.5) {
            cb = s1.r;
            cr = s1.g;
        }
        let luma = (s0.r - params.range.y) * params.range.x;
        let u = (cb - 128.0 / 255.0) * params.range.z;
        let v = (cr - 128.0 / 255.0) * params.range.z;
        let rgb = vec3<f32>(
            luma + params.yuv.x * v,
            luma + params.yuv.y * u + params.yuv.z * v,
            luma + params.yuv.w * u,
        );
        rgba = vec4<f32>(clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
    }
    return vec4<f32>(grade(rgba.rgb) * rgba.a, rgba.a);
}

// One direction of a separable Gaussian blur.
@fragment
fn fs_blur(in: VertexOutput) -> @location(0) vec4<f32> {
    let sigma = max(params.extra.x, 0.0001);
    var sum = vec4<f32>(0.0);
    var weights = 0.0;
    for (var i = -16; i <= 16; i = i + 1) {
        let offset = f32(i);
        let weight = exp(-0.5 * offset * offset / (sigma * sigma));
        sum = sum + textureSampleLevel(tex0, samp, in.uv + params.misc.zw * offset, 0.0) * weight;
        weights = weights + weight;
    }
    return sum / weights;
}

// A layer added to its track, weighted by its gain (additive blending).
@fragment
fn fs_add(in: VertexOutput) -> @location(0) vec4<f32> {
    return textureSample(tex0, samp, in.uv) * params.misc.y;
}

// A track laid over the tracks below (premultiplied "over" blending).
// Where the gains of a crossfade add up to more than 1, the sum is normalised.
@fragment
fn fs_track(in: VertexOutput) -> @location(0) vec4<f32> {
    let t = textureSample(tex0, samp, in.uv);
    let alpha = min(t.a, 1.0);
    let rgb = t.rgb / max(t.a, 1.0);
    return vec4<f32>(rgb, alpha) * params.extra.y;
}

// An adjustment event: grade what is below, seen over black.
@fragment
fn fs_adjust(in: VertexOutput) -> @location(0) vec4<f32> {
    let below = textureSample(tex0, samp, in.uv).rgb;
    return vec4<f32>(mix(below, grade(below), params.misc.y), 1.0);
}

// The finished composite over black, opaque.
@fragment
fn fs_present(in: VertexOutput) -> @location(0) vec4<f32> {
    return vec4<f32>(textureSample(tex0, samp, in.uv).rgb, 1.0);
}

// The composite converted for the video encoders: BT.709, video range, 4:2:0.
// Same maths as `vegars_media::color::rgba_to_yuv420`. params.yuv holds the
// weights of red, green and blue in the luma.
fn luma_of(rgb: vec3<f32>) -> f32 {
    return dot(rgb, params.yuv.xyz);
}

@fragment
fn fs_luma(in: VertexOutput) -> @location(0) vec4<f32> {
    let rgb = clamp(textureSample(tex0, samp, in.uv).rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>((16.0 + 219.0 * luma_of(rgb)) / 255.0, 0.0, 0.0, 1.0);
}

// Drawn at half size: each texel is sampled where four pixels meet, which
// averages them.
@fragment
fn fs_chroma(in: VertexOutput) -> @location(0) vec4<f32> {
    let rgb = clamp(textureSample(tex0, samp, in.uv).rgb, vec3<f32>(0.0), vec3<f32>(1.0));
    let luma = luma_of(rgb);
    let cb = (rgb.b - luma) / (2.0 * (1.0 - params.yuv.z));
    let cr = (rgb.r - luma) / (2.0 * (1.0 - params.yuv.x));
    return vec4<f32>((128.0 + 224.0 * cb) / 255.0, (128.0 + 224.0 * cr) / 255.0, 0.0, 1.0);
}
