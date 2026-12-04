//! Hardware ray tracing (`EXPERIMENTAL_RAY_QUERY`) with dedicated Metal and Vulkan backends.
//!
//! Merges all `StaticGameMesh` batches into a single unified `PREFER_FAST_TRACE` BLAS
//! (eliminating overlapping world-spanning TLAS bounding boxes so every ray traverses
//! one tight spatial BVH), while caching individual BLASes only for small dynamic objects.
mod metal;
mod vulkan;

use super::{
    fixed::FixedMaterial,
    scene::{GameMesh, StaticGameMesh},
};
use bevy::{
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
    Blas, BlasBuildEntry, BlasGeometries, BlasTriangleGeometrySizeDescriptor, Buffer,
    BufferDescriptor, BufferUsages, CommandEncoder, Tlas, TlasInstance,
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
        match self {
            Self::Metal(m) => m.create_tlas(device),
            Self::Vulkan(v) => v.create_tlas(device),
        }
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
        match self {
            Self::Metal(m) => m.create_blas(device, vertex_count, index_count),
            Self::Vulkan(v) => v.create_blas(device, vertex_count, index_count),
        }
    }

    fn triangle_geometry<'a>(
        &self,
        size: &'a BlasTriangleGeometrySizeDescriptor,
        vertex_buffer: &'a Buffer,
        index_buffer: &'a Buffer,
    ) -> BlasGeometries<'a> {
        match self {
            Self::Metal(_) => metal::blas_triangle_geometry(size, vertex_buffer, index_buffer),
            Self::Vulkan(_) => vulkan::blas_triangle_geometry(size, vertex_buffer, index_buffer),
        }
    }

    fn build_acceleration_structures<'a>(
        &self,
        encoder: &mut CommandEncoder,
        blas_entries: &'a [BlasBuildEntry<'a>],
        tlas: &'a Tlas,
    ) {
        match self {
            Self::Metal(m) => m.build_acceleration_structures(encoder, blas_entries, tlas),
            Self::Vulkan(v) => v.build_acceleration_structures(encoder, blas_entries, tlas),
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) struct RtInstanceGpu {
    /// rgb = material diffuse * average texture color, a = metalness (0..1).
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
}

#[derive(Resource, Default)]
struct ExtractedRtScene {
    enabled: bool,
    static_world_update: Option<Option<ExtractedStaticWorld>>,
    dynamic_meshes_to_upload: Vec<(AssetId<Mesh>, ExtractedMeshData)>,
    removed_meshes: Vec<AssetId<Mesh>>,
    dynamic_instances: Vec<ExtractedDynamicInstance>,
}

#[derive(Default)]
struct ExtractCaches {
    known_dynamic_meshes: HashSet<AssetId<Mesh>>,
    static_signature: Vec<(AssetId<Mesh>, AssetId<FixedMaterial>)>,
    has_static_world: bool,
    texture_colors: HashMap<AssetId<Image>, [f32; 3]>,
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
    pub(crate) tlas: Tlas,
    pub(crate) instance_buffer: Buffer,
    pub(crate) tri_normal_buffer: Buffer,
    dummy_blas: CachedBlas,
    static_blas: Option<UnifiedStaticBlas>,
    dynamic_blas_cache: HashMap<AssetId<Mesh>, CachedBlas>,
    dynamic_tri_cursor: u32,
    prev_dynamic_instances: Vec<ExtractedDynamicInstance>,
    prev_tlas_count: usize,
    tlas_initialized: bool,
    tlas_dirty: bool,
    pending_static_build: bool,
    pending_dynamic_builds: Vec<AssetId<Mesh>>,
}

impl HardwareRtState {
    fn new(backend: RtBackend, device: &RenderDevice, queue: &RenderQueue) -> Self {
        let wgpu_device = device.wgpu_device();
        let tlas = backend.create_tlas(device);
        let instance_buffer = wgpu_device.create_buffer(&BufferDescriptor {
            label: Some("ballance_rt_instances"),
            size: (MAX_RT_INSTANCES * std::mem::size_of::<RtInstanceGpu>()) as u64,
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
        queue.write_buffer(&tri_normal_buffer, 0, slice_as_bytes(&default_normal));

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
            backend,
            tlas,
            instance_buffer,
            tri_normal_buffer,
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
        let (Some(device), Some(queue), Some(adapter)) = (
            render_app.world().get_resource::<RenderDevice>().cloned(),
            render_app.world().get_resource::<RenderQueue>().cloned(),
            render_app
                .world()
                .get_resource::<RenderAdapterInfo>()
                .cloned(),
        ) else {
            return;
        };
        let Some(backend) = RtBackend::probe(&device, &adapter) else {
            set_active_backend(RtBackendKind::None);
            return;
        };
        set_active_backend(backend.kind());
        let state = HardwareRtState::new(backend, &device, &queue);
        render_app
            .insert_resource(state)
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
            *texture_colors
                .entry(img_id)
                .or_insert_with(|| images.get(img_id).map_or([1., 1., 1.], sample_average_rgb))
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
    mut caches: Local<ExtractCaches>,
    enabled: Extract<Option<Res<HardwareRtEnabled>>>,
    mut mesh_events: Extract<MessageReader<AssetEvent<Mesh>>>,
    meshes: Extract<Res<Assets<Mesh>>>,
    materials: Extract<Res<Assets<FixedMaterial>>>,
    images: Extract<Res<Assets<Image>>>,
    query: Extract<
        Query<
            (
                &Mesh3d,
                &MeshMaterial3d<FixedMaterial>,
                &GlobalTransform,
                &InheritedVisibility,
                Has<StaticGameMesh>,
            ),
            With<GameMesh>,
        >,
    >,
) {
    out.static_world_update = None;
    out.dynamic_meshes_to_upload.clear();
    out.removed_meshes.clear();
    out.dynamic_instances.clear();

    let is_enabled = enabled.as_deref().is_some_and(|flag| flag.0);
    out.enabled = is_enabled;

    let mut modified_meshes = HashSet::new();
    for event in mesh_events.read() {
        match *event {
            AssetEvent::Modified { id } => {
                modified_meshes.insert(id);
                caches.known_dynamic_meshes.remove(&id);
            }
            AssetEvent::Removed { id } | AssetEvent::Unused { id } => {
                caches.known_dynamic_meshes.remove(&id);
                out.removed_meshes.push(id);
            }
            _ => {}
        }
    }

    if !is_enabled {
        return;
    }

    let mut static_entries: Vec<(AssetId<Mesh>, AssetId<FixedMaterial>, Mat4)> = Vec::new();
    let mut static_sig: Vec<(AssetId<Mesh>, AssetId<FixedMaterial>)> = Vec::new();

    for (mesh_handle, mat_handle, transform, visibility, is_static) in &query {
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
        if !caches.known_dynamic_meshes.contains(&mesh_id) || modified_meshes.contains(&mesh_id) {
            if let Some(mesh) = meshes.get(mesh_id)
                && let Some(data) = extract_mesh_geometry(mesh)
            {
                caches.known_dynamic_meshes.insert(mesh_id);
                out.dynamic_meshes_to_upload.push((mesh_id, data));
            } else {
                continue;
            }
        }
        let (albedo, emissive, flags) =
            material_surface_props(mat, &images, &mut caches.texture_colors);
        out.dynamic_instances.push(ExtractedDynamicInstance {
            mesh_id,
            transform: mat4_to_tlas_transform(transform.to_matrix()),
            albedo,
            emissive,
            flags,
        });
    }

    static_sig.sort_unstable();
    let static_modified = static_sig
        .iter()
        .any(|(mesh_id, _)| modified_meshes.contains(mesh_id));
    if !caches.has_static_world || static_modified || static_sig != caches.static_signature {
        caches.static_signature = static_sig;
        caches.has_static_world = true;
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
                    material_surface_props(mat, &images, &mut caches.texture_colors);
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
                    merged_normals.extend(data.tri_normals.iter().map(|n| {
                        let wn = matrix
                            .transform_vector3(Vec3::new(n[0], n[1], n[2]))
                            .normalize_or_zero();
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
    let state = state.into_inner();
    for removed in &extracted.removed_meshes {
        state.dynamic_blas_cache.remove(removed);
    }
    if state.dynamic_blas_cache.is_empty() {
        state.dynamic_tri_cursor = DYNAMIC_TRI_BASE;
    }

    if !extracted.enabled {
        if !state.tlas_initialized {
            state.tlas[0] = Some(TlasInstance::new(
                &state.dummy_blas.blas,
                identity_tlas_transform(),
                0,
                0x00,
            ));
            state.prev_tlas_count = 1;
            state.tlas_dirty = true;
        }
        return;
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
                queue.write_buffer(
                    &state.tri_normal_buffer,
                    (tri_offset as usize * std::mem::size_of::<[f32; 4]>()) as u64,
                    slice_as_bytes(&world.tri_normals),
                );
                let (vertex_buffer, index_buffer) =
                    state
                        .backend
                        .create_blas_buffers(&device, &world.positions, &world.indices);
                let (blas, size_desc) = state.backend.create_blas(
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
    let needed_tris: usize = extracted
        .dynamic_meshes_to_upload
        .iter()
        .map(|(_, d)| d.tri_normals.len())
        .sum();
    if state.dynamic_tri_cursor as usize + needed_tris > MAX_RT_TRIANGLES {
        state.dynamic_blas_cache.clear();
        state.dynamic_tri_cursor = DYNAMIC_TRI_BASE;
    }

    state.pending_dynamic_builds.clear();
    for (mesh_id, data) in &extracted.dynamic_meshes_to_upload {
        let tri_count = data.tri_normals.len() as u32;
        if tri_count == 0
            || state.dynamic_tri_cursor as usize + data.tri_normals.len() > MAX_RT_TRIANGLES
        {
            continue;
        }
        let tri_offset = state.dynamic_tri_cursor;
        state.dynamic_tri_cursor += tri_count;
        queue.write_buffer(
            &state.tri_normal_buffer,
            (tri_offset as usize * std::mem::size_of::<[f32; 4]>()) as u64,
            slice_as_bytes(&data.tri_normals),
        );
        let (vertex_buffer, index_buffer) =
            state
                .backend
                .create_blas_buffers(&device, &data.positions, &data.indices);
        let (blas, size_desc) = state.backend.create_blas(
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
    let dynamic_changed = extracted.dynamic_instances != state.prev_dynamic_instances;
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

    if let Some(static_world) = &state.static_blas {
        gpu_instances.extend_from_slice(&static_world.materials);
        tlas_entries.push(TlasInstance::new(
            &static_world.cached.blas,
            identity_tlas_transform(),
            0,
            0xFF,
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
        gpu_instances.push(RtInstanceGpu {
            albedo: inst.albedo,
            emissive: inst.emissive,
            meta: [cached.tri_offset, inst.flags, 0, 0],
        });
        tlas_entries.push(TlasInstance::new(&cached.blas, inst.transform, slot, 0xFF));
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

    queue.write_buffer(&state.instance_buffer, 0, slice_as_bytes(&gpu_instances));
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
    let need_dummy = !state.dummy_blas.built;
    if !need_dummy
        && !state.pending_static_build
        && state.pending_dynamic_builds.is_empty()
        && !state.tlas_dirty
    {
        return;
    }

    let state = state.into_inner();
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
                geometry: state.backend.triangle_geometry(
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
                geometry: state.backend.triangle_geometry(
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
                    geometry: state.backend.triangle_geometry(
                        &cached.size_desc,
                        &cached.vertex_buffer,
                        &cached.index_buffer,
                    ),
                });
            }
        }
        state
            .backend
            .build_acceleration_structures(encoder, &blas_entries, &state.tlas);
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
            tri_normals.push([0., 1., 0., 0.]);
            continue;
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

fn sample_average_rgb(image: &Image) -> [f32; 3] {
    let Some(data) = image.data.as_deref() else {
        return [1., 1., 1.];
    };
    let w = image.texture_descriptor.size.width as usize;
    let h = image.texture_descriptor.size.height as usize;
    if w == 0 || h == 0 || data.len() < w * h * 4 {
        return [1., 1., 1.];
    }
    let sx = (w / 8).max(1);
    let sy = (h / 8).max(1);
    let mut sum = [0.0f32; 3];
    let mut count = 0.0f32;
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            let idx = (y * w + x) * 4;
            let a = data[idx + 3] as f32 / 255.0;
            if a > 0.1 {
                sum[0] += data[idx] as f32 / 255.0;
                sum[1] += data[idx + 1] as f32 / 255.0;
                sum[2] += data[idx + 2] as f32 / 255.0;
                count += 1.0;
            }
            x += sx;
        }
        y += sy;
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

fn slice_as_bytes<T: Copy>(slice: &[T]) -> &[u8] {
    // SAFETY: Caller passes plain `#[repr(C)]` POD arrays/structs with no uninitialized padding.
    unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice)) }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn extract_mesh_geometry_computes_triangle_normals() {
        let mut mesh = Mesh::new(
            bevy::render::render_resource::PrimitiveTopology::TriangleList,
            bevy::asset::RenderAssetUsages::default(),
        );
        mesh.insert_attribute(
            Mesh::ATTRIBUTE_POSITION,
            vec![[0., 0., 0.], [1., 0., 0.], [0., 0., -1.]],
        );
        mesh.insert_indices(Indices::U32(vec![0, 1, 2]));
        let data = extract_mesh_geometry(&mesh).unwrap();
        assert_eq!(data.tri_normals.len(), 1);
        assert!((data.tri_normals[0][1] - 1.0).abs() < 1e-5);
    }
}
