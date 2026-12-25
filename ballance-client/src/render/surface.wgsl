// Both per-pixel paths work in linear light. Legacy vertex-lit CK materials
// keep their original byte-space modulation at the end of fragment().
#ifdef LIT_SURFACE
fn fresnel(f0: vec3<f32>, cosine: f32) -> vec3<f32> {
    let a = 1. - clamp(cosine, 0., 1.);
    let b = a * a;
    return f0 + (1. - f0) * (b * b * a);
}

// GGX distribution with Schlick-Smith visibility. Lamp intensities are in
// diffuse-white units, so pi cancels between the diffuse and specular BRDFs.
fn specular_lobe(nh: f32, nl: f32, nv: f32, roughness: f32) -> f32 {
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = nh * nh * (a2 - 1.) + 1.;
    let k = (roughness + 1.) * (roughness + 1.) * 0.125;
    return a2 / (4. * denom * denom * mix(nl, 1., k) * mix(nv, 1., k));
}

// Preserve all channels below the knee. One scale for all three channels
// avoids turning bright coloured surfaces white when the output is SDR.
fn compress_highlights(rgb: vec3<f32>) -> vec3<f32> {
    let peak = max(rgb.r, max(rgb.g, rgb.b));
    let knee = 0.65;
    if peak <= knee { return rgb; }
    let excess = peak - knee;
    let mapped = knee + (1. - knee) * excess / (1. - knee + excess);
    return rgb * (mapped / peak);
}

struct Finish {
    tilt: vec3<f32>,
    roughness: f32,
    metal: f32,
}

#ifdef OPAQUE_TEXTURE
fn sample_finish(in: Output) -> Finish {
    // Take derivatives across the quad before any material-dependent branch.
    // Reconstruct the UV frame here so batched and generated meshes don't
    // need tangents. Mirrored triangles and mirror-repeat both change parity.
    let px = dpdx(in.world_pos);
    let py = dpdy(in.world_pos);
    let ux = dpdx(in.uv);
    let uy = dpdy(in.uv);
    let nx = dpdx(in.world_normal);
    let ny = dpdy(in.world_normal);
    if !has_detail() { return Finish(); }
    let map = textureSampleGrad(detail_texture, color_sampler, in.uv, ux, uy);
    var slope = (map.xy * 255. - 128.) / 508.;
    if (surface.alpha_test.z & 0x800u) != 0u {
        slope *= select(vec2<f32>(1.), vec2<f32>(-1.), fract(in.uv * 0.5) >= vec2<f32>(0.5));
    }
    let t = px * uy.y - py * ux.y;
    let b = py * ux.x - px * uy.x;
    let inv = inverseSqrt(max(vec2<f32>(dot(t,t), dot(b,b)), vec2<f32>(1e-20)));
    let tilt = (t * (slope.x * inv.x) + b * (slope.y * inv.y)) * sign(ux.x * uy.y - ux.y * uy.x);
    // MSAA smooths silhouettes but a thin rail can also have a subpixel
    // highlight. Broaden the GGX distribution with screen-space curvature.
    let variance = min(0.04, 0.08 * (dot(nx, nx) + dot(ny, ny)));
    let alpha = map.z * map.z;
    return Finish(tilt, sqrt(sqrt(alpha * alpha + variance)), map.w);
}
#endif

fn shade_surface(in: Output, texel: vec4<f32>, blend: f32, finish: Finish) -> vec3<f32> {
    let p = in.world_pos;
    let raw_n = in.world_normal;
    let n2 = dot(raw_n, raw_n);
    let base_n = select(vec3<f32>(0., 1., 0.), raw_n * inverseSqrt(max(n2, 1e-10)), n2 > 1e-10);
    var n = base_n;
    if has_detail() {
        n = normalize(base_n + finish.tilt - base_n * dot(base_n, finish.tilt));
    }
    let eye = view.world_position.xyz - p;
    let dist2 = dot(eye, eye);
    let v = eye * inverseSqrt(max(dist2, 1e-8));
    let nv = clamp(dot(n, v), 0., 1.);
    let raw_metal = surface.alpha_test.z;
    let glass = (raw_metal & 0x200u) != 0u;
    var metal = min(f32(raw_metal & 0xFFu) * 0.01, 1.);
    var pane = 0.;
    var pane_core = 0.;
    if has_detail() {
        metal = finish.metal;
    } else if (raw_metal & 0x300u) != 0u {
        // These masks were authored against sRGB texture bytes.
        let bytes = linear_to_gamma(texel.rgb);
        let peak = max(bytes.r, max(bytes.g, bytes.b));
        let sat = (peak - min(bytes.r, min(bytes.g, bytes.b))) / max(peak, 0.001);
        if glass {
            pane = smoothstep(0.18, 0.45, peak) * smoothstep(0.15, 0.40, sat);
            pane_core = smoothstep(0.32, 0.96, peak);
        } else {
            metal *= (1. - smoothstep(0.10, 0.22, sat)) * smoothstep(0.08, 0.20, peak);
        }
    }

    let ball_delta = lighting.ball_sphere.xyz - p;
    let ball_dist2 = dot(ball_delta, ball_delta);
#ifdef HARDWARE_RT
    const classic = false;
#else
    // Material detail alone keeps the original vertex lighting and shadows.
    let classic = !per_pixel_lighting();
#endif
    let has_ball = !classic && lighting.counts.z != 0u && lighting.ball_sphere.w > 0.;
    var ao = 1.;
    if has_ball && ball_dist2 < 225. {
        ao = sphere_ao(ball_delta, ball_dist2, base_n, lighting.ball_sphere.w);
    }
#ifdef HARDWARE_RT
    ao *= box_ao(p, base_n);
#else
    // Outward normals on the player face away from its own centre.
    let outside = has_ball && dot(base_n, ball_delta) > 0.;
#endif

    let gloss = clamp(max(surface.specular.r, max(surface.specular.g, surface.specular.b)), 0., 1.);
    let f0 = reflectance(texel.rgb * surface.diffuse.rgb, metal, gloss);
    let power = max(surface.settings.x, 0.);
    let authored_roughness = mix(0.76, 0.25, max(metal, gloss * power / (power + 6.)));
    let roughness = select(authored_roughness, finish.roughness, has_detail());
    let view_f = mix(f0, fresnel(f0, nv), 1. - roughness);
    // Relief changes the BRDF, never the geometry used to bias shadow rays.
    let origin = p + base_n * 0.06;
    var indirect = vec4<f32>(0.);
#ifdef HARDWARE_RT
    if !glass { indirect = irradiance(p, base_n); }
#endif
    let ambient = lighting.ambient.rgb * surface.ambient.rgb + open_sky(n) * surface.diffuse.rgb;
    var diffuse = surface.emissive.rgb + (ambient * (1. - indirect.a) + surface.diffuse.rgb * indirect.rgb)
        * ao * (1. - view_f);
    if classic { diffuse = in.diffuse.rgb; }
    var specular = vec3<f32>(0.);
#ifdef HARDWARE_RT
    // Isolate the key shadow query from the light loop, especially on Metal.
    var key_visibility = 1.;
    if lighting.counts.x > 0u && !glass && dist2 < SHADOW_RANGE * SHADOW_RANGE {
        let lamp = lighting.lamps[0];
        let key = sample_lamp(lamp, p);
        if lamp.attenuation.w < 0.5 && dot(n, key.direction) * key.attenuation > 0. {
            if lamp.direction.w >= 2.5 {
                key_visibility = sun_visibility(origin, key);
            } else {
                key_visibility = trace_shadow(origin, key.direction, key.distance);
            }
            key_visibility = mix(key_visibility, 1., shadow_fade(dist2));
        }
    }
#endif
    for (var i = 0u; i < lighting.counts.x; i++) {
        let lamp = lighting.lamps[i];
        let light = sample_lamp(lamp, p);
        let nl = dot(n, light.direction);
        if classic {
            // Only the change in incidence due to local relief is missing
            // from Gouraud lighting. Apply it in the authored colour space.
            let delta = max(0., nl) - max(0., dot(base_n, light.direction));
            diffuse += surface.diffuse.rgb * lamp.color.rgb * (delta * light.attenuation);
        }
        if nl <= 0. || light.attenuation <= 0. { continue; }
        var visible = 1.;
#ifdef HARDWARE_RT
        visible = select(1., key_visibility, i == 0u);
#else
        if outside && !glass && ball_dist2 < 1600. {
            visible = sphere_shadow(origin, light.direction, lighting.ball_sphere, 0.06);
        }
#endif
        let h_sum = light.direction + v;
        let h = h_sum * inverseSqrt(max(dot(h_sum,h_sum), 1e-8));
        let nh = clamp(dot(n, h), 0., 1.);
        let intensity = lamp.color.rgb * (nl * light.attenuation * visible);
        let ks = fresnel(f0, dot(h, v)) * lamp.color.a;
        if !classic { diffuse += surface.diffuse.rgb * (1. - ks) * intensity; }
        specular += intensity * ks * specular_lobe(nh, nl, nv, roughness);
    }

    let refl_dir = reflect(-v, n);
    var reflected = env_reflection(refl_dir);
#ifdef HARDWARE_RT
#ifdef RT_REFLECTIVE
    if (metal > 0.20 || glass) && dist2 < 10000. {
        let traced = trace_reflection(origin, refl_dir);
        if has_detail() {
            reflected = mix(reflected, traced, smoothstep(0.20, 0.55, metal));
        } else {
            reflected = traced;
        }
    }
#endif
#else
    if outside && ball_dist2 < 400. {
        let t = intersect_sphere(origin, refl_dir, lighting.ball_sphere);
        if t > 0. {
            let hit_n = normalize(origin + refl_dir * t - lighting.ball_sphere.xyz);
            reflected = vec3<f32>(mix(0.04, 0.5, hit_n.y * 0.5 + 0.5));
        }
    }
#endif
    // The part reflected by the finish has already been removed from the
    // diffuse ambient term. Rough surfaces return less directional detail.
    let env_spec = reflected * view_f * (1. - roughness) * mix(0.12, 1., metal) * ao;
    var color = diffuse * texel.rgb;
    if classic {
        color = gamma_to_linear(saturate(diffuse) * linear_to_gamma(texel.rgb)) * (1. - view_f);
    }
    if blend == 3. { color = mix(diffuse, texel.rgb, texel.a); }
    if blend == 1. || blend == 7. { color = texel.rgb; }
    if blend == 8. { color = diffuse + texel.rgb; }
    var result = color + specular + env_spec;
    if pane > 0.001 {
        let gn = select(-n, n, dot(n, v) >= 0.);
        let transmitted_dir = refract(-v, gn, 1. / 1.52);
        var transmitted = env_reflection(transmitted_dir);
#ifdef RT_REFLECTIVE
        if dist2 < 10000. { transmitted = trace_reflection(p - gn * 0.05, transmitted_dir); }
#endif
        let weight = fresnel(vec3<f32>(0.043), dot(gn, v));
        let glow = vec3<f32>(1., 0.64, 0.06) * (0.32 + 0.72 * pane_core);
        let tinted = transmitted * vec3<f32>(1., 0.72, 0.19) + glow;
        result = mix(result, mix(tinted, reflected, weight) + specular, pane);
    }
    return compress_highlights(result);
}
#endif

@fragment
fn fragment(in: Output) -> @location(0) vec4<f32> {
#ifdef OPAQUE_TEXTURE
    // Keep trilinear/anisotropic filtering. Recover a little contrast lost
    // between mip levels without sharpening silhouettes or projected light.
    let fine = textureSampleBias(color_texture, color_sampler, in.uv, -0.375);
    let coarse = textureSampleBias(color_texture, color_sampler, in.uv, 1.25);
    let detail = (fine.rgb - coarse.rgb) * 0.32;
    let limit = min(fine.rgb, 1. - fine.rgb) * 0.26;
    let texel = vec4<f32>(fine.rgb + clamp(detail, -limit, limit), fine.a);
    let finish = sample_finish(in);
#else
    let texel = textureSample(color_texture, color_sampler, in.uv);
#ifdef LIT_SURFACE
    let finish = Finish();
#endif
#endif
    // CK texture blend determines alpha independently of lighting. Reject
    // cutouts before gamma conversion, lamp evaluation and ray queries.
    let blend = surface.settings.w;
    let decal = blend == 1. || blend == 7.;
    var base_alpha = in.diffuse.a;
#ifdef LIT_SURFACE
    if per_pixel_lighting() { base_alpha = surface.diffuse.a; }
#endif
    let keep_alpha = blend == 3. || blend == 8.;
    let alpha = select(select(base_alpha * texel.a, base_alpha, keep_alpha), texel.a, decal);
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
#ifdef LIT_SURFACE
    if per_pixel_lighting() || has_detail() {
        return vec4<f32>(shade_surface(in, texel, blend, finish), alpha);
    }
#endif
    let bytes = linear_to_gamma(texel.rgb);
    let lit_diffuse = in.diffuse;
    var color = lit_diffuse.rgb * bytes;
    // VXTEXTUREBLEND_DECALALPHA keeps the material alpha.
    if blend == 3. { color = mix(lit_diffuse.rgb, bytes, texel.a); }
    if decal { color = bytes; }
    if blend == 8. { color = lit_diffuse.rgb + bytes; }
    // Radiant core & halo bloom on luminous particles / glow sprites when RT is enabled.
    if lighting.counts.y != 0u && surface.alpha_test.w == 1u {
        let lum = max(color.r, max(color.g, color.b));
        let glow = smoothstep(0.06, 0.92, lum);
        let core = vec3<f32>(1.0, 0.96, 0.88) * (glow * glow * 0.58);
        color = color * (1.32 + 0.50 * glow) + core;
    }
#ifdef ADDITIVE_OVERLAY
    // Emission is modulated by the graphic, including its black border.
    // A zero contribution must not block later particles in the depth buffer.
    let final_rgb = saturate(color);
    if all(final_rgb == vec3<f32>(0.)) { discard; }
#else
    let final_rgb = clamp(color + in.specular, vec3<f32>(0.), vec3<f32>(1.));
#endif
    return vec4<f32>(gamma_to_linear(final_rgb), alpha);
}
