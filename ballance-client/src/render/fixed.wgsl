#import bevy_pbr::{forward_io::Vertex, mesh_functions, mesh_view_bindings::view, view_transformations::position_world_to_clip}

struct Lamp { position: vec4<f32>, direction: vec4<f32>, color: vec4<f32>, attenuation: vec4<f32> }
struct Lighting {
    ambient: vec4<f32>,
    lamps: array<Lamp, 12>,
    counts: vec4<u32>,
    sky_clip_from_local: mat4x4<f32>,
    ball_sphere: vec4<f32>,
}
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
#ifdef LIT_SURFACE
    out.world_pos = p.xyz;
    let world_n = mesh_functions::mesh_normal_local_to_world(in.normal, in.instance_index);
    out.world_normal = world_n;
    if lighting.counts.y == 0u {
        let n = normalize(world_n);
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
                att = select(0., 1. / max(dot(lamp.attenuation.xyz, vec3<f32>(1., d, d * d)), 0.00001), d <= lamp.position.w);
            }
            let ndotl = max(dot(n, l), 0.);
            diffuse += surface.diffuse.rgb * lamp.color.rgb * ndotl * att;
            if surface.settings.x > 0.05 && ndotl > 0. {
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
// Exact analytical ambient occlusion of a sphere occluder on a shading point.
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
    return clamp(1. - res * 0.72, 0.25, 1.);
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
@fragment
fn fragment(in: Output) -> @location(0) vec4<f32> {
    let texel = textureSample(color_texture, color_sampler, in.uv);
    let bytes = linear_to_gamma(texel.rgb);
    var lit_diffuse = in.diffuse;
    var lit_specular = in.specular;
    var lantern_glass_mask = 0.0;
    var lantern_glass_color = vec3<f32>(0.0);
#ifdef LIT_SURFACE
    if lighting.counts.y != 0u {
        let n_len = length(in.world_normal);
        let n = select(vec3<f32>(0., 1., 0.), in.world_normal / n_len, n_len > 0.00001);
        let p = in.world_pos;
        let v_delta = view.world_position.xyz - p;
        let v = v_delta / max(length(v_delta), 0.00001);
        let raw_metal = surface.alpha_test.z;
        let is_lantern_glass = (raw_metal & 0x200u) != 0u;
        var metal = f32(raw_metal & 0xFFu) * 0.01;
        let cmax = max(bytes.r, max(bytes.g, bytes.b));
        let cmin = min(bytes.r, min(bytes.g, bytes.b));
        let sat = (cmax - cmin) / max(cmax, 0.001);
        if (raw_metal & 0x100u) != 0u {
            let steel_mask = (1.0 - smoothstep(0.10, 0.22, sat)) * smoothstep(0.08, 0.20, cmax);
            metal *= steel_mask;
        }
        if is_lantern_glass {
            lantern_glass_mask = smoothstep(0.18, 0.45, cmax) * smoothstep(0.15, 0.40, sat);
        }
        let has_ball = lighting.counts.z != 0u;
        let to_ball = lighting.ball_sphere.xyz - p;
        let dist2 = dot(to_ball, to_ball);
        let r_ext = lighting.ball_sphere.w + 0.12;
        let r_ball = lighting.ball_sphere.w + 0.25;
        let external_to_ball = has_ball && dist2 > r_ext * r_ext;
        let is_ball_surface = has_ball && dist2 <= r_ball * r_ball;
        var ao = 1.0;
        if external_to_ball && dist2 < 225.0 {
            ao = sphere_ao(p, n, lighting.ball_sphere);
        }
        let hemi = mix(0.88, 1.08, clamp(n.y * 0.5 + 0.5, 0., 1.));
        let refl_dir = reflect(-v, n);
        let bounce = mix(vec3<f32>(0.06, 0.06, 0.07), vec3<f32>(0.14, 0.15, 0.17), clamp(n.y * 0.5 + 0.5, 0.0, 1.0)) * ao;
        var diffuse = surface.emissive.rgb + surface.ambient.rgb * lighting.ambient.rgb * ao * hemi + surface.diffuse.rgb * bounce;
        var specular = vec3<f32>(0.);
        var glass_spec = vec3<f32>(0.);
        let can_cast_shadow = !is_lantern_glass && external_to_ball && dist2 < 1600.0;
        let p_off = p + n * 0.05;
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
                let d = sqrt(max(d2, 0.00001));
                l = delta / d;
                let win = max(1.0 - d2 / max(r2, 0.00001), 0.0);
                att = (win * win) / max(dot(lamp.attenuation.xyz, vec3<f32>(1., d, d2)), 0.00001);
            }
            let raw_ndotl = dot(n, l);
            if raw_ndotl <= -0.10 {
                continue;
            }
            let ndotl = max(raw_ndotl, 0.);
            let wrap = max((raw_ndotl + 0.10) / 1.10, 0.0);
            let ndotl_diff = select(ndotl, mix(ndotl, wrap, 0.30), i == 0u);
            var vis = 1.0;
            if can_cast_shadow {
                vis = mix(0.36, 1., sphere_shadow(p_off, l, lighting.ball_sphere, 0.06));
            }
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
            // Fast squaring specular sheen (ndoth^32) + crisp metallic glint along reflected ray.
            let s2 = ndoth * ndoth;
            let s4 = s2 * s2;
            let s8 = s4 * s4;
            let s16 = s8 * s8;
            let s32 = s16 * s16;
            specular += lamp.color.rgb * s32 * (0.07 + 0.38 * metal) * ndotl * att * vis;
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
        }
        // Conductor Fresnel + reflected-ray sky/horizon/ball reflection.
        let ndotv = clamp(dot(n, v), 0., 1.);
        let f1 = 1. - ndotv;
        let f2 = f1 * f1;
        let f4 = f2 * f2;
        var refl_color = env_reflection(refl_dir);
        if external_to_ball && dist2 < 400.0 {
            let hit_t = intersect_sphere(p_off, refl_dir, lighting.ball_sphere);
            if hit_t > 0. {
                let hit_p = p_off + refl_dir * hit_t;
                let hit_n = normalize(hit_p - lighting.ball_sphere.xyz);
                let ball_shade = mix(0.14, 0.72, clamp(hit_n.y * 0.5 + 0.5, 0., 1.));
                let ball_mix = mix(0.68, 0.88, metal);
                refl_color = mix(refl_color, vec3<f32>(ball_shade), ball_mix);
            }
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
            let refr_color = env_reflection(refr_dir);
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
        let spec_strength = clamp(max(surface.specular.r, max(surface.specular.g, surface.specular.b)), 0., 1.);
        let dielectric_fresnel = f4 * (0.06 + 0.14 * spec_strength) * select(1.0, 1.4, is_ball_surface);
        if metal > 0.05 {
            let f0 = mix(vec3<f32>(0.04), clamp(bytes * 1.12 + vec3<f32>(0.14), vec3<f32>(0.38), vec3<f32>(0.96)), metal);
            let metal_fresnel = f0 + (vec3<f32>(1.0) - f0) * f4;
            // Metals reflect the environment strongly and attenuate diffuse albedo.
            diffuse *= mix(1.0, 0.72, metal);
            specular += refl_color * metal_fresnel * (0.28 + 0.58 * metal) * ao;
        } else {
            specular += refl_color * dielectric_fresnel * ao;
        }
        lit_diffuse = vec4<f32>(clamp(diffuse, vec3<f32>(0.), vec3<f32>(1.)), surface.diffuse.a);
        lit_specular = clamp(specular, vec3<f32>(0.), vec3<f32>(1.));
    }
#endif
    var color = lit_diffuse.rgb * bytes;
    var alpha = lit_diffuse.a * texel.a;
    // VXTEXTUREBLEND_DECALALPHA keeps the material alpha.
    if surface.settings.w == 3. { color = mix(lit_diffuse.rgb, bytes, texel.a); alpha = lit_diffuse.a; }
    if surface.settings.w == 1. || surface.settings.w == 7. { color = bytes; alpha = texel.a; }
    if surface.settings.w == 8. { color = lit_diffuse.rgb + bytes; alpha = lit_diffuse.a; }
    // Radiant core & halo bloom on luminous particles / glow sprites when RT is enabled.
    if lighting.counts.y != 0u && surface.alpha_test.w == 1u {
        let lum = max(color.r, max(color.g, color.b));
        let glow = smoothstep(0.06, 0.92, lum);
        let core = vec3<f32>(1.0, 0.96, 0.88) * (glow * glow * 0.58);
        color = color * (1.32 + 0.50 * glow) + core;
    }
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
