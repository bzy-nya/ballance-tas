//! Draw Ballance's fixed-function phases (sky, opaque, alpha-mask, transparent)
//! in a single Core3d render pass on a minimal single-threaded Core3d schedule.

use bevy::{
    camera::{CameraOutputMode, NormalizedRenderTarget, Viewport},
    core_pipeline::{Core3d, upscaling::upscaling},
    ecs::{
        error::{BevyError, ErrorContext},
        schedule::{
            FixedBitSet, MainThreadExecutor, MultiThreadedExecutor, SingleThreadedExecutor,
            SystemExecutor, SystemSchedule,
        },
    },
    prelude::*,
    render::{
        ExtractSchedule, Render, RenderApp,
        camera::ExtractedCamera,
        diagnostic::RecordDiagnostics,
        render_resource::{RenderPassDescriptor, StoreOp},
        renderer::{RenderContext, RenderGraph, ViewQuery},
        view::{
            ViewDepthTexture, ViewTarget,
            window::{ExtractedWindows, WindowSurfaces, need_surface_configuration},
        },
    },
};

/// The game uses only fixed-function meshes in Core3d, including its sky.
/// Replace Bevy's multi-pass PBR/prepass/post-process Core3d schedule with a
/// minimal single-threaded chain covering optional RT and one fused 3D pass,
/// optional Egui overlay pass, and viewport output.
pub(crate) struct GamePass;

#[cfg(any(test, target_os = "macos"))]
#[derive(Resource)]
pub(crate) struct PassTimestamps {
    pub queries: wgpu::QuerySet,
    pub first: u32,
}

#[cfg(any(test, target_os = "macos"))]
impl PassTimestamps {
    pub fn elapsed([start, end]: [u64; 2], ns_per_tick: f64) -> Option<std::time::Duration> {
        if start == 0 || end <= start || end == u64::MAX {
            return None;
        }
        std::time::Duration::try_from_secs_f64((end - start) as f64 * ns_per_tick * 1e-9).ok()
    }
}

impl Plugin for GamePass {
    fn build(&self, _app: &mut App) {}

    fn finish(&self, app: &mut App) {
        // Ballance has a single 3D view and ~50 batched drawables; running main
        // and render schedules single-threaded avoids ComputeTaskPool wakeups
        // and cross-thread synchronization on microsecond systems every frame.
        if let Some(s) = app.get_schedule_mut(First) {
            s.set_executor(SingleThreadedExecutor::new());
        }
        if let Some(s) = app.get_schedule_mut(PreUpdate) {
            s.set_executor(SingleThreadedExecutor::new());
        }
        if let Some(s) = app.get_schedule_mut(Update) {
            s.set_executor(SingleThreadedExecutor::new());
        }
        if let Some(s) = app.get_schedule_mut(bevy_egui::EguiPrimaryContextPass) {
            s.set_executor(SingleThreadedExecutor::new());
        }
        if let Some(s) = app.get_schedule_mut(PostUpdate) {
            s.set_executor(SingleThreadedExecutor::new());
        }
        if let Some(s) = app.get_schedule_mut(Last) {
            s.set_executor(SingleThreadedExecutor::new());
        }

        let mut schedule = Core3d::base_schedule();
        schedule.set_executor(SingleThreadedExecutor::new());
        schedule.add_systems(
            (
                super::rt::build_acceleration_structures,
                super::fixed_pass::indirect_light,
                draw,
                bevy_egui::render::prepare_egui_pass
                    .run_if(resource_exists::<bevy_egui::render::systems::EguiRenderData>),
                bevy_egui::render::egui_pass
                    .run_if(resource_exists::<bevy_egui::render::systems::EguiRenderData>),
                upscaling.run_if(needs_blit),
            )
                .chain(),
        );
        let render_app = app.sub_app_mut(RenderApp);
        super::fixed_pass::install(render_app);
        render_app.add_schedule(schedule);
        if let Some(render) = render_app.get_schedule_mut(Render) {
            render.set_executor(RenderExecutor::new());
        }
        if let Some(graph) = render_app.get_schedule_mut(RenderGraph) {
            graph.set_executor(SingleThreadedExecutor::new());
        }
        if let Some(extract) = render_app.get_schedule_mut(ExtractSchedule) {
            extract.set_executor(SingleThreadedExecutor::new());
            extract.set_apply_final_deferred(false);
        }
    }
}

/// Runs the `Render` schedule single-threaded on steady frames, falling back to
/// Bevy's multi-threaded executor only on frames where macOS/iOS surface
/// creation/reconfiguration requires dispatching `create_surfaces` (`NonSend`)
/// onto the main thread via [`MainThreadExecutor`].
struct RenderExecutor {
    single: SingleThreadedExecutor,
    multi: MultiThreadedExecutor,
}

impl RenderExecutor {
    fn new() -> Self {
        Self {
            single: SingleThreadedExecutor::new(),
            multi: MultiThreadedExecutor::new(),
        }
    }
}

fn needs_surface_configuration(world: &mut World) -> bool {
    if !world.contains_resource::<ExtractedWindows>()
        || !world.contains_resource::<WindowSurfaces>()
    {
        return false;
    }
    world
        .run_system_cached(need_surface_configuration)
        .unwrap_or(true)
}

impl SystemExecutor for RenderExecutor {
    fn init(&mut self, schedule: &SystemSchedule) {
        self.single.init(schedule);
        self.multi.init(schedule);
    }

    fn run(
        &mut self,
        schedule: &mut SystemSchedule,
        world: &mut World,
        skip_systems: Option<&FixedBitSet>,
        error_handler: fn(BevyError, ErrorContext),
    ) {
        let needs_main_thread = cfg!(any(target_os = "macos", target_os = "ios"))
            && world.contains_resource::<MainThreadExecutor>()
            && needs_surface_configuration(world);
        if needs_main_thread {
            self.multi.run(schedule, world, skip_systems, error_handler);
        } else {
            self.single
                .run(schedule, world, skip_systems, error_handler);
        }
    }

    fn set_apply_final_deferred(&mut self, value: bool) {
        self.single.set_apply_final_deferred(value);
        self.multi.set_apply_final_deferred(value);
    }
}

fn direct_image_resolve(
    camera: &ExtractedCamera,
    target: &ViewTarget,
    msaa: &Msaa,
    has_egui: bool,
) -> bool {
    // When a single MSAA 3D camera renders into an offscreen viewport Image
    // without Egui overlays attached, resolve directly into the output texture
    // and skip the redundant upscaling blit pass.
    !has_egui
        && camera.sorted_camera_index_for_target == 0
        && matches!(camera.target, Some(NormalizedRenderTarget::Image(_)))
        && matches!(
            camera.output_mode,
            CameraOutputMode::Write {
                blend_state: None,
                ..
            }
        )
        && camera.viewport.is_none()
        && camera.compositing_space.is_none()
        && msaa.samples() > 1
        && target.out_texture_view_format() == Some(target.main_texture_format())
        && target
            .sampled_main_texture()
            .zip(target.out_texture())
            .is_some_and(|(sampled, output)| sampled.size() == output.texture().size())
}

fn needs_blit(
    view: ViewQuery<(
        &ExtractedCamera,
        &ViewTarget,
        &Msaa,
        Has<bevy_egui::render::EguiCameraView>,
    )>,
) -> bool {
    let (camera, target, msaa, has_egui) = view.into_inner();
    !matches!(camera.output_mode, CameraOutputMode::Skip)
        && !direct_image_resolve(camera, target, msaa, has_egui)
}

fn draw(
    world: &World,
    view: ViewQuery<(
        &ExtractedCamera,
        &ViewTarget,
        &ViewDepthTexture,
        &Msaa,
        Has<bevy_egui::render::EguiCameraView>,
    )>,
    mut ctx: RenderContext,
) {
    let (camera, target, depth, msaa, has_egui) = view.into_inner();
    let diagnostics = ctx.diagnostic_recorder();
    let diagnostics = diagnostics.as_deref();
    let mut color = target.get_color_attachment();
    if direct_image_resolve(camera, target, msaa, has_egui) {
        color.resolve_target = target
            .out_texture_color_attachment(None)
            .map(|out| out.view);
        color.ops.store = StoreOp::Discard;
    } else if color.resolve_target.is_some() {
        // Only the resolved single-sample main texture is read by Egui/upscaling.
        color.ops.store = StoreOp::Discard;
    }
    // No post-process reads depth after the fused pass.
    let mut depth = depth.get_attachment(StoreOp::Store);
    if let Some(ops) = &mut depth.depth_ops {
        ops.store = StoreOp::Discard;
    }
    let label = "ballance_world";
    // Capture GPU work from the first vertex to the last fragment. Encoder
    // markers outside the pass can include driver scheduling gaps.
    #[cfg(any(test, target_os = "macos"))]
    let timestamp_writes =
        world
            .get_resource::<PassTimestamps>()
            .map(|timestamps| wgpu::RenderPassTimestampWrites {
                query_set: &timestamps.queries,
                beginning_of_pass_write_index: Some(timestamps.first),
                end_of_pass_write_index: Some(timestamps.first + 1),
            });
    let mut pass = ctx.begin_tracked_render_pass(RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(color)],
        depth_stencil_attachment: Some(depth),
        #[cfg(any(test, target_os = "macos"))]
        timestamp_writes,
        ..default()
    });
    let span = diagnostics.pass_span(&mut pass, label);
    if let Some(viewport) = Viewport::from_viewport_and_override(camera.viewport.as_ref(), None) {
        pass.set_camera_viewport(&viewport);
    }
    super::fixed_pass::draw(world, &mut pass);
    span.end(&mut pass);
}

#[cfg(test)]
mod tests {
    use super::PassTimestamps;
    use std::time::Duration;

    #[test]
    fn timestamps_reject_stale_or_missing_samples_and_preserve_tick_precision() {
        for pair in [[0, 10], [10, 0], [10, 9], [10, 10], [10, u64::MAX]] {
            assert_eq!(PassTimestamps::elapsed(pair, 1.), None);
        }
        let start = 1 << 56;
        assert_eq!(
            PassTimestamps::elapsed([start, start + 5], 2.),
            Some(Duration::from_nanos(10))
        );
    }
}
