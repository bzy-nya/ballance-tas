use super::*;
pub(super) use crate::render::background::SkyView;
use crate::render::{RenderAssets, background};

pub fn sync<R: ReplaySource>(
    trace: Option<Res<super::trace::Trace>>,
    mut g: NonSendMut<Gui<R>>,
    mut commands: Commands,
    main: Query<(&Transform, &Projection), With<ViewCamera>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<fixed::FixedMaterial>>,
    mut images: ResMut<Assets<Image>>,
) {
    let _span = trace.as_deref().and_then(|t| t.span("sky"));
    let g = &mut *g;
    let shared = g
        .player
        .as_ref()
        .filter(|p| g.live_view && p.error.is_none())
        .and_then(|p| p.presentation_scene());
    let scene = shared.as_ref().map(|shared| shared.borrow());
    let sky = g.player.as_ref().and_then(|p| {
        let level = if g.fit_guest_viewport {
            scene.as_ref()?;
            active_level(p)?
        } else {
            p.level
        };
        Some(background::SkyScene {
            pack: &p.pack,
            level,
            assets_path: &g.options.assets,
            live: scene
                .as_deref()
                .map(|scene| (scene, g.scene_objects.skies.as_slice())),
        })
    });
    let aspect = if g.viewport.is_positive() {
        g.viewport.width() / g.viewport.height()
    } else {
        g.guest_size[0] / g.guest_size[1].max(1.)
    };
    g.sky_clip_from_local = g.sky.sync(
        &mut g.view,
        sky,
        aspect,
        main.single().ok(),
        &mut commands,
        RenderAssets {
            meshes: &mut meshes,
            materials: &mut materials,
            images: &mut images,
        },
    );
}
