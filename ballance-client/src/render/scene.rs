use super::fixed::{DrawState, FixedMaterial, FixedMaterial3d};
use super::movie::Movie;
use ballance_core::Result;
use ballance_host::assets::scene::SceneResource;
use ballance_host::scene::SceneContext;
use bevy::{
    asset::RenderAssetUsages,
    image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor},
    mesh::{Indices, VertexAttributeValues},
    prelude::*,
    render::render_resource::{Extent3d, PrimitiveTopology, TextureDimension, TextureFormat},
};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Weak},
};

mod detail;
mod motion;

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

fn srgb_to_linear_u8(v: u8) -> f32 {
    let c = v as f32 / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_u8(c: f32) -> u8 {
    let c = c.clamp(0.0, 1.0);
    let s = if c <= 0.0031308 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round() as u8
}

fn build_mipmaps(size: [u32; 2], data: Vec<u8>) -> (u32, Vec<u8>) {
    let lut: [f32; 256] = std::array::from_fn(|i| srgb_to_linear_u8(i as u8));
    // Filter premultiplied linear RGB, then store straight-alpha sRGB.
    mip_chain(
        size,
        data,
        |pixel, area| {
            let weight = area * pixel[3] as f32;
            Vec4::new(
                lut[pixel[0] as usize],
                lut[pixel[1] as usize],
                lut[pixel[2] as usize],
                1.,
            ) * weight
        },
        |sum, area| {
            let rgb = sum.truncate() * if sum.w > 0. { sum.w.recip() } else { 0. };
            [
                linear_to_srgb_u8(rgb.x),
                linear_to_srgb_u8(rgb.y),
                linear_to_srgb_u8(rgb.z),
                (sum.w / area).round() as u8,
            ]
        },
    )
}

fn mip_chain(
    [width, height]: [u32; 2],
    mut data: Vec<u8>,
    weighted: impl Fn(&[u8], f32) -> Vec4,
    encode: impl Fn(Vec4, f32) -> [u8; 4],
) -> (u32, Vec<u8>) {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    if width == 0 || height == 0 || (width == 1 && height == 1) || data.len() != expected {
        return (1, data);
    }
    let mut levels = 1u32;
    let mut mw = width as usize;
    let mut mh = height as usize;
    let mut prev_start = 0usize;
    data.reserve(expected / 3 + 16);
    let mut next = Vec::with_capacity(((mw / 2).max(1) * (mh / 2).max(1)) * 4);
    while mw > 1 || mh > 1 {
        let nw = (mw / 2).max(1);
        let nh = (mh / 2).max(1);
        next.clear();
        let prev = &data[prev_start..];
        // Intersect the destination footprint with source texels in integer
        // coordinates. An odd axis can overlap three texels, including the edge.
        let area = (mw * mh) as f32;
        for y in 0..nh {
            let (top, bottom) = (y * mh, (y + 1) * mh);
            for x in 0..nw {
                let (left, right) = (x * mw, (x + 1) * mw);
                let mut sum = Vec4::ZERO;
                for sy in top / nh..bottom.div_ceil(nh) {
                    let dy = bottom.min((sy + 1) * nh) - top.max(sy * nh);
                    for sx in left / nw..right.div_ceil(nw) {
                        let dx = right.min((sx + 1) * nw) - left.max(sx * nw);
                        let i = (sy * mw + sx) * 4;
                        sum += weighted(&prev[i..i + 4], (dx * dy) as f32);
                    }
                }
                next.extend_from_slice(&encode(sum, area));
            }
        }
        prev_start = data.len();
        data.extend_from_slice(&next);
        mw = nw;
        mh = nh;
        levels += 1;
    }
    (levels, data)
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

fn rgba_image_mipmapped(
    [width, height]: [u32; 2],
    rgba: Vec<u8>,
    address: ImageAddressMode,
    anisotropic: bool,
) -> Image {
    let mut image = rgba_image([width, height], rgba, address);
    if let Some(base) = image.data.take() {
        let (mip_level_count, data) = build_mipmaps([width, height], base);
        image.texture_descriptor.mip_level_count = mip_level_count;
        image.data = Some(data);
    }
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: address,
        address_mode_v: address,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: if anisotropic { 16 } else { 1 },
        ..ImageSamplerDescriptor::linear()
    });
    image
}

fn uses_world_anisotropy(address: ImageAddressMode, premultiplied: bool) -> bool {
    // Only tiled/mirrored 3D world surfaces benefit from mipmaps & anisotropic
    // filtering; billboard clouds/particles and skybox faces use ClampToEdge
    // with heavy overdraw where 16x anisotropy wastes huge GPU bandwidth.
    !premultiplied
        && matches!(
            address,
            ImageAddressMode::Repeat | ImageAddressMode::MirrorRepeat
        )
}

/// Bit 8 of `Surface.alpha_test.z`: modulate metalness per-pixel using texture
/// chroma so composite wood+steel textures (e.g. `E_Holzbeschlag.bmp` boxes and
/// `Wood_Metal*.bmp` bridges) stay matte on wood and metallic only on steel strips.
const METAL_MASK_ACHROMATIC: u32 = 0x100;
/// Bit 9 of `Surface.alpha_test.z`: render lantern glass (`Laterne_Glas`) as
/// physical refractive/reflective glowing yellow glass when ray tracing is enabled.
pub(crate) const MATERIAL_LANTERN_GLASS: u32 = 0x200;
/// Upper bits of the same word, outside the legacy finish / glass mask.
pub(super) const MATERIAL_DETAIL_READY: u32 = 0x400;
const MATERIAL_MIRRORED: u32 = 0x800;
pub(super) const MATERIAL_METAL_INLAYS: u32 = 0x1000;

fn material_metalness(
    material_name: &[u8],
    texture_name: Option<&[u8]>,
    material: &ballance_host::assets::appearance::Material,
) -> u32 {
    let mat = String::from_utf8_lossy(material_name).to_ascii_lowercase();
    let tex = texture_name
        .map(|n| String::from_utf8_lossy(n).to_ascii_lowercase())
        .unwrap_or_default();
    let has = |needle: &str| tex.contains(needle) || mat.contains(needle);

    if has("laterne_glas") {
        // Keep dark painted iron mullions metallic while turning the yellow pane
        // into refractive, reflective lantern glass in the RT shaders.
        return 62 | MATERIAL_LANTERN_GLASS;
    }

    // Keep road/floor surfaces, rough stone/wood/paper balls, and plain wood matte.
    if has("ball_stone")
        || has("ball_wood")
        || has("ball_paper")
        || has("floor_top_flat")
        || has("floor_top_borderless")
        || has("floor_top_profilflat")
        || has("modul03_floor")
        || has("modul03_wall")
        || has("modul11_wood")
        || has("modul11_13_wood")
        || has("wood_plain")
        || has("wood_old")
        || has("wood_panel")
        || has("wood_raft")
        || has("wood_nailed")
        || has("wood_misc")
        || has("sandsack")
        || has("brick")
        || has("column_")
    {
        return 0;
    }
    if has("floor_top_profil") || has("floor_top_border") || has("floor_side") || has("checkpoint")
    {
        return 12;
    }

    // Composite wood + riveted grey steel trim (boxes & wooden bridges):
    // mask per-pixel in shader so only the grey steel border/straps are metallic.
    if has("holzbeschlag") || has("wood_metal") {
        return 72 | METAL_MASK_ACHROMATIC;
    }

    if has("rail_environment")
        || has("trafo_environment")
        || has("domeenvironment")
        || has("ufo_env")
        || has("misc_ufo")
        || has("extraball")
        || has("chrome")
    {
        return 92;
    }
    if has("metal") || has("rail") || has("trafo") || has("gitter") || has("steel") || has("iron") {
        return 68;
    }
    let spec_max = material.specular[0]
        .max(material.specular[1])
        .max(material.specular[2]);
    if material.power >= 8.0 && spec_max >= 0.25 {
        return ((spec_max * 45.0).round() as u32).clamp(20, 55);
    }
    0
}

const STATIC_BATCH_MIN_PARTS: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SharedMaterialKey {
    Live {
        source: u32,
        prelit: bool,
    },
    Authored {
        resource_ptr: usize,
        local: u32,
        prelit: bool,
    },
    Default {
        prelit: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct MaterialValueKey {
    diffuse: [u32; 4],
    ambient: [u32; 4],
    specular: [u32; 4],
    emissive: [u32; 4],
    settings: [u32; 4],
    alpha_test: [u32; 4],
    texture: Option<AssetId<Image>>,
    detail_map: Option<AssetId<Image>>,
    alpha_kind: u8,
    alpha_cutoff: u32,
    double_sided: bool,
    blend: Option<[u8; 2]>,
    depth_write: bool,
    depth_compare: u8,
    texture_cutout: bool,
}

impl MaterialValueKey {
    fn from_material(m: &FixedMaterial) -> Self {
        let (alpha_kind, alpha_cutoff) = match m.alpha {
            AlphaMode::Opaque => (0, 0),
            AlphaMode::Mask(c) => (1, c.to_bits()),
            AlphaMode::Blend => (2, 0),
            AlphaMode::Premultiplied => (3, 0),
            AlphaMode::AlphaToCoverage => (4, 0),
            AlphaMode::Add => (5, 0),
            AlphaMode::Multiply => (6, 0),
        };
        Self {
            diffuse: m.surface.diffuse.to_array().map(f32::to_bits),
            ambient: m.surface.ambient.to_array().map(f32::to_bits),
            specular: m.surface.specular.to_array().map(f32::to_bits),
            emissive: m.surface.emissive.to_array().map(f32::to_bits),
            settings: m.surface.settings.to_array().map(f32::to_bits),
            alpha_test: m.surface.alpha_test.to_array(),
            texture: m.texture.as_ref().map(Handle::id),
            detail_map: m.detail_map.as_ref().map(Handle::id),
            alpha_kind,
            alpha_cutoff,
            double_sided: m.double_sided,
            blend: m.blend,
            depth_write: m.depth_write,
            depth_compare: m.depth_compare,
            texture_cutout: m.texture_cutout,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct BatchKey {
    material: MaterialValueKey,
    has_uv: bool,
    has_color: bool,
}

struct StaticBatchMember {
    object_id: u32,
    source_mesh: Handle<Mesh>,
    matrix: [[f32; 4]; 4],
    live_material_source: Option<u32>,
}

struct StaticBatch {
    entity: Entity,
    mesh: Handle<Mesh>,
    members: Vec<StaticBatchMember>,
    dirty: bool,
}

struct BatchedObject {
    mesh_id: Option<u32>,
    matrix: [[f32; 4]; 4],
    batches: Vec<BatchKey>,
    partial_unbatched: bool,
    frame: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GhostBall {
    /// Native CK 4x4 world matrix (row-major `[row][col]`).
    pub world_matrix: [[f32; 4]; 4],
    /// Ball object name in `Balls` (e.g. `Ball_Wood`, `Ball_Stone`, `Ball_Paper`).
    pub kind: Option<String>,
    /// Opacity in `0.0..=1.0`.
    pub alpha: f32,
}

/// Slightly inflate the ghost shell so rotated facets never Z-fight with a co-located live ball.
const GHOST_SCALE_FACTOR: f32 = 1.02;

struct GhostDraw {
    key: String,
    alpha_bits: u32,
    pose: Transform,
    entities: Vec<Entity>,
    materials: Vec<Handle<FixedMaterial>>,
}

#[derive(Component)]
pub struct GameMesh;
#[derive(Component)]
pub struct StaticGameMesh;
/// The live player has continuous sphere occlusion in the diffuse pass.
#[derive(Component)]
pub(crate) struct PlayerBallMesh;
/// Keep movable crates separate even when they start a level asleep.
#[derive(Component)]
pub(crate) struct PushBoxMesh;

pub(crate) fn is_player_ball(name: &[u8]) -> bool {
    matches!(name, b"Ball_Stone" | b"Ball_Wood" | b"Ball_Paper")
}

fn is_push_box(name: &[u8]) -> bool {
    name.strip_prefix(b"P_Box_MF")
        .is_some_and(|suffix| suffix.iter().all(u8::is_ascii_digit))
}

#[derive(Component)]
pub struct GhostMesh;
#[derive(Default)]
pub struct SceneView {
    motion: motion::LiveMotion,
    mesh_cache: HashMap<(String, u32), Vec<(Handle<Mesh>, Handle<FixedMaterial>)>>,
    shared_materials: HashMap<SharedMaterialKey, Handle<FixedMaterial>>,
    geometry_cache: HashMap<(usize, u32), CachedGeometry>,
    images: HashMap<(PathBuf, Option<[u8; 3]>, u8, bool), Handle<Image>>,
    detail_maps: detail::Maps,
    predecoded: HashMap<(PathBuf, Option<[u8; 3]>, u8, bool), ([u32; 2], Vec<u8>)>,
    movies: HashMap<u32, MovieImage>,
    media_pack: Option<ballance_core::resources::media_pack::MediaPack>,
    objects: HashMap<u32, DrawObject>,
    batched_objects: HashMap<u32, BatchedObject>,
    static_batches: HashMap<BatchKey, StaticBatch>,
    dynamic_objects: HashSet<u32>,
    mesh_owners: HashMap<u32, Vec<u32>>,
    pub warnings: Vec<String>,
    pub triangles: usize,
    pub visible: usize,
    generation: SceneGeneration,
    live_instance: Option<u64>,
    last_visual_revision: u64,
    last_full_revision: u64,
    dirty_scratch: Vec<u32>,
    dirty_entities_scratch: Vec<u32>,
    generated: HashMap<u32, CachedGeneratedMesh>,
    live_materials: HashMap<AssetId<FixedMaterial>, LiveMaterial>,
    live_materials_by_source: HashMap<u32, Vec<AssetId<FixedMaterial>>>,
    ghost: Option<GhostDraw>,
    anisotropic_filtering: bool,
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
    mesh: ballance_host::assets::geometry::Mesh,
    materials: Vec<Option<u32>>,
}
struct MovieImage {
    file: Vec<u8>,
    decoded: Option<(Movie, Handle<Image>)>,
}
struct CachedGeometry {
    // Keep the address unique without keeping the entire scene alive.
    source: Weak<SceneResource>,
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
    pub mesh: &'a ballance_host::assets::geometry::Mesh,
    pub materials: Vec<Option<MaterialBinding>>,
}
pub(crate) struct VisualObject<'a> {
    pub id: u32,
    pub player_ball: bool,
    pub push_box: bool,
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
        self.batched_objects.clear();
        self.dynamic_objects.clear();
        self.mesh_owners.clear();
        self.shared_materials.clear();
        self.live_materials.clear();
        self.live_materials_by_source.clear();
        self.live_instance = None;
        self.last_visual_revision = 0;
        self.last_full_revision = 0;
        let mut entities: Vec<Entity> = self
            .objects
            .drain()
            .flat_map(|(_, object)| object.entities)
            .collect();
        entities.extend(self.static_batches.drain().map(|(_, batch)| batch.entity));
        if let Some(ghost) = self.ghost.take() {
            entities.extend(ghost.entities);
        }
        entities
    }

    /// Snapshot keys of textures already uploaded to the GPU so background level
    /// loaders can skip re-decoding shared textures.
    pub fn cached_image_keys(&self) -> HashSet<(PathBuf, Option<[u8; 3]>, u8, bool)> {
        self.images.keys().cloned().collect()
    }

    /// Carry persistent GPU texture and geometry caches from the previous view
    /// into a newly loaded view so level/menu switches avoid re-decoding and
    /// re-uploading shared assets.
    pub fn carry_caches_from(&mut self, previous: &mut Self) {
        if self.media_pack.is_none() && previous.media_pack.is_some() {
            self.media_pack = previous.media_pack.clone();
        }
        for (key, handle) in previous.images.drain() {
            self.images.entry(key).or_insert(handle);
        }
        self.detail_maps.carry_from(&mut previous.detail_maps);
        for (key, geom) in previous.geometry_cache.drain() {
            if geom.source.strong_count() != 0 {
                self.geometry_cache.entry(key).or_insert(geom);
            }
        }
        self.anisotropic_filtering = previous.anisotropic_filtering;
    }

    pub fn set_anisotropic_filtering(&mut self, enabled: bool, images: &mut Assets<Image>) {
        if self.anisotropic_filtering == enabled {
            return;
        }
        self.anisotropic_filtering = enabled;
        let clamp = if enabled { 16 } else { 1 };
        let repeat = ImageAddressMode::Repeat as u8;
        let mirror = ImageAddressMode::MirrorRepeat as u8;
        for (&(_, _, address, premultiplied), handle) in &self.images {
            if premultiplied || (address != repeat && address != mirror) {
                continue;
            }
            if let Some(mut image) = images.get_mut(handle)
                && let ImageSampler::Descriptor(desc) = &mut image.sampler
            {
                desc.mipmap_filter = ImageFilterMode::Linear;
                desc.anisotropy_clamp = clamp;
            }
        }
        // The fixed pass keys sampler bindings by GPU resource identity.
        // No material needs to be touched when a sampler changes.
    }

    fn resolve_image_source(&self, name: &[u8]) -> Option<PathBuf> {
        let normalized = String::from_utf8_lossy(name)
            .replace('\\', "/")
            .to_ascii_lowercase();
        let key = normalized.trim_start_matches("../");
        let pack = self.media_pack.as_ref()?;
        pack.get(key).map(|entry| PathBuf::from(&entry.path))
    }

    fn decode_image_rgba(&self, path: &Path) -> std::result::Result<image::RgbaImage, String> {
        let pack = self
            .media_pack
            .as_ref()
            .ok_or_else(|| format!("resource.pack not loaded for {}", path.display()))?;
        let entry = pack
            .get(&path.to_string_lossy())
            .ok_or_else(|| format!("missing entry in resource.pack: {}", path.display()))?;
        let img = if let Some(slice) = pack.read_slice(entry) {
            image::load_from_memory(slice)
        } else {
            let bytes = pack
                .read_bytes(entry)
                .map_err(|e| format!("{}: {e}", entry.path))?;
            image::load_from_memory(&bytes)
        }
        .map_err(|e| format!("{}: {e}", entry.path))?;
        Ok(img.into_rgba8())
    }

    /// Pre-decode image files referenced by `pack` on a background thread so the
    /// first rendered frame of a level does not stall on synchronous disk decode.
    pub fn predecode_pack_textures(
        &mut self,
        pack: &ballance_core::resources::ResourcePack,
        already_uploaded: &HashSet<(PathBuf, Option<[u8; 3]>, u8, bool)>,
    ) {
        let mut to_decode = HashSet::new();
        let mut enqueue = |name: &[u8], transparent, address: ImageAddressMode| {
            let Some(path) = self.resolve_image_source(name) else {
                return;
            };
            let key = (path, transparent, address as u8, false);
            if !already_uploaded.contains(&key)
                && !self.images.contains_key(&key)
                && !self.predecoded.contains_key(&key)
            {
                to_decode.insert(key);
            }
        };
        for entry in pack.entries() {
            // Sky names are constructed by the sky controller and are not
            // listed among the authored textures. Decode them on the loader.
            if let Some(level) = entry
                .namespace
                .strip_prefix("Level_")
                .and_then(|n| n.parse::<u8>().ok())
                && let Some(ballance_host::assets::table::Cell::String(prefix)) =
                    super::fixed::level_cell(pack, level, b"Sky")
            {
                for file in super::background::sky_faces(&prefix) {
                    enqueue(file.as_bytes(), None, ImageAddressMode::ClampToEdge);
                }
            }
            for texture in entry.scene().presentation.textures.values() {
                if let Some(name) = texture.files.first() {
                    enqueue(name, texture.transparent_color, ImageAddressMode::Repeat);
                }
            }
        }
        for cache_key in to_decode {
            let (ref path, transparent, _, _) = cache_key;
            let Ok(mut pixels) = self.decode_image_rgba(path) else {
                continue;
            };
            if let Some(color) = transparent {
                for p in pixels.pixels_mut() {
                    if p.0[..3] == color {
                        p.0[3] = 0;
                    }
                }
            }
            let size = [pixels.width(), pixels.height()];
            self.predecoded.insert(cache_key, (size, pixels.into_raw()));
        }
    }
    pub fn new(root: &Path) -> Result<Self> {
        let mut s = Self::default();
        s.media_pack = Some(ballance_core::resources::media_pack::MediaPack::open_required(root)?);
        Ok(s)
    }
    pub(super) fn warn(&mut self, why: String) {
        if !self.warnings.contains(&why) {
            self.warnings.push(why);
        }
    }
    pub(crate) fn image(
        &mut self,
        scene: &SceneResource,
        id: u32,
        images: &mut Assets<Image>,
        address: ImageAddressMode,
    ) -> Option<Handle<Image>> {
        let texture = scene.texture(id)?;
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
            .texture(object.local)?;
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
        let Some(path) = self.resolve_image_source(name) else {
            let normalized = String::from_utf8_lossy(name)
                .replace('\\', "/")
                .to_ascii_lowercase();
            let key = normalized.trim_start_matches("../");
            self.warn(format!("Missing texture: {key}"));
            return None;
        };
        let key = (path.clone(), transparent, address as u8, premultiplied);
        if let Some(h) = self.images.get(&key) {
            return Some(h.clone());
        }
        if let Some((size, raw)) = self.predecoded.remove(&key) {
            let image = if uses_world_anisotropy(address, premultiplied) {
                rgba_image_mipmapped(size, raw, address, self.anisotropic_filtering)
            } else {
                rgba_image(size, raw, address)
            };
            let h = images.add(image);
            self.images.insert(key, h.clone());
            return Some(h);
        }
        let mut pixels = match self.decode_image_rgba(&path) {
            Ok(pixels) => pixels,
            Err(error) => {
                self.warn(error);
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
        let image = if uses_world_anisotropy(address, premultiplied) {
            rgba_image_mipmapped(size, pixels.into_raw(), address, self.anisotropic_filtering)
        } else {
            rgba_image(size, pixels.into_raw(), address)
        };
        let h = images.add(image);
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
        let mut groups: BTreeMap<u16, Vec<u16>> = BTreeMap::new();
        for (triangle, material) in data.triangles.iter().zip(&data.material_indices) {
            // Reflection changes handedness, so reverse triangle winding.
            groups
                .entry(*material)
                .or_default()
                .extend([triangle[0], triangle[2], triangle[1]]);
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
                mesh.insert_indices(Indices::U16(indices));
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
            let prelit = data.flags & 0x80 != 0;
            let mut live_id = None;
            let mut authored_mat: Option<(&SceneResource, u32)> = None;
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
                authored_mat = Some((material_source, id));
            }
            let shared_key = if let Some(source) = live_id {
                SharedMaterialKey::Live { source, prelit }
            } else if let Some((material_source, id)) = authored_mat {
                SharedMaterialKey::Authored {
                    resource_ptr: material_source as *const SceneResource as usize,
                    local: id,
                    prelit,
                }
            } else {
                SharedMaterialKey::Default { prelit }
            };
            let handle = if let Some(existing) = self.shared_materials.get(&shared_key) {
                existing.clone()
            } else {
                let mut material = FixedMaterial::default();
                material.surface.settings.y = f32::from(prelit);
                if let Some((material_source, id)) = authored_mat
                    && let Some(m) = material_source.material(id)
                {
                    material = FixedMaterial::authored(m, prelit);
                    let address = match m.modes >> 28 {
                        2 => ImageAddressMode::MirrorRepeat,
                        3 | 4 => ImageAddressMode::ClampToEdge,
                        _ => ImageAddressMode::Repeat,
                    };
                    let texture_info = m.texture.and_then(|tid| material_source.texture(tid));
                    let material_name = material_source
                        .objects
                        .get(id as usize)
                        .map(|o| o.name.as_slice())
                        .unwrap_or_default();
                    let filename = texture_info.and_then(|t| t.files.first().map(Vec::as_slice));
                    material.surface.alpha_test.z = material_metalness(material_name, filename, m);
                    material.texture = m
                        .texture
                        .and_then(|id| self.image(material_source, id, images, address));
                    material.color_key(texture_info.is_some_and(|t| t.transparent_color.is_some()));
                    if let Some(name) = filename {
                        self.detail_maps
                            .attach(&mut material, name, address, images);
                    }
                }
                let handle = materials.add(material.clone());
                self.shared_materials.insert(shared_key, handle.clone());
                if let Some(source) = live_id {
                    self.register_live_material(
                        handle.id(),
                        LiveMaterial {
                            source,
                            base: material,
                            state: DrawState::default(),
                        },
                    );
                }
                handle
            };
            parts.push((mesh, handle));
        }
        if generated.is_none() {
            self.geometry_cache
                .entry(geometry_key)
                .or_insert_with(|| CachedGeometry {
                    source: Arc::downgrade(source),
                    parts: geometry,
                });
        }
        self.mesh_cache.insert(key, parts.clone());
        parts
    }
    fn register_live_material(&mut self, id: AssetId<FixedMaterial>, binding: LiveMaterial) {
        let source = binding.source;
        self.live_materials.insert(id, binding);
        let list = self.live_materials_by_source.entry(source).or_default();
        if !list.contains(&id) {
            list.push(id);
        }
    }

    fn reset_generation(&mut self, generation: SceneGeneration, commands: &mut Commands) {
        self.motion = Default::default();
        // The previous simulation can still own its pack during the view handoff.
        self.geometry_cache
            .retain(|_, geom| geom.source.strong_count() != 0);
        self.mesh_cache.clear();
        self.shared_materials.clear();
        self.live_materials.clear();
        self.live_materials_by_source.clear();
        self.triangles = 0;
        self.visible = 0;
        self.generated.clear();
        self.batched_objects.clear();
        self.dynamic_objects.clear();
        self.mesh_owners.clear();
        self.live_instance = None;
        self.last_visual_revision = 0;
        self.last_full_revision = 0;
        for (_, draw) in self.objects.drain() {
            for entity in draw.entities {
                commands.entity(entity).despawn();
            }
        }
        if let Some(ghost) = self.ghost.take() {
            for entity in ghost.entities {
                commands.entity(entity).despawn();
            }
        }
        for (_, batch) in self.static_batches.drain() {
            commands.entity(batch.entity).despawn();
        }
        self.generation = generation;
    }

    fn clear_batches_only(&mut self, commands: &mut Commands) {
        self.batched_objects.clear();
        for (_, batch) in self.static_batches.drain() {
            commands.entity(batch.entity).despawn();
        }
    }

    fn build_live_visual_object<'a>(
        scene: &'a SceneContext,
        id: u32,
        skies: &mut Vec<u32>,
    ) -> Option<VisualObject<'a>> {
        let object = scene.object(id).ok()?;
        // TT Sky is drawn with its own projection and depth pass.
        if object.properties.contains_key("sky_distortion") {
            if !skies.contains(&id) {
                skies.push(id);
            }
            return None;
        }
        let matrix = object.matrix?;
        let mesh = scene.object(object.current_mesh?).ok()?;
        let source = &scene.resources.get(&mesh.resource)?.source;
        let generated = scene
            .generated_meshes
            .get(&mesh.id)
            .map(|(mesh, map)| GeneratedMesh {
                mesh,
                materials: map
                    .iter()
                    .map(|id| {
                        let material = scene.object(*id).ok()?;
                        Some(MaterialBinding {
                            source: scene.resources.get(&material.resource)?.source.clone(),
                            local: material.local,
                            global: *id,
                        })
                    })
                    .collect(),
            });
        let (resource, mesh_id) = if generated.is_some() {
            (format!("procedural:{}", mesh.id).into(), mesh.id)
        } else {
            (Cow::Borrowed(mesh.resource.as_str()), mesh.local)
        };
        Some(VisualObject {
            id,
            player_ball: is_player_ball(&object.name),
            push_box: is_push_box(&object.name),
            resource,
            source,
            mesh: Some(mesh_id),
            generated,
            matrix,
            // A hidden parent does not hide a child the game explicitly showed.
            hidden: object.hidden,
            state: DrawState::read(&object.properties),
        })
    }

    fn sync_generated_mesh(
        &mut self,
        object: &VisualObject<'_>,
        commands: &mut Commands,
        meshes: &mut Assets<Mesh>,
    ) {
        let Some(g) = &object.generated else {
            return;
        };
        let changed = self.generated.get(&object.id).is_none_or(|old| {
            &old.mesh != g.mesh
                || old
                    .materials
                    .iter()
                    .copied()
                    .ne(g.materials.iter().map(|m| m.as_ref().map(|m| m.global)))
        });
        if !changed {
            return;
        }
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
                    if g.mesh.flags & 0x80 != 0 && g.mesh.colors.len() == g.mesh.positions.len() {
                        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, g.mesh.colors.clone());
                    }
                }
            }
        } else {
            if let Some(draw) = self.objects.remove(&object.id) {
                if !draw.pose.1 {
                    self.visible = self.visible.saturating_sub(1);
                }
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

    fn upsert_draw_object(
        &mut self,
        object: VisualObject<'_>,
        live: Option<&SceneContext>,
        frame: u64,
        track_visible_delta: bool,
        commands: &mut Commands,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<FixedMaterial>,
        images: &mut Assets<Image>,
    ) {
        self.sync_generated_mesh(&object, commands, meshes);
        let visibility = if object.hidden {
            Visibility::Hidden
        } else {
            if !track_visible_delta {
                self.visible += 1;
            }
            Visibility::Visible
        };
        let pose = (object.matrix, object.hidden);
        if let Some(draw) = self.objects.get_mut(&object.id)
            && draw.mesh == object.mesh
        {
            let was_hidden = draw.pose.1;
            draw.frame = frame;
            if draw.state != object.state
                && let Some(mesh) = object.mesh
                && let Some(base) = self.mesh_cache.get(&(object.resource.to_string(), mesh))
            {
                let mut new_live_bindings = Vec::new();
                for ((handle, (_, base)), &entity) in
                    draw.materials.iter_mut().zip(base).zip(&draw.entities)
                {
                    let mut next = materials.get(base).unwrap().clone();
                    object.state.apply(&mut next);
                    if handle == base {
                        // Keep a stable draw entity and private material through fades.
                        *handle = materials.add(next);
                        if let Some(mut binding) = self.live_materials.get(&base.id()).cloned() {
                            binding.state = object.state;
                            new_live_bindings.push((handle.id(), binding));
                        }
                        commands
                            .entity(entity)
                            .insert(FixedMaterial3d(handle.clone()));
                    } else {
                        if materials.get(handle.id()).is_some_and(|old| *old != next) {
                            *materials.get_mut(handle.id()).unwrap() = next;
                        }
                        if let Some(binding) = self.live_materials.get_mut(&handle.id()) {
                            binding.state = object.state;
                        }
                    }
                }
                for (id, binding) in new_live_bindings {
                    self.register_live_material(id, binding);
                }
            }
            let draw = self.objects.get_mut(&object.id).unwrap();
            draw.state = object.state;
            if draw.pose != pose {
                let mut next = transform(object.matrix);
                if !was_hidden && !object.hidden && self.motion.blending() {
                    next = self
                        .motion
                        .moving_object(object.id, transform(draw.pose.0), next);
                }
                for &entity in &draw.entities {
                    commands.entity(entity).insert((next, visibility));
                }
                draw.pose = pose;
                if track_visible_delta && was_hidden != object.hidden {
                    if object.hidden {
                        self.visible = self.visible.saturating_sub(1);
                    } else {
                        self.visible += 1;
                    }
                }
            }
            return;
        }
        if let Some(previous) = self.objects.remove(&object.id) {
            if track_visible_delta && !previous.pose.1 {
                self.visible = self.visible.saturating_sub(1);
            }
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
                    if let Some(mut binding) = self.live_materials.get(&material.id()).cloned() {
                        binding.state = object.state;
                        self.register_live_material(handle.id(), binding);
                    }
                    handle
                } else {
                    material
                };
                draw.materials.push(material.clone());
                let mut entity = commands.spawn((
                    GameMesh,
                    Mesh3d(mesh),
                    FixedMaterial3d(material),
                    transform,
                    visibility,
                ));
                if object.player_ball {
                    entity.insert(PlayerBallMesh);
                } else if object.push_box {
                    entity.insert(PushBoxMesh);
                }
                draw.entities.push(entity.id());
            }
        }
        if track_visible_delta && !object.hidden {
            self.visible += 1;
        }
        self.objects.insert(object.id, draw);
    }

    fn demote_batched_object(&mut self, object_id: u32, commands: &mut Commands) -> bool {
        let Some(batched) = self.batched_objects.remove(&object_id) else {
            return false;
        };
        self.dynamic_objects.insert(object_id);
        if batched.partial_unbatched {
            if let Some(partial) = self.objects.remove(&object_id) {
                for entity in partial.entities {
                    commands.entity(entity).despawn();
                }
            }
        }
        self.visible = self.visible.saturating_sub(1);
        for key in batched.batches {
            if let Some(batch) = self.static_batches.get_mut(&key) {
                let before = batch.members.len();
                batch.members.retain(|m| m.object_id != object_id);
                if batch.members.len() != before {
                    batch.dirty = true;
                }
            }
        }
        true
    }

    fn rebuild_dirty_batches(&mut self, commands: &mut Commands, meshes: &mut Assets<Mesh>) {
        let mut empty_keys = Vec::new();
        for (&key, batch) in &mut self.static_batches {
            if !batch.dirty {
                continue;
            }
            batch.dirty = false;
            if batch.members.is_empty() {
                commands.entity(batch.entity).despawn();
                empty_keys.push(key);
            } else {
                let combined =
                    build_batched_mesh(&batch.members, key.has_uv, key.has_color, meshes);
                if let Some(mut current) = meshes.get_mut(&batch.mesh) {
                    *current = combined;
                }
            }
        }
        for key in empty_keys {
            self.static_batches.remove(&key);
        }
    }

    fn update_live_material_entry(
        id: AssetId<FixedMaterial>,
        binding: &LiveMaterial,
        scene: &SceneContext,
        materials: &mut Assets<FixedMaterial>,
    ) -> Option<bool> {
        let current = materials.get(id)?;
        let Ok(object) = scene.object(binding.source) else {
            return Some(false);
        };
        // The base already contains the authored blend and color key.
        if object.properties.is_empty()
            && binding.state == DrawState::default()
            && *current == binding.base
        {
            return Some(false);
        }
        let mut next = binding.base.clone();
        next.properties(&object.properties);
        binding.state.apply(&mut next);
        next.color_key(next.texture_cutout);
        if *current != next {
            *materials.get_mut(id).unwrap() = next;
            return Some(true);
        }
        Some(false)
    }

    fn sync_all_live_materials(
        &mut self,
        scene: &SceneContext,
        materials: &mut Assets<FixedMaterial>,
    ) -> HashSet<u32> {
        let mut removed = Vec::new();
        let mut changed_sources = HashSet::new();
        for (&id, binding) in &self.live_materials {
            match Self::update_live_material_entry(id, binding, scene, materials) {
                None => removed.push((id, binding.source)),
                Some(true) => {
                    changed_sources.insert(binding.source);
                }
                Some(false) => {}
            }
        }
        for (id, source) in removed {
            self.live_materials.remove(&id);
            if let Some(list) = self.live_materials_by_source.get_mut(&source) {
                list.retain(|&entry| entry != id);
            }
        }
        changed_sources
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sync_ghost_ball(
        &mut self,
        ghost: Option<&GhostBall>,
        balls: Option<&Arc<SceneResource>>,
        commands: &mut Commands,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<FixedMaterial>,
        images: &mut Assets<Image>,
    ) {
        let Some(ghost) = ghost else {
            if let Some(existing) = self.ghost.take() {
                for entity in existing.entities {
                    commands.entity(entity).despawn();
                }
            }
            return;
        };
        let key = ghost.kind.as_deref().unwrap_or("Ball_Wood").to_owned();
        let alpha = ghost.alpha.clamp(0.05, 0.95);
        let mut pose = transform(ghost.world_matrix);
        pose.scale *= Vec3::splat(GHOST_SCALE_FACTOR);

        if let Some(existing) = &mut self.ghost {
            if existing.key.eq_ignore_ascii_case(&key) {
                if existing.alpha_bits != alpha.to_bits() {
                    for handle in &existing.materials {
                        if let Some(mut mat) = materials.get_mut(handle) {
                            mat.surface.diffuse.w = alpha;
                        }
                    }
                    existing.alpha_bits = alpha.to_bits();
                }
                if existing.pose != pose {
                    for &entity in &existing.entities {
                        commands.entity(entity).insert(pose);
                    }
                    existing.pose = pose;
                }
                return;
            }
            for entity in existing.entities.drain(..) {
                commands.entity(entity).despawn();
            }
            self.ghost = None;
        }

        let authored_parts = balls.and_then(|source| {
            let target = key.as_bytes();
            let entity_id = source
                .objects
                .iter()
                .enumerate()
                .find(|(idx, o)| {
                    o.name.eq_ignore_ascii_case(target)
                        && source.entities.contains_key(&(*idx as u32))
                })
                .or_else(|| {
                    source.objects.iter().enumerate().find(|(idx, o)| {
                        o.name.eq_ignore_ascii_case(b"Ball_Wood")
                            && source.entities.contains_key(&(*idx as u32))
                    })
                })
                .map(|(idx, _)| idx as u32)?;
            let mesh_id = source.entities.get(&entity_id)?.current_mesh?;
            let parts = self.parts(
                "Balls", source, mesh_id, None, None, meshes, materials, images,
            );
            (!parts.is_empty()).then_some(parts)
        });

        let mut spawned_entities = Vec::new();
        let mut spawned_materials = Vec::new();
        if let Some(parts) = authored_parts {
            for (mesh_handle, base_mat_handle) in parts {
                let mut mat = materials.get(&base_mat_handle).cloned().unwrap_or_default();
                let d = mat.surface.diffuse;
                mat.surface.diffuse = Vec4::new(
                    (d.x * 0.72 + 0.20).min(1.),
                    (d.y * 0.88 + 0.14).min(1.),
                    (d.z * 0.95 + 0.25).min(1.),
                    alpha,
                );
                mat.surface.emissive += Vec4::new(0.08, 0.24, 0.34, 0.);
                mat.surface.alpha_test = UVec4::ZERO;
                mat.texture_cutout = false;
                mat.alpha = AlphaMode::Blend;
                mat.blend = Some([5, 6]);
                mat.depth_write = false;
                mat.depth_compare = 4;
                mat.double_sided = false;
                let mat_handle = materials.add(mat);
                let entity = commands
                    .spawn((
                        GhostMesh,
                        Mesh3d(mesh_handle),
                        FixedMaterial3d(mat_handle.clone()),
                        pose,
                        Visibility::Visible,
                    ))
                    .id();
                spawned_entities.push(entity);
                spawned_materials.push(mat_handle);
            }
        } else {
            let mesh_handle = meshes.add(Sphere::new(2.0));
            let mut mat = FixedMaterial::default();
            mat.surface.diffuse = Vec4::new(0.45, 0.88, 1.0, alpha);
            mat.surface.emissive = Vec4::new(0.14, 0.36, 0.48, 0.);
            mat.surface.settings.y = 0.;
            mat.surface.alpha_test = UVec4::ZERO;
            mat.texture_cutout = false;
            mat.alpha = AlphaMode::Blend;
            mat.blend = Some([5, 6]);
            mat.depth_write = false;
            mat.depth_compare = 4;
            mat.double_sided = false;
            let mat_handle = materials.add(mat);
            let entity = commands
                .spawn((
                    GhostMesh,
                    Mesh3d(mesh_handle),
                    FixedMaterial3d(mat_handle.clone()),
                    pose,
                    Visibility::Visible,
                ))
                .id();
            spawned_entities.push(entity);
            spawned_materials.push(mat_handle);
        }

        self.ghost = Some(GhostDraw {
            key,
            alpha_bits: alpha.to_bits(),
            pose,
            entities: spawned_entities,
            materials: spawned_materials,
        });
    }

    pub(crate) fn sync_live(
        &mut self,
        generation: SceneGeneration,
        scene: &SceneContext,
        entity_ids: &[u32],
        skies: &mut Vec<u32>,
        commands: &mut Commands,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<FixedMaterial>,
        images: &mut Assets<Image>,
    ) {
        let instance_id = scene.visual_instance_id();
        let visual_rev = scene.visual_revision();
        let full_rev = scene.visual_full_revision();

        if self.generation == generation
            && self.live_instance == Some(instance_id)
            && self.last_full_revision == full_rev
        {
            if self.last_visual_revision == visual_rev {
                return;
            }
            // Fast path: incremental dirty-list update.
            let mut dirty_ids = std::mem::take(&mut self.dirty_scratch);
            dirty_ids.clear();
            dirty_ids.extend(scene.visual_dirty_since(self.last_visual_revision));
            dirty_ids.sort_unstable();
            dirty_ids.dedup();

            let mut dirty_entities = std::mem::take(&mut self.dirty_entities_scratch);
            dirty_entities.clear();
            let mut demote_material_sources = Vec::new();

            for &id in &dirty_ids {
                if let Some(mat_ids) = self.live_materials_by_source.get(&id).cloned() {
                    let mut any_changed = false;
                    for mat_id in mat_ids {
                        if let Some(binding) = self.live_materials.get(&mat_id)
                            && Self::update_live_material_entry(mat_id, binding, scene, materials)
                                == Some(true)
                        {
                            any_changed = true;
                        }
                    }
                    if any_changed {
                        demote_material_sources.push(id);
                    }
                }
                if let Some(owners) = self.mesh_owners.get(&id) {
                    dirty_entities.extend_from_slice(owners);
                }
                if self.objects.contains_key(&id)
                    || self.batched_objects.contains_key(&id)
                    || scene.object(id).is_ok_and(|o| o.matrix.is_some())
                {
                    dirty_entities.push(id);
                }
            }
            for source_id in demote_material_sources {
                let affected_objects: Vec<u32> = self
                    .static_batches
                    .values()
                    .flat_map(|b| b.members.iter())
                    .filter(|m| m.live_material_source == Some(source_id))
                    .map(|m| m.object_id)
                    .collect();
                for obj_id in affected_objects {
                    if self.demote_batched_object(obj_id, commands) {
                        dirty_entities.push(obj_id);
                    }
                }
            }
            dirty_entities.sort_unstable();
            dirty_entities.dedup();

            let frame = self.frame;
            for &id in &dirty_entities {
                let maybe_obj = Self::build_live_visual_object(scene, id, skies);
                let Some(object) = maybe_obj else {
                    self.demote_batched_object(id, commands);
                    if let Some(draw) = self.objects.remove(&id) {
                        if !draw.pose.1 {
                            self.visible = self.visible.saturating_sub(1);
                        }
                        for entity in draw.entities {
                            commands.entity(entity).despawn();
                        }
                    }
                    continue;
                };
                if let Some(batched) = self.batched_objects.get(&id) {
                    let unchanged = !object.hidden
                        && object.generated.is_none()
                        && object.state == DrawState::default()
                        && batched.mesh_id == object.mesh
                        && batched.matrix == object.matrix;
                    if unchanged {
                        continue;
                    }
                    self.demote_batched_object(id, commands);
                }
                self.upsert_draw_object(
                    object,
                    Some(scene),
                    frame,
                    true,
                    commands,
                    meshes,
                    materials,
                    images,
                );
            }
            self.rebuild_dirty_batches(commands, meshes);
            self.dirty_scratch = dirty_ids;
            self.dirty_entities_scratch = dirty_entities;
            self.last_visual_revision = visual_rev;
            return;
        }

        // In-place full sync for same-instance restores (e.g. native checkpoint rewind):
        // keep static level batches intact and update only objects/materials that changed.
        let same_instance =
            self.generation == generation && self.live_instance == Some(instance_id);
        if same_instance
            && !self.batched_objects.is_empty()
            && entity_ids.len() <= self.batched_objects.len() + self.objects.len() + 64
        {
            self.frame = self.frame.wrapping_add(1);
            let frame = self.frame;
            self.mesh_owners.clear();

            let changed_sources = self.sync_all_live_materials(scene, materials);
            if !changed_sources.is_empty() {
                let affected: Vec<u32> = self
                    .static_batches
                    .values()
                    .flat_map(|b| b.members.iter())
                    .filter(|m| {
                        m.live_material_source
                            .is_some_and(|src| changed_sources.contains(&src))
                    })
                    .map(|m| m.object_id)
                    .collect();
                for obj_id in affected {
                    self.demote_batched_object(obj_id, commands);
                }
            }

            for &id in entity_ids {
                if let Ok(obj) = scene.object(id)
                    && let Some(mesh_obj_id) = obj.current_mesh
                {
                    self.mesh_owners.entry(mesh_obj_id).or_default().push(id);
                }
                let Some(object) = Self::build_live_visual_object(scene, id, skies) else {
                    self.demote_batched_object(id, commands);
                    continue;
                };
                if let Some(batched) = self.batched_objects.get_mut(&id) {
                    let unchanged = !object.hidden
                        && object.generated.is_none()
                        && object.state == DrawState::default()
                        && batched.mesh_id == object.mesh
                        && batched.matrix == object.matrix;
                    if unchanged {
                        batched.frame = frame;
                        if batched.partial_unbatched
                            && let Some(draw) = self.objects.get_mut(&id)
                        {
                            draw.frame = frame;
                        }
                        continue;
                    }
                    self.demote_batched_object(id, commands);
                }
                self.upsert_draw_object(
                    object,
                    Some(scene),
                    frame,
                    false,
                    commands,
                    meshes,
                    materials,
                    images,
                );
            }

            let stale_batched: Vec<u32> = self
                .batched_objects
                .iter()
                .filter_map(|(&id, batched)| (batched.frame != frame).then_some(id))
                .collect();
            for id in stale_batched {
                self.demote_batched_object(id, commands);
            }
            self.rebuild_dirty_batches(commands, meshes);
            self.objects.retain(|_, draw| {
                if draw.frame == frame {
                    return true;
                }
                for &entity in &draw.entities {
                    commands.entity(entity).despawn();
                }
                false
            });
            self.visible = self.batched_objects.len()
                + self
                    .objects
                    .iter()
                    .filter(|(id, draw)| !draw.pose.1 && !self.batched_objects.contains_key(id))
                    .count();
            let _ = self.sync_all_live_materials(scene, materials);
            self.last_visual_revision = visual_rev;
            self.last_full_revision = full_rev;
            return;
        }

        // Full sync path (new generation, new simulation instance, or initial level load).
        let instance_changed =
            self.live_instance.is_some() && self.live_instance != Some(instance_id);
        if self.generation != generation || instance_changed {
            self.reset_generation(generation, commands);
        } else {
            self.clear_batches_only(commands);
            self.mesh_owners.clear();
        }
        self.frame = self.frame.wrapping_add(1);
        let frame = self.frame;
        self.visible = 0;

        // First collect live visual objects and prepare their parts/materials.
        struct BatchCandidate {
            object_id: u32,
            mesh_id: Option<u32>,
            matrix: [[f32; 4]; 4],
            parts: Vec<(
                Option<BatchKey>,
                Handle<Mesh>,
                Handle<FixedMaterial>,
                Option<u32>,
            )>,
        }
        let mut batch_counts: HashMap<BatchKey, usize> = HashMap::new();
        let mut candidates: Vec<BatchCandidate> = Vec::new();
        let mut unbatched_ids: Vec<u32> = Vec::new();

        for &id in entity_ids {
            if let Ok(obj) = scene.object(id)
                && let Some(mesh_obj_id) = obj.current_mesh
            {
                self.mesh_owners.entry(mesh_obj_id).or_default().push(id);
            }
            let Some(object) = Self::build_live_visual_object(scene, id, skies) else {
                continue;
            };
            // Check eligibility for static batching.
            let det = transform(object.matrix).to_matrix().determinant();
            let eligible = !object.hidden
                && !object.player_ball
                && !object.push_box
                && object.generated.is_none()
                && object.state == DrawState::default()
                && !self.dynamic_objects.contains(&object.id)
                && object.mesh.is_some()
                && det.abs() > 1e-12;
            if !eligible {
                self.upsert_draw_object(
                    object,
                    Some(scene),
                    frame,
                    false,
                    commands,
                    meshes,
                    materials,
                    images,
                );
                continue;
            }
            let mesh_id = object.mesh.unwrap();
            let parts = self.parts(
                &object.resource,
                object.source,
                mesh_id,
                None,
                Some(scene),
                meshes,
                materials,
                images,
            );
            // Apply live material properties before checking AlphaMode::Blend!
            let mut part_keys = Vec::with_capacity(parts.len());
            let mut any_batchable = false;
            for (mesh_handle, mat_handle) in parts {
                let live_source = self.live_materials.get(&mat_handle.id()).map(|b| b.source);
                if let Some(binding) = self.live_materials.get(&mat_handle.id()) {
                    let _ = Self::update_live_material_entry(
                        mat_handle.id(),
                        binding,
                        scene,
                        materials,
                    );
                }
                let mat_val_key = materials.get(&mat_handle).and_then(|m| {
                    (!matches!(m.alpha, AlphaMode::Blend))
                        .then(|| MaterialValueKey::from_material(m))
                });
                let mesh_layout = meshes.get(&mesh_handle).and_then(|m| {
                    if m.indices().is_none()
                        || m.attribute(Mesh::ATTRIBUTE_POSITION).is_none()
                        || m.attribute(Mesh::ATTRIBUTE_NORMAL).is_none()
                    {
                        return None;
                    }
                    Some((
                        m.attribute(Mesh::ATTRIBUTE_UV_0).is_some(),
                        m.attribute(Mesh::ATTRIBUTE_COLOR).is_some(),
                    ))
                });
                let key = match (mat_val_key, mesh_layout) {
                    (Some(mat_key), Some((has_uv, has_color))) => {
                        any_batchable = true;
                        let key = BatchKey {
                            material: mat_key,
                            has_uv,
                            has_color,
                        };
                        *batch_counts.entry(key).or_default() += 1;
                        Some(key)
                    }
                    _ => None,
                };
                part_keys.push((key, mesh_handle, mat_handle, live_source));
            }
            if any_batchable {
                candidates.push(BatchCandidate {
                    object_id: object.id,
                    mesh_id: object.mesh,
                    matrix: object.matrix,
                    parts: part_keys,
                });
            } else {
                self.upsert_draw_object(
                    object,
                    Some(scene),
                    frame,
                    false,
                    commands,
                    meshes,
                    materials,
                    images,
                );
            }
        }

        // Per-part static batching: every part whose BatchKey has >= STATIC_BATCH_MIN_PARTS
        // instances merges into a shared world-space mesh; remaining unique/blend parts spawn normally.
        let mut grouped: HashMap<BatchKey, (Handle<FixedMaterial>, Vec<StaticBatchMember>)> =
            HashMap::new();
        for candidate in candidates {
            let any_batched = candidate.parts.iter().any(|(k, _, _, _)| {
                k.is_some_and(|key| {
                    batch_counts.get(&key).copied().unwrap_or(0) >= STATIC_BATCH_MIN_PARTS
                })
            });
            if !any_batched {
                unbatched_ids.push(candidate.object_id);
                continue;
            }
            // Despawn any previous individual entity for this object.
            if let Some(previous) = self.objects.remove(&candidate.object_id) {
                for entity in previous.entities {
                    commands.entity(entity).despawn();
                }
            }
            let mut batches = Vec::new();
            let mut leftover_entities = Vec::new();
            let mut leftover_materials = Vec::new();
            let obj_transform = transform(candidate.matrix);
            for (opt_key, source_mesh, mat_handle, live_material_source) in candidate.parts {
                if let Some(key) = opt_key
                    && batch_counts.get(&key).copied().unwrap_or(0) >= STATIC_BATCH_MIN_PARTS
                {
                    if !batches.contains(&key) {
                        batches.push(key);
                    }
                    grouped
                        .entry(key)
                        .or_insert_with(|| {
                            // Clone a dedicated immutable FixedMaterial for this static batch so
                            // mutating any single live_id material never affects other batched objects.
                            let batch_mat = materials
                                .get(&mat_handle)
                                .cloned()
                                .map(|m| materials.add(m))
                                .unwrap_or(mat_handle);
                            (batch_mat, Vec::new())
                        })
                        .1
                        .push(StaticBatchMember {
                            object_id: candidate.object_id,
                            source_mesh,
                            matrix: candidate.matrix,
                            live_material_source,
                        });
                } else {
                    leftover_materials.push(mat_handle.clone());
                    leftover_entities.push(
                        commands
                            .spawn((
                                GameMesh,
                                Mesh3d(source_mesh),
                                FixedMaterial3d(mat_handle),
                                obj_transform,
                                Visibility::Visible,
                            ))
                            .id(),
                    );
                }
            }
            let partial_unbatched = !leftover_entities.is_empty();
            if partial_unbatched {
                self.objects.insert(
                    candidate.object_id,
                    DrawObject {
                        mesh: candidate.mesh_id,
                        entities: leftover_entities,
                        materials: leftover_materials,
                        pose: (candidate.matrix, false),
                        state: DrawState::default(),
                        frame,
                    },
                );
            }
            self.batched_objects.insert(
                candidate.object_id,
                BatchedObject {
                    mesh_id: candidate.mesh_id,
                    matrix: candidate.matrix,
                    batches,
                    partial_unbatched,
                    frame,
                },
            );
            self.visible += 1;
        }
        for id in unbatched_ids {
            if let Some(object) = Self::build_live_visual_object(scene, id, skies) {
                self.upsert_draw_object(
                    object,
                    Some(scene),
                    frame,
                    false,
                    commands,
                    meshes,
                    materials,
                    images,
                );
            }
        }
        for (key, (material, members)) in grouped {
            let combined = build_batched_mesh(&members, key.has_uv, key.has_color, meshes);
            let mesh = meshes.add(combined);
            let entity = commands
                .spawn((
                    GameMesh,
                    StaticGameMesh,
                    Mesh3d(mesh.clone()),
                    FixedMaterial3d(material.clone()),
                    Transform::IDENTITY,
                    Visibility::Visible,
                ))
                .id();
            self.static_batches.insert(
                key,
                StaticBatch {
                    entity,
                    mesh,
                    members,
                    dirty: false,
                },
            );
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
        let _ = self.sync_all_live_materials(scene, materials);
        self.live_instance = Some(instance_id);
        self.last_visual_revision = visual_rev;
        self.last_full_revision = full_rev;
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
            self.reset_generation(generation, commands);
        } else if !self.static_batches.is_empty() {
            self.clear_batches_only(commands);
        }
        self.live_instance = None;
        self.frame = self.frame.wrapping_add(1);
        let frame = self.frame;
        self.visible = 0;
        for object in objects {
            self.upsert_draw_object(
                object, live, frame, false, commands, meshes, materials, images,
            );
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
            let _ = self.sync_all_live_materials(scene, materials);
        }
    }
}

fn batch_indices(indices: Vec<u32>, vertices: usize) -> Indices {
    if vertices <= usize::from(u16::MAX) + 1 {
        Indices::U16(indices.into_iter().map(|index| index as u16).collect())
    } else {
        Indices::U32(indices)
    }
}

fn build_batched_mesh(
    members: &[StaticBatchMember],
    has_uv: bool,
    has_color: bool,
    meshes: &Assets<Mesh>,
) -> Mesh {
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut normals: Vec<[f32; 3]> = Vec::new();
    let mut uvs: Vec<[f32; 2]> = Vec::new();
    let mut colors: Vec<[f32; 4]> = Vec::new();
    let mut indices: Vec<u32> = Vec::new();
    let mut remap: Vec<u32> = Vec::new();

    for member in members {
        let Some(src) = meshes.get(&member.source_mesh) else {
            continue;
        };
        let Some(VertexAttributeValues::Float32x3(src_pos)) =
            src.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            continue;
        };
        let Some(VertexAttributeValues::Float32x3(src_norm)) =
            src.attribute(Mesh::ATTRIBUTE_NORMAL)
        else {
            continue;
        };
        let src_uv = if has_uv {
            match src.attribute(Mesh::ATTRIBUTE_UV_0) {
                Some(VertexAttributeValues::Float32x2(v)) => Some(v.as_slice()),
                _ => continue,
            }
        } else {
            None
        };
        let src_col = if has_color {
            match src.attribute(Mesh::ATTRIBUTE_COLOR) {
                Some(VertexAttributeValues::Float32x4(v)) => Some(v.as_slice()),
                _ => continue,
            }
        } else {
            None
        };
        let Some(src_idx) = src.indices() else {
            continue;
        };
        let world_mat = transform(member.matrix).to_matrix();
        let flip_winding = world_mat.determinant() < 0.0;
        let normal_mat = Mat3::from_mat4(world_mat).inverse().transpose();
        remap.clear();
        remap.resize(src_pos.len(), u32::MAX);
        let mut triangles = src_idx.iter();
        while let (Some(a), Some(b), Some(c)) =
            (triangles.next(), triangles.next(), triangles.next())
        {
            let ordered = if flip_winding { [a, c, b] } else { [a, b, c] };
            for i in ordered {
                let mapped = if remap[i] != u32::MAX {
                    remap[i]
                } else {
                    let next = positions.len() as u32;
                    remap[i] = next;
                    positions.push(
                        world_mat
                            .transform_point3(Vec3::from_array(src_pos[i]))
                            .to_array(),
                    );
                    normals.push(
                        (normal_mat * Vec3::from_array(src_norm[i]))
                            .normalize_or_zero()
                            .to_array(),
                    );
                    if let Some(uv) = src_uv {
                        uvs.push(uv[i]);
                    }
                    if let Some(col) = src_col {
                        colors.push(col[i]);
                    }
                    next
                };
                indices.push(mapped);
            }
        }
    }

    let mut mesh = Mesh::new(
        PrimitiveTopology::TriangleList,
        RenderAssetUsages::default(),
    );
    let vertex_count = positions.len();
    mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, positions);
    mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, normals);
    if has_uv {
        mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, uvs);
    }
    if has_color {
        mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, colors);
    }
    // Source faces are 16-bit. Only a merged batch can exceed their range.
    mesh.insert_indices(batch_indices(indices, vertex_count));
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_batches_only_widen_indices_when_the_last_vertex_needs_it() {
        assert_eq!(
            batch_indices(vec![0, 1, 65535], 65536),
            Indices::U16(vec![0, 1, 65535])
        );
        assert_eq!(
            batch_indices(vec![0, 1, 65536], 65537),
            Indices::U32(vec![0, 1, 65536])
        );
    }

    #[test]
    fn batches_preserve_winding_and_remap_both_source_index_widths() {
        let mut meshes = Assets::<Mesh>::default();
        let mut member = |object_id, indices, scale| {
            let mut mesh = Mesh::new(PrimitiveTopology::TriangleList, default());
            mesh.insert_attribute(
                Mesh::ATTRIBUTE_POSITION,
                vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            );
            mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[0., 0., 1.]; 3]);
            mesh.insert_indices(indices);
            StaticBatchMember {
                object_id,
                source_mesh: meshes.add(mesh),
                matrix: Mat4::from_scale(Vec3::new(scale, 1., 1.)).to_cols_array_2d(),
                live_material_source: None,
            }
        };
        let members = [
            member(1, Indices::U16(vec![0, 1, 2]), 1.),
            member(2, Indices::U32(vec![0, 1, 2]), -1.),
        ];
        let batch = build_batched_mesh(&members, false, false, &meshes);
        assert_eq!(batch.indices(), Some(&Indices::U16(vec![0, 1, 2, 3, 4, 5])));
        let Some(VertexAttributeValues::Float32x3(positions)) =
            batch.attribute(Mesh::ATTRIBUTE_POSITION)
        else {
            panic!("batch has no positions");
        };
        for triangle in positions.chunks_exact(3) {
            let a = Vec3::from_array(triangle[0]);
            let b = Vec3::from_array(triangle[1]);
            let c = Vec3::from_array(triangle[2]);
            assert!((b - a).cross(c - a).z > 0.);
        }
    }

    fn triangle_scene() -> SceneResource {
        let pack = ballance_core::resources::ResourcePack::empty_native(["test"]);
        let mut source = (*pack.resource("test").unwrap()).clone();
        source.meshes.insert(
            0,
            ballance_host::assets::geometry::Mesh {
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
        source
    }

    #[test]
    fn fading_state_keeps_draw_entities_and_material_handles_and_reuses_geometry_after_reset() {
        use ballance_host::assets::parameter::{StoredValue, Value};
        use bevy::ecs::world::CommandQueue;
        let source = Arc::new(triangle_scene());
        let object = |id, namespace, state| VisualObject {
            id,
            player_ball: false,
            push_box: false,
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
            let handle = &world.get::<FixedMaterial3d>(current).unwrap().0;
            if step > 0 {
                assert_eq!(*private_material.get_or_insert(handle.id()), handle.id());
            }
            let shared = view.objects[&2].entities[0];
            let base = &world.get::<FixedMaterial3d>(shared).unwrap().0;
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

    #[test]
    fn geometry_cache_only_keeps_meshes_of_live_sources_between_views() {
        let mut meshes = Assets::default();
        let mut materials = Assets::default();
        let mut images = Assets::default();
        let mut load = |view: &mut SceneView, name: &str, source: &Arc<SceneResource>| {
            view.parts(
                name,
                source,
                0,
                None,
                None,
                &mut meshes,
                &mut materials,
                &mut images,
            )[0]
            .0
            .id()
        };
        let mut view = SceneView::default();
        let shared = Arc::new(triangle_scene());
        let shared_mesh = load(&mut view, "Balls", &shared);
        for _ in 0..4 {
            let level = Arc::new(triangle_scene());
            let weak = Arc::downgrade(&level);
            load(&mut view, "Level_01", &level);
            drop(level);
            assert!(weak.upgrade().is_none());
            let mut next = SceneView::default();
            next.carry_caches_from(&mut view);
            assert_eq!(next.geometry_cache.len(), 1);
            assert_eq!(load(&mut next, "Balls", &shared), shared_mesh);
            view = next;
        }
    }

    #[test]
    fn mipmaps_cover_odd_edges_and_filter_in_premultiplied_linear_space() {
        for size in [[3, 1], [1, 3]] {
            let (_, data) =
                build_mipmaps(size, vec![0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255]);
            assert_eq!(&data[12..], &[156, 156, 156, 255]);
        }
        let mut pixels = vec![0; 5 * 3 * 4];
        pixels[14 * 4..].copy_from_slice(&[255, 128, 0, 255]);
        let (_, data) = build_mipmaps([5, 3], pixels);
        assert_eq!(&data[60..], &[0, 0, 0, 0, 255, 128, 0, 34, 255, 128, 0, 17]);
        let (_, data) = build_mipmaps([2, 1], vec![255, 0, 0, 255, 0, 255, 0, 0]);
        assert_eq!(&data[8..], &[255, 0, 0, 128]);
    }

    #[test]
    fn mipmap_chain_and_anisotropy_toggle_update_only_3d_samplers() {
        let (levels_pot, data_pot) = build_mipmaps([8, 8], vec![255u8; 8 * 8 * 4]);
        assert_eq!(levels_pot, 4);
        assert_eq!(data_pot.len(), (64 + 16 + 4 + 1) * 4);

        let (levels_npot, data_npot) = build_mipmaps([5, 3], vec![128u8; 5 * 3 * 4]);
        assert_eq!(levels_npot, 3);
        assert_eq!(data_npot.len(), (15 + 2 + 1) * 4);

        let mut images = Assets::<Image>::default();
        let tex_3d = images.add(rgba_image_mipmapped(
            [4, 4],
            vec![200u8; 4 * 4 * 4],
            ImageAddressMode::Repeat,
            false,
        ));
        let tex_ui = images.add(rgba_image(
            [4, 4],
            vec![200u8; 4 * 4 * 4],
            ImageAddressMode::ClampToEdge,
        ));
        let tex_particle = images.add(rgba_image(
            [4, 4],
            vec![200u8; 4 * 4 * 4],
            ImageAddressMode::ClampToEdge,
        ));
        let mut view = SceneView::default();
        view.images.insert(
            (
                PathBuf::from("floor.bmp"),
                None,
                ImageAddressMode::Repeat as u8,
                false,
            ),
            tex_3d.clone(),
        );
        view.images.insert(
            (
                PathBuf::from("particle_smoke.bmp"),
                None,
                ImageAddressMode::ClampToEdge as u8,
                false,
            ),
            tex_particle.clone(),
        );
        view.images.insert(
            (
                PathBuf::from("font.bmp"),
                None,
                ImageAddressMode::ClampToEdge as u8,
                true,
            ),
            tex_ui.clone(),
        );

        view.set_anisotropic_filtering(true, &mut images);
        let ImageSampler::Descriptor(desc_3d) = &images.get(&tex_3d).unwrap().sampler else {
            panic!("expected descriptor sampler");
        };
        assert_eq!(desc_3d.anisotropy_clamp, 16);
        let ImageSampler::Descriptor(desc_particle) = &images.get(&tex_particle).unwrap().sampler
        else {
            panic!("expected descriptor sampler");
        };
        assert_eq!(desc_particle.anisotropy_clamp, 1);
        let ImageSampler::Descriptor(desc_ui) = &images.get(&tex_ui).unwrap().sampler else {
            panic!("expected descriptor sampler");
        };
        assert_eq!(desc_ui.anisotropy_clamp, 1);

        view.set_anisotropic_filtering(false, &mut images);
        let ImageSampler::Descriptor(desc_3d) = &images.get(&tex_3d).unwrap().sampler else {
            panic!("expected descriptor sampler");
        };
        assert_eq!(desc_3d.anisotropy_clamp, 1);

        let neutral = ballance_host::assets::appearance::Material {
            diffuse: [1.; 4],
            ambient: [0.; 4],
            specular: [0.; 4],
            emissive: [0.; 4],
            power: 0.,
            flags: 0,
            modes: 0,
            texture: None,
        };
        assert!(material_metalness(b"Rail", Some(b"Rail_Environment.bmp"), &neutral) >= 85);
        assert!(material_metalness(b"Metal", Some(b"Metal_stained.bmp"), &neutral) >= 60);
        assert_eq!(
            material_metalness(b"Metal", Some(b"Metal_stained.bmp"), &neutral)
                & METAL_MASK_ACHROMATIC,
            0
        );
        let box_metal = material_metalness(b"Holzbeschlag", Some(b"E_Holzbeschlag.bmp"), &neutral);
        assert!((box_metal & 0xFF) >= 65);
        assert_ne!(box_metal & METAL_MASK_ACHROMATIC, 0);
        let bridge_metal = material_metalness(b"Wood", Some(b"Wood_Metal.bmp"), &neutral);
        assert!((bridge_metal & 0xFF) >= 65);
        assert_ne!(bridge_metal & METAL_MASK_ACHROMATIC, 0);
        assert_eq!(
            material_metalness(b"Ball_Stone", Some(b"Ball_Stone.bmp"), &neutral),
            0
        );
        assert!(material_metalness(b"Road", Some(b"Floor_Top_Profil.bmp"), &neutral) <= 15);
        assert_eq!(
            material_metalness(b"Road", Some(b"Floor_Top_Flat.bmp"), &neutral),
            0
        );
        assert_eq!(
            material_metalness(b"Wood", Some(b"Wood_Plain.bmp"), &neutral),
            0
        );
        let lantern_glass =
            material_metalness(b"Laterne_Glas", Some(b"Laterne_Glas.bmp"), &neutral);
        assert_ne!(lantern_glass & MATERIAL_LANTERN_GLASS, 0);
        let menu_lantern_glass =
            material_metalness(b"I_Laterne_Glas", Some(b"Laterne_Glas.bmp"), &neutral);
        assert_ne!(menu_lantern_glass & MATERIAL_LANTERN_GLASS, 0);
        let lantern_metal = material_metalness(b"Laterne_Metal", None, &neutral);
        assert_eq!(lantern_metal & MATERIAL_LANTERN_GLASS, 0);
        assert!((lantern_metal & 0xFF) >= 60);
    }

    #[test]
    fn same_instance_restore_sync_keeps_static_batches_and_restores_transforms_in_place() {
        use ballance_host::scene::SceneContext;
        use bevy::ecs::world::CommandQueue;

        let mut source = triangle_scene();
        source.objects.clear();
        let make_entity = |x: f32| ballance_host::assets::geometry::Entity {
            pickable: true,
            world_matrix: [
                [1., 0., 0., 0.],
                [0., 1., 0., 0.],
                [0., 0., 1., 0.],
                [x, 0., 0., 1.],
            ],
            parent: None,
            current_mesh: Some(0),
            meshes: vec![Some(0)],
        };
        source
            .objects
            .push(ballance_host::assets::scene::ObjectSlot {
                class: 32,
                name: b"Mesh".to_vec(),
            });
        for (local, x) in [(1u32, 0.), (2, 10.), (3, 20.), (4, 30.)] {
            source
                .objects
                .push(ballance_host::assets::scene::ObjectSlot {
                    class: 33,
                    name: format!("Obj_{local}").into_bytes(),
                });
            source.entities.insert(local, make_entity(x));
        }
        source.bindings = Arc::new(ballance_host::binding::SceneBindings {
            reserved: (0..=4).collect(),
            ..Default::default()
        });
        let source = Arc::new(source);

        let mut live = SceneContext::default();
        live.load("test", source, None).unwrap();
        let entity_ids: Vec<u32> = live
            .objects()
            .filter(|o| o.matrix.is_some())
            .map(|o| o.id)
            .collect();
        assert_eq!(entity_ids.len(), 4);
        let moving_id = entity_ids[3];

        // Capture snapshot at t=0.
        let snap_t0 = live.snapshot();

        let mut world = World::new();
        let mut queue = CommandQueue::default();
        let mut view = SceneView::default();
        let mut meshes = Assets::default();
        let mut materials = Assets::default();
        let mut images = Assets::default();
        let mut skies = Vec::new();
        let generation = SceneGeneration {
            revision: 1,
            level: 1,
            live: true,
        };

        // Initial sync builds static batch for the 4 identical objects.
        let pres_t0 = live.presentation_snapshot().into_scene();
        {
            let mut commands = Commands::new(&mut queue, &world);
            view.sync_live(
                generation,
                &pres_t0,
                &entity_ids,
                &mut skies,
                &mut commands,
                &mut meshes,
                &mut materials,
                &mut images,
            );
        }
        queue.apply(&mut world);
        assert_eq!(view.static_batches.len(), 1);
        let initial_batch_entity = view.static_batches.values().next().unwrap().entity;

        // Move one object forward (simulating playing forward to t=1).
        live.set_matrix(
            moving_id,
            [
                [1., 0., 0., 0.],
                [0., 1., 0., 0.],
                [0., 0., 1., 0.],
                [99., 0., 0., 1.],
            ],
            false,
        )
        .unwrap();
        let pres_t1 = live.presentation_snapshot().into_scene();
        {
            let mut commands = Commands::new(&mut queue, &world);
            view.sync_live(
                generation,
                &pres_t1,
                &entity_ids,
                &mut skies,
                &mut commands,
                &mut meshes,
                &mut materials,
                &mut images,
            );
        }
        queue.apply(&mut world);
        assert_eq!(view.static_batches.len(), 1);
        assert_eq!(
            view.static_batches.values().next().unwrap().entity,
            initial_batch_entity
        );
        let moved_entity = view.objects[&moving_id].entities[0];
        assert_eq!(
            world.get::<Transform>(moved_entity).unwrap().translation.x,
            99.
        );

        // Restore snapshot back to t=0 (bumps visual_full_revision on the same visual_instance_id).
        live.restore_snapshot(&snap_t0);
        let pres_restored = live.presentation_snapshot().into_scene();
        assert_eq!(
            pres_restored.visual_instance_id(),
            pres_t0.visual_instance_id()
        );
        assert!(pres_restored.visual_full_revision() > pres_t1.visual_full_revision());
        {
            let mut commands = Commands::new(&mut queue, &world);
            view.sync_live(
                generation,
                &pres_restored,
                &entity_ids,
                &mut skies,
                &mut commands,
                &mut meshes,
                &mut materials,
                &mut images,
            );
        }
        queue.apply(&mut world);

        // Unchanged static batch entity stays untouched (no despawn/respawn flicker),
        // and the dynamic entity's Transform reverts in place to x=30!
        assert_eq!(view.static_batches.len(), 1);
        assert_eq!(
            view.static_batches.values().next().unwrap().entity,
            initial_batch_entity
        );
        assert_eq!(view.objects[&moving_id].entities[0], moved_entity);
        assert_eq!(
            world.get::<Transform>(moved_entity).unwrap().translation.x,
            30.
        );
        assert_eq!(view.visible, 4);
    }

    #[test]
    fn sync_ghost_ball_inflates_shell_clears_alpha_test_and_caches_pose() {
        use bevy::ecs::world::CommandQueue;

        let mut world = World::new();
        let mut queue = CommandQueue::default();
        let mut view = SceneView::default();
        let mut meshes = Assets::default();
        let mut materials = Assets::default();
        let mut images = Assets::default();

        let ghost = GhostBall {
            world_matrix: [
                [1., 0., 0., 0.],
                [0., 1., 0., 0.],
                [0., 0., 1., 0.],
                [12., 4., -6., 1.],
            ],
            kind: Some("Ball_Stone".into()),
            alpha: 0.45,
        };
        {
            let mut commands = Commands::new(&mut queue, &world);
            view.sync_ghost_ball(
                Some(&ghost),
                None,
                &mut commands,
                &mut meshes,
                &mut materials,
                &mut images,
            );
        }
        queue.apply(&mut world);

        let entity = view.ghost.as_ref().unwrap().entities[0];
        assert!(world.get::<GhostMesh>(entity).is_some());
        assert!(world.get::<GameMesh>(entity).is_none());
        let tf = world.get::<Transform>(entity).unwrap();
        assert!((tf.scale.x - GHOST_SCALE_FACTOR).abs() < 1e-5);
        assert!((tf.scale.y - GHOST_SCALE_FACTOR).abs() < 1e-5);
        assert!((tf.scale.z - GHOST_SCALE_FACTOR).abs() < 1e-5);
        let mat_handle = &world.get::<FixedMaterial3d>(entity).unwrap().0;
        let mat = materials.get(mat_handle).unwrap();
        assert_eq!(mat.alpha, AlphaMode::Blend);
        assert!(!mat.depth_write);
        assert_eq!(mat.depth_compare, 4);
        assert_eq!(mat.surface.alpha_test, UVec4::ZERO);
        assert!(!mat.texture_cutout);

        // Re-syncing the exact same pose does not rewrite Transform.
        world.clear_trackers();
        {
            let mut commands = Commands::new(&mut queue, &world);
            view.sync_ghost_ball(
                Some(&ghost),
                None,
                &mut commands,
                &mut meshes,
                &mut materials,
                &mut images,
            );
        }
        queue.apply(&mut world);
        let mut changed = world.query_filtered::<Entity, (With<GhostMesh>, Changed<Transform>)>();
        assert_eq!(changed.iter(&world).count(), 0);
    }
}
