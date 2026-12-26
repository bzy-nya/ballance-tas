struct Surface { diffuse: vec4<f32>, ambient: vec4<f32>, specular: vec4<f32>, emissive: vec4<f32>, settings: vec4<f32>, alpha_test: vec4<u32> }
@group(1) @binding(0) var<uniform> surface: Surface;
@group(1) @binding(1) var color_texture: texture_2d<f32>;
@group(1) @binding(2) var color_sampler: sampler;
@group(1) @binding(3) var<storage, read> lighting: Lighting;
@group(1) @binding(10) var detail_texture: texture_2d<f32>;

struct Instance { world: mat4x4<f32>, normal: mat3x3<f32> }
@group(0) @binding(1) var<storage, read> instances: array<Instance>;
fn has_detail() -> bool {
#ifdef OPAQUE_TEXTURE
    return lighting.counts.w != 0u && (surface.alpha_test.z & 0x400u) != 0u;
#else
    return false;
#endif
}
fn per_pixel_lighting() -> bool {
#ifdef ADDITIVE_OVERLAY
    return false;
#else
    return lighting.counts.y != 0u;
#endif
}
struct Vertex {
    @builtin(instance_index) instance_index: u32,
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
#ifdef VERTEX_UVS_A
    @location(2) uv: vec2<f32>,
#endif
#ifdef VERTEX_COLORS
    @location(3) color: vec4<f32>,
#endif
}
struct Output {
    @builtin(position) position: vec4<f32>,
    @location(0) diffuse: vec4<f32>,
    @location(1) specular: vec3<f32>,
    @location(2) uv: vec2<f32>,
#ifdef LIT_SURFACE
    @location(3) world_pos: vec3<f32>,
    @location(4) world_normal: vec3<f32>,
#endif
}
@vertex
fn vertex(in: Vertex) -> Output {
    var out: Output;
    var p = vec4<f32>(in.position, 1.);
    if surface.alpha_test.y != 0u {
        let clip = lighting.sky_clip_from_local * p;
        // Reverse-Z far plane (z = 0): behind all opaque world geometry,
        // passing GreaterEqual against the cleared depth buffer.
        out.position = vec4<f32>(clip.xy, 0., clip.w);
    } else {
        p = instances[in.instance_index].world * p;
        out.position = view.clip_from_world * vec4<f32>(p.xyz, 1.);
    }
    out.uv = vec2<f32>(0.);
#ifdef VERTEX_UVS_A
    out.uv = in.uv;
#endif
    out.diffuse = surface.diffuse;
    out.specular = vec3<f32>(0.);
#ifdef LIT_SURFACE
    out.world_pos = p.xyz;
    let raw_n = instances[in.instance_index].normal * in.normal;
    let n2 = dot(raw_n, raw_n);
    let world_n = select(vec3<f32>(0.), raw_n * inverseSqrt(max(n2, 1e-10)), n2 > 1e-10);
    out.world_normal = world_n;
    if !per_pixel_lighting() {
        let n = world_n;
        let has_specular = surface.settings.x > 0.05 && any(surface.specular.rgb != vec3<f32>(0.));
        var v = vec3<f32>(0.);
        if has_specular { v = normalize(view.world_position.xyz - p.xyz); }
        var diffuse = surface.emissive.rgb + surface.ambient.rgb * lighting.ambient.rgb;
        var specular = vec3<f32>(0.);
        for (var i = 0u; i < lighting.counts.x; i += 1u) {
            let lamp = lighting.lamps[i];
            var l = -lamp.direction.xyz;
            var att = 1.;
            if lamp.direction.w < 2.5 {
                let delta = lamp.position.xyz - p.xyz;
                let d = length(delta);
                if d > lamp.position.w { continue; }
                l = delta / max(d, 0.00001);
                att = 1. / max(dot(lamp.attenuation.xyz, vec3<f32>(1., d, d * d)), 0.00001);
            }
            let ndotl = max(dot(n, l), 0.);
            diffuse += surface.diffuse.rgb * lamp.color.rgb * ndotl * att;
            if has_specular && ndotl > 0. {
                let h = normalize(l + v);
                specular += surface.specular.rgb * lamp.color.rgb * lamp.color.a * pow(max(dot(n, h), 0.), surface.settings.x) * att;
            }
        }
        out.diffuse = vec4<f32>(clamp(diffuse, vec3<f32>(0.), vec3<f32>(1.)), surface.diffuse.a);
        out.specular = clamp(specular, vec3<f32>(0.), vec3<f32>(1.));
    }
#else
    // Lighting is disabled for CK prelit meshes, sky, and particle/sprite batches.
    if surface.settings.y > 0.5 && surface.settings.y < 1.5 {
        out.diffuse = vec4<f32>(1.);
#ifdef VERTEX_COLORS
        out.diffuse = in.color;
#endif
    }
#endif
    return out;
}
fn gamma_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}
fn linear_to_gamma(c: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(max(c, vec3<f32>(0.)), vec3<f32>(1. / 2.4)) - 0.055, c * 12.92, c <= vec3<f32>(0.0031308));
}
#ifdef LIT_SURFACE
// Soft penumbra visibility factor along shadow ray (p + t * l) against a sphere occluder.
fn sphere_shadow(p: vec3<f32>, l: vec3<f32>, sphere: vec4<f32>, soft: f32) -> f32 {
    let oc = sphere.xyz - p;
    let t = dot(oc, l);
    if t <= 0. {
        return 1.;
    }
    let d2 = dot(oc, oc) - t * t;
    let r = sphere.w;
    let penumbra = max(soft * t, 0.12);
    let r_outer = r + penumbra;
    if d2 >= r_outer * r_outer {
        return 1.;
    }
    let d = sqrt(max(d2, 0.));
    return smoothstep(r - penumbra, r_outer, d);
}
// Projected solid angle of the ball. Across the receiver's horizon use
// a quadratic matching both endpoint slopes, from zero to the full disc.
// Contact stays dark even if the physical ball slightly penetrates the floor.
fn sphere_ao(delta: vec3<f32>, dist2: f32, n: vec3<f32>, radius: f32) -> f32 {
    let inv_d = inverseSqrt(max(dist2, radius * radius));
    let s = radius * inv_d;
    let c = dot(n, delta) * inv_d;
    let cap = max(c + s, 0.);
    let projected = select(cap * cap * 0.25 * s, c * s * s, c >= s);
    let fade = 1. - smoothstep(144., 225., dist2);
    return 1. - 0.72 * projected * fade;
}
// Analytical ray-sphere intersection returning positive hit distance or -1 on miss.
fn intersect_sphere(ro: vec3<f32>, rd: vec3<f32>, sphere: vec4<f32>) -> f32 {
    let oc = ro - sphere.xyz;
    let b = dot(oc, rd);
    if b > 0. {
        return -1.;
    }
    let c = dot(oc, oc) - sphere.w * sphere.w;
    let disc = b * b - c;
    if disc < 0. {
        return -1.;
    }
    let t = -b - sqrt(disc);
    return select(-1., t, t > 0.02);
}
// Procedural sky-horizon-ground reflection map for crisp metallic chrome sheen.
fn env_reflection(rd: vec3<f32>) -> vec3<f32> {
    let y = rd.y;
    let sky_top = vec3<f32>(0.28, 0.52, 0.88);
    let horizon = vec3<f32>(0.88, 0.93, 1.0);
    let ground_near = vec3<f32>(0.18, 0.22, 0.28);
    let ground_deep = vec3<f32>(0.07, 0.09, 0.13);
    var col = select(
        mix(ground_deep, ground_near, clamp(y * 3.0 + 1.0, 0., 1.)),
        mix(horizon, sky_top, smoothstep(0.0, 0.65, y)),
        y >= 0.0,
    );
    // Sharp horizon glow band that gives curved rails and chrome strong metallic contrast.
    let band = 1.0 - smoothstep(0.0, 0.16, abs(y));
    let az = 0.5 + 0.5 * sin(rd.x * 5.0 + rd.z * 3.5);
    col += vec3<f32>(0.32, 0.36, 0.42) * band * (0.65 + 0.35 * az);
    // Subtle cloud streak reflections in the upper hemisphere.
    if y > 0.08 {
        let inv_y = 1.0 / (y + 0.25);
        let uv = rd.xz * inv_y;
        let streak = 0.5 + 0.5 * sin(uv.x * 2.2 + sin(uv.y * 1.7));
        let streak2 = 0.5 + 0.5 * cos(uv.y * 2.8 - uv.x * 1.3);
        col += vec3<f32>(0.18, 0.20, 0.24) * (streak * streak2) * smoothstep(0.08, 0.35, y);
    }
    return col;
}
#endif
