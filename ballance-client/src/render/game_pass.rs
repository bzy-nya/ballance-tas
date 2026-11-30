//! Draw Ballance's fixed-function phases without storing and reloading the
//! multisampled color and depth attachments between opaque and blended meshes.

use bevy::{
    camera::{CameraOutputMode, NormalizedRenderTarget, Viewport},
    core_pipeline::{
        Core3d, Core3dSystems,
        core_3d::{
            AlphaMask3d, Opaque3d, Transparent3d, main_opaque_pass_3d, main_transparent_pass_3d,
        },
        upscaling::upscaling,
    },
    ecs::schedule::ScheduleCleanupPolicy,
    prelude::*,
    render::{
        RenderApp,
        camera::ExtractedCamera,
        diagnostic::RecordDiagnostics,
        render_phase::{ViewBinnedRenderPhases, ViewSortedRenderPhases},
        render_resource::{RenderPassDescriptor, StoreOp},
        renderer::{RenderContext, ViewQuery},
        view::{ExtractedView, ViewDepthTexture, ViewTarget},
    },
};

/// The game uses only fixed-function meshes in Core3d, including its sky.
/// Reuse Bevy's queueing, sorting, GPU instance preparation and output passes.
pub(crate) struct GamePass;

#[cfg(test)]
#[derive(Resource)]
pub(crate) struct PassTimestamps(pub wgpu::QuerySet);

impl Plugin for GamePass {
    fn build(&self, _app: &mut App) {}

    fn finish(&self, app: &mut App) {
        app.sub_app_mut(RenderApp)
            .world_mut()
            .schedule_scope(Core3d, |world, schedule| {
                let policy = ScheduleCleanupPolicy::RemoveSystemsOnly;
                schedule
                    .remove_systems_in_set(main_opaque_pass_3d, world, policy)
                    .expect("Bevy opaque pass");
                schedule
                    .remove_systems_in_set(main_transparent_pass_3d, world, policy)
                    .expect("Bevy transparent pass");
                schedule
                    .remove_systems_in_set(upscaling, world, policy)
                    .expect("Bevy viewport blit");
                schedule.add_systems((
                    draw.in_set(Core3dSystems::MainPass),
                    upscaling
                        .run_if(needs_blit)
                        .after(Core3dSystems::PostProcess),
                ));
            });
    }
}

fn direct_sky_output(camera: &ExtractedCamera, target: &ViewTarget, msaa: &Msaa) -> bool {
    // The first camera replaces the entire viewport image with its resolved
    // sky. With matching formats and extents that resolve can also serve as
    // the copy. A resize can update the GPU image before the camera size.
    camera.sorted_camera_index_for_target == 0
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

fn needs_blit(view: ViewQuery<(&ExtractedCamera, &ViewTarget, &Msaa)>) -> bool {
    let (camera, target, msaa) = view.into_inner();
    !direct_sky_output(camera, target, msaa)
}

fn draw(
    world: &World,
    view: ViewQuery<(
        &ExtractedCamera,
        &ExtractedView,
        &ViewTarget,
        &ViewDepthTexture,
        &Msaa,
    )>,
    opaque: Res<ViewBinnedRenderPhases<Opaque3d>>,
    masked: Res<ViewBinnedRenderPhases<AlphaMask3d>>,
    blended: Res<ViewSortedRenderPhases<Transparent3d>>,
    mut ctx: RenderContext,
) {
    let entity = view.entity();
    let (camera, view, target, depth, msaa) = view.into_inner();
    let key = &view.retained_view_entity;
    let (Some(opaque), Some(masked), Some(blended)) =
        (opaque.get(key), masked.get(key), blended.get(key))
    else {
        return;
    };

    let diagnostics = ctx.diagnostic_recorder();
    let diagnostics = diagnostics.as_deref();
    let mut color = target.get_color_attachment();
    if direct_sky_output(camera, target, msaa) {
        // Keep the sky's samples for the world camera and mark the output
        // as written, so the world blit still blends over the resolved sky.
        color.resolve_target = target
            .out_texture_color_attachment(None)
            .map(|out| out.view);
    } else if matches!(camera.clear_color, ClearColorConfig::None) && color.resolve_target.is_some()
    {
        // The remaining consumer samples the single-sample world resolve.
        color.ops.store = StoreOp::Discard;
    }
    // Both cameras clear depth independently. No post-process reads it.
    let mut depth = depth.get_attachment(StoreOp::Store);
    if let Some(ops) = &mut depth.depth_ops {
        ops.store = StoreOp::Discard;
    }
    let label = if matches!(camera.clear_color, ClearColorConfig::None) {
        "ballance_world"
    } else {
        "ballance_sky"
    };
    // Metal timestamps are available at pass boundaries even when timestamps
    // inside render passes are unsupported.
    #[cfg(test)]
    let timestamp_writes = world.get_resource::<PassTimestamps>().map(|timestamps| {
        let start = u32::from(label == "ballance_world") * 2;
        wgpu::RenderPassTimestampWrites {
            query_set: &timestamps.0,
            beginning_of_pass_write_index: Some(start),
            end_of_pass_write_index: Some(start + 1),
        }
    });
    let mut pass = ctx.begin_tracked_render_pass(RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(color)],
        depth_stencil_attachment: Some(depth),
        #[cfg(test)]
        timestamp_writes,
        ..default()
    });
    let span = diagnostics.pass_span(&mut pass, label);
    if let Some(viewport) = Viewport::from_viewport_and_override(camera.viewport.as_ref(), None) {
        pass.set_camera_viewport(&viewport);
    }
    if !opaque.is_empty()
        && let Err(error) = opaque.render(&mut pass, world, entity)
    {
        error!("Ballance opaque phase: {error:?}");
    }
    if !masked.is_empty()
        && let Err(error) = masked.render(&mut pass, world, entity)
    {
        error!("Ballance alpha mask phase: {error:?}");
    }
    if !blended.items.is_empty()
        && let Err(error) = blended.render(&mut pass, world, entity)
    {
        error!("Ballance transparent phase: {error:?}");
    }
    span.end(&mut pass);
}
