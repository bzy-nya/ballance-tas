use super::fixed::{DrawState, FixedMaterial};
use super::movie::Movie;
use ballance_core::{Error, Result};
use bevy::{
    asset::RenderAssetUsages,
    image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor},
    mesh::Indices,
    prelude::*,
    render::render_resource::{Extent3d, PrimitiveTopology, TextureDimension, TextureFormat},
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};
use virtools_runtime::assets::scene::SceneResource;
use virtools_runtime::context::SceneContext;

/// CK is left-handed, Y-up, with row vectors. Reflect Z on both sides;
/// translation stays in native game units and never enters core in this form.
pub fn transform(matrix: [[f32; 4]; 4]) -> Transform {
    let ck = Mat4::from_cols_array_2d(&matrix);
    let reflect = Mat4::from_scale(Vec3::new(1., 1., -1.));
    Transform::from_matrix(reflect * ck * reflect)
}
pub fn position(p: [f32; 3]) -> Vec3 {
    Vec3::new(p[0], p[1], -p[2])
}

fn rgba_image([width, height]: [u32; 2], rgba: Vec<u8>, address: ImageAddressMode) -> Image {
    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        rgba,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: address,
        address_mode_v: address,
        ..ImageSamplerDescriptor::linear()
    });
    image
}

#[derive(Component)]
pub struct GameMesh;
#[derive(Default)]
pub struct SceneView {
    mesh_cache: HashMap<(String, u32), Vec<(Handle<Mesh>, Handle<FixedMaterial>)>>,
    geometry_cache: HashMap<(usize, u32), CachedGeometry>,
    images: HashMap<(PathBuf, Option<[u8; 3]>, u8, bool), Handle<Image>>,
    movies: HashMap<u32, MovieImage>,
    files: HashMap<String, PathBuf>,
    objects: HashMap<u32, DrawObject>,
    pub warnings: Vec<String>,
    pub triangles: usize,
    pub visible: usize,
    generation: SceneGeneration,
    generated: HashMap<u32, CachedGeneratedMesh>,
    live_materials: HashMap<AssetId<FixedMaterial>, LiveMaterial>,
    frame: u64,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SceneGeneration {
    pub revision: u64,
    pub level: u8,
    pub live: bool,
}
struct DrawObject {
    mesh: Option<u32>,
    entities: Vec<Entity>,
    materials: Vec<Handle<FixedMaterial>>,
    pose: ([[f32; 4]; 4], bool),
    state: DrawState,
    frame: u64,
}
struct CachedGeneratedMesh {
    mesh: virtools_runtime::assets::geometry::Mesh,
    materials: Vec<Option<u32>>,
}
struct MovieImage {
    file: Vec<u8>,
    decoded: Option<(Movie, Handle<Image>)>,
}
struct CachedGeometry {
    // Keep pointer identity valid while the imported GPU geometry is cached.
    _source: Arc<SceneResource>,
    parts: Vec<Handle<Mesh>>,
}
#[derive(Clone)]
struct LiveMaterial {
    source: u32,
    base: FixedMaterial,
    state: DrawState,
}
#[derive(Clone)]
pub struct MaterialBinding {
    pub source: Arc<SceneResource>,
    pub local: u32,
    pub global: u32,
}
pub(crate) struct GeneratedMesh<'a> {
    pub mesh: &'a virtools_runtime::assets::geometry::Mesh,
    pub materials: Vec<Option<MaterialBinding>>,
}
pub(crate) struct VisualObject<'a> {
    pub id: u32,
    pub resource: Cow<'a, str>,
    pub source: &'a Arc<SceneResource>,
    pub mesh: Option<u32>,
    pub matrix: [[f32; 4]; 4],
    pub hidden: bool,
    pub generated: Option<GeneratedMesh<'a>>,
    pub state: DrawState,
}

impl SceneView {
    pub fn drain_entities(&mut self) -> Vec<Entity> {
        self.movies.clear();
        self.objects
            .drain()
            .flat_map(|(_, object)| object.entities)
            .collect()
    }
    pub fn new(root: &Path) -> Result<Self> {
        fn collect(root: &Path, dir: &Path, files: &mut HashMap<String, PathBuf>) -> Result<()> {
            let mut entries = std::fs::read_dir(dir)
                .map_err(|e| Error(e.to_string()))?
                .collect::<std::io::Result<Vec<_>>>()
                .map_err(|e| Error(e.to_string()))?;
            entries.sort_by_key(|e| e.file_name());
            for file in entries {
                if file.file_type().map_err(|e| Error(e.to_string()))?.is_dir() {
                    collect(root, &file.path(), files)?;
                } else {
                    files.insert(
                        file.path()
                            .strip_prefix(root)
                            .unwrap()
                            .to_string_lossy()
                            .replace('\\', "/")
                            .to_ascii_lowercase(),
                        file.path(),
                    );
                    files
                        .entry(file.file_name().to_string_lossy().to_ascii_lowercase())
                        .or_insert(file.path());
                }
            }
            Ok(())
        }
        let mut s = Self::default();
        collect(root, root, &mut s.files)?;
        Ok(s)
    }
    pub(super) fn warn(&mut self, why: String) {
        if !self.warnings.contains(&why) {
            self.warnings.push(why);
        }
    }
    pub(super) fn image(
        &mut self,
        scene: &SceneResource,
        id: u32,
        images: &mut Assets<Image>,
        address: ImageAddressMode,
    ) -> Option<Handle<Image>> {
        let texture = match scene.texture(id) {
            Ok(Some(t)) => t,
            Ok(None) => return None,
            Err(e) => {
                self.warn(e.to_string());
                return None;
            }
        };
        self.image_file(
            texture.files.first()?,
            texture.transparent_color,
            images,
            address,
        )
    }
    pub(super) fn image_file(
        &mut self,
        name: &[u8],
        transparent: Option<[u8; 3]>,
        images: &mut Assets<Image>,
        address: ImageAddressMode,
    ) -> Option<Handle<Image>> {
        self.load_image(name, transparent, images, address, false)
    }
    pub(super) fn overlay_image(
        &mut self,
        scene: &SceneContext,
        id: u32,
        images: &mut Assets<Image>,
    ) -> Option<Handle<Image>> {
        let object = scene.object(id).ok()?;
        let slot = object
            .properties
            .get("current_slot")
            .and_then(|value| value.as_int().ok())
            .and_then(|slot| usize::try_from(slot).ok())
            .unwrap_or(0);
        if let Some(file) = object
            .properties
            .get("movie_file")
            .and_then(|value| value.string().ok())
            && let Some(image) = self.movie_image(scene, id, file, slot, images)
        {
            return Some(image);
        }
        let texture = scene
            .resources
            .get(&object.resource)?
            .source
            .texture(object.local)
            .ok()??;
        let filename = object
            .properties
            .get(&format!("texture_file:{slot}"))
            .and_then(|value| value.string().ok())
            .or_else(|| texture.files.get(slot).map(Vec::as_slice))
            .filter(|name| !name.is_empty())?;
        self.load_image(
            filename,
            texture.transparent_color,
            images,
            ImageAddressMode::ClampToEdge,
            true,
        )
    }
    fn movie_image(
        &mut self,
        scene: &SceneContext,
        id: u32,
        file: &[u8],
        slot: usize,
        images: &mut Assets<Image>,
    ) -> Option<Handle<Image>> {
        if self.movies.get(&id).is_none_or(|movie| movie.file != file) {
            let decoded = scene
                .system
                .file(file)
                .and_then(Movie::load)
                .and_then(|mut movie| {
                    let mut rgba = Vec::new();
                    movie.frame(slot, &mut rgba)?;
                    let image = rgba_image(movie.size(), rgba, ImageAddressMode::ClampToEdge);
                    Some((movie, images.add(image)))
                });
            if decoded.is_none() {
                self.warn(format!(
                    "Could not decode movie texture: {}",
                    String::from_utf8_lossy(file)
                ));
            }
            self.movies.insert(
                id,
                MovieImage {
                    file: file.to_vec(),
                    decoded,
                },
            );
        }
        let entry = self.movies.get_mut(&id)?;
        let (movie, image) = entry.decoded.as_mut()?;
        if movie.current_slot() != Some(slot)
            && movie
                .frame(slot, images.get_mut(image.id())?.data.as_mut()?)
                .is_none()
        {
            entry.decoded = None;
            self.warn(format!(
                "Could not decode movie texture frame {slot}: {}",
                String::from_utf8_lossy(file)
            ));
            return None;
        }
        Some(image.clone())
    }
    fn load_image(
        &mut self,
        name: &[u8],
        transparent: Option<[u8; 3]>,
        images: &mut Assets<Image>,
        address: ImageAddressMode,
        premultiplied: bool,
    ) -> Option<Handle<Image>> {
        let normalized = String::from_utf8_lossy(name)
            .replace('\\', "/")
            .to_ascii_lowercase();
        let key = normalized.trim_start_matches("../");
        let key = if self.files.contains_key(key) {
            key
        } else {
            key.rsplit('/').next()?
        };
        let Some(path) = self.files.get(key).cloned() else {
            self.warn(format!("Missing texture: {key}"));
            return None;
        };
        let key = (path.clone(), transparent, address as u8, premultiplied);
        if let Some(h) = self.images.get(&key) {
            return Some(h.clone());
        }
        let mut pixels = match image::open(&path) {
            Ok(i) => i.into_rgba8(),
            Err(e) => {
                self.warn(format!("{}: {e}", path.display()));
                return None;
            }
        };
        if let Some(color) = transparent {
            for p in pixels.pixels_mut() {
                if p.0[..3] == color {
                    p.0[3] = 0;
                }
            }
        }
        if premultiplied {
            // egui blends user textures with premultiplied alpha. Multiply in
            // linear space before the GPU filters these sRGB atlas pixels.
            for pixel in pixels.pixels_mut() {
                let [r, g, b, a] = pixel.0;
                if a == 0 {
                    pixel.0 = [0; 4];
                } else if a < 255 {
                    let rgba = LinearRgba::from(Srgba::rgba_u8(r, g, b, a));
                    let color = Srgba::from(LinearRgba::new(
                        rgba.red * rgba.alpha,
                        rgba.green * rgba.alpha,
                        rgba.blue * rgba.alpha,
                        rgba.alpha,
                    ));
                    pixel.0 = [color.red, color.green, color.blue, color.alpha]
                        .map(|channel| (channel * 255.).round() as u8);
                }
            }
        }
        let size = [pixels.width(), pixels.height()];
        let h = images.add(rgba_image(size, pixels.into_raw(), address));
        self.images.insert(key, h.clone());
        Some(h)
    }
    fn parts(
        &mut self,
        namespace: &str,
        source: &Arc<SceneResource>,
        mesh: u32,
        generated: Option<&GeneratedMesh<'_>>,
        live: Option<&SceneContext>,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<FixedMaterial>,
        images: &mut Assets<Image>,
    ) -> Vec<(Handle<Mesh>, Handle<FixedMaterial>)> {
        let key = (namespace.to_owned(), mesh);
        if let Some(parts) = self.mesh_cache.get(&key) {
            return parts.clone();
        }
        let Some(data) = generated
            .map(|g| g.mesh)
            .or_else(|| source.meshes.get(&mesh))
        else {
            self.warn(format!("Missing mesh {namespace}:{mesh}"));
            return vec![];
        };
        if data.flags & 2 == 0 {
            self.mesh_cache.insert(key, vec![]);
            return vec![];
        }
        let mut groups: BTreeMap<u16, Vec<u32>> = BTreeMap::new();
        for (triangle, material) in data.triangles.iter().zip(&data.material_indices) {
            // Reflection changes handedness, so reverse triangle winding.
            groups.entry(*material).or_default().extend([
                triangle[0] as u32,
                triangle[2] as u32,
                triangle[1] as u32,
            ]);
        }
        let mut parts = Vec::new();
        let geometry_key = (Arc::as_ptr(source) as usize, mesh);
        let cached = generated
            .is_none()
            .then(|| self.geometry_cache.get(&geometry_key))
            .flatten()
            .map(|g| g.parts.clone());
        let mut geometry = Vec::new();
        for (part_index, (slot, indices)) in groups.into_iter().enumerate() {
            self.triangles += indices.len() / 3;
            let mesh = if let Some(handle) = cached.as_ref().and_then(|parts| parts.get(part_index))
            {
                handle.clone()
            } else {
                let mut mesh = Mesh::new(
                    PrimitiveTopology::TriangleList,
                    RenderAssetUsages::default(),
                );
                mesh.insert_attribute(
                    Mesh::ATTRIBUTE_POSITION,
                    data.positions
                        .iter()
                        .map(|p| [p[0], p[1], -p[2]])
                        .collect::<Vec<_>>(),
                );
                if data.uvs.len() == data.positions.len() {
                    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, data.uvs.clone());
                }
                if data.flags & 0x80 != 0 && data.colors.len() == data.positions.len() {
                    mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, data.colors.clone());
                }
                mesh.insert_indices(Indices::U32(indices));
                if data.normals.len() == data.positions.len() {
                    mesh.insert_attribute(
                        Mesh::ATTRIBUTE_NORMAL,
                        data.normals
                            .iter()
                            .map(|n| [n[0], n[1], -n[2]])
                            .collect::<Vec<_>>(),
                    );
                } else {
                    mesh.compute_smooth_normals();
                }
                meshes.add(mesh)
            };
            geometry.push(mesh.clone());
            let mut material = FixedMaterial::default();
            let mut live_id = None;
            material.surface.settings.y = f32::from(data.flags & 0x80 != 0);
            if let Some(id) = data.materials.get(slot as usize).copied().flatten() {
                let (material_source, id) = if let Some(g) = generated {
                    let Some(binding) = g.materials.get(id as usize).and_then(Option::as_ref)
                    else {
                        continue;
                    };
                    live_id = Some(binding.global);
                    (binding.source.as_ref(), binding.local)
                } else {
                    live_id = live.and_then(|scene| scene.resolve(namespace, id).ok());
                    (source.as_ref(), id)
                };
                let (material_source, id) = live_id
                    .and_then(|id| live?.object(id).ok())
                    .and_then(|o| {
                        live?
                            .resources
                            .get(&o.resource)
                            .map(|r| (r.source.as_ref(), o.local))
                    })
                    .unwrap_or((material_source, id));
                match material_source.material(id) {
                    Ok(Some(m)) => {
                        material = FixedMaterial::authored(&m, data.flags & 0x80 != 0);
                        let address = match m.modes >> 28 {
                            2 => ImageAddressMode::MirrorRepeat,
                            3 | 4 => ImageAddressMode::ClampToEdge,
                            _ => ImageAddressMode::Repeat,
                        };
                        material.texture = m
                            .texture
                            .and_then(|id| self.image(material_source, id, images, address));
                        material.color_key(
                            m.texture
                                .and_then(|id| material_source.texture(id).ok().flatten())
                                .is_some_and(|t| t.transparent_color.is_some()),
                        );
                    }
                    Ok(None) => {}
                    Err(e) => self.warn(format!("Material {namespace}:{id}: {e}")),
                }
            }
            let handle = materials.add(material.clone());
            if let Some(source) = live_id {
                self.live_materials.insert(
                    handle.id(),
                    LiveMaterial {
                        source,
                        base: material,
                        state: DrawState::default(),
                    },
                );
            }
            parts.push((mesh, handle));
        }
        if generated.is_none() {
            self.geometry_cache
                .entry(geometry_key)
                .or_insert_with(|| CachedGeometry {
                    _source: source.clone(),
                    parts: geometry,
                });
        }
        self.mesh_cache.insert(key, parts.clone());
        parts
    }
    pub(crate) fn sync<'a>(
        &mut self,
        generation: SceneGeneration,
        objects: impl IntoIterator<Item = VisualObject<'a>>,
        live: Option<&SceneContext>,
        commands: &mut Commands,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<FixedMaterial>,
        images: &mut Assets<Image>,
    ) {
        if self.generation != generation {
            self.mesh_cache.clear();
            self.live_materials.clear();
            self.triangles = 0;
            self.generated.clear();
            for (_, draw) in self.objects.drain() {
                for entity in draw.entities {
                    commands.entity(entity).despawn();
                }
            }
            self.generation = generation;
        }
        self.frame = self.frame.wrapping_add(1);
        let frame = self.frame;
        self.visible = 0;
        for object in objects {
            if let Some(g) = &object.generated {
                let changed = self.generated.get(&object.id).is_none_or(|old| {
                    &old.mesh != g.mesh
                        || old
                            .materials
                            .iter()
                            .copied()
                            .ne(g.materials.iter().map(|m| m.as_ref().map(|m| m.global)))
                });
                if changed {
                    let compatible = self.generated.get(&object.id).is_some_and(|old| {
                        old.mesh.flags == g.mesh.flags
                            && old.mesh.positions.len() == g.mesh.positions.len()
                            && old.mesh.triangles == g.mesh.triangles
                            && old.mesh.materials == g.mesh.materials
                            && old.mesh.material_indices == g.mesh.material_indices
                            && old
                                .materials
                                .iter()
                                .copied()
                                .eq(g.materials.iter().map(|m| m.as_ref().map(|m| m.global)))
                    });
                    let key = object.mesh.map(|id| (object.resource.to_string(), id));
                    if compatible
                        && key
                            .as_ref()
                            .is_some_and(|key| self.mesh_cache.contains_key(key))
                    {
                        for (handle, _) in &self.mesh_cache[key.as_ref().unwrap()] {
                            if let Some(mut mesh) = meshes.get_mut(handle) {
                                mesh.insert_attribute(
                                    Mesh::ATTRIBUTE_POSITION,
                                    g.mesh
                                        .positions
                                        .iter()
                                        .map(|p| [p[0], p[1], -p[2]])
                                        .collect::<Vec<_>>(),
                                );
                                if g.mesh.uvs.len() == g.mesh.positions.len() {
                                    mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, g.mesh.uvs.clone());
                                }
                                if !g.mesh.normals.is_empty() {
                                    mesh.insert_attribute(
                                        Mesh::ATTRIBUTE_NORMAL,
                                        g.mesh
                                            .normals
                                            .iter()
                                            .map(|p| [p[0], p[1], -p[2]])
                                            .collect::<Vec<_>>(),
                                    );
                                }
                                if g.mesh.flags & 0x80 != 0
                                    && g.mesh.colors.len() == g.mesh.positions.len()
                                {
                                    mesh.insert_attribute(
                                        Mesh::ATTRIBUTE_COLOR,
                                        g.mesh.colors.clone(),
                                    );
                                }
                            }
                        }
                    } else {
                        if let Some(draw) = self.objects.remove(&object.id) {
                            for entity in draw.entities {
                                commands.entity(entity).despawn();
                            }
                        }
                        if let Some(key) = key {
                            self.mesh_cache.remove(&key);
                        }
                    }
                    self.generated.insert(
                        object.id,
                        CachedGeneratedMesh {
                            mesh: g.mesh.clone(),
                            materials: g
                                .materials
                                .iter()
                                .map(|m| m.as_ref().map(|m| m.global))
                                .collect(),
                        },
                    );
                }
            }
            let visibility = if object.hidden {
                Visibility::Hidden
            } else {
                self.visible += 1;
                Visibility::Visible
            };
            let pose = (object.matrix, object.hidden);
            if let Some(draw) = self.objects.get_mut(&object.id)
                && draw.mesh == object.mesh
            {
                draw.frame = frame;
                if draw.state != object.state
                    && let Some(mesh) = object.mesh
                    && let Some(base) = self.mesh_cache.get(&(object.resource.to_string(), mesh))
                {
                    for ((handle, (_, base)), &entity) in
                        draw.materials.iter_mut().zip(base).zip(&draw.entities)
                    {
                        let mut next = materials.get(base).unwrap().clone();
                        object.state.apply(&mut next);
                        if handle == base {
                            // Keep a stable draw entity and private material through fades.
                            *handle = materials.add(next);
                            if let Some(mut binding) = self.live_materials.get(&base.id()).cloned()
                            {
                                binding.state = object.state;
                                self.live_materials.insert(handle.id(), binding);
                            }
                            commands
                                .entity(entity)
                                .insert(MeshMaterial3d(handle.clone()));
                        } else {
                            if materials.get(handle.id()).is_some_and(|old| *old != next) {
                                *materials.get_mut(handle.id()).unwrap() = next;
                            }
                            if let Some(binding) = self.live_materials.get_mut(&handle.id()) {
                                binding.state = object.state;
                            }
                        }
                    }
                }
                draw.state = object.state;
                if draw.pose != pose {
                    let transform = transform(object.matrix);
                    for &entity in &draw.entities {
                        commands.entity(entity).insert((transform, visibility));
                    }
                    draw.pose = pose;
                }
                continue;
            }
            if let Some(previous) = self.objects.remove(&object.id) {
                for entity in previous.entities {
                    commands.entity(entity).despawn();
                }
            }
            let mut draw = DrawObject {
                mesh: object.mesh,
                entities: Vec::new(),
                materials: Vec::new(),
                pose,
                state: object.state,
                frame,
            };
            if let Some(mesh) = object.mesh {
                let transform = transform(object.matrix);
                for (mesh, material) in self.parts(
                    &object.resource,
                    object.source,
                    mesh,
                    object.generated.as_ref(),
                    live,
                    meshes,
                    materials,
                    images,
                ) {
                    let material = if object.state != DrawState::default() {
                        let mut value = materials.get(&material).unwrap().clone();
                        object.state.apply(&mut value);
                        let handle = materials.add(value);
                        if let Some(mut binding) = self.live_materials.get(&material.id()).cloned()
                        {
                            binding.state = object.state;
                            self.live_materials.insert(handle.id(), binding);
                        }
                        handle
                    } else {
                        material
                    };
                    draw.materials.push(material.clone());
                    draw.entities.push(
                        commands
                            .spawn((
                                GameMesh,
                                Mesh3d(mesh),
                                MeshMaterial3d(material),
                                transform,
                                visibility,
                            ))
                            .id(),
                    );
                }
            }
            self.objects.insert(object.id, draw);
        }
        self.objects.retain(|_, draw| {
            if draw.frame == frame {
                return true;
            }
            for &entity in &draw.entities {
                commands.entity(entity).despawn();
            }
            false
        });
        if let Some(scene) = live {
            self.live_materials.retain(|id, binding| {
                let Some(current) = materials.get(*id) else {
                    return false;
                };
                if let Ok(object) = scene.object(binding.source) {
                    // The base already contains the authored blend and color key.
                    if object.properties.is_empty()
                        && binding.state == DrawState::default()
                        && *current == binding.base
                    {
                        return true;
                    }
                    let mut next = binding.base.clone();
                    next.properties(&object.properties);
                    binding.state.apply(&mut next);
                    next.color_key(next.texture_cutout);
                    if *current != next {
                        *materials.get_mut(*id).unwrap() = next;
                    }
                }
                true
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fading_state_keeps_draw_entities_and_material_handles_and_reuses_geometry_after_reset() {
        use bevy::ecs::world::CommandQueue;
        use virtools_runtime::assets::parameter::{StoredValue, Value};
        let mut source =
            SceneResource::decode(include_bytes!("../../../fixtures/assets/two-nodes.nmo"))
                .unwrap();
        source.meshes.insert(
            0,
            virtools_runtime::assets::geometry::Mesh {
                flags: 2,
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                normals: vec![[0., 0., 1.]; 3],
                uvs: vec![[0., 0.]; 3],
                colors: vec![],
                triangles: vec![[0, 1, 2]],
                material_indices: vec![0],
                materials: vec![None],
            },
        );
        let source = Arc::new(source);
        let object = |id, namespace, state| VisualObject {
            id,
            resource: Cow::Borrowed(namespace),
            source: &source,
            mesh: Some(0),
            matrix: Mat4::IDENTITY.to_cols_array_2d(),
            hidden: false,
            generated: None,
            state,
        };
        let mut world = World::new();
        let mut queue = CommandQueue::default();
        let mut view = SceneView::default();
        let mut meshes = Assets::default();
        let mut materials = Assets::default();
        let mut images = Assets::default();
        let mut entity = None;
        let mut private_material = None;
        let mut shared_geometry = None;
        for step in 0..=33 {
            let state = if (1..=32).contains(&step) {
                let properties = [
                    ("alpha_blend", 1u32),
                    ("alpha_test", 1),
                    ("alpha_function", 5),
                    ("alpha_reference", step),
                ]
                .into_iter()
                .map(|(name, value)| {
                    (
                        name.into(),
                        Value {
                            guid: [0, 0],
                            stored: StoredValue::Bytes(value.to_le_bytes().to_vec()),
                        },
                    )
                })
                .collect();
                DrawState::read(&properties)
            } else {
                DrawState::default()
            };
            view.sync(
                SceneGeneration::default(),
                vec![
                    object(1, "preview", state),
                    object(2, "preview", DrawState::default()),
                ],
                None,
                &mut Commands::new(&mut queue, &world),
                &mut meshes,
                &mut materials,
                &mut images,
            );
            queue.apply(&mut world);
            let current = view.objects[&1].entities[0];
            assert_eq!(*entity.get_or_insert(current), current);
            let handle = &world
                .get::<MeshMaterial3d<FixedMaterial>>(current)
                .unwrap()
                .0;
            if step > 0 {
                assert_eq!(*private_material.get_or_insert(handle.id()), handle.id());
            }
            let shared = view.objects[&2].entities[0];
            let base = &world
                .get::<MeshMaterial3d<FixedMaterial>>(shared)
                .unwrap()
                .0;
            let mut expected = materials.get(base).unwrap().clone();
            state.apply(&mut expected);
            assert_eq!(
                *materials.get(handle).unwrap(),
                expected,
                "fade step {step}"
            );
            assert_eq!(materials.get(base).unwrap().alpha, AlphaMode::Opaque);
            let geometry = world.get::<Mesh3d>(current).unwrap().0.id();
            assert_eq!(*shared_geometry.get_or_insert(geometry), geometry);
            assert_eq!(meshes.len(), 1);
            assert_eq!(materials.len(), if step == 0 { 1 } else { 2 });
        }
        view.sync(
            SceneGeneration {
                revision: 1,
                ..default()
            },
            vec![object(1, "runtime", DrawState::default())],
            None,
            &mut Commands::new(&mut queue, &world),
            &mut meshes,
            &mut materials,
            &mut images,
        );
        queue.apply(&mut world);
        assert!(world.get_entity(entity.unwrap()).is_err());
        let current = view.objects[&1].entities[0];
        assert_eq!(
            world.get::<Mesh3d>(current).unwrap().0.id(),
            shared_geometry.unwrap()
        );
        assert_eq!(
            meshes.len(),
            1,
            "preview and runtime share imported GPU geometry"
        );
    }

    #[test]
    fn ck_translation_and_rotation_keep_native_scale_after_reflection() {
        let m = [
            [0., 0., 1., 0.],
            [0., 1., 0., 0.],
            [-1., 0., 0., 0.],
            [10., 20., 30., 1.],
        ];
        let t = transform(m);
        assert_eq!(t.translation, Vec3::new(10., 20., -30.));
        let p = t.to_matrix().transform_point3(position([2., 0., 0.]));
        assert!((p - Vec3::new(10., 20., -32.)).length() < 1e-5);
        // CK cameras look down +Z; Bevy cameras look down -Z.
        assert!((t.forward().as_vec3() - position([m[2][0], m[2][1], m[2][2]])).length() < 1e-5);
    }
}
