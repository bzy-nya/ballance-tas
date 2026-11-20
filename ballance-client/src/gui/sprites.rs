use super::*;
use crate::render::RenderAssets;
#[cfg(test)]
pub(super) use crate::render::sprites::GameSprite;
pub(super) use crate::render::sprites::SpriteView;

pub fn render<R: ReplaySource>(
    trace: Option<Res<super::trace::Trace>>,
    mut g: NonSendMut<Gui<R>>,
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<fixed::FixedMaterial>>,
    mut images: ResMut<Assets<Image>>,
    camera: Query<&Transform, With<ViewCamera>>,
) {
    let _span = trace.as_deref().and_then(|t| t.span("sprites"));
    let g = &mut *g;
    g.sprites.reset(g.revision, g.live_view, &mut commands);
    let Some(player) = g
        .player
        .as_ref()
        .filter(|p| g.live_view && p.error.is_none())
    else {
        return;
    };
    let (Some(shared), Ok(camera)) = (player.presentation_scene(), camera.single()) else {
        return;
    };
    g.sprites.render(
        &mut g.view,
        &shared.borrow(),
        &g.scene_objects.sprites,
        camera,
        &mut commands,
        RenderAssets {
            meshes: &mut meshes,
            materials: &mut materials,
            images: &mut images,
        },
    );
}
