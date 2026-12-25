//! The client has one 3D camera. Keep its CK instances on the GPU across
//! frames, independent of visibility and draw order. Bevy still owns frustum
//! culling, image uploads and the shared vertex/index allocation.
mod irradiance;

use super::{
    fixed::{FIXED_SHADER, FixedMaterial, FixedMaterial3d, Lighting, MaterialKey, Surface},
    rt::{GpuRtScene, HardwareRtState},
};
use bevy::{
    camera::visibility::VisibleEntities,
    core_pipeline::core_3d::CORE_3D_DEPTH_FORMAT,
    ecs::entity::EntityHashMap,
    mesh::VertexBufferLayout,
    prelude::*,
    render::{
        Extract, ExtractSchedule, Render, RenderSystems,
        mesh::{RenderMesh, RenderMeshBufferInfo, allocator::MeshAllocator},
        render_asset::RenderAssets,
        render_phase::TrackedRenderPass,
        render_resource::{binding_types::*, *},
        renderer::{RenderDevice, RenderQueue},
        storage::{GpuShaderBuffer, ShaderBuffer},
        texture::{FallbackImage, GpuImage},
        view::{ExtractedView, ViewTarget},
    },
};
use std::{any::TypeId, collections::HashMap};

pub(super) fn install(app: &mut SubApp) {
    app.init_resource::<Scene>()
        .init_resource::<DrawList>()
        .add_systems(ExtractSchedule, extract)
        .add_systems(Render, prepare.in_set(RenderSystems::PrepareBindGroups));
}

#[derive(Default, PartialEq, ShaderType)]
struct GameView {
    clip_from_world: Mat4,
    world_position: Vec4,
}

// WGSL storage layout: four world columns and three padded normal columns.
type Instance = [[f32; 4]; 7];

fn instance(world: Mat4) -> Instance {
    let normal = super::normal_matrix(world);
    let [x, y, z, w] = world.to_cols_array_2d();
    [
        x,
        y,
        z,
        w,
        normal.x_axis.extend(0.).to_array(),
        normal.y_axis.extend(0.).to_array(),
        normal.z_axis.extend(0.).to_array(),
    ]
}

#[derive(Default)]
struct Instances {
    values: Vec<Instance>,
    free: Vec<usize>,
    dirty: Vec<usize>,
    #[cfg(test)]
    uploads: usize,
    buffer: Option<Buffer>,
}

impl Instances {
    fn insert(&mut self, world: Mat4) -> usize {
        let index = self.free.pop().unwrap_or_else(|| {
            self.values.push(Default::default());
            self.values.len() - 1
        });
        self.set(index, world);
        index
    }

    fn set(&mut self, slot: usize, world: Mat4) {
        self.values[slot] = instance(world);
        self.dirty.push(slot);
    }

    fn flush(&mut self, device: &RenderDevice, queue: &RenderQueue) -> bool {
        const STRIDE: u64 = size_of::<Instance>() as u64;
        let size = self.values.len().max(1) as u64 * STRIDE;
        let grow = self.buffer.as_ref().is_none_or(|b| b.size() < size);
        if grow {
            let buffer = device.create_buffer(&BufferDescriptor {
                label: Some("CK transforms"),
                size: self.values.len().max(64).next_power_of_two() as u64 * STRIDE,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            if !self.values.is_empty() {
                queue.write_buffer(&buffer, 0, bytemuck::cast_slice(&self.values));
            }
            self.buffer = Some(buffer);
        } else if !self.dirty.is_empty() {
            self.dirty.sort_unstable();
            self.dirty.dedup();
            // Adjacent dynamic objects need only one staging allocation.
            for run in self.dirty.chunk_by(|a, b| *a + 1 == *b) {
                let first = run[0];
                let end = run[run.len() - 1] + 1;
                queue.write_buffer(
                    self.buffer.as_ref().unwrap(),
                    first as u64 * STRIDE,
                    bytemuck::cast_slice(&self.values[first..end]),
                );
            }
        }
        #[cfg(test)]
        {
            self.uploads += if grow {
                self.values.len()
            } else {
                self.dirty.len()
            };
        }
        self.dirty.clear();
        grow
    }
}

struct Object {
    mesh: AssetId<Mesh>,
    material: AssetId<FixedMaterial>,
    world: Mat4,
    slot: usize,
}

#[derive(Resource, Default)]
struct Scene {
    objects: EntityHashMap<Object>,
    visible: Vec<Entity>,
    instances: Instances,
    materials: HashMap<AssetId<FixedMaterial>, Material>,
    warm: bool,
    lighting_changed: bool,
}

impl Scene {
    fn remove(&mut self, entity: Entity) {
        if let Some(old) = self.objects.remove(&entity) {
            self.instances.free.push(old.slot);
        }
    }

    fn update(
        &mut self,
        entity: Entity,
        mesh: AssetId<Mesh>,
        material: AssetId<FixedMaterial>,
        world: Mat4,
    ) {
        if let Some(object) = self.objects.get_mut(&entity) {
            if object.world != world {
                object.world = world;
                self.instances.set(object.slot, world);
            }
            if object.mesh != mesh || object.material != material {
                object.mesh = mesh;
                object.material = material;
                self.warm = true;
            }
        } else {
            let slot = self.instances.insert(world);
            self.objects.insert(
                entity,
                Object {
                    mesh,
                    material,
                    world,
                    slot,
                },
            );
            self.warm = true;
        }
    }
}

type ChangedObject = Or<(
    Changed<Mesh3d>,
    Changed<FixedMaterial3d>,
    Changed<GlobalTransform>,
)>;

fn extract(
    mut scene: ResMut<Scene>,
    camera: Extract<Query<&VisibleEntities, With<Camera3d>>>,
    changed: Extract<Query<(Entity, &Mesh3d, &FixedMaterial3d, &GlobalTransform), ChangedObject>>,
    mut removed: Extract<RemovedComponents<FixedMaterial3d>>,
    mut removed_mesh: Extract<RemovedComponents<Mesh3d>>,
    assets: Extract<Res<Assets<FixedMaterial>>>,
    mut events: Extract<MessageReader<AssetEvent<FixedMaterial>>>,
    mut lights: Extract<MessageReader<AssetEvent<ShaderBuffer>>>,
) {
    // Lighting is updated in place, so the GPU buffer ID alone does not
    // identify changes to the light sources or the ball's position.
    for event in lights.read() {
        scene.lighting_changed |= event.is_modified(super::fixed::LIGHTING_BUFFER.id());
    }
    for entity in removed.read().chain(removed_mesh.read()) {
        scene.remove(entity);
    }
    for (entity, mesh, material, world) in &changed {
        scene.update(entity, mesh.0.id(), material.0.id(), world.to_matrix());
    }
    for event in events.read() {
        match *event {
            AssetEvent::Added { id } | AssetEvent::Modified { id } => {
                if let Some(source) = assets.get(id) {
                    let material = scene.materials.entry(id).or_default();
                    let key = MaterialKey::from(source);
                    let warm = MaterialKey::from(&material.source) != key;
                    material.source.clone_from(source);
                    scene.warm |= warm;
                }
            }
            AssetEvent::Removed { id } => {
                scene.materials.remove(&id);
            }
            _ => {}
        }
    }
    // Only the compact culling result crosses worlds every frame. Hidden
    // entities keep their slots for the next camera move or replay seek.
    scene.visible.clear();
    if let Ok(visible) = camera.single() {
        scene
            .visible
            .extend_from_slice(visible.get(TypeId::of::<Mesh3d>()));
    }
}

#[derive(Default)]
struct Material {
    source: FixedMaterial,
    uniform: UniformBuffer<Surface>,
    binding: Option<(
        (TextureViewId, SamplerId, BufferId, TextureViewId),
        BindGroup,
    )>,
}

struct Resources<'a> {
    device: &'a RenderDevice,
    queue: &'a RenderQueue,
    images: &'a RenderAssets<GpuImage>,
    fallback: &'a FallbackImage,
    lights: &'a RenderAssets<GpuShaderBuffer>,
    rt: Option<(&'a GpuRtScene, &'a irradiance::Volume)>,
}

impl Material {
    fn bind(&mut self, gpu: &Resources, layout: &BindGroupLayout) -> Option<()> {
        let image = match &self.source.texture {
            Some(handle) => gpu.images.get(handle)?,
            None => &gpu.fallback.d2,
        };
        let lights = &gpu.lights.get(&self.source.lighting)?.buffer;
        let detail = self
            .source
            .detail_map
            .as_ref()
            .and_then(|h| gpu.images.get(h));
        let mut surface = self.source.surface;
        if detail.is_some() {
            surface.alpha_test.z |= super::scene::MATERIAL_DETAIL_READY;
        }
        let detail_view = &detail.unwrap_or(&gpu.fallback.d2).texture_view;
        if self.uniform.buffer().is_none() || self.uniform.get() != &surface {
            self.uniform.set(surface);
            self.uniform.write_buffer(gpu.device, gpu.queue);
        }
        // Anisotropy, movie frames and image reloads can replace the GPU
        // resources without changing the material or even the asset handle.
        let key = (
            image.texture_view.id(),
            image.sampler.id(),
            lights.id(),
            detail_view.id(),
        );
        if self.binding.as_ref().is_none_or(|(old, _)| *old != key) {
            let mut entries = vec![
                BindGroupEntry {
                    binding: 0,
                    resource: self.uniform.binding()?,
                },
                BindGroupEntry {
                    binding: 1,
                    resource: BindingResource::TextureView(&image.texture_view),
                },
                BindGroupEntry {
                    binding: 2,
                    resource: BindingResource::Sampler(&image.sampler),
                },
                BindGroupEntry {
                    binding: 3,
                    resource: lights.as_entire_binding(),
                },
                BindGroupEntry {
                    binding: 10,
                    resource: BindingResource::TextureView(detail_view),
                },
            ];
            if let Some((rt, probes)) = gpu.rt {
                entries.extend([
                    BindGroupEntry {
                        binding: 4,
                        resource: rt.tlas.as_binding(),
                    },
                    BindGroupEntry {
                        binding: 5,
                        resource: rt.instance_buffer.as_entire_binding(),
                    },
                    BindGroupEntry {
                        binding: 6,
                        resource: rt.tri_normal_buffer.as_entire_binding(),
                    },
                    BindGroupEntry {
                        binding: 7,
                        resource: BindingResource::TextureView(&probes.view),
                    },
                    BindGroupEntry {
                        binding: 8,
                        resource: BindingResource::Sampler(&probes.sampler),
                    },
                    BindGroupEntry {
                        binding: 9,
                        resource: probes.sun.as_entire_binding(),
                    },
                    BindGroupEntry {
                        binding: 11,
                        resource: rt.box_buffer.as_entire_binding(),
                    },
                ]);
            }
            let group = gpu
                .device
                .create_bind_group("CK material", layout, &entries);
            self.binding = Some((key, group));
        }
        Some(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct Geometry {
    topology: PrimitiveTopology,
    uv: bool,
    color: bool,
}

impl Geometry {
    fn from_mesh(mesh: &RenderMesh) -> Self {
        let layout = &mesh.layout.0;
        Self {
            topology: mesh.primitive_topology(),
            uv: layout.contains(Mesh::ATTRIBUTE_UV_0),
            color: layout.contains(Mesh::ATTRIBUTE_COLOR),
        }
    }

    // All CK mesh producers emit position, normal, optional UV and optional
    // vertex diffuse, in Bevy attribute-ID order. This also lets us compile
    // the emitter layouts before the first particle has been spawned.
    fn vertex_layout(self) -> VertexBufferLayout {
        use VertexFormat::*;
        let formats = [
            Some(Float32x3),
            Some(Float32x3),
            self.uv.then_some(Float32x2),
            self.color.then_some(Float32x4),
        ];
        let mut layout = VertexBufferLayout::from_vertex_formats(
            VertexStepMode::Vertex,
            formats.into_iter().flatten(),
        );
        if self.color && !self.uv {
            layout.attributes[2].shader_location = 3;
        }
        layout
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Target {
    format: TextureFormat,
    samples: u32,
}

struct Pipelines {
    view: BindGroupLayoutDescriptor,
    material: BindGroupLayoutDescriptor,
    material_layout: BindGroupLayout,
    rt: bool,
    indirect: Option<irradiance::Pipeline>,
    variants: HashMap<(Target, Geometry, MaterialKey), CachedRenderPipelineId>,
}

impl Pipelines {
    fn new(cache: &PipelineCache, rt: bool) -> Self {
        use ShaderStages as Stages;
        let view = BindGroupLayoutDescriptor::new(
            "CK view",
            &[
                uniform_buffer::<GameView>(false).build(0, Stages::VERTEX_FRAGMENT),
                storage_buffer_read_only_sized(
                    false,
                    BufferSize::new(size_of::<Instance>() as u64),
                )
                .build(1, Stages::VERTEX),
            ],
        );
        let mut entries = vec![
            uniform_buffer::<Surface>(false).build(0, Stages::VERTEX_FRAGMENT),
            texture_2d(TextureSampleType::Float { filterable: true }).build(1, Stages::FRAGMENT),
            sampler(SamplerBindingType::Filtering).build(2, Stages::FRAGMENT),
            storage_buffer_read_only::<Lighting>(false).build(3, Stages::VERTEX_FRAGMENT),
            texture_2d(TextureSampleType::Float { filterable: true }).build(10, Stages::FRAGMENT),
        ];
        if rt {
            entries.extend([
                acceleration_structure().build(4, Stages::FRAGMENT),
                storage_buffer_read_only_sized(false, None).build(5, Stages::FRAGMENT),
                storage_buffer_read_only_sized(false, None).build(6, Stages::FRAGMENT),
                texture_3d(TextureSampleType::Float { filterable: true })
                    .build(7, Stages::FRAGMENT),
                sampler(SamplerBindingType::Filtering).build(8, Stages::FRAGMENT),
                storage_buffer_read_only_sized(false, None).build(9, Stages::FRAGMENT),
                storage_buffer_read_only_sized(false, None).build(11, Stages::FRAGMENT),
            ]);
        }
        let material = BindGroupLayoutDescriptor::new("CK material", &entries);
        let material_layout = cache.get_bind_group_layout(&material);
        Self {
            view,
            material,
            material_layout,
            indirect: rt.then(|| irradiance::Pipeline::new(cache)),
            rt,
            variants: default(),
        }
    }

    fn pipeline(
        &mut self,
        cache: &PipelineCache,
        target: Target,
        geometry: Geometry,
        material: MaterialKey,
    ) -> CachedRenderPipelineId {
        let key = material.normalized(self.rt);
        *self
            .variants
            .entry((target, geometry, key))
            .or_insert_with(|| {
                let mut vertex = VertexState {
                    shader: FIXED_SHADER,
                    entry_point: Some("vertex".into()),
                    buffers: vec![geometry.vertex_layout()],
                    ..default()
                };
                if geometry.uv {
                    vertex.shader_defs.push("VERTEX_UVS_A".into());
                }
                if geometry.color {
                    vertex.shader_defs.push("VERTEX_COLORS".into());
                }
                let mut descriptor = RenderPipelineDescriptor {
                    label: Some("CK fixed".into()),
                    layout: vec![self.view.clone(), self.material.clone()],
                    vertex,
                    fragment: Some(FragmentState {
                        shader: FIXED_SHADER,
                        entry_point: Some("fragment".into()),
                        targets: vec![Some(ColorTargetState {
                            format: target.format,
                            blend: None,
                            write_mask: ColorWrites::ALL,
                        })],
                        ..default()
                    }),
                    primitive: PrimitiveState {
                        topology: geometry.topology,
                        ..default()
                    },
                    depth_stencil: Some(DepthStencilState {
                        format: CORE_3D_DEPTH_FORMAT,
                        depth_write_enabled: Some(true),
                        depth_compare: Some(CompareFunction::GreaterEqual),
                        stencil: default(),
                        bias: default(),
                    }),
                    multisample: MultisampleState {
                        count: target.samples,
                        ..default()
                    },
                    ..default()
                };
                key.specialize(&mut descriptor, self.rt);
                cache.queue_render_pipeline(descriptor)
            })
    }

    fn warm_common(&mut self, cache: &PipelineCache, target: Target) {
        let particles = Geometry {
            topology: PrimitiveTopology::TriangleList,
            uv: true,
            color: true,
        };
        let world = Geometry {
            color: false,
            ..particles
        };
        for key in MaterialKey::common() {
            self.pipeline(cache, target, world, key);
        }
        let prelit = FixedMaterial {
            double_sided: false,
            ..default()
        };
        self.pipeline(cache, target, particles, MaterialKey::from(&prelit));
        let glow = FixedMaterial {
            blend: Some([2, 2]),
            depth_write: false,
            ..prelit
        };
        self.pipeline(cache, target, particles, MaterialKey::from(&glow));
        for blend in [[5, 6], [5, 2], [2, 2]] {
            let mut effect = FixedMaterial {
                blend: Some(blend),
                alpha: AlphaMode::Blend,
                depth_write: false,
                ..default()
            };
            for cutout in [false, true] {
                effect.color_key(cutout);
                self.pipeline(cache, target, particles, MaterialKey::from(&effect));
                self.pipeline(cache, target, world, MaterialKey::from(&effect));
            }
        }
        self.pipeline(
            cache,
            target,
            particles,
            MaterialKey::from(&FixedMaterial::sky(None)),
        );
    }
}

struct Draw {
    mesh: AssetId<Mesh>,
    material: AssetId<FixedMaterial>,
    pipeline: CachedRenderPipelineId,
    slot: u32,
    phase: u8,
    depth: f32,
}

#[derive(Resource, Default)]
pub(super) struct DrawList {
    view: UniformBuffer<GameView>,
    binding: Option<BindGroup>,
    target: Option<Target>,
    // Cache each set of pipelines across settings changes. A material
    // bind group, unlike its layout, holds resources from one live scene.
    pipelines: Option<Pipelines>,
    rt_pipelines: Option<Pipelines>,
    probes: Option<irradiance::Volume>,
    hardware_rt: bool,
    items: Vec<Draw>,
}

fn prepare(
    mut scene: ResMut<Scene>,
    mut list: ResMut<DrawList>,
    views: Query<(&ExtractedView, &ViewTarget, &Msaa), With<Camera3d>>,
    cache: Res<PipelineCache>,
    device: Res<RenderDevice>,
    queue: Res<RenderQueue>,
    images: Res<RenderAssets<GpuImage>>,
    meshes: Res<RenderAssets<RenderMesh>>,
    fallback: Res<FallbackImage>,
    lights: Res<RenderAssets<GpuShaderBuffer>>,
    rt: Option<Res<HardwareRtState>>,
) {
    let list = &mut *list;
    list.items.clear();
    let rt = rt.as_deref().and_then(|state| state.scene.as_ref());
    if list.hardware_rt != rt.is_some() {
        list.hardware_rt = rt.is_some();
        list.target = None;
        list.binding = None;
        list.probes = rt.map(|_| irradiance::Volume::new(&device));
        // Hidden materials also hold the previous TLAS and buffer bindings.
        for material in scene.materials.values_mut() {
            material.binding = None;
        }
    }
    let Ok((view, output, msaa)) = views.single() else {
        return;
    };
    let scene = &mut *scene;
    let pipelines = if list.hardware_rt {
        &mut list.rt_pipelines
    } else {
        &mut list.pipelines
    }
    .get_or_insert_with(|| Pipelines::new(&cache, list.hardware_rt));
    let target = Target {
        format: output.main_texture_format(),
        samples: msaa.samples(),
    };
    if list.target != Some(target) {
        list.target = Some(target);
        pipelines.warm_common(&cache, target);
        scene.warm = true;
    }
    // Queue variants for the entire loaded map, including hidden objects,
    // before waiting for a visibility change to reveal a new material.
    if std::mem::take(&mut scene.warm) {
        for object in scene.objects.values() {
            if let (Some(mesh), Some(material)) = (
                meshes.get(object.mesh),
                scene.materials.get(&object.material),
            ) {
                pipelines.pipeline(
                    &cache,
                    target,
                    Geometry::from_mesh(mesh),
                    MaterialKey::from(&material.source),
                );
            } else {
                scene.warm = true;
            }
        }
    }
    let camera = GameView {
        clip_from_world: view
            .clip_from_world
            .unwrap_or_else(|| view.clip_from_view * view.world_from_view.to_matrix().inverse()),
        world_position: view.world_from_view.translation().extend(1.),
    };
    let view_changed = list.view.buffer().is_none() || list.view.get() != &camera;
    if view_changed {
        list.view.set(camera);
        list.view.write_buffer(&device, &queue);
    }
    if let (Some(probes), Some(pipeline), Some(rt)) = (&mut list.probes, &pipelines.indirect, rt) {
        probes.dirty |= view_changed || scene.lighting_changed || rt.tlas_dirty;
        scene.lighting_changed = false;
        probes.prepare(&device, pipeline, &list.view, &lights, rt);
    }
    let gpu = Resources {
        device: &device,
        queue: &queue,
        images: &images,
        fallback: &fallback,
        lights: &lights,
        rt: rt.zip(list.probes.as_ref()),
    };
    if scene.instances.flush(&device, &queue) || list.binding.is_none() {
        list.binding = Some(device.create_bind_group(
            "CK view",
            &cache.get_bind_group_layout(&pipelines.view),
            &BindGroupEntries::sequential((
                &list.view,
                scene.instances.buffer.as_ref().unwrap().as_entire_binding(),
            )),
        ));
    }
    let range = view.rangefinder3d();
    for entity in &scene.visible {
        let Some(object) = scene.objects.get(entity) else {
            continue;
        };
        let Some(mesh) = meshes.get(object.mesh) else {
            continue;
        };
        let Some(material) = scene.materials.get_mut(&object.material) else {
            continue;
        };
        if material.bind(&gpu, &pipelines.material_layout).is_none() {
            continue;
        }
        let pipeline = pipelines.pipeline(
            &cache,
            target,
            Geometry::from_mesh(mesh),
            MaterialKey::from(&material.source),
        );
        let phase = match material.source.alpha {
            AlphaMode::Opaque if material.source.surface.alpha_test.y != 0 => 0,
            AlphaMode::Opaque => 1,
            AlphaMode::Mask(_) => 2,
            _ => 3,
        };
        let depth = if phase == 3 {
            range.distance(&object.world.transform_point3(mesh.aabb_center))
        } else {
            0.
        };
        list.items.push(Draw {
            mesh: object.mesh,
            material: object.material,
            pipeline,
            slot: object.slot as u32,
            phase,
            depth,
        });
    }
    list.items.sort_by(|a, b| {
        a.phase.cmp(&b.phase).then_with(|| {
            if a.phase == 3 {
                a.depth.total_cmp(&b.depth)
            } else {
                (a.pipeline, a.material).cmp(&(b.pipeline, b.material))
            }
        })
    });
}

pub(super) fn draw<'a>(world: &'a World, pass: &mut TrackedRenderPass<'a>) {
    let list = world.resource::<DrawList>();
    let Some(view) = &list.binding else { return };
    let scene = world.resource::<Scene>();
    let cache = world.resource::<PipelineCache>();
    let meshes = world.resource::<RenderAssets<RenderMesh>>();
    let allocator = world.resource::<MeshAllocator>();
    pass.set_bind_group(0, view, &[]);
    for item in &list.items {
        let Some(pipeline) = cache.get_render_pipeline(item.pipeline) else {
            continue;
        };
        let Some(vertex) = allocator.mesh_vertex_slice(&item.mesh) else {
            continue;
        };
        let material = scene.materials[&item.material].binding.as_ref().unwrap();
        pass.set_render_pipeline(pipeline);
        pass.set_bind_group(1, &material.1, &[]);
        pass.set_vertex_buffer(0, vertex.buffer.slice(..));
        let instance = item.slot..item.slot + 1;
        match meshes.get(item.mesh).unwrap().buffer_info {
            RenderMeshBufferInfo::Indexed {
                count,
                index_format,
            } => {
                let Some(index) = allocator.mesh_index_slice(&item.mesh) else {
                    continue;
                };
                pass.set_index_buffer(index.buffer.slice(..), index_format);
                pass.draw_indexed(
                    index.range.start..index.range.start + count,
                    vertex.range.start as i32,
                    instance,
                );
            }
            RenderMeshBufferInfo::NonIndexed => pass.draw(vertex.range, instance),
        }
    }
}

pub(super) fn indirect_light(
    mut list: ResMut<DrawList>,
    cache: Res<PipelineCache>,
    mut ctx: bevy::render::renderer::RenderContext,
) {
    if let Some(probes) = &mut list.probes
        && probes.dirty
    {
        probes.dispatch(&cache, ctx.command_encoder());
    }
}

/// A held replay frame must reuse both transform storage and all material
/// bindings. Take snapshots outside the timed benchmark loop.
#[cfg(test)]
pub(crate) fn resident_resources(app: &App) -> impl PartialEq + std::fmt::Debug + use<> {
    let world = app.sub_app(bevy::render::RenderApp).world();
    let scene = world.resource::<Scene>();
    let list = world.resource::<DrawList>();
    let materials: HashMap<_, _> = scene
        .materials
        .iter()
        .filter_map(|(id, m)| Some((*id, (m.uniform.buffer()?.id(), m.binding.as_ref()?.1.id()))))
        .collect();
    assert!(!materials.is_empty() && !list.items.is_empty());
    (
        scene.instances.uploads,
        scene.instances.buffer.as_ref().unwrap().id(),
        list.binding.as_ref().unwrap().id(),
        list.probes.as_ref().map(irradiance::Volume::ids),
        materials,
    )
}

#[cfg(test)]
pub(crate) fn probe_updates(app: &App) -> Option<u64> {
    let world = app.sub_app(bevy::render::RenderApp).world();
    world
        .resource::<DrawList>()
        .probes
        .as_ref()
        .map(|p| p.updates)
}

#[cfg(test)]
pub(crate) fn hardware_rt_in_use(app: &App) -> bool {
    let world = app.sub_app(bevy::render::RenderApp).world();
    let list = world.resource::<DrawList>();
    let allocated = world
        .get_resource::<HardwareRtState>()
        .is_some_and(|rt| rt.scene.is_some());
    assert_eq!(list.hardware_rt, allocated);
    assert_eq!(list.probes.is_some(), allocated);
    assert!(!list.items.is_empty());
    allocated
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::mesh::MeshVertexBufferLayouts;

    #[test]
    fn static_slots_survive_visibility_and_only_moved_objects_are_dirty() {
        let mut scene = Scene::default();
        let static_id = Entity::from_raw_u32(1).unwrap();
        let moving = Entity::from_raw_u32(2).unwrap();
        let world = Mat4::from_scale_rotation_translation(
            Vec3::new(1., 2., 3.),
            Quat::from_rotation_x(0.6),
            Vec3::X,
        );
        let update = |scene: &mut Scene, id, matrix| {
            scene.update(id, AssetId::default(), AssetId::default(), matrix)
        };
        update(&mut scene, static_id, Mat4::IDENTITY);
        update(&mut scene, moving, world);
        scene.instances.dirty.clear();
        // Mesh edits and reappearing entities may be tagged Changed even
        // though the transform is already resident.
        update(&mut scene, static_id, Mat4::IDENTITY);
        update(&mut scene, moving, world);
        assert!(scene.instances.dirty.is_empty());
        let next = Mat4::from_translation(Vec3::Y) * world;
        update(&mut scene, moving, next);
        assert_eq!(scene.instances.dirty, [1]);
        assert_eq!(scene.instances.values[0], instance(Mat4::IDENTITY));
        assert_eq!(scene.instances.values[1], instance(next));
        scene.remove(moving);
        scene.remove(moving);
        let replacement = Entity::from_raw_u32(3).unwrap();
        update(&mut scene, replacement, Mat4::IDENTITY);
        assert_eq!(scene.objects[&replacement].slot, 1);
        assert_eq!(scene.instances.values.len(), 2);
        assert!(scene.instances.free.is_empty());
    }

    #[test]
    fn prewarmed_layouts_match_mesh_allocator_offsets() {
        for (uv, color) in [(false, false), (true, false), (false, true), (true, true)] {
            let geometry = Geometry {
                topology: PrimitiveTopology::TriangleList,
                uv,
                color,
            };
            let mut mesh = Mesh::new(geometry.topology, default());
            mesh.insert_attribute(Mesh::ATTRIBUTE_POSITION, vec![[0.; 3]]);
            mesh.insert_attribute(Mesh::ATTRIBUTE_NORMAL, vec![[1.; 3]]);
            let mut attrs = vec![
                Mesh::ATTRIBUTE_POSITION.at_shader_location(0),
                Mesh::ATTRIBUTE_NORMAL.at_shader_location(1),
            ];
            if uv {
                mesh.insert_attribute(Mesh::ATTRIBUTE_UV_0, vec![[0.; 2]]);
                attrs.push(Mesh::ATTRIBUTE_UV_0.at_shader_location(2));
            }
            if color {
                mesh.insert_attribute(Mesh::ATTRIBUTE_COLOR, vec![[1.; 4]]);
                attrs.push(Mesh::ATTRIBUTE_COLOR.at_shader_location(3));
            }
            let layout =
                mesh.get_mesh_vertex_buffer_layout(&mut MeshVertexBufferLayouts::default());
            assert_eq!(
                geometry.vertex_layout(),
                layout.0.get_layout(&attrs).unwrap()
            );
        }
    }

    #[test]
    fn shader_keys_only_split_for_reflection_on_lit_rt_materials() {
        let mut matte = FixedMaterial::default();
        matte.surface.settings.y = 0.;
        let mut metal = matte.clone();
        metal.surface.alpha_test.z = 100;
        let key = |m: &FixedMaterial, rt| MaterialKey::from(m).normalized(rt);
        assert_eq!(key(&matte, false), key(&metal, false));
        assert_ne!(key(&matte, true), key(&metal, true));
        matte.surface.settings.y = 1.;
        metal.surface.settings.y = 1.;
        assert_eq!(key(&matte, true), key(&metal, true));
    }
}
