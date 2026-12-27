//! Hardware ray tracing (`EXPERIMENTAL_RAY_QUERY`) with dedicated Metal and Vulkan backends.
//!
//! Merges all `StaticGameMesh` batches into a single unified `PREFER_FAST_TRACE` BLAS
//! (eliminating overlapping world-spanning TLAS bounding boxes so every ray traverses
//! one tight spatial BVH), while caching individual BLASes only for small dynamic objects.
mod metal;
pub(super) mod sun;
mod vulkan;

use super::{
    fixed::{FixedMaterial, FixedMaterial3d},
    scene::{GameMesh, PlayerBallMesh, PushBoxMesh, StaticGameMesh},
};
use bevy::{
    camera::primitives::Aabb,
    mesh::{Indices, VertexAttributeValues},
    prelude::*,
    render::{
        Extract, ExtractSchedule, Render, RenderApp, RenderSystems,
        renderer::{RenderAdapterInfo, RenderContext, RenderDevice, RenderQueue},
    },
};
use std::{
    collections::{HashMap, HashSet},
    sync::atomic::{AtomicU8, Ordering},
};
use wgpu::{
    AccelerationStructureFlags, AccelerationStructureGeometryFlags,
    AccelerationStructureUpdateMode, Blas, BlasBuildEntry, BlasGeometries,
    BlasGeometrySizeDescriptors, BlasTriangleGeometrySizeDescriptor, Buffer, BufferDescriptor,
    BufferUsages, CommandEncoder, CreateBlasDescriptor, CreateTlasDescriptor, Features,
    IndexFormat, Tlas, TlasInstance, VertexFormat,
};

pub(crate) const MAX_RT_INSTANCES: usize = 1024;
const MAX_RT_TRIANGLES: usize = 262_144;
/// Fixed start offset in `tri_normal_buffer` for dynamic BLASes.
/// Static world triangles occupy `1..DYNAMIC_TRI_BASE`, so rebuilding the static
/// BLAS on level change never invalidates cached dynamic BLASes.
const DYNAMIC_TRI_BASE: u32 = 196_608;
/// Flag bit in `RtInstanceGpu.meta[1]` indicating per-triangle material indices
/// packed into `rt_tri_normals[tri].w` (used by the unified static BLAS).
const RT_FLAG_PER_TRI_MATERIAL: u32 = 2;
// Bit 0 is visible to direct shadows and reflections, bit 1 to diffuse
// probes. The player and push boxes have continuous receiver-side occlusion.
const WORLD_MASK: u8 = 0b11;
const SURFACE_ONLY: u8 = 0b01;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RtBackendKind {
    None = 0,
    Metal = 1,
    Vulkan = 2,
}

static ACTIVE_BACKEND: AtomicU8 = AtomicU8::new(0);

pub fn active_backend() -> RtBackendKind {
    match ACTIVE_BACKEND.load(Ordering::Relaxed) {
        1 => RtBackendKind::Metal,
        2 => RtBackendKind::Vulkan,
        _ => RtBackendKind::None,
    }
}

pub fn is_active() -> bool {
    active_backend() != RtBackendKind::None
}

pub(crate) fn shader_defs() -> &'static [&'static str] {
    match active_backend() {
        RtBackendKind::Metal => metal::SHADER_DEFS,
        RtBackendKind::Vulkan => vulkan::SHADER_DEFS,
        RtBackendKind::None => &[],
    }
}

fn set_active_backend(kind: RtBackendKind) {
    ACTIVE_BACKEND.store(kind as u8, Ordering::Relaxed);
}

/// Main-world toggle synchronized from `Gui::per_pixel_raytrace`.
#[derive(Resource, Default)]
pub(crate) struct HardwareRtEnabled(pub bool);

enum RtBackend {
    Metal(metal::MetalRtBackend),
    Vulkan(vulkan::VulkanRtBackend),
}

pub(super) fn probe_backend(
    device: &RenderDevice,
    adapter: &RenderAdapterInfo,
    expected: wgpu::Backend,
) -> Option<String> {
    if adapter.backend != expected
        || !device.features().contains(Features::EXPERIMENTAL_RAY_QUERY)
    {
        return None;
    }
    Some(adapter.name.clone())
}

pub(super) fn create_tlas(device: &RenderDevice, label: &'static str, max_instances: u32) -> Tlas {
    device.wgpu_device().create_tlas(&CreateTlasDescriptor {
        label: Some(label),
        max_instances,
        flags: AccelerationStructureFlags::PREFER_FAST_BUILD,
        update_mode: AccelerationStructureUpdateMode::Build,
    })
}

pub(super) fn create_blas(
    device: &RenderDevice,
    label: &'static str,
    vertex_count: u32,
    index_count: u32,
) -> (Blas, BlasTriangleGeometrySizeDescriptor) {
    let size_desc = BlasTriangleGeometrySizeDescriptor {
        vertex_format: VertexFormat::Float32x3,
        vertex_count,
        index_format: Some(IndexFormat::Uint32),
        index_count: Some(index_count),
        flags: AccelerationStructureGeometryFlags::OPAQUE,
    };
    let blas = device.wgpu_device().create_blas(
        &CreateBlasDescriptor {
            label: Some(label),
            flags: AccelerationStructureFlags::PREFER_FAST_TRACE,
            update_mode: AccelerationStructureUpdateMode::Build,
        },
        BlasGeometrySizeDescriptors::Triangles {
            descriptors: vec![size_desc.clone()],
        },
    );
    (blas, size_desc)
}

pub(super) fn blas_triangle_geometry<'a>(
    size: &'a BlasTriangleGeometrySizeDescriptor,
    vertex_buffer: &'a Buffer,
    index_buffer: &'a Buffer,
) -> BlasGeometries<'a> {
    BlasGeometries::TriangleGeometries(vec![wgpu::BlasTriangleGeometry {
        size,
        vertex_buffer,
        first_vertex: 0,
        vertex_stride: 12,
        index_buffer: Some(index_buffer),
        first_index: Some(0),
        transform_buffer: None,
        transform_buffer_offset: None,
    }])
}

impl RtBackend {
    fn probe(device: &RenderDevice, adapter: &RenderAdapterInfo) -> Option<Self> {
        if let Some(m) = metal::MetalRtBackend::probe(device, adapter) {
            return Some(Self::Metal(m));
        }
        if let Some(v) = vulkan::VulkanRtBackend::probe(device, adapter) {
            return Some(Self::Vulkan(v));
        }
        None
    }

    fn kind(&self) -> RtBackendKind {
        match self {
            Self::Metal(_) => RtBackendKind::Metal,
            Self::Vulkan(_) => RtBackendKind::Vulkan,
        }
    }

    fn label(&self) -> (&'static str, &str) {
        match self {
            Self::Metal(m) => ("Metal", &m.adapter_name),
            Self::Vulkan(v) => ("Vulkan", &v.adapter_name),
        }
    }

    fn create_tlas(&self, device: &RenderDevice) -> Tlas {
        let label = match self {
            Self::Metal(_) => metal::TLAS_LABEL,
            Self::Vulkan(_) => vulkan::TLAS_LABEL,
        };
        create_tlas(device, label, MAX_RT_INSTANCES as u32)
    }

    fn create_blas_buffers(
        &self,
        device: &RenderDevice,
        positions: &[[f32; 3]],
        indices: &[u32],
    ) -> (Buffer, Buffer) {
        match self {
            Self::Metal(m) => m.create_blas_buffers(device, positions, indices),
            Self::Vulkan(v) => v.create_blas_buffers(device, positions, indices),
        }
    }

    fn create_blas(
        &self,
        device: &RenderDevice,
        vertex_count: u32,
        index_count: u32,
    ) -> (Blas, BlasTriangleGeometrySizeDescriptor) {
        let label = match self {
            Self::Metal(_) => metal::BLAS_LABEL,
            Self::Vulkan(_) => vulkan::BLAS_LABEL,
        };
        create_blas(device, label, vertex_count, index_count)
    }

    fn triangle_geometry<'a>(
        &self,
        size: &'a BlasTriangleGeometrySizeDescriptor,
        vertex_buffer: &'a Buffer,
        index_buffer: &'a Buffer,
    ) -> BlasGeometries<'a> {
        blas_triangle_geometry(size, vertex_buffer, index_buffer)
    }

    fn build_acceleration_structures<'a>(
        &self,
        encoder: &mut CommandEncoder,
        blas_entries: &'a [BlasBuildEntry<'a>],
        tlas: &'a Tlas,
    ) {
        // wgpu-hal records backend-appropriate acceleration-structure builds
        // and synchronization barriers before the following render pass.
        encoder.build_acceleration_structures(blas_entries.iter(), std::iter::once(tlas));
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct RtInstanceGpu {
    /// rgb = diffuse reflectance times mean linear texture color, a = metalness.
    pub albedo: [f32; 4],
    /// rgb = emissive color, a = specular power / sheen factor.
    pub emissive: [f32; 4],
    /// x = triangle normal offset in `rt_tri_normals`, y = flags.
    pub meta: [u32; 4],
}

struct ExtractedMeshData {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    tri_normals: Vec<[f32; 4]>,
}

struct ExtractedStaticWorld {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    tri_normals: Vec<[f32; 4]>,
    materials: Vec<RtInstanceGpu>,
}

#[derive(Clone, PartialEq)]
struct ExtractedDynamicInstance {
    mesh_id: AssetId<Mesh>,
    transform: [f32; 12],
    albedo: [f32; 4],
    emissive: [f32; 4],
    flags: u32,
    mask: u8,
}

/// An oriented box in world space. Compute axes from the exact transform
/// used by the TLAS, including interpolated poses between simulation ticks.
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
#[repr(C)]
struct AmbientBox {
    center: [f32; 4],
    axes: [[f32; 4]; 3],
}

impl AmbientBox {
    fn new(world: Mat4, bounds: &Aabb) -> Option<Self> {
        let center = world.transform_point3(bounds.center.into());
        let mut axes = [[0.; 4]; 3];
        let mut half = Vec3::ZERO;
        for i in 0..3 {
            let edge = world.col(i).truncate() * bounds.half_extents[i];
            half[i] = edge.length();
            if !half[i].is_finite() || half[i] < 1e-5 {
                return None;
            }
            axes[i] = (edge / half[i]).extend(half[i]).to_array();
        }
        // The spherical contact kernel fades to zero at 15 world units.
        let range = 15. + half.length();
        Some(Self {
            center: center.extend(range * range).to_array(),
            axes,
        })
    }
}

#[derive(Resource, Default)]
struct ExtractedRtScene {
    enabled: bool,
    static_signature: Option<Vec<(AssetId<Mesh>, AssetId<FixedMaterial>)>>,
    static_world_update: Option<Option<ExtractedStaticWorld>>,
    dynamic_meshes_to_upload: Vec<(AssetId<Mesh>, ExtractedMeshData)>,
    invalidated_meshes: HashSet<AssetId<Mesh>>,
    reset_dynamic: bool,
    dynamic_instances: Vec<ExtractedDynamicInstance>,
    boxes: Vec<AmbientBox>,
}

impl ExtractedRtScene {
    fn begin_frame(&mut self, enabled: bool) {
        self.enabled = enabled;
        self.static_world_update = None;
        self.invalidated_meshes.clear();
        self.dynamic_meshes_to_upload.clear();
        self.dynamic_instances.clear();
        self.boxes.clear();
        self.reset_dynamic = false;
        if !enabled {
            // In-place batch edits keep their asset IDs. Events consumed while
            // RT is off won't be replayed, so rebuild on the next enabled frame.
            self.static_signature = None;
        }
    }

    fn static_changed(
        &mut self,
        mut signature: Vec<(AssetId<Mesh>, AssetId<FixedMaterial>)>,
    ) -> bool {
        signature.sort_unstable();
        if self.static_signature.as_ref() == Some(&signature)
            && !signature
                .iter()
                .any(|(mesh, _)| self.invalidated_meshes.contains(mesh))
        {
            return false;
        }
        self.static_signature = Some(signature);
        true
    }

    fn collect_dynamic_uploads(
        &mut self,
        meshes: &Assets<Mesh>,
        cursor: u32,
        is_resident: impl Fn(&AssetId<Mesh>) -> bool,
    ) {
        let mut queued = HashSet::new();
        let mut enqueue = |id| {
            if queued.insert(id)
                && let Some(data) = meshes.get(id).and_then(extract_mesh_geometry)
            {
                let count = data.tri_normals.len();
                self.dynamic_meshes_to_upload.push((id, data));
                return count;
            }
            0
        };
        let mut end = cursor as usize;
        for instance in &self.dynamic_instances {
            let id = instance.mesh_id;
            if !is_resident(&id) || self.invalidated_meshes.contains(&id) {
                end += enqueue(id);
            }
        }
        // Before evicting any BLAS, queue all live meshes in this submission.
        // A shared mesh needs only one upload, even across both passes.
        if end > MAX_RT_TRIANGLES {
            self.reset_dynamic = true;
            for instance in &self.dynamic_instances {
                enqueue(instance.mesh_id);
            }
        }
    }
}

struct CachedBlas {
    blas: Blas,
    size_desc: BlasTriangleGeometrySizeDescriptor,
    vertex_buffer: Buffer,
    index_buffer: Buffer,
    tri_offset: u32,
    built: bool,
}

struct UnifiedStaticBlas {
    cached: CachedBlas,
    materials: Vec<RtInstanceGpu>,
}

#[derive(Resource)]
pub struct HardwareRtState {
    backend: RtBackend,
    // Keep the capability available to the menu. Only a live scene may
    // select ray-query pipelines or bind an acceleration structure.
    pub(super) scene: Option<GpuRtScene>,
}

pub(super) struct GpuRtScene {
    pub(super) tlas: Tlas,
    pub(super) instance_buffer: Buffer,
    pub(super) box_buffer: Buffer,
    prev_boxes: Vec<AmbientBox>,
    pub(super) tri_normal_buffer: Buffer,
    pub(super) casters: sun::Casters,
    dummy_blas: CachedBlas,
    static_blas: Option<UnifiedStaticBlas>,
    dynamic_blas_cache: HashMap<AssetId<Mesh>, CachedBlas>,
    dynamic_tri_cursor: u32,
    prev_dynamic_instances: Vec<ExtractedDynamicInstance>,
    prev_tlas_count: usize,
    tlas_initialized: bool,
    pub(super) tlas_dirty: bool,
    pending_static_build: bool,
    pending_dynamic_builds: Vec<AssetId<Mesh>>,
}

impl GpuRtScene {
    fn new(backend: &RtBackend, device: &RenderDevice, queue: &RenderQueue) -> Self {
        let wgpu_device = device.wgpu_device();
        let tlas = backend.create_tlas(device);
        let instance_buffer = wgpu_device.create_buffer(&BufferDescriptor {
            label: Some("ballance_rt_instances"),
            size: (MAX_RT_INSTANCES * std::mem::size_of::<RtInstanceGpu>()) as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let box_buffer = wgpu_device.create_buffer(&BufferDescriptor {
            label: Some("Ballance box occlusion"),
            // One aligned count followed by at most one box per instance.
            size: (16 + MAX_RT_INSTANCES * size_of::<AmbientBox>()) as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let tri_normal_buffer = wgpu_device.create_buffer(&BufferDescriptor {
            label: Some("ballance_rt_tri_normals"),
            size: (MAX_RT_TRIANGLES * std::mem::size_of::<[f32; 4]>()) as u64,
            usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let default_normal: [[f32; 4]; 1] = [[0., 1., 0., 0.]];
        queue.write_buffer(&tri_normal_buffer, 0, bytemuck::cast_slice(&default_normal));

        let dummy_pos = [[0.0f32; 3]; 3];
        let dummy_idx = [0u32, 1, 2];
        let (vertex_buffer, index_buffer) =
            backend.create_blas_buffers(device, &dummy_pos, &dummy_idx);
        let (blas, size_desc) = backend.create_blas(device, 3, 3);
        let dummy_blas = CachedBlas {
            blas,
            size_desc,
            vertex_buffer,
            index_buffer,
            tri_offset: 0,
            built: false,
        };
        let (api, name) = backend.label();
        info!("Hardware ray tracing initialized ({api}: {name})");
        Self {
            tlas,
            instance_buffer,
            box_buffer,
            prev_boxes: Vec::new(),
            tri_normal_buffer,
            casters: sun::Casters::new(wgpu_device),
            dummy_blas,
            static_blas: None,
            dynamic_blas_cache: HashMap::new(),
            dynamic_tri_cursor: DYNAMIC_TRI_BASE,
            prev_dynamic_instances: Vec::new(),
            prev_tlas_count: 0,
            tlas_initialized: false,
            tlas_dirty: true,
            pending_static_build: false,
            pending_dynamic_builds: Vec::new(),
        }
    }
}

pub(crate) struct HardwareRtPlugin;

impl Plugin for HardwareRtPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<HardwareRtEnabled>();
        set_active_backend(RtBackendKind::None);
    }

    fn finish(&self, app: &mut App) {
        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        let (Some(device), Some(adapter)) = (
            render_app.world().get_resource::<RenderDevice>(),
            render_app.world().get_resource::<RenderAdapterInfo>(),
        ) else {
            return;
        };
        let Some(backend) = RtBackend::probe(device, adapter) else {
            set_active_backend(RtBackendKind::None);
            return;
        };
        set_active_backend(backend.kind());
        render_app
            .insert_resource(HardwareRtState {
                backend,
                scene: None,
            })
            .init_resource::<ExtractedRtScene>()
            .add_systems(ExtractSchedule, extract_rt_scene)
            .add_systems(
                Render,
                prepare_rt_scene.in_set(RenderSystems::PrepareResources),
            );
    }
}

pub(crate) fn install(app: &mut App) {
    app.add_plugins(HardwareRtPlugin);
}

fn material_surface_props(
    mat: &FixedMaterial,
    images: &Assets<Image>,
    texture_colors: &mut HashMap<AssetId<Image>, [f32; 3]>,
) -> ([f32; 4], [f32; 4], u32) {
    let tex_rgb = mat
        .texture
        .as_ref()
        .map(|h| {
            let img_id = h.id();
            images.get(img_id).map_or([1.; 3], |image| {
                *texture_colors
                    .entry(img_id)
                    .or_insert_with(|| sample_average_rgb(image))
            })
        })
        .unwrap_or([1., 1., 1.]);
    let d = mat.surface.diffuse;
    let raw_metal = mat.surface.alpha_test.z;
    let base_metal = (raw_metal & 0xFF) as f32 * 0.01;
    let metal = if raw_metal & 0x100 != 0 {
        base_metal * 0.30
    } else {
        base_metal
    };
    let albedo = [
        (d.x * tex_rgb[0]).clamp(0., 1.),
        (d.y * tex_rgb[1]).clamp(0., 1.),
        (d.z * tex_rgb[2]).clamp(0., 1.),
        metal,
    ];
    let e = mat.surface.emissive;
    let emissive = [e.x, e.y, e.z, mat.surface.settings.x];
    let flags = u32::from(mat.double_sided);
    (albedo, emissive, flags)
}

fn extract_rt_scene(
    mut out: ResMut<ExtractedRtScene>,
    mut texture_colors: Local<HashMap<AssetId<Image>, [f32; 3]>>,
    state: Res<HardwareRtState>,
    enabled: Extract<Option<Res<HardwareRtEnabled>>>,
    mut mesh_events: Extract<MessageReader<AssetEvent<Mesh>>>,
    mut material_events: Extract<MessageReader<AssetEvent<FixedMaterial>>>,
    mut image_events: Extract<MessageReader<AssetEvent<Image>>>,
    meshes: Extract<Res<Assets<Mesh>>>,
    materials: Extract<Res<Assets<FixedMaterial>>>,
    images: Extract<Res<Assets<Image>>>,
    query: Extract<
        Query<
            (
                &Mesh3d,
                &FixedMaterial3d,
                &GlobalTransform,
                &InheritedVisibility,
                Has<StaticGameMesh>,
                Has<PlayerBallMesh>,
                Has<PushBoxMesh>,
                Option<&Aabb>,
            ),
            With<GameMesh>,
        >,
    >,
) {
    out.begin_frame(enabled.as_deref().is_some_and(|flag| flag.0));
    if !out.enabled {
        mesh_events.clear();
        material_events.clear();
        image_events.clear();
        texture_colors.clear();
        return;
    }

    // A changed colour or image can change reflected light without changing
    // either asset handle. Static batches bake these properties into the BLAS
    // material table, whereas dynamic instances resolve them every frame.
    for event in material_events.read() {
        if let AssetEvent::Modified { id } = event
            && out
                .static_signature
                .as_ref()
                .is_some_and(|s| s.iter().any(|(_, m)| m == id))
        {
            out.static_signature = None;
        }
    }
    for event in image_events.read() {
        if let AssetEvent::Modified { id } | AssetEvent::Removed { id } | AssetEvent::Unused { id } =
            event
            && texture_colors.remove(id).is_some()
            && out.static_signature.as_ref().is_some_and(|s| {
                s.iter().any(|(_, m)| {
                    materials
                        .get(*m)
                        .and_then(|m| m.texture.as_ref())
                        .is_some_and(|t| t.id() == *id)
                })
            })
        {
            out.static_signature = None;
        }
    }

    for event in mesh_events.read() {
        match *event {
            AssetEvent::Modified { id }
            | AssetEvent::Removed { id }
            | AssetEvent::Unused { id } => {
                out.invalidated_meshes.insert(id);
            }
            _ => {}
        }
    }

    let mut static_entries: Vec<(AssetId<Mesh>, AssetId<FixedMaterial>, Mat4)> = Vec::new();
    let mut static_sig: Vec<(AssetId<Mesh>, AssetId<FixedMaterial>)> = Vec::new();

    for (
        mesh_handle,
        mat_handle,
        transform,
        visibility,
        is_static,
        player_ball,
        push_box,
        bounds,
    ) in &query
    {
        if !visibility.get() {
            continue;
        }
        let Some(mat) = materials.get(&mat_handle.0) else {
            continue;
        };
        if mat.surface.alpha_test.y != 0
            || mat.surface.settings.y > 0.5
            || matches!(mat.alpha, AlphaMode::Blend)
            || (mat.surface.alpha_test.z & super::scene::MATERIAL_LANTERN_GLASS) != 0
        {
            continue;
        }
        let mesh_id = mesh_handle.0.id();
        let mat_id = mat_handle.0.id();
        if is_static {
            static_entries.push((mesh_id, mat_id, transform.to_matrix()));
            static_sig.push((mesh_id, mat_id));
            continue;
        }
        if out.dynamic_instances.len() + 64 >= MAX_RT_INSTANCES {
            continue;
        }
        let (albedo, emissive, flags) = material_surface_props(mat, &images, &mut texture_colors);
        let world = transform.to_matrix();
        let mask = if player_ball {
            SURFACE_ONLY
        } else if push_box && let Some(volume) = bounds.and_then(|b| AmbientBox::new(world, b)) {
            out.boxes.push(volume);
            SURFACE_ONLY
        } else {
            WORLD_MASK
        };
        out.dynamic_instances.push(ExtractedDynamicInstance {
            mesh_id,
            transform: mat4_to_tlas_transform(world),
            albedo,
            emissive,
            flags,
            mask,
        });
    }

    let scene = state.scene.as_ref();
    let cursor = scene.map_or(DYNAMIC_TRI_BASE, |s| s.dynamic_tri_cursor);
    out.collect_dynamic_uploads(&meshes, cursor, |id| {
        scene.is_some_and(|s| s.dynamic_blas_cache.contains_key(id))
    });
    if out.static_changed(static_sig) {
        if static_entries.is_empty() {
            out.static_world_update = Some(None);
        } else {
            let mut merged_positions = Vec::new();
            let mut merged_indices = Vec::new();
            let mut merged_normals = Vec::new();
            // Slot 0 is reserved for the unified static BLAS header; static batch materials
            // occupy slots `1..=K`, and each triangle's `w` holds `f32::from_bits(mat_slot)`.
            let mut static_materials = vec![RtInstanceGpu {
                albedo: [1., 1., 1., 0.],
                emissive: [0.; 4],
                meta: [1, RT_FLAG_PER_TRI_MATERIAL, 0, 0],
            }];
            for (mesh_id, mat_id, matrix) in static_entries {
                if static_materials.len() >= MAX_RT_INSTANCES / 2 {
                    break;
                }
                let (Some(mesh), Some(mat)) = (meshes.get(mesh_id), materials.get(mat_id)) else {
                    continue;
                };
                let Some(data) = extract_mesh_geometry(mesh) else {
                    continue;
                };
                if merged_normals.len() + data.tri_normals.len() >= DYNAMIC_TRI_BASE as usize - 1 {
                    break;
                }
                let mat_slot = static_materials.len() as u32;
                let (albedo, emissive, flags) =
                    material_surface_props(mat, &images, &mut texture_colors);
                static_materials.push(RtInstanceGpu {
                    albedo,
                    emissive,
                    meta: [1, flags, 0, 0],
                });
                let base_vertex = merged_positions.len() as u32;
                let is_identity = matrix == Mat4::IDENTITY;
                if is_identity {
                    merged_positions.extend_from_slice(&data.positions);
                } else {
                    merged_positions.extend(
                        data.positions
                            .iter()
                            .map(|&p| matrix.transform_point3(Vec3::from_array(p)).to_array()),
                    );
                }
                merged_indices.extend(data.indices.iter().map(|&i| base_vertex + i));
                let packed_slot = f32::from_bits(mat_slot);
                if is_identity {
                    merged_normals.extend(
                        data.tri_normals
                            .iter()
                            .map(|n| [n[0], n[1], n[2], packed_slot]),
                    );
                } else {
                    let normal = super::normal_matrix(matrix);
                    merged_normals.extend(data.tri_normals.iter().map(|n| {
                        let wn = (normal * Vec3::new(n[0], n[1], n[2])).normalize_or_zero();
                        [wn.x, wn.y, wn.z, packed_slot]
                    }));
                }
            }
            if merged_normals.is_empty() {
                out.static_world_update = Some(None);
            } else {
                out.static_world_update = Some(Some(ExtractedStaticWorld {
                    positions: merged_positions,
                    indices: merged_indices,
                    tri_normals: merged_normals,
                    materials: static_materials,
                }));
            }
        }
    }
}

fn prepare_rt_scene(
    extracted: Res<ExtractedRtScene>,
    device: Res<RenderDevice>,
    queue: Res<RenderQueue>,
    state: ResMut<HardwareRtState>,
) {
    let HardwareRtState { backend, scene } = state.into_inner();
    if !extracted.enabled {
        *scene = None;
        return;
    }
    let state = scene.get_or_insert_with(|| GpuRtScene::new(backend, &device, &queue));
    if extracted.boxes.len() != state.prev_boxes.len() {
        let count = extracted.boxes.len() as u32;
        queue.write_buffer(&state.box_buffer, 0, bytemuck::bytes_of(&count));
    }
    if extracted.boxes != state.prev_boxes {
        if !extracted.boxes.is_empty() {
            queue.write_buffer(
                &state.box_buffer,
                16,
                bytemuck::cast_slice(&extracted.boxes),
            );
        }
        state.prev_boxes.clone_from(&extracted.boxes);
    }
    let old_len = state.dynamic_blas_cache.len();
    if extracted.reset_dynamic {
        state.dynamic_blas_cache.clear();
    } else {
        for id in &extracted.invalidated_meshes {
            state.dynamic_blas_cache.remove(id);
        }
    }
    let evicted = old_len != state.dynamic_blas_cache.len();
    if state.dynamic_blas_cache.is_empty() {
        state.dynamic_tri_cursor = DYNAMIC_TRI_BASE;
    }

    let mut static_changed = false;
    if let Some(update) = &extracted.static_world_update {
        static_changed = true;
        match update {
            None => {
                state.static_blas = None;
                state.pending_static_build = false;
            }
            Some(world) => {
                let tri_offset = 1u32;
                state
                    .casters
                    .upload(&queue, tri_offset, &world.positions, &world.indices);
                queue.write_buffer(
                    &state.tri_normal_buffer,
                    (tri_offset as usize * std::mem::size_of::<[f32; 4]>()) as u64,
                    bytemuck::cast_slice(&world.tri_normals),
                );
                let (vertex_buffer, index_buffer) =
                    backend.create_blas_buffers(&device, &world.positions, &world.indices);
                let (blas, size_desc) = backend.create_blas(
                    &device,
                    world.positions.len() as u32,
                    world.indices.len() as u32,
                );
                state.static_blas = Some(UnifiedStaticBlas {
                    cached: CachedBlas {
                        blas,
                        size_desc,
                        vertex_buffer,
                        index_buffer,
                        tri_offset,
                        built: false,
                    },
                    materials: world.materials.clone(),
                });
                state.pending_static_build = true;
            }
        }
    }

    // Upload any new or modified dynamic meshes into BLAS + triangle normal storage.
    state.pending_dynamic_builds.clear();
    for (mesh_id, data) in &extracted.dynamic_meshes_to_upload {
        // If even the live set exceeds the normal buffer, keep the geometry
        // traceable and use the reserved default normal at slot zero.
        let tri_offset =
            reserve_dynamic_normals(&mut state.dynamic_tri_cursor, data.tri_normals.len());
        if tri_offset != 0 {
            state
                .casters
                .upload(&queue, tri_offset, &data.positions, &data.indices);
            queue.write_buffer(
                &state.tri_normal_buffer,
                (tri_offset as usize * std::mem::size_of::<[f32; 4]>()) as u64,
                bytemuck::cast_slice(&data.tri_normals),
            );
        }
        let (vertex_buffer, index_buffer) =
            backend.create_blas_buffers(&device, &data.positions, &data.indices);
        let (blas, size_desc) = backend.create_blas(
            &device,
            data.positions.len() as u32,
            data.indices.len() as u32,
        );
        state.dynamic_blas_cache.insert(
            *mesh_id,
            CachedBlas {
                blas,
                size_desc,
                vertex_buffer,
                index_buffer,
                tri_offset,
                built: false,
            },
        );
        state.pending_dynamic_builds.push(*mesh_id);
    }

    for (&id, entry) in &state.dynamic_blas_cache {
        if !entry.built && !state.pending_dynamic_builds.contains(&id) {
            state.pending_dynamic_builds.push(id);
        }
    }

    // Skip TLAS & instance buffer rebuilds when nothing in the scene moved.
    let dynamic_changed = evicted || extracted.dynamic_instances != state.prev_dynamic_instances;
    if !static_changed
        && !dynamic_changed
        && state.pending_dynamic_builds.is_empty()
        && !state.pending_static_build
        && state.tlas_initialized
    {
        return;
    }
    state.prev_dynamic_instances = extracted.dynamic_instances.clone();

    let mut gpu_instances = Vec::with_capacity(
        state.static_blas.as_ref().map_or(0, |s| s.materials.len())
            + extracted.dynamic_instances.len(),
    );
    let mut tlas_entries = Vec::with_capacity(1 + extracted.dynamic_instances.len());
    state.casters.begin();

    if let Some(static_world) = &state.static_blas {
        gpu_instances.extend_from_slice(&static_world.materials);
        state
            .casters
            .push(&static_world.cached, identity_tlas_transform());
        tlas_entries.push(TlasInstance::new(
            &static_world.cached.blas,
            identity_tlas_transform(),
            0,
            WORLD_MASK,
        ));
    }

    for inst in &extracted.dynamic_instances {
        if gpu_instances.len() >= MAX_RT_INSTANCES || tlas_entries.len() >= MAX_RT_INSTANCES {
            break;
        }
        let Some(cached) = state.dynamic_blas_cache.get(&inst.mesh_id) else {
            continue;
        };
        let slot = gpu_instances.len() as u32;
        state.casters.push(cached, inst.transform);
        gpu_instances.push(RtInstanceGpu {
            albedo: inst.albedo,
            emissive: inst.emissive,
            meta: [cached.tri_offset, inst.flags, 0, 0],
        });
        tlas_entries.push(TlasInstance::new(
            &cached.blas,
            inst.transform,
            slot,
            inst.mask,
        ));
    }

    if tlas_entries.is_empty() {
        gpu_instances.push(RtInstanceGpu::default());
        tlas_entries.push(TlasInstance::new(
            &state.dummy_blas.blas,
            identity_tlas_transform(),
            0,
            0x00,
        ));
    }

    state.casters.submit(&queue);
    queue.write_buffer(&state.instance_buffer, 0, bytemuck::cast_slice(&gpu_instances));
    let new_count = tlas_entries.len();
    for (i, entry) in tlas_entries.into_iter().enumerate() {
        state.tlas[i] = Some(entry);
    }
    for i in new_count..state.prev_tlas_count {
        state.tlas[i] = None;
    }
    state.prev_tlas_count = new_count;
    state.tlas_dirty = true;
}

/// Core3d system running immediately before `GamePass::draw` to record hardware
/// BLAS/TLAS builds into the active frame's command encoder.
pub(crate) fn build_acceleration_structures(
    state: Option<ResMut<HardwareRtState>>,
    mut ctx: RenderContext,
) {
    let Some(state) = state else {
        return;
    };
    let HardwareRtState { backend, scene } = state.into_inner();
    let Some(state) = scene else {
        return;
    };
    let need_dummy = !state.dummy_blas.built;
    if !need_dummy
        && !state.pending_static_build
        && state.pending_dynamic_builds.is_empty()
        && !state.tlas_dirty
    {
        return;
    }

    let encoder: &mut CommandEncoder = ctx.command_encoder();
    {
        let mut blas_entries = Vec::with_capacity(
            state.pending_dynamic_builds.len()
                + usize::from(need_dummy)
                + usize::from(state.pending_static_build),
        );
        if need_dummy {
            blas_entries.push(BlasBuildEntry {
                blas: &state.dummy_blas.blas,
                geometry: backend.triangle_geometry(
                    &state.dummy_blas.size_desc,
                    &state.dummy_blas.vertex_buffer,
                    &state.dummy_blas.index_buffer,
                ),
            });
        }
        if state.pending_static_build
            && let Some(static_world) = &state.static_blas
            && !static_world.cached.built
        {
            blas_entries.push(BlasBuildEntry {
                blas: &static_world.cached.blas,
                geometry: backend.triangle_geometry(
                    &static_world.cached.size_desc,
                    &static_world.cached.vertex_buffer,
                    &static_world.cached.index_buffer,
                ),
            });
        }
        for id in &state.pending_dynamic_builds {
            if let Some(cached) = state.dynamic_blas_cache.get(id)
                && !cached.built
            {
                blas_entries.push(BlasBuildEntry {
                    blas: &cached.blas,
                    geometry: backend.triangle_geometry(
                        &cached.size_desc,
                        &cached.vertex_buffer,
                        &cached.index_buffer,
                    ),
                });
            }
        }
        backend.build_acceleration_structures(encoder, &blas_entries, &state.tlas);
    }

    if need_dummy {
        state.dummy_blas.built = true;
    }
    if state.pending_static_build
        && let Some(static_world) = &mut state.static_blas
    {
        static_world.cached.built = true;
    }
    state.pending_static_build = false;
    for id in state.pending_dynamic_builds.drain(..) {
        if let Some(cached) = state.dynamic_blas_cache.get_mut(&id) {
            cached.built = true;
        }
    }
    state.tlas_initialized = true;
    state.tlas_dirty = false;
}

fn reserve_dynamic_normals(cursor: &mut u32, count: usize) -> u32 {
    if count > MAX_RT_TRIANGLES - *cursor as usize {
        return 0;
    }
    let offset = *cursor;
    *cursor += count as u32;
    offset
}

fn extract_mesh_geometry(mesh: &Mesh) -> Option<ExtractedMeshData> {
    let VertexAttributeValues::Float32x3(positions) = mesh.attribute(Mesh::ATTRIBUTE_POSITION)?
    else {
        return None;
    };
    if positions.is_empty() {
        return None;
    }
    let indices: Vec<u32> = match mesh.indices() {
        Some(Indices::U32(idx)) => idx.clone(),
        Some(Indices::U16(idx)) => idx.iter().map(|&i| i as u32).collect(),
        None => (0..positions.len() as u32).collect(),
    };
    let tri_count = indices.len() / 3;
    if tri_count == 0 {
        return None;
    }
    let indices = indices[..tri_count * 3].to_vec();
    let vnormals = match mesh.attribute(Mesh::ATTRIBUTE_NORMAL) {
        Some(VertexAttributeValues::Float32x3(n)) if n.len() == positions.len() => Some(n),
        _ => None,
    };
    let mut tri_normals = Vec::with_capacity(tri_count);
    for tri in indices.chunks_exact(3) {
        let (i0, i1, i2) = (tri[0] as usize, tri[1] as usize, tri[2] as usize);
        if i0 >= positions.len() || i1 >= positions.len() || i2 >= positions.len() {
            // Neither the BLAS nor the sun projection may read past the mesh.
            return None;
        }
        let n = if let Some(vn) = vnormals {
            let avg =
                Vec3::from_array(vn[i0]) + Vec3::from_array(vn[i1]) + Vec3::from_array(vn[i2]);
            if avg.length_squared() > 1e-6 {
                avg.normalize()
            } else {
                face_normal(positions[i0], positions[i1], positions[i2])
            }
        } else {
            face_normal(positions[i0], positions[i1], positions[i2])
        };
        tri_normals.push([n.x, n.y, n.z, 0.]);
    }
    Some(ExtractedMeshData {
        positions: positions.clone(),
        indices,
        tri_normals,
    })
}

fn face_normal(p0: [f32; 3], p1: [f32; 3], p2: [f32; 3]) -> Vec3 {
    let a = Vec3::from_array(p0);
    let b = Vec3::from_array(p1);
    let c = Vec3::from_array(p2);
    let n = (b - a).cross(c - a);
    if n.length_squared() > 1e-8 {
        n.normalize()
    } else {
        Vec3::Y
    }
}

pub(super) fn sample_average_rgb(image: &Image) -> [f32; 3] {
    let Some(data) = image.data.as_deref() else {
        return [1., 1., 1.];
    };
    let w = image.texture_descriptor.size.width as usize;
    let h = image.texture_descriptor.size.height as usize;
    if w == 0 || h == 0 || data.len() < w * h * 4 {
        return [1., 1., 1.];
    }
    use wgpu::TextureFormat::*;
    let format = image.texture_descriptor.format;
    let channels = match format {
        Rgba8Unorm | Rgba8UnormSrgb => [0, 1, 2],
        Bgra8Unorm | Bgra8UnormSrgb => [2, 1, 0],
        _ => return [1.; 3],
    };
    // Sample texel centers in an 8x8 stratification. Decode *before*
    // averaging so that a black and white checker reflects 50% gray.
    let nx = w.min(8);
    let ny = h.min(8);
    let mut sum = [0.0f32; 3];
    let mut count = 0.0f32;
    for row in 0..ny {
        let y = (2 * row + 1) * h / (2 * ny);
        for column in 0..nx {
            let x = (2 * column + 1) * w / (2 * nx);
            let idx = (y * w + x) * 4;
            let a = data[idx + 3] as f32 / 255.0;
            if a > 0.1 {
                for (value, offset) in sum.iter_mut().zip(channels) {
                    let c = data[idx + offset] as f32 / 255.;
                    *value += if format.is_srgb() {
                        Srgba::gamma_function(c)
                    } else {
                        c
                    };
                }
                count += 1.0;
            }
        }
    }
    if count <= 0.0 {
        [1., 1., 1.]
    } else {
        [sum[0] / count, sum[1] / count, sum[2] / count]
    }
}

fn identity_tlas_transform() -> [f32; 12] {
    [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.]
}

fn mat4_to_tlas_transform(m: Mat4) -> [f32; 12] {
    let x = m.x_axis;
    let y = m.y_axis;
    let z = m.z_axis;
    let w = m.w_axis;
    [x.x, y.x, z.x, w.x, x.y, y.y, z.y, w.y, x.z, y.z, z.z, w.z]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_occlusion_tracks_an_offset_mesh_with_rotation_and_scale() {
        let bounds = Aabb::from_min_max(Vec3::new(1., -2., -1.), Vec3::new(3., 2., 1.));
        let world = Mat4::from_scale_rotation_translation(
            Vec3::new(2., 1.5, 0.5),
            Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
            Vec3::new(7., 8., 9.),
        );
        let volume = AmbientBox::new(world, &bounds).unwrap();
        let center = Vec4::from_array(volume.center);
        assert!(center.truncate().abs_diff_eq(Vec3::new(7., 12., 9.), 1e-5));
        for (axis, expected) in volume.axes.into_iter().zip([
            Vec4::new(0., 1., 0., 2.),
            Vec4::new(-1., 0., 0., 3.),
            Vec4::new(0., 0., 1., 0.5),
        ]) {
            assert!(Vec4::from_array(axis).abs_diff_eq(expected, 1e-5));
        }
        assert!(AmbientBox::new(Mat4::from_scale(Vec3::X), &bounds).is_none());
    }

    #[test]
    fn ray_hit_albedo_averages_linear_opaque_texels_in_rgb_order() {
        let mut image = Image::new(
            wgpu::Extent3d {
                width: 3,
                height: 1,
                depth_or_array_layers: 1,
            },
            wgpu::TextureDimension::D2,
            vec![0, 128, 255, 255, 0, 128, 0, 255, 255, 255, 255, 0],
            wgpu::TextureFormat::Bgra8UnormSrgb,
            default(),
        );
        let mean = Vec3::from_array(sample_average_rgb(&image));
        assert!(mean.abs_diff_eq(Vec3::new(0.5, 0.21586, 0.), 1e-5));
        image.texture_descriptor.format = wgpu::TextureFormat::Rgba8Unorm;
        assert_eq!(sample_average_rgb(&image), [0., 128. / 255., 0.5]);
    }

    #[test]
    fn scaled_hit_normals_stay_perpendicular_to_world_geometry() {
        let world = Mat4::from_scale_rotation_translation(
            Vec3::new(0.5, 2., 4.),
            Quat::from_rotation_y(0.7),
            Vec3::new(5., -20., 30.),
        );
        let a = Vec3::new(1., -1., 0.);
        let b = Vec3::new(0., 1., -1.);
        let local = a.cross(b).normalize();
        let baked = (super::super::normal_matrix(world) * local).normalize();
        let geometric = world
            .transform_vector3(a)
            .cross(world.transform_vector3(b))
            .normalize();
        assert!(baked.abs_diff_eq(geometric, 1e-5));
        // The shader multiplies the local normal by the three linear columns
        // of the ray query's world_to_object matrix, ignoring translation.
        let inv = world.inverse();
        let hit = Vec3::new(
            local.dot(inv.x_axis.truncate()),
            local.dot(inv.y_axis.truncate()),
            local.dot(inv.z_axis.truncate()),
        );
        assert!(hit.normalize().abs_diff_eq(baked, 1e-5));
        assert_eq!(super::super::normal_matrix(Mat4::ZERO), Mat3::ZERO);
    }

    #[test]
    fn mat4_converts_to_row_major_3x4_tlas_transform() {
        let m = Mat4::from_scale_rotation_translation(
            Vec3::new(2., 3., 4.),
            Quat::IDENTITY,
            Vec3::new(10., 20., -30.),
        );
        let t = mat4_to_tlas_transform(m);
        assert_eq!(t, [2., 0., 0., 10., 0., 3., 0., 20., 0., 0., 4., -30.]);
    }

    fn triangle() -> Mesh {
        let mut mesh = Mesh::new(
            bevy::render::render_resource::PrimitiveTopology::TriangleList,
            bevy::asset::RenderAssetUsages::default(),
        );
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_POSITION,
            vec![[0., 0., 0.], [1., 0., 0.], [0., 0., -1.]],
        );
        mesh.insert_indices(Indices::U32(vec![0, 1, 2]));
        mesh
    }

    #[test]
    fn extract_mesh_geometry_computes_triangle_normals() {
        let data = extract_mesh_geometry(&triangle()).unwrap();
        assert_eq!(data.tri_normals.len(), 1);
        assert!((data.tri_normals[0][1] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn invalid_indices_never_reach_the_blas_or_sun_projection() {
        let mut mesh = triangle();
        mesh.insert_indices(Indices::U32(vec![0, 1, 3]));
        assert!(extract_mesh_geometry(&mesh).is_none());
    }

    #[test]
    fn reenable_rebuilds_static_geometry_even_if_batch_ids_are_unchanged() {
        let mut scene = ExtractedRtScene::default();
        let signature = vec![(AssetId::default(), AssetId::default())];
        scene.begin_frame(true);
        assert!(scene.static_changed(signature.clone()));
        scene.begin_frame(true);
        assert!(!scene.static_changed(signature.clone()));
        scene.begin_frame(false);
        scene.invalidated_meshes.insert(signature[0].0);
        scene.begin_frame(true);
        assert!(scene.invalidated_meshes.is_empty());
        assert!(scene.static_changed(signature.clone()));
        scene.begin_frame(true);
        assert!(!scene.static_changed(signature));
    }

    #[test]
    fn overflow_requeues_every_visible_mesh_once_in_the_same_frame() {
        let mut meshes = Assets::default();
        let old = meshes.add(triangle());
        let new = meshes.add(triangle());
        let mut scene = ExtractedRtScene::default();
        for remaining in [1, 0] {
            scene.begin_frame(true);
            for mesh_id in [old.id(), new.id(), old.id(), new.id()] {
                scene.dynamic_instances.push(ExtractedDynamicInstance {
                    mesh_id,
                    transform: identity_tlas_transform(),
                    albedo: [1.; 4],
                    emissive: [0.; 4],
                    flags: 0,
                    mask: WORLD_MASK,
                });
            }
            scene.collect_dynamic_uploads(&meshes, MAX_RT_TRIANGLES as u32 - remaining, |id| {
                *id == old.id()
            });
            let uploads: Vec<_> = scene
                .dynamic_meshes_to_upload
                .iter()
                .map(|(id, _)| *id)
                .collect();
            if remaining == 1 {
                assert!(!scene.reset_dynamic);
                assert_eq!(uploads, [new.id()]);
            } else {
                assert!(scene.reset_dynamic);
                assert_eq!(uploads, [new.id(), old.id()]);
            }
        }
    }

    #[test]
    fn oversized_mesh_uses_reserved_normal_without_overrunning_other_meshes() {
        let mut cursor = DYNAMIC_TRI_BASE;
        let capacity = MAX_RT_TRIANGLES - DYNAMIC_TRI_BASE as usize;
        assert_eq!(reserve_dynamic_normals(&mut cursor, capacity + 1), 0);
        assert_eq!(
            reserve_dynamic_normals(&mut cursor, capacity),
            DYNAMIC_TRI_BASE
        );
        assert_eq!(reserve_dynamic_normals(&mut cursor, 1), 0);
        assert_eq!(cursor as usize, MAX_RT_TRIANGLES);
    }
}
