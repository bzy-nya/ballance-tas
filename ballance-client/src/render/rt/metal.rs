//! Metal hardware ray-tracing backend (`MTLAccelerationStructure` + `MTLResidencySet`).
//!
//! Uses `wgpu` `EXPERIMENTAL_RAY_QUERY` on Apple Silicon / macOS 15+ where
//! `MTLDevice.supportsRaytracing` and `supportsRaytracingFromRender` are available.
use bevy::render::renderer::{RenderAdapterInfo, RenderDevice};
use wgpu::{Buffer, BufferUsages, util::DeviceExt};

pub(super) const SHADER_DEFS: &[&str] = &["HARDWARE_RT", "HARDWARE_RT_METAL"];
pub(super) const TLAS_LABEL: &str = "ballance_metal_tlas";
pub(super) const BLAS_LABEL: &str = "ballance_metal_blas";

pub(super) struct MetalRtBackend {
    pub(super) adapter_name: String,
}

impl MetalRtBackend {
    pub(super) fn probe(device: &RenderDevice, adapter: &RenderAdapterInfo) -> Option<Self> {
        let adapter_name = super::probe_backend(device, adapter, wgpu::Backend::Metal)?;
        Some(Self { adapter_name })
    }

    pub(super) fn create_blas_buffers(
        &self,
        device: &RenderDevice,
        positions: &[[f32; 3]],
        indices: &[u32],
    ) -> (Buffer, Buffer) {
        let wgpu_device = device.wgpu_device();
        let vertex_buffer = wgpu_device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ballance_metal_blas_vertices"),
            contents: bytemuck::cast_slice(positions),
            usage: BufferUsages::BLAS_INPUT,
        });
        let index_buffer = wgpu_device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("ballance_metal_blas_indices"),
            contents: bytemuck::cast_slice(indices),
            usage: BufferUsages::BLAS_INPUT,
        });
        (vertex_buffer, index_buffer)
    }
}
