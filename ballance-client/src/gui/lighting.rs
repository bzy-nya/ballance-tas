use super::*;
use bevy::render::storage::ShaderBuffer;

pub(super) fn sync<R: ReplaySource>(
    trace: Option<Res<trace::Trace>>,
    g: NonSend<Gui<R>>,
    mut buffers: ResMut<Assets<ShaderBuffer>>,
    mut previous: Local<Option<fixed::Lighting>>,
) {
    let _span = trace.as_deref().and_then(|t| t.span("lighting"));
    let Some(player) = &g.player else {
        return;
    };
    let shared = if g.live_view && player.error.is_none() {
        player.presentation_scene()
    } else {
        None
    };
    let scene = shared.as_ref().map(|shared| shared.borrow());
    let live = scene
        .as_deref()
        .map(|scene| (scene, g.scene_objects.lights.as_slice()));
    let mut lighting = fixed::lighting(&player.pack, player.level, live);
    lighting.sky_clip_from_local = g.sky_clip_from_local;
    fixed::update_lighting(lighting, &mut buffers, &mut previous);
}
