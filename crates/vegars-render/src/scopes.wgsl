// Video scopes: the pixels of a picture are counted once, then each scope is
// drawn from the counts. The sizes match `scopes.rs`.

const LEVELS: u32 = 256u;
const WAVEFORM_COLUMNS: u32 = 512u;
const PARADE_COLUMNS: u32 = 256u;
const PARADE: u32 = WAVEFORM_COLUMNS * LEVELS;
const VECTORSCOPE: u32 = PARADE + 3u * PARADE_COLUMNS * LEVELS;
const HISTOGRAM: u32 = VECTORSCOPE + LEVELS * LEVELS;
const HIGHEST: u32 = HISTOGRAM + 3u * LEVELS;

@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var<storage, read_write> counts: array<atomic<u32>>;

fn level(value: f32) -> u32 {
    return u32(clamp(value, 0.0, 1.0) * 255.0 + 0.5);
}

@compute @workgroup_size(8, 8)
fn count(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(picture);
    if (id.x >= size.x || id.y >= size.y) {
        return;
    }
    let rgb = textureLoad(picture, vec2<i32>(id.xy), 0).rgb;
    let luma = dot(rgb, vec3<f32>(0.2126, 0.7152, 0.0722));
    atomicAdd(&counts[id.x * WAVEFORM_COLUMNS / size.x * LEVELS + level(luma)], 1u);
    let column = id.x * PARADE_COLUMNS / size.x;
    for (var channel = 0u; channel < 3u; channel = channel + 1u) {
        let value = level(rgb[channel]);
        atomicAdd(&counts[PARADE + (channel * PARADE_COLUMNS + column) * LEVELS + value], 1u);
        atomicAdd(&counts[HISTOGRAM + channel * LEVELS + value], 1u);
    }
    let cb = level((rgb.b - luma) / 1.8556 + 0.5);
    let cr = level((rgb.r - luma) / 1.5748 + 0.5);
    atomicAdd(&counts[VECTORSCOPE + cr * LEVELS + cb], 1u);
}

// The highest bar of the histogram. Black and white, where everything out of
// range ends up, would hide the rest.
@compute @workgroup_size(1)
fn measure() {
    var highest = 1u;
    for (var channel = 0u; channel < 3u; channel = channel + 1u) {
        for (var value = 1u; value < LEVELS - 1u; value = value + 1u) {
            highest = max(highest, atomicLoad(&counts[HISTOGRAM + channel * LEVELS + value]));
        }
    }
    atomicStore(&counts[HIGHEST], highest);
}

struct Scope {
    // 0 waveform, 1 parade, 2 vectorscope, 3 histogram.
    kind: u32,
    pixels: f32,
};

@group(0) @binding(0) var<uniform> scope: Scope;
@group(0) @binding(1) var<storage, read> counted: array<u32>;

struct VertexOutput {
    @builtin(position) position: vec4<f32>,
    // From the bottom left corner to the top right one.
    @location(0) at: vec2<f32>,
};

@vertex
fn vs_scope(@builtin(vertex_index) index: u32) -> VertexOutput {
    let corner = vec2<f32>(f32(index & 1u) * 2.0, f32(index >> 1u) * 2.0);
    var out: VertexOutput;
    out.position = vec4<f32>(corner * 2.0 - 1.0, 0.0, 1.0);
    out.at = corner;
    return out;
}

// How bright `count` pixels are, out of about `expected` in a column.
fn glow(count: u32, expected: f32) -> f32 {
    return 1.0 - exp(-60.0 * f32(count) / max(expected, 1.0));
}

// The channels of a colour are never written one by one through an index: the
// shader compiler of Direct3D 12 stops on it.
@fragment
fn fs_scope(in: VertexOutput) -> @location(0) vec4<f32> {
    let at = clamp(in.at, vec2<f32>(0.0), vec2<f32>(0.99999));
    let row = u32(at.y * f32(LEVELS));
    var color = vec3<f32>(0.0);
    switch scope.kind {
        case 0u: {
            let column = u32(at.x * f32(WAVEFORM_COLUMNS));
            let light = glow(counted[column * LEVELS + row], scope.pixels / f32(WAVEFORM_COLUMNS));
            color = vec3<f32>(0.75, 1.0, 0.8) * light;
        }
        case 1u: {
            let column = u32(at.x * f32(3u * PARADE_COLUMNS));
            let light = glow(counted[PARADE + column * LEVELS + row], scope.pixels / f32(PARADE_COLUMNS));
            let channel = column / PARADE_COLUMNS;
            let own = vec3<bool>(channel == 0u, channel == 1u, channel == 2u);
            color = select(vec3<f32>(0.25), vec3<f32>(1.0), own) * light;
        }
        case 2u: {
            let column = u32(at.x * f32(LEVELS));
            let light = 1.0 - exp(-4000.0 * f32(counted[VECTORSCOPE + row * LEVELS + column]) / scope.pixels);
            let cb = at.x - 0.5;
            let cr = at.y - 0.5;
            let r = 0.55 + 1.5748 * cr;
            let b = 0.55 + 1.8556 * cb;
            let g = (0.55 - 0.2126 * r - 0.0722 * b) / 0.7152;
            color = clamp(vec3<f32>(r, g, b), vec3<f32>(0.1), vec3<f32>(1.0)) * light;
        }
        default: {
            let column = u32(at.x * f32(LEVELS));
            let heights = vec3<f32>(
                f32(counted[HISTOGRAM + column]),
                f32(counted[HISTOGRAM + LEVELS + column]),
                f32(counted[HISTOGRAM + 2u * LEVELS + column]),
            ) / f32(counted[HIGHEST]);
            color = select(vec3<f32>(0.0), vec3<f32>(0.8), vec3<f32>(at.y) < heights);
        }
    }
    return vec4<f32>(color, 1.0);
}
