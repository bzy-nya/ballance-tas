//! Build conservative sun bounds, mark visible receivers, then integrate
//! only the tiles that can light them.
//! No previous camera, replay frame or random seed affects the result.
use super::*;
use crate::render::fixed::{INDIRECT_SHADER, LIGHTING_BUFFER};

// Two probes per tile axis. The atlas covers the shadow range at a
// constant world-space pitch, including the corners of a widescreen view.
const TILES: u32 = 36;
const SIDE: u32 = 2 * TILES;
// 160 x 120 visibility rays. Probe resolution stays independent of window size.
const RECEIVER_GROUPS: [u32; 2] = [20, 15];
const FORMAT: TextureFormat = TextureFormat::Rgba16Float;
// SunBounds in sun.wgsl: status, count, three height layers, then the
// compacted list. Only clear the prefix. Each live index is overwritten.
const SUN_SIDE: u64 = 256;
const SUN_PREFIX_BYTES: u64 = (2 + 3 * SUN_SIDE * SUN_SIDE) * 4;

pub(super) struct Pipeline {
    layout: BindGroupLayout,
    passes: [CachedComputePipelineId; 4],
}

impl Pipeline {
    pub(super) fn new(cache: &PipelineCache) -> Self {
        let layout = BindGroupLayoutDescriptor::new(
            "Ballance diffuse probes",
            &BindGroupLayoutEntries::sequential(
                ShaderStages::COMPUTE,
                (
                    uniform_buffer::<GameView>(false),
                    storage_buffer_read_only::<Lighting>(false),
                    acceleration_structure(),
                    storage_buffer_read_only_sized(false, None),
                    storage_buffer_read_only_sized(false, None),
                    texture_storage_3d(FORMAT, StorageTextureAccess::WriteOnly),
                    storage_buffer_sized(false, None),
                    storage_buffer_read_only_sized(false, None),
                    storage_buffer_read_only_sized(false, None),
                    storage_buffer_sized(false, None),
                ),
            ),
        );
        let queue = |name: &'static str| {
            cache.queue_compute_pipeline(ComputePipelineDescriptor {
                label: Some(name.into()),
                entry_point: Some(name.into()),
                shader: INDIRECT_SHADER,
                shader_defs: crate::render::rt::shader_defs()
                    .iter()
                    .map(|&s| s.into())
                    .chain(std::iter::once("PROBE_PASS".into()))
                    .collect(),
                layout: vec![layout.clone()],
                ..default()
            })
        };
        Self {
            layout: cache.get_bind_group_layout(&layout),
            passes: [
                queue("find_casters"),
                queue("sun_bounds"),
                queue("mark_receivers"),
                queue("integrate"),
            ],
        }
    }
}

pub(super) struct Volume {
    pub(super) view: TextureView,
    pub(super) sampler: Sampler,
    pub(super) sun: Buffer,
    caster_rows: u32,
    tiles: Buffer,
    binding: Option<(BufferId, BindGroup, [CachedComputePipelineId; 4])>,
    // Remains set across compilation, occlusion and skipped render frames.
    pub(super) dirty: bool,
    #[cfg(test)]
    pub(super) updates: u64,
}

impl Volume {
    pub(super) fn new(device: &RenderDevice) -> Self {
        // Six directional irradiance values per probe, packed along Z.
        let texture = device.create_texture(&TextureDescriptor {
            label: Some("Ballance diffuse irradiance"),
            size: Extent3d {
                width: SIDE,
                height: SIDE,
                depth_or_array_layers: 6 * SIDE,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D3,
            format: FORMAT,
            usage: TextureUsages::STORAGE_BINDING | TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        Self {
            view: texture.create_view(&default()),
            sampler: device.create_sampler(&SamplerDescriptor {
                min_filter: FilterMode::Linear,
                mag_filter: FilterMode::Linear,
                ..default()
            }),
            sun: device.create_buffer(&BufferDescriptor {
                label: Some("Sun height bounds"),
                size: SUN_PREFIX_BYTES + crate::render::rt::sun::MAX_CASTERS * 4,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            caster_rows: 0,
            tiles: device.create_buffer(&BufferDescriptor {
                label: Some("Ballance probe tiles"),
                size: (TILES as u64).pow(3) * 4,
                usage: BufferUsages::STORAGE,
                mapped_at_creation: false,
            }),
            binding: None,
            dirty: true,
            #[cfg(test)]
            updates: 0,
        }
    }

    pub(super) fn prepare(
        &mut self,
        device: &RenderDevice,
        pipeline: &Pipeline,
        camera: &UniformBuffer<GameView>,
        lights: &RenderAssets<GpuShaderBuffer>,
        scene: &GpuRtScene,
    ) {
        self.caster_rows = scene.casters.rows();
        let Some(lights) = lights.get(&LIGHTING_BUFFER) else {
            self.binding = None;
            return;
        };
        let buffer = &lights.buffer;
        if self
            .binding
            .as_ref()
            .is_some_and(|(id, ..)| *id == buffer.id())
        {
            return;
        }
        let binding = device.create_bind_group(
            "Ballance diffuse probes",
            &pipeline.layout,
            &BindGroupEntries::sequential((
                camera,
                buffer.as_entire_binding(),
                scene.tlas.as_binding(),
                scene.instance_buffer.as_entire_binding(),
                scene.tri_normal_buffer.as_entire_binding(),
                &self.view,
                self.tiles.as_entire_binding(),
                scene.casters.triangles.as_entire_binding(),
                scene.casters.batches.as_entire_binding(),
                self.sun.as_entire_binding(),
            )),
        );
        self.binding = Some((buffer.id(), binding, pipeline.passes));
        self.dirty = true;
    }

    pub(super) fn dispatch(&mut self, cache: &PipelineCache, encoder: &mut wgpu::CommandEncoder) {
        let Some((_, group, [find, sun, mark, integrate])) = &self.binding else {
            return;
        };
        let (Some(mark), Some(integrate)) = (
            cache.get_compute_pipeline(*mark),
            cache.get_compute_pipeline(*integrate),
        ) else {
            return;
        };
        // A cleared header forces the original ray path while the pipeline
        // compiles or when a scene exceeds the caster budget.
        encoder.clear_buffer(&self.sun, 0, Some(SUN_PREFIX_BYTES));
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some("Ballance lighting"),
            ..default()
        });
        pass.set_bind_group(0, &**group, &[]);
        let sun = cache
            .get_compute_pipeline(*find)
            .zip(cache.get_compute_pipeline(*sun));
        if self.caster_rows != 0
            && let Some((find, sun)) = sun
        {
            pass.set_pipeline(find);
            pass.dispatch_workgroups(self.caster_rows, 1, 1);
            pass.set_pipeline(sun);
            // Stride through the selected triangles without reading back a count.
            pass.dispatch_workgroups(4096, 1, 1);
        }
        pass.set_pipeline(mark);
        pass.dispatch_workgroups(RECEIVER_GROUPS[0], RECEIVER_GROUPS[1], 1);
        pass.set_pipeline(integrate);
        pass.dispatch_workgroups(TILES, TILES, TILES);
        self.dirty = sun.is_none();
        #[cfg(test)]
        {
            self.updates += 1;
        }
    }

    #[cfg(test)]
    pub(super) fn ids(&self) -> (TextureViewId, BindGroupId) {
        (self.view.id(), self.binding.as_ref().unwrap().1.id())
    }
}
