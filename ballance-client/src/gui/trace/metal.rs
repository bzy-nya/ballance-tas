//! GPU measurements for full profiles. The 3D pass, presentation blit
//! and CPU completion notification can all be far apart on an overloaded queue.
use super::{EventData, RenderClock, Trace};
use crate::render::game_pass::PassTimestamps;
use bevy::{
    prelude::*,
    render::{
        GpuResourceAppExt,
        renderer::{RenderContext, RenderDevice, RenderGraph, RenderGraphSystems, RenderQueue},
        view::{ViewDepthTexture, ViewTarget},
    },
};
use objc2::runtime::ProtocolObject;
use objc2_metal::{MTLCommandBuffer, MTLCommandBufferStatus};
use objc2_quartz_core::CACurrentMediaTime;
use std::{
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

impl Trace {
    pub(in crate::gui) fn metal_command(
        &self,
        name: &'static str,
        frame: u64,
        commands: &ProtocolObject<dyn MTLCommandBuffer>,
    ) {
        let trace = self.clone();
        let submitted = CACurrentMediaTime();
        let handler =
            block2::RcBlock::new(move |item: NonNull<ProtocolObject<dyn MTLCommandBuffer>>| {
                let notified = CACurrentMediaTime();
                // SAFETY: Metal supplies a live command buffer throughout this callback.
                let buffer = unsafe { item.as_ref() };
                let start = buffer.GPUStartTime();
                let end = buffer.GPUEndTime();
                if buffer.status() != MTLCommandBufferStatus::Completed
                    || start <= 0.
                    || end < start
                {
                    trace.record(
                        "metal_timestamp_unavailable",
                        frame,
                        Duration::ZERO,
                        EventData::MetalCommandUnavailable {
                            command: name,
                            status: buffer.status().0,
                        },
                    );
                    return;
                }
                trace.record(
                    name,
                    frame,
                    Duration::from_secs_f64(end - start),
                    EventData::MetalCommand {
                        submitted_seconds: submitted,
                        gpu_start_seconds: start,
                        gpu_end_seconds: end,
                        submit_to_gpu_ms: (start - submitted) * 1000.,
                        callback_delay_ms: (notified - end) * 1000.,
                    },
                );
            });
        // SAFETY: Metal copies the block. It owns the trace and has no borrowed inputs.
        unsafe { commands.addCompletedHandler(block2::RcBlock::as_ptr(&handler)) };
    }
}

// Use the world pass itself. Signal-only command buffers measure just the
// marker, and separate queue timestamps include gaps between commands.
pub(super) fn install(render: &mut SubApp) {
    render.init_gpu_resource::<Samples>().add_systems(
        RenderGraph,
        (
            begin.in_set(RenderGraphSystems::Begin),
            finish
                .after(RenderGraphSystems::Render)
                .before(RenderGraphSystems::Submit),
        ),
    );
}

const BYTES: u64 = 2 * size_of::<u64>() as u64;

struct Slot {
    queries: wgpu::QuerySet,
    resolve: wgpu::Buffer,
    readback: wgpu::Buffer,
    busy: Arc<AtomicBool>,
    // A counter can be resolved once the producing submission has finished.
    pending: Option<(u64, f64)>,
}

impl Slot {
    fn new(device: &wgpu::Device) -> Self {
        let buffer = |usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Ballance GPU timestamps"),
                size: BYTES,
                usage,
                mapped_at_creation: false,
            })
        };
        Self {
            queries: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("Ballance world pass"),
                ty: wgpu::QueryType::Timestamp,
                count: 2,
            }),
            resolve: buffer(wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC),
            readback: buffer(wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST),
            busy: Arc::default(),
            pending: None,
        }
    }
}

#[derive(Default, Resource)]
struct Samples {
    slots: Vec<Slot>,
    current: Option<usize>,
}

fn begin(
    mut commands: Commands,
    device: Res<RenderDevice>,
    mut samples: ResMut<Samples>,
    trace: Res<Trace>,
    views: Query<(), (With<ViewTarget>, With<ViewDepthTexture>)>,
    existing: Option<Res<PassTimestamps>>,
) {
    if existing.is_some() || !trace.profile_display() || views.is_empty() {
        return;
    }
    let device = device.wgpu_device();
    if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
        return;
    }
    // Both the sample and its readback can span several updates. Drop
    // measurements at capacity without ever blocking a render submission.
    let index = match samples
        .slots
        .iter()
        .position(|s| s.pending.is_none() && !s.busy.load(Ordering::Acquire))
    {
        Some(i) => i,
        None if samples.slots.len() < 8 => {
            samples.slots.push(Slot::new(device));
            samples.slots.len() - 1
        }
        None => return,
    };
    samples.current = Some(index);
    commands.insert_resource(PassTimestamps {
        queries: samples.slots[index].queries.clone(),
        first: 0,
    });
}

fn finish(
    mut commands: Commands,
    mut ctx: RenderContext,
    mut samples: ResMut<Samples>,
    queue: Res<RenderQueue>,
    clock: Res<RenderClock>,
    trace: Res<Trace>,
) {
    // A same-submission resolve can return a stale fragment timestamp on
    // Apple GPUs. Only resolve counters whose completion callback has fired.
    // Keep draining even when the pool was full or profiling just ended.
    for slot in &mut samples.slots {
        if !slot.busy.load(Ordering::Acquire)
            && let Some((frame, submitted)) = slot.pending.take()
        {
            slot.read(ctx.command_encoder(), &queue, &trace, frame, submitted);
        }
    }
    if let Some(index) = samples.current.take() {
        commands.remove_resource::<PassTimestamps>();
        let slot = &mut samples.slots[index];
        slot.pending = Some((clock.frame, CACurrentMediaTime()));
        slot.busy.store(true, Ordering::Release);
        let busy = slot.busy.clone();
        ctx.command_encoder()
            .on_submitted_work_done(move || busy.store(false, Ordering::Release));
    }
}

impl Slot {
    fn read(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        queue: &RenderQueue,
        trace: &Trace,
        frame: u64,
        submitted: f64,
    ) {
        // Even a positive timestamp pair can contain an old start counter.
        // The entire pass fits between encoding and observed completion.
        // Compare durations only, since the GPU and host clocks can differ.
        let window_seconds = CACurrentMediaTime() - submitted;
        encoder.resolve_query_set(&self.queries, 0..2, &self.resolve, 0);
        encoder.copy_buffer_to_buffer(&self.resolve, 0, &self.readback, 0, BYTES);
        let readback = self.readback.clone();
        let trace = trace.clone();
        let ns_per_tick = f64::from(queue.get_timestamp_period());
        self.busy.store(true, Ordering::Release);
        let busy = self.busy.clone();
        encoder.map_buffer_on_submit(&self.readback, wgpu::MapMode::Read, .., move |result| {
            let ticks = result.ok().map(|_| {
                let bytes = readback.slice(..).get_mapped_range();
                let times = bytemuck::pod_read_unaligned::<[u64; 2]>(&bytes);
                drop(bytes);
                readback.unmap();
                times
            });
            busy.store(false, Ordering::Release);
            if let Some(ticks) = ticks
                && let Some(duration) = pass_duration(ticks, ns_per_tick, window_seconds)
            {
                trace.record(
                    "metal_gpu_world",
                    frame,
                    duration,
                    EventData::MetalGpuWorld {
                        before_submit_seconds: submitted,
                        start_tick: ticks[0],
                        end_tick: ticks[1],
                        ns_per_tick,
                    },
                );
            } else {
                trace.record(
                    "metal_timestamp_unavailable",
                    frame,
                    Duration::ZERO,
                    EventData::MetalWorldTimestampUnavailable {
                        command: "metal_gpu_world",
                        ticks,
                        ns_per_tick,
                        window_seconds,
                    },
                );
            }
        });
    }
}

fn pass_duration(ticks: [u64; 2], ns_per_tick: f64, window_seconds: f64) -> Option<Duration> {
    PassTimestamps::elapsed(ticks, ns_per_tick)
        .filter(|duration| duration.as_secs_f64() <= window_seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_start_counter_cannot_extend_a_pass_beyond_its_submission() {
        let end = 1_907_334_600_993_000;
        assert_eq!(pass_duration([end - 33_552_542, end], 1., 0.002), None);
        assert_eq!(
            pass_duration([end - 155_000, end], 2., 0.002),
            Some(Duration::from_micros(310))
        );
    }
}
