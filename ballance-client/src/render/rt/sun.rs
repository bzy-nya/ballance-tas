//! Geometry for conservative rejection of unobstructed sun rays. Use the
//! same triangle slots and instance transforms as the acceleration structures.
use super::*;

// Each dispatch row covers up to 64 triangles of one TLAS instance. Repeated
// instances share vertices. Very large instanced scenes fall back to tracing.
const BATCH_SIZE: u32 = 64;
const MAX_BATCHES: usize = MAX_RT_TRIANGLES / BATCH_SIZE as usize + MAX_RT_INSTANCES;
pub(in crate::render) const MAX_CASTERS: u64 = MAX_BATCHES as u64 * BATCH_SIZE as u64;
type Triangle = [[f32; 3]; 3];

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Batch {
    range: [u32; 4],
    world: [f32; 12],
}

#[derive(Default)]
struct Batches {
    data: Vec<Batch>,
    incomplete: bool,
}

impl Batches {
    fn push(&mut self, first: u32, count: u32, world: [f32; 12]) {
        let rows = count.div_ceil(BATCH_SIZE) as usize;
        if first == 0 || self.data.len() + rows > MAX_BATCHES {
            // An unrepresented triangle might be the only shadow caster.
            self.incomplete = true;
            return;
        }
        for offset in (0..count).step_by(BATCH_SIZE as usize) {
            self.data.push(Batch {
                range: [first + offset, (count - offset).min(BATCH_SIZE), 0, 0],
                world,
            });
        }
    }

    fn complete(&self) -> &[Batch] {
        if self.incomplete { &[] } else { &self.data }
    }
}

pub(in crate::render) struct Casters {
    pub(in crate::render) triangles: Buffer,
    pub(in crate::render) batches: Buffer,
    pending: Batches,
}

impl Casters {
    pub(super) fn new(device: &wgpu::Device) -> Self {
        let buffer = |label, size: usize| {
            device.create_buffer(&BufferDescriptor {
                label: Some(label),
                size: size as u64,
                usage: BufferUsages::STORAGE | BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Self {
            triangles: buffer("Sun triangles", MAX_RT_TRIANGLES * size_of::<Triangle>()),
            batches: buffer("Sun batches", MAX_BATCHES * size_of::<Batch>()),
            pending: Batches::default(),
        }
    }

    pub(super) fn upload(
        &self,
        queue: &RenderQueue,
        first: u32,
        positions: &[[f32; 3]],
        indices: &[u32],
    ) {
        let triangles: Vec<Triangle> = indices
            .chunks_exact(3)
            .map(|indices| [indices[0], indices[1], indices[2]].map(|i| positions[i as usize]))
            .collect();
        queue.write_buffer(
            &self.triangles,
            first as u64 * size_of::<Triangle>() as u64,
            bytemuck::cast_slice(&triangles),
        );
    }

    pub(super) fn begin(&mut self) {
        self.pending.data.clear();
        self.pending.incomplete = false;
    }

    pub(super) fn push(&mut self, mesh: &CachedBlas, world: [f32; 12]) {
        self.pending.push(
            mesh.tri_offset,
            mesh.size_desc.index_count.unwrap() / 3,
            world,
        );
    }

    pub(super) fn submit(&self, queue: &RenderQueue) {
        let batches = self.pending.complete();
        if !batches.is_empty() {
            queue.write_buffer(&self.batches, 0, bytemuck::cast_slice(batches));
        }
    }

    pub(in crate::render) fn rows(&self) -> u32 {
        self.pending.complete().len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_instances_keep_their_own_transform_and_partial_last_batch() {
        let mut batches = Batches::default();
        let mut transform = identity_tlas_transform();
        batches.push(7, BATCH_SIZE + 1, transform);
        transform[3] = 12.;
        batches.push(7, BATCH_SIZE + 1, transform);
        let rows = batches.complete();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].range, [7, BATCH_SIZE, 0, 0]);
        assert_eq!(rows[1].range, [7 + BATCH_SIZE, 1, 0, 0]);
        assert_eq!(rows[1].range, rows[3].range);
        assert_eq!(rows[1].world[3], 0.);
        assert_eq!(rows[3].world[3], 12.);
    }

    #[test]
    fn any_missing_caster_disables_rejection_for_the_whole_scene() {
        for (start, count) in [(0, 1), (1, MAX_BATCHES as u32 * BATCH_SIZE)] {
            let mut batches = Batches::default();
            batches.push(1, 1, identity_tlas_transform());
            batches.push(start, count, identity_tlas_transform());
            batches.push(2, 1, identity_tlas_transform());
            assert!(batches.complete().is_empty());
        }
    }
}
