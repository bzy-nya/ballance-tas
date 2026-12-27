//! Vulkan hardware ray-tracing backend (`VK_KHR_acceleration_structure` + `VK_KHR_ray_query`).
//!
//! Uses `wgpu` `EXPERIMENTAL_RAY_QUERY` with `VK_KHR_buffer_device_address` and
//! `VK_KHR_deferred_host_operations` on Vulkan RT-capable GPUs (NVIDIA RTX, AMD RDNA, Intel Arc).
use bevy::render::renderer::{RenderAdapterInfo, RenderDevice};
use wgpu::{Buffer, BufferUsages, util::DeviceExt};

pub(super) const SHADER_DEFS: &[&str] = &["HARDWARE_RT", "HARDWARE_RT_VULKAN"];
pub(super) const TLAS_LABEL: &str = "ballance_vulkan_tlas";
pub(super) const BLAS_LABEL: &str = "ballance_vulkan_blas";

pub(super) struct VulkanRtBackend {
    pub(super) adapter_name: String,
}

impl VulkanRtBackend {
    pub(super) fn probe(device: &RenderDevice, adapter: &RenderAdapterInfo) -> Option<Self> {
        let adapter_name = super::probe_backend(device, adapter, wgpu::Backend::Vulkan)?;
        Some(Self { adapter_name })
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
        let vertex_bytes = pad16(bytemuck::cast_slice(positions));
        let index_bytes = pad16(bytemuck::cast_slice(indices));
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
}

fn pad16(bytes: &[u8]) -> Vec<u8> {
    let aligned = (bytes.len() + 15) & !15;
    let mut out = Vec::with_capacity(aligned.max(16));
    out.extend_from_slice(bytes);
    out.resize(aligned.max(16), 0);
    out
}

#[cfg(test)]
mod tests {
    use super::pad16;

    #[test]
    fn vulkan_blas_padding_aligns_to_16_bytes() {
        assert_eq!(pad16(&[]).len(), 16);
        assert_eq!(pad16(&[1, 2, 3]).len(), 16);
        assert_eq!(pad16(&[7; 16]).len(), 16);
        let padded = pad16(&[9; 20]);
        assert_eq!(padded.len(), 32);
        assert_eq!(&padded[..20], &[9; 20]);
        assert_eq!(&padded[20..], &[0; 12]);
    }
}
