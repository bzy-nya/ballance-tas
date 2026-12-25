// Ray-query helpers shared by the material and irradiance passes.
struct RtInstance {
    albedo: vec4<f32>,
    emissive: vec4<f32>,
    geom: vec4<u32>,
}
const SURFACE_MASK: u32 = 1u;
#ifdef PROBE_PASS
// A probe can be completely enclosed as a ball or crate passes over it.
// Their ambient occlusion is evaluated at the receiver instead. Direct
// shadows and reflections still trace the moving meshes.
const RAY_MASK: u32 = 2u;
@group(0) @binding(1) var<storage, read> lighting: Lighting;
@group(0) @binding(2) var scene_tlas: acceleration_structure;
@group(0) @binding(3) var<storage, read> rt_instances: array<RtInstance>;
@group(0) @binding(4) var<storage, read> rt_tri_normals: array<vec4<f32>>;
#else
const RAY_MASK: u32 = SURFACE_MASK;
@group(1) @binding(4) var scene_tlas: acceleration_structure;
@group(1) @binding(5) var<storage, read> rt_instances: array<RtInstance>;
@group(1) @binding(6) var<storage, read> rt_tri_normals: array<vec4<f32>>;
@group(1) @binding(7) var probe_grid: texture_3d<f32>;
@group(1) @binding(8) var probe_sampler: sampler;
struct AmbientBox {
    center: vec4<f32>,
    axes: mat3x4<f32>,
}
struct BoxField {
    count: u32,
    boxes: array<AmbientBox>,
}
@group(1) @binding(11) var<storage, read> box_field: BoxField;

fn box_ao(p: vec3<f32>, n: vec3<f32>) -> f32 {
    var visibility = 1.;
    for (var i = 0u; i < box_field.count; i++) {
        let center = box_field.boxes[i].center;
        let delta = center.xyz - p;
        if dot(delta, delta) >= center.w { continue; }
        let axes = box_field.boxes[i].axes;
        let basis = mat3x3<f32>(axes[0].xyz, axes[1].xyz, axes[2].xyz);
        let half_size = vec3<f32>(axes[0].w, axes[1].w, axes[2].w);
        // The closest sphere inside a rounded box follows its faces and
        // corners continuously, even when the box tips over an edge.
        let radius = 0.7 * min(half_size.x, min(half_size.y, half_size.z));
        let inner = half_size - radius;
        let to_sphere = delta - basis * clamp(delta * basis, -inner, inner);
        visibility *= sphere_ao(to_sphere, dot(to_sphere, to_sphere), n, radius);
    }
    return visibility;
}
#endif

#ifdef HARDWARE_RT_METAL
const RT_T_MIN: f32 = 0.04;
#else
const RT_T_MIN: f32 = 0.035;
#endif

fn trace_shadow(origin: vec3<f32>, dir: vec3<f32>, max_t: f32) -> f32 {
    if max_t <= RT_T_MIN + 0.02 {
        return 1.;
    }
    var rq: ray_query;
    let ray = RayDesc(
        RAY_FLAG_TERMINATE_ON_FIRST_HIT | RAY_FLAG_FORCE_OPAQUE,
        RAY_MASK, RT_T_MIN, max_t, origin, dir,
    );
    rayQueryInitialize(&rq, scene_tlas, ray);
    rayQueryProceed(&rq);
    let hit = rayQueryGetCommittedIntersection(&rq);
    return select(1., 0., hit.kind == RAY_QUERY_INTERSECTION_TRIANGLE);
}

// Misses carry no surface radiance. The caller integrates the visible
// sky for diffuse rays or looks up the reflected environment for mirrors.
struct SurfaceHit {
    radiance: vec3<f32>,
    distance: f32,
}

fn trace_surface(origin: vec3<f32>, dir: vec3<f32>, range: f32) -> SurfaceHit {
    var rq: ray_query;
    let ray = RayDesc(RAY_FLAG_FORCE_OPAQUE, RAY_MASK, RT_T_MIN, range, origin, dir);
    rayQueryInitialize(&rq, scene_tlas, ray);
    rayQueryProceed(&rq);
    let hit = rayQueryGetCommittedIntersection(&rq);
    if hit.kind != RAY_QUERY_INTERSECTION_TRIANGLE {
        return SurfaceHit(vec3<f32>(0.), range);
    }
    let inst = rt_instances[hit.instance_custom_data];
    // A mesh without space for per-triangle normals uses the default at slot 0.
    let normal_index = select(0u, inst.geom.x + hit.primitive_index, inst.geom.x != 0u);
    let tri_n = rt_tri_normals[normal_index];
    var hit_inst = inst;
    if (inst.geom.y & 2u) != 0u {
        hit_inst = rt_instances[bitcast<u32>(tri_n.w)];
    }
    // Row-vector multiplication applies the inverse transpose. Discard
    // the fourth component, which contains the inverse translation.
    let world_n_raw = (tri_n.xyz * hit.world_to_object).xyz;
    let n_len = length(world_n_raw);
    var hit_n = select(vec3<f32>(0.0, 1.0, 0.0), world_n_raw / n_len, n_len > 0.00001);
    if dot(hit_n, dir) > 0.0 {
        // A probe embedded in a solid must not pick up light from its
        // exterior. Back faces still block the ray, including thin walls.
        if (hit_inst.geom.y & 1u) == 0u {
            return SurfaceHit(vec3<f32>(0.), hit.t);
        }
        hit_n = -hit_n;
    }
    let p = origin + dir * hit.t;
    let albedo = hit_inst.albedo.rgb;
    let metal = hit_inst.albedo.w;
    let kd = 1. - reflectance(albedo, metal, 0.5);
    var direct = vec3<f32>(0.);
    for (var i = 0u; i < lighting.counts.x; i += 1u) {
        let lamp = lighting.lamps[i];
        let light = sample_lamp(lamp, p);
        let ndotl = dot(hit_n, light.direction);
        if light.attenuation <= 0. || ndotl <= 0. { continue; }
        var visible = 1.;
        if i == 0u && lamp.attenuation.w < 0.5 {
            visible = trace_shadow(p + hit_n * 0.06, light.direction, light.distance);
        }
        direct += lamp.color.rgb * (ndotl * light.attenuation * visible);
    }
#ifndef PROBE_PASS
    let indirect = irradiance(p, hit_n);
    direct += indirect.rgb + open_sky(hit_n) * (1. - indirect.a);
#endif
    return SurfaceHit(hit_inst.emissive.rgb + albedo * kd * direct, hit.t);
}

// A single world lattice covers the same visible range as sun shadows.
// Snap by a whole 2x2x2 tile, so moving the camera only changes atlas
// addresses. Neither the probe positions nor the spacing follow the ball.
const PROBE_SPACING: f32 = 3.2;
const SHADOW_RANGE: f32 = 140.;

fn view_forward() -> vec3<f32> {
    let m = view.clip_from_world;
    return vec3<f32>(m[0].w, m[1].w, m[2].w);
}

fn grid_origin(side: f32) -> vec3<f32> {
    let center = view.world_position.xyz + view_forward() * 64.;
    return 2. * floor(center / (2. * PROBE_SPACING) + 0.5) - 0.5 * (side - 1.);
}

fn probe_cell(p: vec3<f32>, side: f32) -> vec3<f32> {
    return p / PROBE_SPACING - grid_origin(side);
}

#ifndef PROBE_PASS
fn shadow_fade(dist2: f32) -> f32 {
    return smoothstep(120. * 120., SHADOW_RANGE * SHADOW_RANGE, dist2);
}

// RGB is bounced light, A is cosine-weighted sky occlusion. Empty tiles
// represent open sky. The normal bias keeps receivers above their surface.
fn irradiance(p: vec3<f32>, n: vec3<f32>) -> vec4<f32> {
    let side = f32(textureDimensions(probe_grid).x);
    let cell = probe_cell(p, side) + 0.45 * n;
    let eye = view.world_position.xyz - p;
    let weight = 1. - shadow_fade(dot(eye, eye));
    if weight == 0. || any(cell < vec3<f32>(0.)) || any(cell > vec3<f32>(side - 1.)) {
        return vec4<f32>(0.);
    }
    let uvw = (cell + 0.5) / side;
    let face = select(vec3<f32>(1.,3.,5.), vec3<f32>(0.,2.,4.), n >= vec3<f32>(0.));
    let slice = (face + uvw.z) / 6.;
    let x = textureSampleLevel(probe_grid, probe_sampler, vec3<f32>(uvw.xy, slice.x), 0.);
    let y = textureSampleLevel(probe_grid, probe_sampler, vec3<f32>(uvw.xy, slice.y), 0.);
    let z = textureSampleLevel(probe_grid, probe_sampler, vec3<f32>(uvw.xy, slice.z), 0.);
    let w = n * n;
    return (x * w.x + y * w.y + z * w.z) * weight;
}

#ifdef RT_REFLECTIVE
fn trace_reflection(origin: vec3<f32>, dir: vec3<f32>) -> vec3<f32> {
    let hit = trace_surface(origin, dir, 65.);
    return mix(hit.radiance, env_reflection(dir), smoothstep(42., 64., hit.distance));
}
#endif
#endif
