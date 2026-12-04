//! Vulkan hardware ray-tracing backend (`VK_KHR_acceleration_structure` + `VK_KHR_ray_query`).
//!
//! Uses `wgpu` `EXPERIMENTAL_RAY_QUERY` with `VK_KHR_buffer_device_address` and
//! `VK_KHR_deferred_host_operations` on Vulkan RT-capable GPUs (NVIDIA RTX, AMD RDNA, Intel Arc).
use bevy::render::renderer::{RenderAdapterInfo, RenderDevice};
use wgpu::{
    AccelerationStructureFlags, AccelerationStructureGeometryFlags,
    AccelerationStructureUpdateMode, Blas, BlasBuildEntry, BlasGeometries,
    BlasGeometrySizeDescriptors, BlasTriangleGeometrySizeDescriptor, Buffer, BufferUsages,
    CommandEncoder, CreateBlasDescriptor, CreateTlasDescriptor, Features, IndexFormat, Tlas,
    VertexFormat, util::DeviceExt,
};

pub(super) const SHADER_DEFS: &[&str] = &["HARDWARE_RT", "HARDWARE_RT_VULKAN"];

pub(super) struct VulkanRtBackend {
    pub(super) adapter_name: String,
    pub(super) max_instances: u32,
}

impl VulkanRtBackend {
    pub(super) fn probe(device: &RenderDevice, adapter: &RenderAdapterInfo) -> Option<Self> {
        if adapter.backend != wgpu::Backend::Vulkan {
            return None;
        }
        if !device.features().contains(Features::EXPERIMENTAL_RAY_QUERY) {
            return None;
        }
        Some(Self {
            adapter_name: adapter.name.clone(),
            max_instances: super::MAX_RT_INSTANCES as u32,
        })
    }

    pub(super) fn create_tlas(&self, device: &RenderDevice) -> Tlas {
        device.wgpu_device().create_tlas(&CreateTlasDescriptor {
            label: Some("ballance_vulkan_tlas"),
            max_instances: self.max_instances,
            flags: AccelerationStructureFlags::PREFER_FAST_BUILD,
            update_mode: AccelerationStructureUpdateMode::Build,
        })
    }

    pub(super) fn create_blas_buffers(
        &self,
        device: &RenderDevice,
        positions: &[[f32; 3]],
        indices: &[u32],
    ) -> (Buffer, Buffer) {
        let wgpu_device = device.wgpu_device();
        // Pad BLAS input buffers to 16-byte multiples to satisfy Vulkan
        // `VK_KHR_acceleration_structure` device-address alignment constraints.
        let vertex_bytes = pad16(as_bytes_f32x3(positions));
        let index_bytes = pad16(as_bytes_u32(indices));
        let vertex_buffer = wgpu_device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ballance_vulkan_blas_vertices"),
            contents: &vertex_bytes,
            usage: BufferUsages::BLAS_INPUT | BufferUsages::COPY_DST,
        });
        let index_buffer = wgpu_device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ballance_vulkan_blas_indices"),
            contents: &index_bytes,
            usage: BufferUsages::BLAS_INPUT | BufferUsages::COPY_DST,
        });
        (vertex_buffer, index_buffer)
    }

    pub(super) fn create_blas(
        &self,
        device: &RenderDevice,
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
                label: Some("ballance_vulkan_blas"),
                flags: AccelerationStructureFlags::PREFER_FAST_TRACE,
                update_mode: AccelerationStructureUpdateMode::Build,
            },
            BlasGeometrySizeDescriptors::Triangles {
                descriptors: vec![size_desc.clone()],
            },
        );
        (blas, size_desc)
    }

    pub(super) fn build_acceleration_structures<'a>(
        &self,
        encoder: &mut CommandEncoder,
        blas_entries: &'a [BlasBuildEntry<'a>],
        tlas: &'a Tlas,
    ) {
        // wgpu-hal Vulkan records `vkCmdBuildAccelerationStructuresKHR` for
        // BLASes, inserts an AS build-to-build barrier, builds TLAS, and places
        // the AS-to-fragment shader barrier before the render pass.
        encoder.build_acceleration_structures(blas_entries.iter(), std::iter::once(tlas));
    }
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

fn as_bytes_f32x3(slice: &[[f32; 3]]) -> &[u8] {
    // SAFETY: `[f32; 3]` has no padding and is plain old data.
    unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice)) }
}

fn as_bytes_u32(slice: &[u32]) -> &[u8] {
    // SAFETY: `u32` has no padding and is plain old data.
    unsafe { std::slice::from_raw_parts(slice.as_ptr().cast::<u8>(), std::mem::size_of_val(slice)) }
}

fn pad16(bytes: &[u8]) -> Vec<u8> {
    let aligned = (bytes.len() + 15) & !15;
    let mut out = Vec::with_capacity(aligned.max(16));
    out.extend_from_slice(bytes);
    out.resize(aligned.max(16), 0);
    out
}
