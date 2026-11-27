// Screen-space text, icon and label quads: one instanced draw for a whole set.
//
// Each instance is one quad in physical pixels with a top-left origin, an
// optional rotation (used for leader lines and icon rotation) and an atlas UV
// rect. The atlas is RGBA: glyphs are stored as white with a coverage alpha, so
// multiplying by the instance colour yields tinted text, while PNG/SVG icon
// resources keep their own colour and are tinted white. The same atlas holds a
// white texel at (0, 0), so plates and leader lines need no second pipeline.
//
// Icons may opt out of the colour multiply (`rot_pad.y` = 1) so a full-colour
// resource is not tinted by the element style.

struct Screen {
    // xy = viewport size in physical pixels.
    size: vec4<f32>,
};

@group(0) @binding(0) var<uniform> screen: Screen;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var atlas_sampler: sampler;

struct TextInstance {
    // xy = quad centre in pixels (origin top-left), zw = quad size in pixels.
    @location(0) center_size: vec4<f32>,
    // x = rotation in radians, y = 1 to keep the texture's own colour (icons),
    // zw = unused.
    @location(1) rot_pad: vec4<f32>,
    // Atlas UV rect: (u0, v0, u1, v1).
    @location(2) uv_rect: vec4<f32>,
    // Premultiplied colour.
    @location(3) color: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
    // 1 = multiply the texture by the instance colour (text/plates), 0 = keep it.
    @location(2) tint: f32,
};

@vertex
fn vs_main(@builtin(vertex_index) vertex_index: u32, instance: TextInstance) -> VsOut {
    var out: VsOut;

    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-0.5, -0.5),
        vec2<f32>(0.5, -0.5),
        vec2<f32>(0.5, 0.5),
        vec2<f32>(-0.5, -0.5),
        vec2<f32>(0.5, 0.5),
        vec2<f32>(-0.5, 0.5),
    );
    let corner = corners[vertex_index];
    let local = corner * instance.center_size.zw;

    let angle = instance.rot_pad.x;
    let rotated = vec2<f32>(
        local.x * cos(angle) - local.y * sin(angle),
        local.x * sin(angle) + local.y * cos(angle),
    );
    let pixel = instance.center_size.xy + rotated;

    // Pixel space (origin top-left, y down) to clip space.
    let ndc = vec2<f32>(
        pixel.x / screen.size.x * 2.0 - 1.0,
        1.0 - pixel.y / screen.size.y * 2.0,
    );
    out.clip_position = vec4<f32>(ndc, 0.0, 1.0);
    out.uv = mix(
        instance.uv_rect.xy,
        instance.uv_rect.zw,
        vec2<f32>(corner.x + 0.5, corner.y + 0.5),
    );
    out.color = instance.color;
    out.tint = 1.0 - instance.rot_pad.y;
    return out;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let texel = textureSample(atlas, atlas_sampler, in.uv);
    // Glyphs are white with a coverage alpha; icon resources keep their RGB.
    let rgb = mix(texel.rgb, in.color.rgb * texel.rgb, in.tint);
    let color = vec4<f32>(rgb, in.color.a * texel.a);
    if (color.a < 0.004) {
        discard;
    }
    return color;
}
