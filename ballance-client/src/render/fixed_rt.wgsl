enable wgpu_ray_query;
#import bevy_pbr::mesh_view_bindings::view

struct Lamp { position: vec4<f32>, direction: vec4<f32>, color: vec4<f32>, attenuation: vec4<f32> }
struct Lighting {
    ambient: vec4<f32>,
    lamps: array<Lamp, 12>,
    counts: vec4<u32>,
    sky_clip_from_local: mat4x4<f32>,
    ball_sphere: vec4<f32>,
}
struct Surface { diffuse: vec4<f32>, ambient: vec4<f32>, specular: vec4<f32>, emissive: vec4<f32>, settings: vec4<f32>, alpha_test: vec4<u32> }
#ifdef RT_REFLECTIVE
struct RtInstance {
    albedo: vec4<f32>,
    emissive: vec4<f32>,
    geom: vec4<u32>,
}
#endif

@group(#{MATERIAL_BIND_GROUP}) @binding(0) var<uniform> surface: Surface;
@group(#{MATERIAL_BIND_GROUP}) @binding(1) var color_texture: texture_2d<f32>;
@group(#{MATERIAL_BIND_GROUP}) @binding(2) var color_sampler: sampler;
@group(#{MATERIAL_BIND_GROUP}) @binding(3) var<storage, read> lighting: Lighting;
@group(#{MATERIAL_BIND_GROUP}) @binding(4) var scene_tlas: acceleration_structure;
#ifdef RT_REFLECTIVE
@group(#{MATERIAL_BIND_GROUP}) @binding(5) var<storage, read> rt_instances: array<RtInstance>;
@group(#{MATERIAL_BIND_GROUP}) @binding(6) var<storage, read> rt_tri_normals: array<vec4<f32>>;
#endif

#ifdef HARDWARE_RT_METAL
const RT_T_MIN: f32 = 0.04;
#else
const RT_T_MIN: f32 = 0.035;
#endif

struct Output {
    @builtin(position) position: vec4<f32>,
    @location(0) diffuse: vec4<f32>,
    @location(1) specular: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) world_pos: vec3<f32>,
    @location(4) world_normal: vec3<f32>,
}

fn gamma_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

fn linear_to_gamma(c: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(max(c, vec3<f32>(0.)), vec3<f32>(1. / 2.4)) - 0.055, c * 12.92, c <= vec3<f32>(0.0031308));
}

// Exact analytical contact ambient occlusion under the active ball.
fn sphere_ao(p: vec3<f32>, n: vec3<f32>, sphere: vec4<f32>) -> f32 {
    let di = sphere.xyz - p;
    let l = length(di);
    let r = sphere.w;
    if l <= r * 1.02 {
        return 1.;
    }
    let nl = dot(n, di / l);
    let h = l / r;
    let h2 = h * h;
    let k2 = 1. - h2 * nl * nl;
    var res = max(0., nl) / h2;
    if k2 > 0. {
        res = clamp(0.5 * (nl * h + 1.) / h2, 0., 1.);
        res = res * res;
    }
    return clamp(1. - res * 0.58, 0.35, 1.);
}

// Pure-polynomial sky-horizon-ground fallback environment (zero transcendentals).
fn env_reflection(rd: vec3<f32>) -> vec3<f32> {
    let y = rd.y;
    let sky_top = vec3<f32>(0.26, 0.50, 0.86);
    let horizon = vec3<f32>(0.90, 0.94, 1.0);
    let ground_near = vec3<f32>(0.17, 0.21, 0.27);
    let ground_deep = vec3<f32>(0.07, 0.09, 0.13);
    var col = select(
        mix(ground_deep, ground_near, clamp(y * 3.0 + 1.0, 0., 1.)),
        mix(horizon, sky_top, smoothstep(0.0, 0.65, y)),
        y >= 0.0,
    );
    let band = 1.0 - smoothstep(0.0, 0.18, abs(y));
    let az = 0.75 + 0.25 * clamp(rd.x * 0.72 + rd.z * 0.69, -1.0, 1.0);
    col += vec3<f32>(0.30, 0.34, 0.40) * band * az;
    return col;
}

// Hardware ray-query shadow test against the full 3D scene TLAS (Metal RT / Vulkan KHR_ray_query).
fn trace_shadow(origin: vec3<f32>, dir: vec3<f32>, max_t: f32) -> f32 {
    if max_t <= RT_T_MIN + 0.02 {
        return 1.0;
    }
    var rq: ray_query;
    let ray = RayDesc(
        RAY_FLAG_TERMINATE_ON_FIRST_HIT | RAY_FLAG_FORCE_OPAQUE,
        0xFFu,
        RT_T_MIN,
        max_t,
        origin,
        dir,
    );
    rayQueryInitialize(&rq, scene_tlas, ray);
    rayQueryProceed(&rq);
    let hit = rayQueryGetCommittedIntersection(&rq);
    return select(1.0, 0.34, hit.kind == RAY_QUERY_INTERSECTION_TRIANGLE);
}

#ifdef RT_REFLECTIVE
// Hardware 1-bounce closest-hit reflection query against the unified-static + dynamic TLAS.
fn trace_reflection(origin: vec3<f32>, dir: vec3<f32>) -> vec3<f32> {
    var rq: ray_query;
    let ray = RayDesc(
        RAY_FLAG_FORCE_OPAQUE,
        0xFFu,
        RT_T_MIN,
        65.0,
        origin,
        dir,
    );
    rayQueryInitialize(&rq, scene_tlas, ray);
    rayQueryProceed(&rq);
    let hit = rayQueryGetCommittedIntersection(&rq);
    if hit.kind != RAY_QUERY_INTERSECTION_TRIANGLE {
        return env_reflection(dir);
    }
    let inst = rt_instances[hit.instance_custom_data];
    let tri_n = rt_tri_normals[inst.geom.x + hit.primitive_index];
    var hit_inst = inst;
    if (inst.geom.y & 2u) != 0u {
        hit_inst = rt_instances[bitcast<u32>(tri_n.w)];
    }
    let world_n_raw = hit.object_to_world * vec4<f32>(tri_n.xyz, 0.0);
    let n_len = length(world_n_raw);
    var hit_n = select(vec3<f32>(0.0, 1.0, 0.0), world_n_raw / n_len, n_len > 0.00001);
    if dot(hit_n, dir) > 0.0 {
        hit_n = -hit_n;
    }
    let hemi = mix(0.85, 1.10, clamp(hit_n.y * 0.5 + 0.5, 0.0, 1.0));
    var lit = hit_inst.emissive.rgb + hit_inst.albedo.rgb * (lighting.ambient.rgb * hemi + vec3<f32>(0.12));
    // Shade hit with primary key light only (avoids nested loop register pressure).
    if lighting.counts.x > 0u {
        let lamp = lighting.lamps[0];
        var l = -lamp.direction.xyz;
        var att = 1.0;
        var in_range = true;
        if lamp.direction.w < 2.5 {
            let hit_p = origin + dir * hit.t;
            let delta = lamp.position.xyz - hit_p;
            let d2 = dot(delta, delta);
            let r2 = lamp.position.w * lamp.position.w;
            if d2 >= r2 {
                in_range = false;
            } else {
                let d = sqrt(max(d2, 0.00001));
                l = delta / d;
                let win = max(1.0 - d2 / max(r2, 0.00001), 0.0);
                att = (win * win) / max(dot(lamp.attenuation.xyz, vec3<f32>(1.0, d, d2)), 0.00001);
            }
        }
        if in_range {
            let ndotl = max(dot(hit_n, l), 0.0);
            lit += hit_inst.albedo.rgb * lamp.color.rgb * ndotl * att;
        }
    }
    if hit_inst.albedo.w > 0.25 {
        lit = mix(lit, env_reflection(reflect(dir, hit_n)), hit_inst.albedo.w * 0.35);
    }
    let fog = smoothstep(42.0, 64.0, hit.t);
    return mix(clamp(lit, vec3<f32>(0.0), vec3<f32>(1.4)), env_reflection(dir), fog);
}
#endif

@fragment
fn fragment(in: Output) -> @location(0) vec4<f32> {
    let texel = textureSample(color_texture, color_sampler, in.uv);
    let bytes = linear_to_gamma(texel.rgb);
    var lit_diffuse = in.diffuse;
    var lit_specular = in.specular;
    var lantern_glass_mask = 0.0;
    var lantern_glass_color = vec3<f32>(0.0);
    if lighting.counts.y != 0u {
        let n_len = length(in.world_normal);
        let n = select(vec3<f32>(0., 1., 0.), in.world_normal / n_len, n_len > 0.00001);
        let p = in.world_pos;
        let v_delta = view.world_position.xyz - p;
        let cam_dist2 = dot(v_delta, v_delta);
        let v = v_delta / max(sqrt(max(cam_dist2, 0.00001)), 0.00001);
        let raw_metal = surface.alpha_test.z;
        let is_lantern_glass = (raw_metal & 0x200u) != 0u;
        var metal = f32(raw_metal & 0xFFu) * 0.01;
        let cmax = max(bytes.r, max(bytes.g, bytes.b));
        let cmin = min(bytes.r, min(bytes.g, bytes.b));
        let sat = (cmax - cmin) / max(cmax, 0.001);
        if (raw_metal & 0x100u) != 0u {
            // Composite wood+steel textures (boxes E_Holzbeschlag, Wood_Metal*):
            // keep warm brown wood completely matte and restrict metalness to neutral grey steel strips.
            let steel_mask = (1.0 - smoothstep(0.10, 0.22, sat)) * smoothstep(0.08, 0.20, cmax);
            metal *= steel_mask;
        }
        if is_lantern_glass {
            // Laterne_Glas.bmp frames each bright yellow glass pane with a dark wrought-iron border.
            lantern_glass_mask = smoothstep(0.18, 0.45, cmax) * smoothstep(0.15, 0.40, sat);
        }
        let has_ball = lighting.counts.z != 0u;
        let to_ball = lighting.ball_sphere.xyz - p;
        let dist2 = dot(to_ball, to_ball);
        let r_ext = lighting.ball_sphere.w + 0.12;
        let external_to_ball = has_ball && dist2 > r_ext * r_ext;
        var ao = 1.0;
        if external_to_ball && dist2 < 225.0 {
            ao = sphere_ao(p, n, lighting.ball_sphere);
        }
        let hemi = mix(0.88, 1.08, clamp(n.y * 0.5 + 0.5, 0., 1.));
        let refl_dir = reflect(-v, n);
        let p_off = p + n * 0.06;

        // Hoist the single primary key-light hardware shadow query outside the
        // lighting loop to keep live register footprint minimal across all tiles.
        var vis0 = 1.0;
        if !is_lantern_glass && lighting.counts.x > 0u && cam_dist2 < 19600.0 {
            let lamp0 = lighting.lamps[0];
            if lamp0.attenuation.w < 0.5 {
                var l0 = -lamp0.direction.xyz;
                var att0 = 1.0;
                var max_t0 = 95.0;
                var in_range0 = true;
                if lamp0.direction.w < 2.5 {
                    let delta0 = lamp0.position.xyz - p;
                    let d2 = dot(delta0, delta0);
                    let r2 = lamp0.position.w * lamp0.position.w;
                    if d2 >= r2 {
                        in_range0 = false;
                    } else {
                        let d = sqrt(max(d2, 0.00001));
                        l0 = delta0 / d;
                        let win0 = max(1.0 - d2 / max(r2, 0.00001), 0.0);
                        att0 = (win0 * win0) / max(dot(lamp0.attenuation.xyz, vec3<f32>(1.0, d, d2)), 0.00001);
                        max_t0 = min(d - 0.10, 95.0);
                    }
                }
                if in_range0 && max(dot(n, l0), 0.0) * att0 > 0.05 {
                    vis0 = trace_shadow(p_off, l0, max_t0);
                }
            }
        }

        let bounce = mix(vec3<f32>(0.06, 0.06, 0.07), vec3<f32>(0.14, 0.15, 0.17), clamp(n.y * 0.5 + 0.5, 0.0, 1.0)) * ao;
        var diffuse = surface.emissive.rgb + surface.ambient.rgb * lighting.ambient.rgb * ao * hemi + surface.diffuse.rgb * bounce;
        var specular = vec3<f32>(0.);
        var glass_spec = vec3<f32>(0.);
        for (var i = 0u; i < lighting.counts.x; i += 1u) {
            let lamp = lighting.lamps[i];
            var l = -lamp.direction.xyz;
            var att = 1.;
            if lamp.direction.w < 2.5 {
                let delta = lamp.position.xyz - p;
                let d2 = dot(delta, delta);
                let r2 = lamp.position.w * lamp.position.w;
                if d2 >= r2 {
                    continue;
                }
                let lamp_dist = sqrt(max(d2, 0.00001));
                l = delta / lamp_dist;
                // C1-smooth windowing so bounded point/particle lights fade smoothly to 0
                // at `range` instead of showing a hard circular cutoff ring.
                let win = max(1.0 - d2 / max(r2, 0.00001), 0.0);
                att = (win * win) / max(dot(lamp.attenuation.xyz, vec3<f32>(1., lamp_dist, d2)), 0.00001);
            }
            let raw_ndotl = dot(n, l);
            if raw_ndotl <= -0.10 {
                continue;
            }
            let ndotl = max(raw_ndotl, 0.);
            let wrap = max((raw_ndotl + 0.10) / 1.10, 0.0);
            let ndotl_diff = select(ndotl, mix(ndotl, wrap, 0.30), i == 0u);
            let vis = select(1.0, vis0, i == 0u);
            diffuse += surface.diffuse.rgb * lamp.color.rgb * ndotl_diff * 1.08 * att * vis;
            if ndotl <= 0. {
                continue;
            }
            let h_sum = l + v;
            let h_len = length(h_sum);
            let h = select(n, h_sum / h_len, h_len > 0.00001);
            let ndoth = max(dot(n, h), 0.0001);
            if surface.settings.x > 0.05 {
                specular += surface.specular.rgb * lamp.color.rgb * lamp.color.a * pow(ndoth, surface.settings.x) * att * vis;
            }
            let s2 = ndoth * ndoth;
            let s4 = s2 * s2;
            let s8 = s4 * s4;
            let s16 = s8 * s8;
            let s32 = s16 * s16;
            specular += lamp.color.rgb * s32 * (0.07 + 0.38 * metal) * ndotl * att * vis;
#ifdef RT_REFLECTIVE
            if metal > 0.15 {
                let rdotl = max(dot(refl_dir, l), 0.0);
                let g2 = rdotl * rdotl;
                let g4 = g2 * g2;
                let g8 = g4 * g4;
                let g16 = g8 * g8;
                let g32 = g16 * g16;
                let g64 = g32 * g32;
                let metal_tint = mix(vec3<f32>(1.0), clamp(bytes * 1.15 + vec3<f32>(0.18), vec3<f32>(0.4), vec3<f32>(1.0)), metal);
                specular += metal_tint * lamp.color.rgb * g64 * (0.85 * metal) * att * vis;
                if is_lantern_glass {
                    let g128 = g64 * g64;
                    glass_spec += lamp.color.rgb * g128 * 1.15 * att;
                }
            }
#endif
        }
        let ndotv = clamp(dot(n, v), 0., 1.);
        let f1 = 1. - ndotv;
        let f2 = f1 * f1;
        let f4 = f2 * f2;
#ifdef RT_REFLECTIVE
        if metal > 0.20 || is_lantern_glass {
            var refl_color: vec3<f32>;
            if cam_dist2 < 10000.0 {
                refl_color = trace_reflection(p_off, refl_dir);
            } else {
                refl_color = env_reflection(refl_dir);
            }
            if is_lantern_glass && lantern_glass_mask > 0.01 {
                let gn = select(-n, n, dot(n, v) >= 0.0);
                let g_ndotv = clamp(dot(gn, v), 0.0, 1.0);
                let gf1 = 1.0 - g_ndotv;
                let gf2 = gf1 * gf1;
                let gf5 = gf2 * gf2 * gf1;
                let glass_fresnel = 0.06 + 0.94 * gf5;
                let refr_raw = refract(-v, gn, 1.0 / 1.52);
                let refr_len2 = dot(refr_raw, refr_raw);
                let refr_dir = select(refl_dir, refr_raw / sqrt(max(refr_len2, 0.00001)), refr_len2 > 0.0001);
                var refr_color: vec3<f32>;
                if cam_dist2 < 10000.0 {
                    refr_color = trace_reflection(p - gn * 0.05, refr_dir);
                } else {
                    refr_color = env_reflection(refr_dir);
                }
                let amber_tint = mix(vec3<f32>(1.0, 0.92, 0.64), vec3<f32>(0.96, 0.74, 0.22), clamp(0.28 + 0.72 * gf1, 0.0, 1.0));
                let transmitted = refr_color * amber_tint;
                let pane_core = smoothstep(0.32, 0.96, cmax);
                let inner_glow = vec3<f32>(1.0, 0.80, 0.20) * (0.24 + 0.44 * pane_core) * (0.55 + 0.45 * g_ndotv)
                    + vec3<f32>(1.0, 0.96, 0.68) * (pane_core * pane_core * 0.28 * g_ndotv);
                let glass_mix = clamp(glass_fresnel * 0.90 + 0.10, 0.0, 0.92);
                lantern_glass_color = mix(
                    transmitted * 0.72 + inner_glow,
                    refl_color * 1.15 + vec3<f32>(0.22, 0.17, 0.05),
                    glass_mix,
                ) + glass_spec;
            }
            let f0 = mix(vec3<f32>(0.04), clamp(bytes * 1.12 + vec3<f32>(0.14), vec3<f32>(0.38), vec3<f32>(0.96)), metal);
            let metal_fresnel = f0 + (vec3<f32>(1.0) - f0) * f4;
            diffuse *= mix(1.0, 0.72, metal);
            specular += refl_color * metal_fresnel * (0.30 + 0.62 * metal) * ao;
        }
#else
        let r_ball = lighting.ball_sphere.w + 0.25;
        if has_ball && dist2 <= r_ball * r_ball {
            let spec_strength = clamp(max(surface.specular.r, max(surface.specular.g, surface.specular.b)), 0., 1.);
            let ball_fresnel = f4 * (0.08 + 0.16 * spec_strength);
            specular += env_reflection(refl_dir) * ball_fresnel * ao;
        } else if metal > 0.05 {
            // Subtle satin road sheen without firing expensive closest-hit rays.
            let satin_fresnel = (0.04 + 0.12 * f4) * metal;
            specular += env_reflection(refl_dir) * satin_fresnel * 0.25 * ao;
        }
#endif
        lit_diffuse = vec4<f32>(clamp(diffuse, vec3<f32>(0.), vec3<f32>(1.)), surface.diffuse.a);
        lit_specular = clamp(specular, vec3<f32>(0.), vec3<f32>(1.));
    }
    var color = lit_diffuse.rgb * bytes;
    var alpha = lit_diffuse.a * texel.a;
    // VXTEXTUREBLEND_DECALALPHA keeps the material alpha.
    if surface.settings.w == 3. { color = mix(lit_diffuse.rgb, bytes, texel.a); alpha = lit_diffuse.a; }
    if surface.settings.w == 1. || surface.settings.w == 7. { color = bytes; alpha = texel.a; }
    if surface.settings.w == 8. { color = lit_diffuse.rgb + bytes; alpha = lit_diffuse.a; }
#ifdef ALPHA_TEST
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
#endif
    var final_rgb = clamp(color + lit_specular, vec3<f32>(0.), vec3<f32>(1.));
    if lantern_glass_mask > 0.001 {
        final_rgb = clamp(mix(final_rgb, lantern_glass_color, lantern_glass_mask), vec3<f32>(0.), vec3<f32>(1.));
    }
    return vec4<f32>(gamma_to_linear(final_rgb), alpha);
}
