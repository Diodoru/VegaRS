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
    // Second row of the transform. row1.w is the number of quarter turns
    // clockwise the textures need.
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
    // For a transition: kind, progress, direction x, direction y.
    misc: vec4<f32>,
    // blur sigma in steps, track level, blend mode, unused.
    extra: vec4<f32>,
    // Lift, one over gamma and gain, for red, green and blue. gain.w is how
    // much of the LUT applies.
    lift: vec4<f32>,
    gamma: vec4<f32>,
    gain: vec4<f32>,
    // Chroma key: chroma of the colour, tolerance, softness.
    key: vec4<f32>,
    // Whether there is a chroma key, its spill removal, steps of the LUT (0
    // without one), aspect ratio of the picture the mask is on.
    key_more: vec4<f32>,
    // Mask: centre, half size in units of the height of the picture.
    mask: vec4<f32>,
    // Shape (0 none, 1 ellipse, 2 rectangle), feather, rotation in radians,
    // whether it is inverted.
    mask_more: vec4<f32>,
};

@group(0) @binding(0) var<uniform> params: Params;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var tex0: texture_2d<f32>;
@group(0) @binding(3) var tex1: texture_2d<f32>;
@group(0) @binding(4) var tex2: texture_2d<f32>;
@group(0) @binding(5) var lut: texture_3d<f32>;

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

// Exposure, white balance, wheels, contrast, saturation: same order as
// VideoFx::grade.
fn grade(rgb: vec3<f32>) -> vec3<f32> {
    let balance = vec3<f32>(
        1.0 + 0.3 * params.grade.w,
        1.0 - 0.3 * params.misc.x,
        1.0 - 0.3 * params.grade.w,
    );
    let balanced = rgb * params.grade.x * balance;
    let lifted = (balanced + params.lift.rgb * (vec3<f32>(1.0) - balanced)) * params.gain.rgb;
    let wheeled = pow(max(lifted, vec3<f32>(0.0)), params.gamma.rgb);
    let contrasted = (wheeled - vec3<f32>(0.5)) * (1.0 + params.grade.y) + vec3<f32>(0.5);
    let luma = dot(contrasted, vec3<f32>(0.2126, 0.7152, 0.0722));
    let saturated = vec3<f32>(luma) + (contrasted - vec3<f32>(luma)) * params.grade.z;
    let graded = clamp(saturated, vec3<f32>(0.0), vec3<f32>(1.0));
    let steps = params.key_more.z;
    if (steps < 1.5) {
        return graded;
    }
    // The first and last steps are at the centre of their texels.
    let looked_up = textureSampleLevel(lut, samp, (graded * (steps - 1.0) + 0.5) / steps, 0.0).rgb;
    return mix(graded, looked_up, params.gain.w);
}

// The colour without the light of the background, and its opacity: same maths
// as ChromaKey::apply.
fn chroma_key(rgb: vec3<f32>) -> vec4<f32> {
    let luma = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    let chroma = vec2<f32>((rgb.b - luma) / 1.8556, (rgb.r - luma) / 1.5748);
    let distance = length(chroma - params.key.xy);
    let alpha = smoothstep(params.key.z, params.key.z + max(params.key.w, 0.001), distance);
    let strength = length(params.key.xy);
    if (strength < 0.001) {
        return vec4<f32>(rgb, alpha);
    }
    let unit = params.key.xy / strength;
    let along = dot(chroma, unit);
    let across = abs(chroma.x * unit.y - chroma.y * unit.x);
    let kept = chroma - unit * max(along - across, 0.0) * params.key_more.y;
    let r = luma + 1.5748 * kept.y;
    let b = luma + 1.8556 * kept.x;
    let g = (luma - 0.2126 * r - 0.0722 * b) / 0.7152;
    return vec4<f32>(clamp(vec3<f32>(r, g, b), vec3<f32>(0.0), vec3<f32>(1.0)), alpha);
}

// How much of the picture shows: same maths as Mask::coverage. A hard edge is
// smoothed over a pixel.
fn mask_coverage(uv: vec2<f32>) -> f32 {
    let from_centre = (uv - params.mask.xy) * vec2<f32>(params.key_more.w, 1.0);
    let s = sin(params.mask_more.z);
    let c = cos(params.mask_more.z);
    let p = vec2<f32>(from_centre.x * c + from_centre.y * s, from_centre.y * c - from_centre.x * s);
    let half = max(params.mask.zw, vec2<f32>(0.0001));
    var distance = (length(p / half) - 1.0) * min(half.x, half.y);
    if (params.mask_more.x > 1.5) {
        let beyond = abs(p) - half;
        distance = max(beyond.x, beyond.y);
    }
    let soft = max(params.mask_more.y, max(fwidth(distance), 0.0001)) * 0.5;
    let inside = 1.0 - smoothstep(-soft, soft, distance);
    let shown = mix(inside, 1.0 - inside, params.mask_more.w);
    return select(shown, 1.0, params.mask_more.x < 0.5);
}

// Where in the textures is a point of the picture as it is shown: same maths
// as vegars_core::turned_uv.
fn turned(uv: vec2<f32>) -> vec2<f32> {
    let turns = params.row1.w;
    if (turns < 0.5) {
        return uv;
    } else if (turns < 1.5) {
        return vec2<f32>(uv.y, 1.0 - uv.x);
    } else if (turns < 2.5) {
        return vec2<f32>(1.0, 1.0) - uv;
    }
    return vec2<f32>(1.0 - uv.y, uv.x);
}

// The RGBA picture at a point, between its four closest texels. Each counts as
// much as it is opaque: the colour of what is transparent, black most of the
// time, would show as a line around the shapes. The result is premultiplied.
fn picture_at(at: vec2<f32>) -> vec4<f32> {
    // Between opaque texels, as in photos, the sampler gives the same in one read
    // instead of four: large photos take many.
    let mixed = textureSampleLevel(tex0, samp, at, 0.0);
    if (mixed.a > 0.9999) {
        return mixed;
    }
    let last = vec2<i32>(textureDimensions(tex0)) - 1;
    let position = at * vec2<f32>(last + 1) - 0.5;
    let first = floor(position);
    let part = position - first;
    var sum = vec4<f32>(0.0);
    for (var i = 0; i < 4; i = i + 1) {
        let next = vec2<i32>(i % 2, i / 2);
        let texel = textureLoad(tex0, clamp(vec2<i32>(first) + next, vec2<i32>(0), last), 0);
        let weights = mix(vec2<f32>(1.0) - part, part, vec2<f32>(next));
        sum = sum + vec4<f32>(texel.rgb * texel.a, texel.a) * weights.x * weights.y;
    }
    return sum;
}

// Content of a layer: solid colour, RGBA picture or YUV frame, keyed, masked
// and graded.
@fragment
fn fs_content(in: VertexOutput) -> @location(0) vec4<f32> {
    let at = turned(in.uv);
    let mode = params.row0.w;
    let is_rgba = mode > 0.5 && mode < 1.5;
    // A sample takes in two texels in each direction. A picture reduced more
    // than that needs several of them, spread over the pixel, for its thin
    // details not to come and go as they move.
    let along_x = dpdx(at);
    let along_y = dpdy(at);
    let size = vec2<f32>(textureDimensions(tex0));
    let texels = vec2<f32>(length(along_x * size), length(along_y * size));
    let count = clamp(vec2<i32>(ceil(texels * 0.5 - 0.01)), vec2<i32>(1), vec2<i32>(16));
    var s0 = vec4<f32>(0.0);
    var s1 = vec4<f32>(0.0);
    var s2 = vec4<f32>(0.0);
    for (var y = 0; y < count.y; y = y + 1) {
        for (var x = 0; x < count.x; x = x + 1) {
            let part = (vec2<f32>(f32(x), f32(y)) + 0.5) / vec2<f32>(count) - 0.5;
            let place = at + along_x * part.x + along_y * part.y;
            if (is_rgba) {
                s0 = s0 + picture_at(place);
            } else {
                s0 = s0 + textureSampleLevel(tex0, samp, place, 0.0);
                s1 = s1 + textureSampleLevel(tex1, samp, place, 0.0);
                s2 = s2 + textureSampleLevel(tex2, samp, place, 0.0);
            }
        }
    }
    let samples = f32(count.x * count.y);
    s0 = s0 / samples;
    s1 = s1 / samples;
    s2 = s2 / samples;
    var rgba = params.color;
    if (is_rgba) {
        rgba = vec4<f32>(s0.rgb / max(s0.a, 0.0001), s0.a);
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
    let shown = mask_coverage(in.uv);
    if (params.key_more.x > 0.5) {
        let keyed = chroma_key(rgba.rgb);
        rgba = vec4<f32>(keyed.rgb, rgba.a * keyed.a);
    }
    let alpha = rgba.a * shown;
    return vec4<f32>(grade(rgba.rgb) * alpha, alpha);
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

// Position in the picture seen as a line of tiles along `direction`: the tile,
// and the place in it. Odd tiles are mirrored, so that they join up.
fn tiled(uv: vec2<f32>, direction: vec2<f32>, travel: f32) -> vec3<f32> {
    let centred = uv - vec2<f32>(0.5);
    let along = dot(centred, direction);
    let position = along + 0.5 - travel;
    let tile = floor(position);
    var local = position - tile;
    if (abs(tile % 2.0) > 0.5) {
        local = 1.0 - local;
    }
    return vec3<f32>(centred + direction * (local - 0.5 - along) + vec2<f32>(0.5), tile);
}

// What is outside of the picture is transparent.
fn inside(uv: vec2<f32>) -> f32 {
    return select(0.0, 1.0, all(uv >= vec2<f32>(0.0)) && all(uv <= vec2<f32>(1.0)));
}

fn outgoing(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(tex0, samp, uv, 0.0) * inside(uv);
}

fn incoming(uv: vec2<f32>) -> vec4<f32> {
    return textureSampleLevel(tex1, samp, uv, 0.0) * inside(uv);
}

// Zoom around the centre, the picture being mirrored beyond its edges.
fn zoomed(uv: vec2<f32>, scale: f32) -> vec2<f32> {
    let position = (uv - vec2<f32>(0.5)) / scale + vec2<f32>(0.5);
    return vec2<f32>(1.0) - abs(vec2<f32>(1.0) - abs(position));
}

// From the outgoing side of a transition (tex0) to the incoming one (tex1).
// params.misc: kind, progress, direction. At both ends of the progress, the
// result is exactly one of the sides.
@fragment
fn fs_transition(in: VertexOutput) -> @location(0) vec4<f32> {
    let kind = i32(params.misc.x + 0.5);
    let p = clamp(params.misc.y, 0.0, 1.0);
    let direction = params.misc.zw;
    let uv = in.uv;
    // Which side is shown by the transitions that hide the cut, and how
    // much it is hidden.
    let half_way = 1.0 - abs(2.0 * p - 1.0);
    var cut = outgoing(uv);
    if (p >= 0.5) {
        cut = incoming(uv);
    }
    switch kind {
        case 0, 1: {
            // Through black or white, where there is a picture.
            let light = f32(kind);
            return vec4<f32>(mix(cut.rgb, vec3<f32>(light * cut.a), half_way), cut.a);
        }
        case 2: {
            // Wipe, with an edge slightly soft.
            let softness = 0.02;
            let edge = p * (1.0 + softness);
            let position = dot(uv - vec2<f32>(0.5), direction) + 0.5;
            let revealed = 1.0 - smoothstep(edge - softness, edge, position);
            return mix(outgoing(uv), incoming(uv), revealed);
        }
        case 3: {
            return outgoing(uv - direction * p) + incoming(uv + direction * (1.0 - p));
        }
        case 4: {
            // The new frame covers the old one whole, even where it is empty:
            // what would show through it would go at once at the end.
            let place = uv + direction * (1.0 - p);
            return incoming(place) + outgoing(uv) * (1.0 - inside(place));
        }
        case 5: {
            let old = textureSampleLevel(tex0, samp, zoomed(uv, 1.0 + 2.0 * p), 0.0);
            let new_one = textureSampleLevel(tex1, samp, zoomed(uv, 0.4 + 0.6 * p), 0.0);
            return mix(old, new_one, smoothstep(0.3, 0.7, p));
        }
        case 6: {
            let light = half_way * half_way;
            return vec4<f32>(min(cut.rgb + vec3<f32>(light * 1.5 * cut.a), vec3<f32>(cut.a)), cut.a);
        }
        default: {
            // Whip pan: two pictures further, blurred along the way.
            let travel = 2.0 * smoothstep(0.0, 1.0, p);
            let blur = 0.35 * sin(3.14159265 * p);
            var sum = vec4<f32>(0.0);
            for (var i = 0; i < 32; i = i + 1) {
                let at = tiled(uv, direction, travel + blur * (f32(i) / 31.0 - 0.5));
                let old = textureSampleLevel(tex0, samp, at.xy, 0.0);
                let new_one = textureSampleLevel(tex1, samp, at.xy, 0.0);
                sum = sum + select(old, new_one, at.z < -0.5);
            }
            return sum / 32.0;
        }
    }
}

// One channel of a blend mode: `b` below, `s` above. The reference is
// `vegars_core::BlendMode::blend`.
fn blend_channel(mode: i32, b: f32, s: f32) -> f32 {
    switch mode {
        case 1: { return min(b + s, 1.0); }
        case 2: { return b + s - b * s; }
        case 3: { return b * s; }
        case 4: { return select(1.0 - 2.0 * (1.0 - b) * (1.0 - s), 2.0 * b * s, b <= 0.5); }
        case 5: { return abs(b - s); }
        default: { return s; }
    }
}

// A track (tex1) laid over the tracks below (tex0) with a blend mode. The
// modes only apply where there is something below.
@fragment
fn fs_blend(in: VertexOutput) -> @location(0) vec4<f32> {
    let below = textureSample(tex0, samp, in.uv);
    let track = textureSample(tex1, samp, in.uv);
    let coverage = min(track.a, 1.0) * params.extra.y;
    let s = clamp(track.rgb / max(track.a, 0.0001), vec3<f32>(0.0), vec3<f32>(1.0));
    let b = clamp(below.rgb / max(below.a, 0.0001), vec3<f32>(0.0), vec3<f32>(1.0));
    let mode = i32(params.extra.z + 0.5);
    let blended = vec3<f32>(
        blend_channel(mode, b.r, s.r),
        blend_channel(mode, b.g, s.g),
        blend_channel(mode, b.b, s.b),
    );
    let rgb = s * coverage * (1.0 - below.a) + below.rgb * (1.0 - coverage) + blended * coverage * below.a;
    return vec4<f32>(rgb, coverage + below.a * (1.0 - coverage));
}

// An adjustment event: grade what is below, seen over black. That black is part
// of the result: a clip that fades out stays dark under the blend modes above.
@fragment
fn fs_adjust(in: VertexOutput) -> @location(0) vec4<f32> {
    let below = textureSample(tex0, samp, in.uv).rgb;
    return vec4<f32>(mix(below, grade(below), params.misc.y), 1.0);
}

// An adjustment event with a mask: from what is below (tex0) to the same
// graded and blurred (tex1).
@fragment
fn fs_masked(in: VertexOutput) -> @location(0) vec4<f32> {
    let below = textureSample(tex0, samp, in.uv).rgb;
    let adjusted = textureSample(tex1, samp, in.uv).rgb;
    return vec4<f32>(mix(below, adjusted, params.misc.y * mask_coverage(in.uv)), 1.0);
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
