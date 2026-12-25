//! Lighting model: parameters and CPU-side state.
//!
//! The ray tracing itself runs on the GPU (`shader.wgsl`). Every emissive
//! circle ("light") is a small area light hovering `HEIGHT` pixels above the
//! scene. For every pixel in a light's range the fragment shader traces a
//! shadow ray towards the light and intersects it analytically with every
//! opaque circle, so moving a circle moves its shadow, with nothing baked.
//!
//! * **Falloff**: inverse-square with a Lambert cosine (so the core is a soft
//!   blob), multiplied by a smooth window
//! * **Soft shadows**: one ray per pixel, treated as a thin cone: a circle's
//!   visibility is a smoothstep over the ray's closest-approach distance whose
//!   width grows with distance from the receiver, like a penumbra from a light
//!   of radius `SOFT_RADIUS`. It also antialiases hard edges.
//! * **Glow**: an additive veil around each light, occluded by the same rays.
//! * **Colour**: all lighting maths is in linear light; output is soft-clipped
//!   (highlights bleed towards white, hue is preserved) and sRGB encoded.
//!
//! The constants below are prepended to the shader by [`wgsl_constants`].

/// Radius of a light's visible body in pixels.
pub const LIGHT_RADIUS: f32 = 4.0;
/// Most lights alive at once. (light config)
pub const MAX_LIGHTS: usize = 32;

/// Distance (px) at which a light's contribution reaches exactly zero.
pub const RANGE: f32 = 340.0;
/// Height of the lights above the scene plane (px). Controls how soft the hot spot is.
pub const HEIGHT: f32 = 26.0;
/// Radiant intensity of a light with colour (1,1,1).
pub const INTENSITY: f32 = 20_000.0;
/// Radius of the area light used for penumbrae (px).
pub const SOFT_RADIUS: f32 = LIGHT_RADIUS;
/// Half a pixel: the footprint of the ray, keeps shadow edges antialiased.
pub const AA_RADIUS: f32 = 0.5;
/// Scale (px) and strength of the additive glow around a light.
pub const GLOW_RADIUS: f32 = 14.0;
pub const GLOW_STRENGTH: f32 = 0.8;

/// Brightness of the scene when lit only by ambient light, once any light exists.
pub const AMBIENT_MIN: f32 = 0.28;
/// How quickly the scene fades between lit and unlit (1/seconds).
const AMBIENT_RATE: f32 = 5.0;

// HDR (only used when the display has headroom above SDR white; SDR output is unchanged).
/// Extra brightness of the direct light and glow in HDR. The scene's own colours stay put,
/// so lit areas gain contrast against the shadows.
pub const HDR_LIGHT_GAIN: f32 = 1.7;
/// Ambient level in HDR relative to SDR once lights exist (< 1 = deeper shadows).
pub const HDR_AMBIENT_SCALE: f32 = 0.7;
/// Light bodies are drawn this many times brighter than white, capped by the display headroom.
pub const HDR_BODY_BOOST: f32 = 3.0;

/// WGSL `const` declarations for the shader, generated from the values above.
pub fn wgsl_constants() -> String {
    format!(
        "const RANGE: f32 = {RANGE:?};\n\
         const HEIGHT: f32 = {HEIGHT:?};\n\
         const INTENSITY: f32 = {INTENSITY:?};\n\
         const SOFT_RADIUS: f32 = {SOFT_RADIUS:?};\n\
         const AA_RADIUS: f32 = {AA_RADIUS:?};\n\
         const GLOW_RADIUS: f32 = {GLOW_RADIUS:?};\n\
         const GLOW_STRENGTH: f32 = {GLOW_STRENGTH:?};\n\
         const AMBIENT_MIN: f32 = {AMBIENT_MIN:?};\n\
         const HDR_LIGHT_GAIN: f32 = {HDR_LIGHT_GAIN:?};\n\
         const HDR_AMBIENT_SCALE: f32 = {HDR_AMBIENT_SCALE:?};\n\
         const HDR_BODY_BOOST: f32 = {HDR_BODY_BOOST:?};\n"
    )
}

/// The ambient level: 1 shows the unlit scene untouched, and it fades down
/// while at least one light exists.
pub struct Lighting {
    ambient: f32,
}

impl Lighting {
    pub fn new() -> Self {
        Self { ambient: 1.0 }
    }

    /// Advance the fade by `dt` seconds and return the ambient level to render with.
    pub fn update(&mut self, has_lights: bool, dt: f32) -> f32 {
        let target = if has_lights { AMBIENT_MIN } else { 1.0 };
        let k = 1.0 - (-dt.clamp(0.0, 0.1) * AMBIENT_RATE).exp();
        self.ambient += (target - self.ambient) * k;
        if (self.ambient - target).abs() < 0.002 {
            self.ambient = target;
        }
        self.ambient
    }
}

/// A random fully-luminous colour: random hue, value always 1 (so at least one
/// channel is 255), saturation between 45% and 100%. Packed as 0x00RRGGBB.
pub fn random_light_color() -> u32 {
    let hue = fastrand::f32() * 6.0;
    let sat = 0.45 + fastrand::f32() * 0.55;
    let x = sat * (1.0 - (hue % 2.0 - 1.0).abs());
    let m = 1.0 - sat;
    let (r, g, b) = match hue as u32 {
        0 => (sat, x, 0.0),
        1 => (x, sat, 0.0),
        2 => (0.0, sat, x),
        3 => (0.0, x, sat),
        4 => (x, 0.0, sat),
        _ => (sat, 0.0, x),
    };
    let ch = |v: f32| ((v + m) * 255.0).round() as u32;
    ch(r) << 16 | ch(g) << 8 | ch(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_light_colours_are_fully_luminous() {
        for _ in 0..500 {
            let c = random_light_color();
            assert_eq!((c >> 16 & 0xFF).max(c >> 8 & 0xFF).max(c & 0xFF), 255);
        }
    }

    #[test]
    fn ambient_dims_with_lights_and_restores_without() {
        let mut l = Lighting::new();
        assert_eq!(l.update(false, 0.016), 1.0);
        let mut a = 1.0;
        for _ in 0..200 {
            a = l.update(true, 0.05);
        }
        assert_eq!(a, AMBIENT_MIN);
        for _ in 0..200 {
            a = l.update(false, 0.05);
        }
        assert_eq!(a, 1.0);
    }

    #[test]
    fn shader_constants_are_valid_wgsl_floats() {
        let c = wgsl_constants();
        assert!(c.contains("const RANGE: f32 = 340.0;"));
        assert!(c.contains("const INTENSITY: f32 = 20000.0;"));
    }
}
