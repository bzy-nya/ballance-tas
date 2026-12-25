struct GameView { clip_from_world: mat4x4<f32>, world_position: vec4<f32> }
@group(0) @binding(0) var<uniform> view: GameView;

struct Lamp { position: vec4<f32>, direction: vec4<f32>, color: vec4<f32>, attenuation: vec4<f32> }
struct Lighting {
    ambient: vec4<f32>,
    lamps: array<Lamp, 12>,
    counts: vec4<u32>,
    sky_clip_from_local: mat4x4<f32>,
    ball_sphere: vec4<f32>,
    sky_color: vec4<f32>,
}

// The level ambient supplies neutral fill. TT Sky's side textures supply
// the coloured part in diffuse-white units. A downward-facing receiver
// sees less sky. This also defines the unoccluded limit of the probe field.
fn open_sky(n: vec3<f32>) -> vec3<f32> {
    let hemisphere = 0.625 + 0.375 * n.y;
    return (lighting.ambient.rgb + 0.20 * lighting.sky_color.rgb) * hemisphere;
}

// CK lamp intensities and material coefficients are linear multipliers.
// Attenuation includes a smooth cutoff for bounded lights.
struct LightSample {
    direction: vec3<f32>,
    attenuation: f32,
    distance: f32,
}

fn sample_lamp(lamp: Lamp, p: vec3<f32>) -> LightSample {
    if lamp.direction.w >= 2.5 {
        return LightSample(-lamp.direction.xyz, 1., 95.);
    }
    let delta = lamp.position.xyz - p;
    let d2 = dot(delta, delta);
    let r2 = lamp.position.w * lamp.position.w;
    if d2 >= r2 {
        return LightSample(vec3<f32>(0.), 0., 0.);
    }
    let d = sqrt(max(d2, 0.00001));
    let win = 1. - d2 / max(r2, 0.00001);
    let falloff = dot(lamp.attenuation.xyz, vec3<f32>(1., d, d2));
    return LightSample(delta / d, win * win / max(falloff, 0.00001), min(d - 0.1, 95.));
}

// The legacy metal mask describes a finish, including painted rails and
// rivets. It is not a binary, bare-conductor classification.
fn reflectance(albedo: vec3<f32>, metal: f32, gloss: f32) -> vec3<f32> {
    let coat = vec3<f32>(0.018 + 0.042 * gloss);
    return mix(coat, vec3<f32>(0.28) + 0.50 * min(albedo, vec3<f32>(1.)), metal);
}
