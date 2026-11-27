// Batched vector fill. One draw over every polygon / circle / sector triangle;
// the CPU tessellates the shapes, the shader only projects and tints them.
//
// The uniform is the plot-specific `PlotUniform` (camera + viewport + depth
// bias), shared by all three plot pipelines. Tile/globe/icon keep the older
// 80-byte `CameraUniform` unchanged.

struct Camera {
    view_proj: mat4x4<f32>,
    eye: vec4<f32>,
    // xy = viewport size in physical pixels, zw = its reciprocal.
    screen: vec4<f32>,
    // Clip-space depth bias (fraction of w) for fill / line / point.
    depth_bias: vec4<f32>,
};

@group(0) @binding(0) var<uniform> camera: Camera;

struct VsIn {
    @location(0) position: vec3<f32>,
    @location(1) color: vec4<f32>,
    // x = style (0 solid, 1 hatch, 2 cross hatch, 3 dots), y = spacing px,
    // z = line thickness / dot radius px, w = pattern angle in radians.
    @location(2) params: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) color: vec4<f32>,
    // Flat: every vertex of one shape carries the same pattern.
    @location(1) @interpolate(flat) params: vec4<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var clip = camera.view_proj * vec4<f32>(in.position, 1.0);
    // In the 2D plane the fill is exactly coplanar with the tile quads, and at
    // a 9,000 km eye altitude one f32 depth step is ~10 km of ground distance,
    // so a world-space lift cannot separate them. A clip-space bias (the same
    // term the hardware polygon offset uses) can, and it is projection
    // independent: on the globe it simply makes the already lifted patch win
    // over the ellipsoid shell.
    clip.z = clip.z - camera.depth_bias.x * clip.w;

    var out: VsOut;
    out.clip_position = clip;
    out.color = in.color;
    out.params = in.params;
    return out;
}

// `1` where the framebuffer pixel is inside a pattern stroke, `0` inside a gap.
// Patterns are screen-space so a hatch keeps its spacing at every zoom and looks
// the same on the 2D plane and on the globe.
fn pattern_coverage(coordinate: vec2<f32>, params: vec4<f32>) -> f32 {
    let style = params.x;
    if (style < 0.5) {
        return 1.0;
    }
    let spacing = max(params.y, 2.0);
    let thickness = clamp(params.z, 0.5, 8.0);
    let angle = params.w;
    let rotated = vec2<f32>(
        coordinate.x * cos(angle) + coordinate.y * sin(angle),
        -coordinate.x * sin(angle) + coordinate.y * cos(angle),
    );

    if (style < 1.5) {
        // Hatch: distance to the nearest stripe centre line.
        let offset = abs(fract(rotated.y / spacing + 0.5) - 0.5) * spacing;
        return select(0.0, 1.0, offset <= thickness * 0.5);
    }
    if (style < 2.5) {
        // Cross hatch: the union of both axes.
        let dx = abs(fract(rotated.x / spacing + 0.5) - 0.5) * spacing;
        let dy = abs(fract(rotated.y / spacing + 0.5) - 0.5) * spacing;
        return select(0.0, 1.0, min(dx, dy) <= thickness * 0.5);
    }
    // Dots: one round spot per grid cell.
    let cell = fract(rotated / spacing) - vec2<f32>(0.5, 0.5);
    let radius = clamp(params.z, 0.5, 8.0) / spacing;
    return select(0.0, 1.0, length(cell) <= radius);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    if (in.color.a < 0.004) {
        discard;
    }
    if (in.params.x < 0.5) {
        return in.color;
    }
    // `@builtin(position)` is the framebuffer pixel centre: the stable coordinate
    // for a screen-space pattern.
    if (pattern_coverage(in.clip_position.xy, in.params) < 0.5) {
        return vec4<f32>(0.0, 0.0, 0.0, 0.0);
    }
    // Pattern strokes read best slightly stronger than the body fill.
    return vec4<f32>(in.color.rgb, min(1.0, in.color.a * 1.6));
}
