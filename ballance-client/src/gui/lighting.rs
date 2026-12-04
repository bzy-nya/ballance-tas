use super::*;
use ballance_host::assets::scene::SceneResource;
use bevy::render::storage::ShaderBuffer;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

const LANTERN_LIGHT_RANGE: f32 = 42.0;
const LANTERN_LIGHT_COLOR: Vec4 = Vec4::new(1.45, 1.08, 0.24, 1.0);
const LANTERN_LIGHT_ATTENUATION: Vec4 = Vec4::new(1.0, 0.035, 0.0028, 1.0);
const MAX_LANTERN_LIGHTS: usize = 4;

#[derive(Default)]
pub(super) struct LanternLightCache {
    revision: u64,
    mesh_lanterns: HashMap<(usize, u32), Vec<[f32; 3]>>,
}

#[derive(Clone, Copy)]
struct SmoothedLight {
    position: Vec3,
    rgb: Vec3,
    intensity: f32,
    range: f32,
    fade: f32,
    score: f32,
}

#[derive(Default)]
pub(super) struct ParticleLightState {
    revision: u64,
    lights: HashMap<u32, SmoothedLight>,
    selected: HashSet<u32>,
}

pub(super) fn sync<R: ReplaySource>(
    trace: Option<Res<trace::Trace>>,
    time: Option<Res<Time>>,
    g: NonSend<Gui<R>>,
    mut rt_enabled: Option<ResMut<crate::render::rt::HardwareRtEnabled>>,
    mut buffers: ResMut<Assets<ShaderBuffer>>,
    mut previous: Local<Option<fixed::Lighting>>,
    mut particle_lights: Local<ParticleLightState>,
    mut lantern_lights: Local<LanternLightCache>,
) {
    let _span = trace.as_deref().and_then(|t| t.span("lighting"));
    if let Some(flag) = rt_enabled.as_deref_mut() {
        flag.0 = g.per_pixel_raytrace;
    }
    let Some(player) = &g.player else {
        return;
    };
    let shared = if g.live_view && player.error.is_none() {
        player.presentation_scene()
    } else {
        None
    };
    let scene = shared.as_ref().map(|shared| shared.borrow());
    let live = scene
        .as_deref()
        .map(|scene| (scene, g.scene_objects.lights.as_slice()));
    let mut lighting = fixed::lighting(&player.pack, player.level, live);
    lighting.sky_clip_from_local = g.sky_clip_from_local;
    lighting.counts.y = u32::from(g.per_pixel_raytrace);
    let ball_position = player
        .observation()
        .and_then(|o| o.ball.as_ref())
        .map(|b| scene::position(b.position))
        .or_else(|| {
            let scene = scene.as_deref()?;
            for &id in &g.scene_objects.entities {
                let Ok(object) = scene.object(id) else {
                    continue;
                };
                if object.hidden {
                    continue;
                }
                if matches!(
                    object.name.as_slice(),
                    b"Ball_Stone" | b"Ball_Wood" | b"Ball_Paper"
                ) && let Some(matrix) = object.matrix
                {
                    return Some(scene::position([matrix[3][0], matrix[3][1], matrix[3][2]]));
                }
            }
            None
        });
    if let Some(center) = ball_position {
        lighting.counts.z = 1;
        lighting.ball_sphere = center.extend(2.0);
    }
    if g.per_pixel_raytrace {
        if let Some(scene) = scene.as_deref() {
            let dt = time
                .as_deref()
                .map_or(1.0 / 60.0, |t| t.delta_secs())
                .clamp(1.0 / 240.0, 0.05);
            add_particle_lights(
                &mut lighting,
                scene,
                ball_position,
                g.revision,
                dt,
                &mut particle_lights,
            );
            add_live_lantern_lights(
                &mut lighting,
                scene,
                &g.scene_objects.entities,
                ball_position,
                g.revision,
                &mut lantern_lights,
            );
        } else {
            particle_lights.lights.clear();
            particle_lights.selected.clear();
            add_preview_lantern_lights(
                &mut lighting,
                &player.pack,
                player.level,
                ball_position,
                g.revision,
                &mut lantern_lights,
            );
        }
    } else {
        particle_lights.lights.clear();
        particle_lights.selected.clear();
    }
    fixed::update_lighting(lighting, &mut buffers, &mut previous);
}

fn add_particle_lights(
    lighting: &mut fixed::Lighting,
    scene: &ballance_host::scene::SceneContext,
    focus: Option<Vec3>,
    revision: u64,
    dt: f32,
    state: &mut ParticleLightState,
) {
    if state.revision != revision {
        state.revision = revision;
        state.lights.clear();
        state.selected.clear();
    }
    let free = lighting
        .lamps
        .len()
        .saturating_sub(lighting.counts.x as usize);
    if free == 0 {
        return;
    }
    let smooth = 1.0 - (-dt * 10.0).exp();
    let fade_in = 1.0 - (-dt * 14.0).exp();
    let fade_out = (-dt * 12.0).exp();
    let mut active_ids = HashSet::new();

    for (&emitter_id, emitter) in &scene.emitters {
        if !emitter.visible
            || emitter.particles.is_empty()
            || !(emitter.destination_blend == 2 || matches!(emitter.render_mode, 1 | 2))
        {
            continue;
        }
        let owner = scene.object(emitter.owner).ok();
        if owner.is_some_and(|o| o.hidden) {
            continue;
        }
        if let Some(tex_id) = emitter.texture
            && let Ok(tex_obj) = scene.object(tex_id)
        {
            let name = String::from_utf8_lossy(&tex_obj.name).to_ascii_lowercase();
            if name.contains("smoke") || name.contains("wolken") {
                continue;
            }
        }
        let mut sum_pos = Vec3::ZERO;
        let mut sum_rgb = Vec3::ZERO;
        let mut sum_size = 0.0f32;
        let mut sum_w = 0.0f32;
        let mut live_count = 0usize;
        // Iterate all particles (no stride subsampling) to avoid index-shift flicker.
        for p in &emitter.particles {
            let peak = p.color[0].max(p.color[1]).max(p.color[2]).clamp(0., 1.);
            let alpha = p.color[3].clamp(0., 1.);
            let w = peak * alpha * p.size.max(0.25);
            if w <= 0.01 {
                continue;
            }
            sum_pos += scene::position(p.position) * w;
            sum_rgb +=
                Vec3::new(p.color[0], p.color[1], p.color[2]).clamp(Vec3::ZERO, Vec3::ONE) * w;
            sum_size += p.size.max(0.25);
            sum_w += w;
            live_count += 1;
        }
        if sum_w <= 0.02 || live_count == 0 {
            continue;
        }
        let mut center = sum_pos / sum_w;
        // Gently anchor stationary emitters toward their owner transform to damp centroid jitter.
        if let Some(m) = owner.and_then(|o| o.matrix) {
            let anchor = scene::position([m[3][0], m[3][1], m[3][2]]);
            if center.distance_squared(anchor) < 100.0 {
                center = center.lerp(anchor, 0.45);
            }
        }
        let rgb = sum_rgb / sum_w;
        let avg_size = sum_size / live_count as f32;
        let intensity = (0.38 + (live_count as f32).sqrt() * 0.14).clamp(0.40, 1.15);
        let range = (18.0 + avg_size * 2.5 + (live_count as f32).sqrt() * 1.5).clamp(20.0, 34.0);
        let proximity = focus.map_or(1.0, |f| 1.0 / (1.0 + center.distance_squared(f) * 0.002));
        let hysteresis = if state.selected.contains(&emitter_id) {
            1.35
        } else {
            1.0
        };
        let score = sum_w * proximity * hysteresis;
        active_ids.insert(emitter_id);

        state
            .lights
            .entry(emitter_id)
            .and_modify(|entry| {
                entry.position = entry.position.lerp(center, smooth);
                entry.rgb = entry.rgb.lerp(rgb, smooth);
                entry.intensity += (intensity - entry.intensity) * smooth;
                entry.range += (range - entry.range) * smooth;
                entry.fade += (1.0 - entry.fade) * fade_in;
                entry.score = score;
            })
            .or_insert(SmoothedLight {
                position: center,
                rgb,
                intensity,
                range,
                fade: fade_in.max(0.2),
                score,
            });
    }

    // Smoothly fade out inactive emitters instead of cutting them off in a single frame.
    state.lights.retain(|id, entry| {
        if !active_ids.contains(id) {
            entry.fade *= fade_out;
            entry.score *= fade_out;
        }
        entry.fade > 0.015
    });

    let mut ranked: Vec<(u32, SmoothedLight)> = state
        .lights
        .iter()
        .map(|(&id, &light)| (id, light))
        .collect();
    ranked.sort_by(|a, b| b.1.score.total_cmp(&a.1.score));

    state.selected.clear();
    for (id, light) in ranked.into_iter().take(free.min(3)) {
        state.selected.insert(id);
        let gain = light.intensity * light.fade;
        let slot = lighting.counts.x as usize;
        lighting.lamps[slot] = fixed::Lamp {
            position: light.position.extend(light.range),
            direction: Vec4::new(0., -1., 0., 1.),
            color: Vec4::new(
                (light.rgb.x * gain).min(1.4),
                (light.rgb.y * gain).min(1.4),
                (light.rgb.z * gain).min(1.4),
                1.0,
            ),
            attenuation: Vec4::new(1.0, 0.05, 0.008, 1.0),
        };
        lighting.counts.x += 1;
    }
}

fn is_lantern_glass_material(source: &SceneResource, mat_local: u32) -> bool {
    if let Some(obj) = source.objects.get(mat_local as usize)
        && String::from_utf8_lossy(&obj.name)
            .to_ascii_lowercase()
            .contains("laterne_glas")
    {
        return true;
    }
    if let Some(mat) = source.material(mat_local)
        && let Some(tex_id) = mat.texture
        && let Some(tex) = source.texture(tex_id)
        && let Some(file) = tex.files.first()
        && String::from_utf8_lossy(file)
            .to_ascii_lowercase()
            .contains("laterne_glas")
    {
        return true;
    }
    false
}

fn extract_mesh_lantern_centers(source: &SceneResource, mesh_local: u32) -> Vec<[f32; 3]> {
    let Some(mesh) = source.meshes.get(&mesh_local) else {
        return Vec::new();
    };
    let mut glass_slots = Vec::new();
    for (slot, mat_id) in mesh.materials.iter().enumerate() {
        if let Some(mat_local) = mat_id
            && is_lantern_glass_material(source, *mat_local)
        {
            glass_slots.push(slot as u16);
        }
    }
    if glass_slots.is_empty() {
        return Vec::new();
    }
    let mut vertices = HashSet::new();
    for (tri, &mat_idx) in mesh.triangles.iter().zip(&mesh.material_indices) {
        if glass_slots.contains(&mat_idx) {
            vertices.extend(*tri);
        }
    }
    let mut clusters: Vec<([f32; 3], u32)> = Vec::new();
    for vi in vertices {
        let Some(&p) = mesh.positions.get(vi as usize) else {
            continue;
        };
        let mut merged = false;
        for (sum, count) in &mut clusters {
            let inv = 1.0 / *count as f32;
            let dx = p[0] - sum[0] * inv;
            let dy = p[1] - sum[1] * inv;
            let dz = p[2] - sum[2] * inv;
            if dx * dx + dy * dy + dz * dz < 16.0 {
                sum[0] += p[0];
                sum[1] += p[1];
                sum[2] += p[2];
                *count += 1;
                merged = true;
                break;
            }
        }
        if !merged {
            clusters.push((p, 1));
        }
    }
    clusters
        .into_iter()
        .map(|(sum, count)| {
            let inv = 1.0 / count as f32;
            [sum[0] * inv, sum[1] * inv, sum[2] * inv]
        })
        .collect()
}

fn transform_ck_point(matrix: [[f32; 4]; 4], p: [f32; 3]) -> Vec3 {
    let wx = p[0] * matrix[0][0] + p[1] * matrix[1][0] + p[2] * matrix[2][0] + matrix[3][0];
    let wy = p[0] * matrix[0][1] + p[1] * matrix[1][1] + p[2] * matrix[2][1] + matrix[3][1];
    let wz = p[0] * matrix[0][2] + p[1] * matrix[1][2] + p[2] * matrix[2][2] + matrix[3][2];
    scene::position([wx, wy, wz])
}

fn push_ranked_lantern_lights(
    lighting: &mut fixed::Lighting,
    mut positions: Vec<Vec3>,
    focus: Option<Vec3>,
) {
    let free = lighting
        .lamps
        .len()
        .saturating_sub(lighting.counts.x as usize);
    if free == 0 || positions.is_empty() {
        return;
    }
    if let Some(focus) = focus {
        positions.retain(|p| p.distance_squared(focus) <= 150.0 * 150.0);
        positions.sort_by(|a, b| {
            a.distance_squared(focus)
                .total_cmp(&b.distance_squared(focus))
        });
    }
    for pos in positions.into_iter().take(free.min(MAX_LANTERN_LIGHTS)) {
        let slot = lighting.counts.x as usize;
        lighting.lamps[slot] = fixed::Lamp {
            position: pos.extend(LANTERN_LIGHT_RANGE),
            direction: Vec4::new(0., -1., 0., 1.),
            color: LANTERN_LIGHT_COLOR,
            attenuation: LANTERN_LIGHT_ATTENUATION,
        };
        lighting.counts.x += 1;
    }
}

fn add_live_lantern_lights(
    lighting: &mut fixed::Lighting,
    scene: &ballance_host::scene::SceneContext,
    entities: &[u32],
    focus: Option<Vec3>,
    revision: u64,
    cache: &mut LanternLightCache,
) {
    if cache.revision != revision {
        cache.revision = revision;
        cache.mesh_lanterns.clear();
    }
    let mut positions = Vec::new();
    for &id in entities {
        let Ok(object) = scene.object(id) else {
            continue;
        };
        if object.hidden {
            continue;
        }
        let (Some(matrix), Some(mesh_id)) = (object.matrix, object.current_mesh) else {
            continue;
        };
        let Ok(mesh_obj) = scene.object(mesh_id) else {
            continue;
        };
        let Some(res) = scene.resources.get(&mesh_obj.resource) else {
            continue;
        };
        let key = (Arc::as_ptr(&res.source) as usize, mesh_obj.local);
        let locals = cache
            .mesh_lanterns
            .entry(key)
            .or_insert_with(|| extract_mesh_lantern_centers(&res.source, mesh_obj.local));
        for &local_pos in locals.iter() {
            positions.push(transform_ck_point(matrix, local_pos));
        }
    }
    push_ranked_lantern_lights(lighting, positions, focus);
}

fn add_preview_lantern_lights(
    lighting: &mut fixed::Lighting,
    pack: &ballance_core::resources::ResourcePack,
    level: u8,
    focus: Option<Vec3>,
    revision: u64,
    cache: &mut LanternLightCache,
) {
    if cache.revision != revision {
        cache.revision = revision;
        cache.mesh_lanterns.clear();
    }
    let Ok(source) = pack.resource(&format!("Level_{level:02}")) else {
        return;
    };
    let mut positions = Vec::new();
    for (&id, entity) in &source.entities {
        if source.hidden(id) {
            continue;
        }
        let Some(mesh_local) = entity.current_mesh else {
            continue;
        };
        let key = (Arc::as_ptr(&source) as usize, mesh_local);
        let locals = cache
            .mesh_lanterns
            .entry(key)
            .or_insert_with(|| extract_mesh_lantern_centers(&source, mesh_local));
        for &local_pos in locals.iter() {
            positions.push(transform_ck_point(entity.world_matrix, local_pos));
        }
    }
    push_ranked_lantern_lights(lighting, positions, focus);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn preview_lantern_lights_emit_yellow_point_lights_for_level_and_menu() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let pack = ballance_core::resources::ResourcePack::load_native_level(&root, 1).unwrap();
        let mut lighting = fixed::Lighting::default();
        let mut cache = LanternLightCache::default();
        add_preview_lantern_lights(&mut lighting, &pack, 1, None, 1, &mut cache);
        assert_eq!(lighting.counts.x as usize, MAX_LANTERN_LIGHTS);
        for i in 0..MAX_LANTERN_LIGHTS {
            let lamp = lighting.lamps[i];
            assert_eq!(lamp.direction.w, 1.0);
            assert!(lamp.color.x > lamp.color.y && lamp.color.y > lamp.color.z * 3.0);
            assert_eq!(lamp.position.w, LANTERN_LIGHT_RANGE);
        }

        // MenuLevel has 2 lanterns on I_Tower_Mesh
        let menu_pack = ballance_core::resources::ResourcePack::load_menu_assets(&root).unwrap();
        let menu_src = menu_pack.resource("MenuLevel").unwrap();
        let mut total = 0;
        for (&id, entity) in &menu_src.entities {
            if !menu_src.hidden(id)
                && let Some(mesh_local) = entity.current_mesh
            {
                total += extract_mesh_lantern_centers(&menu_src, mesh_local).len();
            }
        }
        assert_eq!(total, 2);
    }
}
