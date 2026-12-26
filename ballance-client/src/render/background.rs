//! TT Sky is rendered in the main 3D view at the reverse-Z far plane with
//! widened projection and rotation-only parallax. Face names come from
//! Levelinit's AllLevel.
use super::{RenderAssets, fixed, scene::SceneView};
use ballance_core::resources::ResourcePack;
use ballance_host::assets::{geometry::Mesh as CkMesh, table::Cell};
use ballance_host::scene::SceneContext;
use bevy::prelude::*;
use bevy::{
    camera::{CameraProjection, visibility::RenderLayers},
    image::ImageAddressMode,
    mesh::Indices,
    render::render_resource::PrimitiveTopology,
};

#[derive(Default)]
pub struct SkyView {
    entities: Vec<Entity>,
    key: String,
    mesh: Option<CkMesh>,
    pub(crate) horizon: Vec3,
}
#[derive(Clone, Copy)]
struct Settings {
    sides: usize,
    top: bool,
    bottom: bool,
    radius: f32,
    height: f32,
    y: f32,
    distortion: f32,
}
fn sky_operands(
    r: &ballance_host::assets::scene::SceneResource,
) -> Option<&ballance_host::binding::Operands> {
    r.actions(ballance_host::binding::Effect::Sky, None)
        .next()
        .map(|(_, args)| args)
}

fn settings(pack: &ResourcePack) -> Option<Settings> {
    let r = pack.resource("Gameplay").ok()?;
    let b = sky_operands(&r)?;
    let input = |i: usize| r.parameters.value(*b.input_parameters.get(i)?).ok();
    let local = |i: usize| r.parameters.value(*b.local_parameters.get(i)?).ok();
    let sides = usize::try_from(local(0)?.as_int().ok()?).ok()?;
    let radius = input(3)?.float().ok()?;
    let height = if input(4)?.boolean().ok()? {
        2. * radius * (std::f32::consts::PI / sides as f32).sin()
    } else {
        input(5)?.float().ok()?
    };
    Some(Settings {
        sides,
        top: local(1)?.boolean().ok()?,
        bottom: local(2)?.boolean().ok()?,
        radius,
        height,
        y: input(6)?.float().ok()?,
        distortion: input(0)?.as_scalar().ok()?,
    })
}
fn build(s: Settings) -> CkMesh {
    let mut mesh = CkMesh {
        flags: 0x82,
        positions: vec![],
        normals: vec![],
        uvs: vec![],
        colors: vec![],
        triangles: vec![],
        material_indices: vec![],
        materials: vec![],
    };
    for side in 0..s.sides {
        let a =
            2. * std::f32::consts::PI * side as f32 / s.sides as f32 + 1.25 * std::f32::consts::PI;
        let b = a + 2. * std::f32::consts::PI / s.sides as f32;
        let (x, z, u, v) = (
            a.cos() * s.radius,
            a.sin() * s.radius,
            b.cos() * s.radius,
            b.sin() * s.radius,
        );
        let (top, bottom) = (s.y + s.height * 0.5, s.y - s.height * 0.5);
        let i = mesh.positions.len() as u16;
        mesh.positions
            .extend([[x, bottom, z], [u, bottom, v], [u, top, v], [x, top, z]]);
        mesh.uvs.extend([[1., 1.], [0., 1.], [0., 0.], [1., 0.]]);
        mesh.triangles
            .extend([[i + 2, i, i + 1], [i + 2, i + 3, i]]);
        mesh.material_indices.extend([side as u16; 2]);
        let uv = |x: f32, z: f32| {
            let scale = std::f32::consts::FRAC_PI_4.sin() / (x * x + z * z).sqrt();
            [x * scale + 0.5, -z * scale + 0.5]
        };
        if s.top {
            let i = mesh.positions.len() as u16;
            mesh.positions
                .extend([[x, top, z], [u, top, v], [0., top, 0.]]);
            mesh.uvs.extend([uv(x, z), uv(u, v), [0.5, 0.5]]);
            mesh.triangles.push([i, i + 1, i + 2]);
            mesh.material_indices.push(s.sides as u16);
        }
        if s.bottom {
            let i = mesh.positions.len() as u16;
            mesh.positions
                .extend([[x, bottom, z], [0., bottom, 0.], [u, bottom, v]]);
            mesh.uvs.extend([uv(x, z), [0.5, 0.5], uv(u, v)]);
            mesh.triangles.push([i, i + 1, i + 2]);
            mesh.material_indices
                .push((s.sides + usize::from(s.top)) as u16);
        }
    }
    mesh.colors.resize(mesh.positions.len(), [1.; 4]);
    mesh
}

pub(super) fn sky_faces(prefix: &[u8]) -> [String; 5] {
    let name = String::from_utf8_lossy(prefix);
    ["Back", "Right", "Front", "Left", "Down"].map(|face| format!("Textures/sky/{name}_{face}.bmp"))
}

fn face_indices(mesh: &CkMesh, slot: u32) -> Vec<u32> {
    mesh.triangles
        .iter()
        .zip(&mesh.material_indices)
        .filter(|(_, index)| {
            if mesh.materials.is_empty() {
                u32::from(**index) == slot
            } else {
                // Runtime meshes reserve material index 0 for the null slot;
                // resolve the slot table instead of treating indices as faces.
                mesh.materials.get(**index as usize) == Some(&Some(slot))
            }
        })
        .flat_map(|(t, _)| [t[0] as u32, t[2] as u32, t[1] as u32])
        .collect()
}

pub struct SkyScene<'a> {
    pub pack: &'a ResourcePack,
    pub level: u8,
    pub assets_path: &'a std::path::Path,
    pub live: Option<(&'a SceneContext, &'a [u32])>,
}

impl SkyView {
    fn clear(&mut self, commands: &mut Commands) {
        for entity in self.entities.drain(..) {
            commands.entity(entity).despawn();
        }
        self.key.clear();
        self.horizon = Vec3::ZERO;
    }

    pub fn sync(
        &mut self,
        scene_view: &mut SceneView,
        scene: Option<SkyScene<'_>>,
        viewport_aspect: f32,
        main: Option<(&Transform, &Projection)>,
        commands: &mut Commands,
        assets: RenderAssets<'_>,
    ) -> Mat4 {
        let RenderAssets {
            meshes,
            materials,
            images,
        } = assets;
        let Some(SkyScene {
            pack,
            level,
            assets_path,
            live,
        }) = scene
        else {
            self.clear(commands);
            return Mat4::IDENTITY;
        };
        let static_settings = settings(pack);
        let Some(Cell::String(prefix)) = fixed::level_cell(pack, level, b"Sky") else {
            self.clear(commands);
            return Mat4::IDENTITY;
        };
        let key = format!(
            "{}:{level}:{}",
            assets_path.display(),
            String::from_utf8_lossy(&prefix)
        );
        let mut live_mesh: Option<&ballance_host::assets::geometry::Mesh> = None;
        let mut distortion = static_settings.map_or(1.0, |s| s.distortion);
        if let Some((scene, skies)) = live {
            // A running sky controller supplies its own geometry, colour and distortion.
            // Prefer Gameplay's background over the previous menu's sky.
            for &id in skies {
                let Ok(o) = scene.object(id) else {
                    continue;
                };
                if o.hidden {
                    continue;
                }
                if !o.properties.contains_key("sky_distortion")
                    && scene
                        .resources
                        .get(&o.resource)
                        .is_none_or(|r| sky_operands(&r.source).is_none())
                {
                    continue;
                }
                if o.resource.to_ascii_lowercase().contains("menu") {
                    continue;
                }
                if let Some((mesh, _)) = o
                    .current_mesh
                    .and_then(|id| scene.generated_meshes.get(&id))
                {
                    live_mesh = Some(mesh);
                    distortion = o
                        .properties
                        .get("sky_distortion")
                        .and_then(|value| value.as_scalar().ok())
                        .unwrap_or(distortion);
                }
            }
        }
        let owned_fallback;
        let data = if let Some(mesh) = live_mesh {
            mesh
        } else if let Some(s) = static_settings {
            owned_fallback = build(s);
            &owned_fallback
        } else {
            self.clear(commands);
            return Mat4::IDENTITY;
        };
        if self.key != key || self.mesh.as_ref() != Some(data) {
            self.clear(commands);
            // TT Sky has no zenith texture. The four horizon faces supply
            // the colour of the diffuse sky, independent of camera rotation.
            let mut horizon = Vec3::ZERO;
            let mut samples = 0u32;
            for (slot, path) in sky_faces(&prefix).iter().enumerate() {
                let indices = face_indices(data, slot as u32);
                if indices.is_empty() {
                    continue;
                }
                let texture = scene_view.image_file(
                    path.as_bytes(),
                    None,
                    images,
                    ImageAddressMode::ClampToEdge,
                );
                if slot < 4
                    && let Some(image) = texture.as_ref().and_then(|id| images.get(id))
                {
                    horizon += Vec3::from_array(super::rt::sample_average_rgb(image));
                    samples += 1;
                }
                let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, default());
                mesh.insert_attribute(
                    Mesh::ATTRIBUTE_POSITION,
                    data.positions
                        .iter()
                        .map(|p| [p[0], p[1], -p[2]])
                        .collect::<Vec<_>>(),
                );
                mesh.insert_attribute(
                    Mesh::ATTRIBUTE_NORMAL,
                    vec![[0., 1., 0.]; data.positions.len()],
                );
                mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, data.uvs.clone());
                mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, data.colors.clone());
                mesh.insert_indices(Indices::U32(indices));
                let material = materials.add(fixed::FixedMaterial::sky(texture));
                let entity = commands
                    .spawn((
                        Mesh3d(meshes.add(mesh)),
                        fixed::FixedMaterial3d(material),
                        Transform::IDENTITY,
                        RenderLayers::layer(0),
                        bevy::camera::visibility::NoFrustumCulling,
                    ))
                    .id();
                self.entities.push(entity);
            }
            self.horizon = horizon / samples.max(1) as f32;
            self.key = key;
            self.mesh = Some(data.clone());
        }
        if let Some((view, Projection::Perspective(p))) = main {
            // Render the sky around the origin with only the view rotation and widened FOV.
            let aspect = viewport_aspect.max(0.1);
            let next = PerspectiveProjection {
                fov: sky_fov(p.fov, aspect, distortion),
                aspect_ratio: aspect,
                near: 1.,
                far: 200.,
                ..default()
            };
            return next.get_clip_from_view() * Mat4::from_quat(view.rotation.conjugate());
        }
        Mat4::IDENTITY
    }
}
fn sky_fov(vertical: f32, aspect: f32, distortion: f32) -> f32 {
    let horizontal = 2. * ((vertical * 0.5).tan() * aspect).atan();
    let widened = horizontal + distortion * (std::f32::consts::PI - horizontal);
    2. * ((widened * 0.5).tan() / aspect).atan()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn original_sky_settings_and_all_level_faces_are_available() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
        let pack = ResourcePack::load(&root).unwrap();
        let s = settings(&pack).expect("Gameplay TT Sky parameters");
        assert_eq!(s.sides, 4);
        assert!(!s.top && s.bottom);
        for level in 1..=13 {
            let Some(Cell::String(prefix)) = fixed::level_cell(&pack, level, b"Sky") else {
                panic!("level {level} sky");
            };
            for face in ["Back", "Right", "Front", "Left", "Down"] {
                assert!(
                    root.join(format!(
                        "Textures/sky/{}_{face}.bmp",
                        String::from_utf8_lossy(&prefix)
                    ))
                    .is_file()
                );
            }
        }
    }
    #[test]
    fn sky_has_four_sides_and_a_bottom_without_a_fake_top() {
        let mesh = build(Settings {
            sides: 4,
            top: false,
            bottom: true,
            radius: 100.,
            height: std::f32::consts::SQRT_2 * 100.,
            y: 0.,
            distortion: 0.15,
        });
        assert_eq!(mesh.positions.len(), 28);
        assert_eq!(mesh.triangles.len(), 12);
        assert_eq!(mesh.material_indices, [0, 0, 4, 1, 1, 4, 2, 2, 4, 3, 3, 4]);
        assert_eq!(
            (0..5)
                .map(|slot| face_indices(&mesh, slot).len())
                .collect::<Vec<_>>(),
            [6, 6, 6, 6, 12]
        );
        assert!(sky_fov(0.8, 16. / 9., 0.15) > 0.8);
    }
}
