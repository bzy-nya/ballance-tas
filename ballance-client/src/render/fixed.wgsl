#import bevy_pbr::{forward_io::Vertex, mesh_functions, mesh_view_bindings::view, view_transformations::position_world_to_clip}

struct Lamp { position: vec4<f32>, direction: vec4<f32>, color: vec4<f32>, attenuation: vec4<f32> }
struct Lighting { ambient: vec4<f32>, lamps: array<Lamp, 8>, counts: vec4<u32>, sky_clip_from_local: mat4x4<f32> }
struct Surface { diffuse: vec4<f32>, ambient: vec4<f32>, specular: vec4<f32>, emissive: vec4<f32>, settings: vec4<f32>, alpha_test: vec4<u32> }
@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> surface: Surface;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var color_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var color_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(3) var<storage, read> lighting: Lighting;

struct Output {
    @builtin(position) position: vec4<f32>,
    @location(0) diffuse: vec4<f32>,
    @location(1) specular: vec3<f32>,
    @location(2) uv: vec2<f32>,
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
        let world = mesh_functions::get_world_from_local(in.instance_index);
        p = mesh_functions::mesh_position_local_to_world(world, p);
        out.position = position_world_to_clip(p.xyz);
    }
    out.uv = vec2<f32>(0.);
#ifdef VERTEX_UVS_A
    out.uv = in.uv;
#endif
    out.diffuse = surface.diffuse;
    out.specular = vec3<f32>(0.);
    if surface.settings.y > 0.5 {
        // Lighting is disabled for CK prelit meshes: vertex diffuse replaces
        // material diffuse. Sprite3D batches instead fill material diffuse.
        if surface.settings.y < 1.5 {
            out.diffuse = vec4<f32>(1.);
#ifdef VERTEX_COLORS
            out.diffuse = in.color;
#endif
        }
    } else {
        let n = normalize(mesh_functions::mesh_normal_local_to_world(in.normal, in.instance_index));
        let v = normalize(view.world_position.xyz - p.xyz);
        var diffuse = surface.emissive.rgb + surface.ambient.rgb * lighting.ambient.rgb;
        var specular = vec3<f32>(0.);
        for (var i = 0u; i < lighting.counts.x; i += 1u) {
            let lamp = lighting.lamps[i];
            var l = -lamp.direction.xyz;
            var att = 1.;
            if lamp.direction.w < 2.5 {
                let delta = lamp.position.xyz - p.xyz;
                let d = length(delta);
                l = delta / max(d, 0.00001);
                att = select(0., 1. / max(dot(lamp.attenuation.xyz, vec3<f32>(1., d, d*d)), 0.00001), d <= lamp.position.w);
            }
            let ndotl = max(dot(n, l), 0.);
            diffuse += surface.diffuse.rgb * lamp.color.rgb * ndotl * att;
            if surface.settings.x > 0.05 && ndotl > 0. {
                let h = normalize(l + v);
                specular += surface.specular.rgb * lamp.color.rgb * lamp.color.a * pow(max(dot(n,h), 0.), surface.settings.x) * att;
            }
        }
        out.diffuse = vec4<f32>(clamp(diffuse, vec3<f32>(0.), vec3<f32>(1.)), surface.diffuse.a);
        out.specular = clamp(specular, vec3<f32>(0.), vec3<f32>(1.));
    }
    return out;
}
fn gamma_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}
fn linear_to_gamma(c: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(max(c,vec3<f32>(0.)), vec3<f32>(1./2.4)) - 0.055, c * 12.92, c <= vec3<f32>(0.0031308));
}
@fragment
fn fragment(in: Output) -> @location(0) vec4<f32> {
    let texel = textureSample(color_texture, color_sampler, in.uv);
    let bytes = linear_to_gamma(texel.rgb);
    var color = in.diffuse.rgb * bytes;
    var alpha = in.diffuse.a * texel.a;
    // VXTEXTUREBLEND_DECALALPHA keeps the material alpha.
    if surface.settings.w == 3. { color = mix(in.diffuse.rgb, bytes, texel.a); alpha = in.diffuse.a; }
    if surface.settings.w == 1. || surface.settings.w == 7. { color = bytes; alpha = texel.a; }
    if surface.settings.w == 8. { color = in.diffuse.rgb + bytes; alpha = in.diffuse.a; }
    let cutoff = surface.settings.z;
    switch surface.alpha_test.x {
        case 1u: { discard; }
        case 2u: { if !(alpha < cutoff) { discard; } }
        case 3u: { if alpha != cutoff { discard; } }
        case 4u: { if !(alpha <= cutoff) { discard; } }
        case 5u: { if !(alpha > cutoff) { discard; } }
        case 6u: { if alpha == cutoff { discard; } }
        case 7u: { if !(alpha >= cutoff) { discard; } }
        default: {}
    }
    return vec4<f32>(gamma_to_linear(clamp(color + in.specular, vec3<f32>(0.), vec3<f32>(1.))), alpha);
}
