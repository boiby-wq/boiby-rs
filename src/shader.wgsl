// Boiby GPU renderer.
//
// The constants RANGE, HEIGHT, INTENSITY, SOFT_RADIUS, AA_RADIUS, GLOW_RADIUS and
// GLOW_STRENGTH are prepended from `light.rs`, so there is one source of truth.
//
// Passes:
//   1. circles   -> albedo texture   (vs_circle / fs_circle_albedo)
//   2. lighting  -> output           (vs_full / fs_light): one shadow ray per pixel per light
//   3. lights    -> output           (vs_circle / fs_circle_out)
//   4. scene     -> surface          (vs_present / fs_present)
//   5. menu / fps panel -> surface   (vs_overlay / fs_overlay), at native resolution
//
// Colours in the albedo texture are sRGB-encoded (blended the same way the CPU
// renderer used to); all lighting maths is done in linear light.

struct Params {
    size: vec2<f32>,
    ambient: f32,
    scale_factor: f32,
    flags: u32,         // bit 0: the output format is *_srgb (hardware encodes for us)
                        // bit 1: HDR output, linear extended range (1.0 = SDR white, may exceed 1)
    n_blockers: u32,
    n_lights: u32,
    _pad: u32,
    overlay: vec4<f32>, // x, y, w, h of the menu / fps panel in output pixels (w == 0: none)
    bar: vec4<f32>,     // x, y, w, h of the controls bar in output pixels (w == 0: none)
    out_size: vec2<f32>, // size of the output surface in pixels
    headroom: f32,      // HDR: times SDR white the display can show (1.0 in SDR)
}

struct Circle {
    x: f32,
    y: f32,
    r: f32,
    color: u32,         // 0x00RRGGBB, sRGB
}

@group(0) @binding(0) var<uniform> params: Params;
// Opaque circles [0, n_blockers) followed by lights [n_blockers, n_blockers + n_lights).
@group(0) @binding(1) var<storage, read> circles: array<Circle>;

@group(1) @binding(0) var albedo_tex: texture_2d<f32>;
@group(1) @binding(1) var overlay_tex: texture_2d<f32>;
@group(2) @binding(0) var rendered_scene: texture_2d<f32>;
@group(2) @binding(1) var rendered_sampler: sampler;

// ---------------------------------------------------------------- colour helpers

fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + vec3<f32>(0.055)) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let lo = x * 12.92;
    let hi = 1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - 0.055;
    return select(hi, lo, x <= vec3<f32>(0.0031308));
}

fn unpack_color(c: u32) -> vec3<f32> {
    return vec3<f32>(f32((c >> 16u) & 255u), f32((c >> 8u) & 255u), f32(c & 255u)) / 255.0;
}

fn is_hdr() -> bool {
    return (params.flags & 2u) != 0u;
}

/// HDR highlight shoulder. Everything up to SDR white is left exactly as it is; above that the
/// brightest channel rolls off smoothly towards the display's headroom (so nothing clips
/// harshly), the hue is kept, and the hottest highlights bleed towards white.
fn hdr_shoulder(c: vec3<f32>) -> vec3<f32> {
    let m = max(c.r, max(c.g, c.b));
    if m <= 1.0 {
        return c;
    }
    let span = max(params.headroom - 1.0, 0.001);
    let nm = 1.0 + span * (1.0 - exp(-(m - 1.0) / span));
    var n = c * (nm / m);
    let t = 0.5 * (nm - 1.0) / span;
    n = n + (vec3<f32>(nm) - n) * t;
    return n;
}

/// sRGB-encoded colour -> value to write to the output.
fn srgb_to_output(c: vec3<f32>) -> vec3<f32> {
    if (params.flags & 3u) != 0u {
        return srgb_to_linear(c);
    }
    return c;
}

/// Linear colour -> value to write to the output.
fn linear_to_output(c: vec3<f32>) -> vec3<f32> {
    if is_hdr() {
        return max(c, vec3<f32>(0.0));
    }
    if (params.flags & 1u) != 0u {
        return clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    }
    return linear_to_srgb(c);
}

fn to_ndc(p: vec2<f32>) -> vec4<f32> {
    return vec4<f32>(p.x / params.size.x * 2.0 - 1.0, 1.0 - p.y / params.size.y * 2.0, 0.0, 1.0);
}

// ---------------------------------------------------------------- circles

struct CircleVsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) center: vec2<f32>,
    @location(1) @interpolate(flat) radius: f32,
    @location(2) @interpolate(flat) color: u32,
}

@vertex
fn vs_circle(
    @builtin(vertex_index) vi: u32,
    @location(0) c: vec3<f32>,
    @location(1) color: u32,
) -> CircleVsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(-1.0, -1.0), vec2<f32>(1.0, -1.0), vec2<f32>(-1.0, 1.0),
        vec2<f32>(-1.0, 1.0), vec2<f32>(1.0, -1.0), vec2<f32>(1.0, 1.0),
    );
    let p = c.xy + corners[vi] * (c.z + 1.5);
    var out: CircleVsOut;
    out.pos = to_ndc(p);
    out.center = c.xy;
    out.radius = c.z;
    out.color = color;
    return out;
}

/// Same antialiasing as the old CPU rasteriser: one pixel wide ramp at the rim.
fn circle_coverage(i: CircleVsOut) -> f32 {
    return clamp(i.radius + 0.5 - length(i.pos.xy - i.center), 0.0, 1.0);
}

@fragment
fn fs_circle_albedo(i: CircleVsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(unpack_color(i.color), circle_coverage(i));
}

@fragment
fn fs_circle_out(i: CircleVsOut) -> @location(0) vec4<f32> {
    var rgb = srgb_to_output(unpack_color(i.color));
    if is_hdr() {
        // light bodies are the hottest thing on screen
        rgb = rgb * min(params.headroom, HDR_BODY_BOOST);
    }
    return vec4<f32>(rgb, circle_coverage(i));
}

// ---------------------------------------------------------------- lighting

@vertex
fn vs_full(@builtin(vertex_index) vi: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment
fn fs_light(@builtin(position) frag: vec4<f32>) -> @location(0) vec4<f32> {
    let p = frag.xy; // pixel centre
    let albedo_srgb = textureLoad(albedo_tex, vec2<i32>(frag.xy), 0).rgb;
    if params.n_lights == 0u && params.ambient >= 1.0 {
        return vec4<f32>(srgb_to_output(albedo_srgb), 1.0);
    }

    // Is this pixel on an opaque circle? Then it is shaded as a dome and must
    // not shadow itself.
    var dome_i = -1;
    for (var i = 0u; i < params.n_blockers; i++) {
        let c = circles[i];
        let d = vec2<f32>(c.x, c.y) - p;
        if dot(d, d) < c.r * c.r {
            dome_i = i32(i);
            break;
        }
    }
    let on_dome = dome_i >= 0;
    var normal = vec2<f32>(0.0);
    if on_dome {
        let c = circles[u32(dome_i)];
        normal = (p - vec2<f32>(c.x, c.y)) / c.r;
    }

    var irradiance = vec3<f32>(0.0);
    var glow = vec3<f32>(0.0);
    let range = RANGE * params.scale_factor;
    let soft_radius = SOFT_RADIUS * params.scale_factor;
    let height = HEIGHT * params.scale_factor;
    let intensity = INTENSITY * params.scale_factor * params.scale_factor;
    let glow_radius = GLOW_RADIUS * params.scale_factor;
    let range2 = range * range;

    for (var li = 0u; li < params.n_lights; li++) {
        let light = circles[params.n_blockers + li];
        let dv = vec2<f32>(light.x, light.y) - p;
        let d2 = dot(dv, dv);
        if d2 >= range2 {
            continue;
        }
        let d = sqrt(d2);
        var u = vec2<f32>(0.0);
        if d > 1e-4 {
            u = dv / d;
        }

        // Shadow ray: pixel -> light, against every other opaque circle.
        var visibility = 1.0;
        for (var i = 0u; i < params.n_blockers; i++) {
            if i32(i) == dome_i {
                continue;
            }
            let o = circles[i];
            let cv = vec2<f32>(o.x, o.y) - p;
            let t = dot(cv, u); // ray parameter of the circle centre's projection
            if t <= 0.0 {
                continue;   // circle is behind the receiver
            }
            let tc = min(t, d); // closest point lies on the segment pixel -> light
            let q = cv - u * tc;
            let dist2 = dot(q, q);
            let reach = o.r + soft_radius + AA_RADIUS;
            if dist2 >= reach * reach {
                continue;
            }
            // Penumbra half-width at the occluder: the light's disc projected
            // from the receiver, plus the pixel's own footprint.
            let soft = length(vec2<f32>(soft_radius * tc / d, AA_RADIUS));
            visibility *= smoothstep(o.r - soft, o.r + soft, sqrt(dist2));
            if visibility < 1e-3 {
                break;
            }
        }
        if visibility < 1e-3 {
            continue;
        }

        // Light at HEIGHT above the plane: inverse square with a Lambert cosine.
        let inv_d3 = inverseSqrt(d2 + height * height);
        var cos_theta = height * inv_d3;
        if on_dome {
            let nz = sqrt(max(1.0 - dot(normal, normal), 0.0));
            cos_theta = max((dot(normal, dv) + nz * height) * inv_d3, 0.0);
        }
        let a = d2 / range2;
        let f = max(1.0 - a * a, 0.0);
        let window = f * f; // finite range, smooth cut-off
        let rgb = srgb_to_linear(unpack_color(light.color));

        irradiance += rgb * (intensity * cos_theta * inv_d3 * inv_d3 * window * visibility);
        var facing = 1.0;
        if on_dome {
            facing = cos_theta;
        }
        glow += rgb * (GLOW_STRENGTH / (1.0 + d2 / (glow_radius * glow_radius)) * window * visibility * facing);
    }

    var ambient = params.ambient;
    var gain = 1.0;
    if is_hdr() {
        // deeper shadows and hotter lights; the unlit scene (ambient 1) is untouched
        let lit_amount = clamp((params.ambient - AMBIENT_MIN) / (1.0 - AMBIENT_MIN), 0.0, 1.0);
        ambient = params.ambient * mix(HDR_AMBIENT_SCALE, 1.0, lit_amount);
        gain = HDR_LIGHT_GAIN;
    }
    var c = srgb_to_linear(albedo_srgb) * (ambient + irradiance * gain) + glow * gain;

    if is_hdr() {
        return vec4<f32>(hdr_shoulder(c), 1.0);
    }

    // Soft clip: scale into range, then bleed the excess towards white.
    let m = max(c.r, max(c.g, c.b));
    if m > 1.0 {
        let inv = 1.0 / m;
        let t = 0.75 * (1.0 - inv);
        let n = c * inv;
        c = n + (vec3<f32>(1.0) - n) * t;
    }
    return vec4<f32>(linear_to_output(c), 1.0);
}

// ---------------------------------------------------------------- fps panel

// Controls bar rows start this far down the overlay texture (OVERLAY_SLOT_H in gpu.rs).
const BAR_ROW: i32 = 1024;

struct OverlayVertexOutput {
    @builtin(position) pos: vec4<f32>,
    @location(0) @interpolate(flat) slot: u32,
}

// Instance 0 draws the menu / fps panel, instance 1 the controls bar.
@vertex
fn vs_overlay(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32) -> OverlayVertexOutput {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    var rect = params.overlay;
    if ii == 1u {
        rect = params.bar;
    }
    let p = rect.xy + corners[vi] * rect.zw;
    var out: OverlayVertexOutput;
    out.pos = vec4<f32>(p.x / params.out_size.x * 2.0 - 1.0, 1.0 - p.y / params.out_size.y * 2.0, 0.0, 1.0);
    out.slot = ii;
    return out;
}

@fragment
fn fs_overlay(i: OverlayVertexOutput) -> @location(0) vec4<f32> {
    var rect = params.overlay;
    var row = 0;
    if i.slot == 1u {
        rect = params.bar;
        row = BAR_ROW;
    }
    let texel = vec2<i32>(i.pos.xy - rect.xy) + vec2<i32>(0, row);
    let t = textureLoad(overlay_tex, texel, 0);
    return vec4<f32>(srgb_to_output(t.rgb), 1.0);
}

struct PresentVertexOutput {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_present(@builtin(vertex_index) vi: u32) -> PresentVertexOutput {
    let p = vec2<f32>(f32((vi << 1u) & 2u), f32(vi & 2u));
    var out: PresentVertexOutput;
    out.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    out.uv = vec2<f32>(p.x, 1.0 - p.y);
    return out;
}

@fragment
fn fs_present(i: PresentVertexOutput) -> @location(0) vec4<f32> {
    return textureSample(rendered_scene, rendered_sampler, i.uv);
}
