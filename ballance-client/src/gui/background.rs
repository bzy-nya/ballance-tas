use super::*;
pub(super) use crate::render::background::{SkyCamera, SkyView};
use crate::render::{RenderAssets, background};

pub fn sync<R: ReplaySource>(
    trace: Option<Res<super::trace::Trace>>,
    mut g: NonSendMut<Gui<R>>,
    mut commands: Commands,
    main: Query<(&Transform, &Projection), (With<ViewCamera>, Without<SkyCamera>)>,
    mut camera: Query<(&mut Transform, &mut Projection), (With<SkyCamera>, Without<ViewCamera>)>,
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
    let sky = g
        .player
        .as_ref()
        .filter(|p| {
            !g.fit_guest_viewport
                || scene.as_deref().is_some_and(|scene| {
                    active_level(p).is_some_and(|level| {
                        scene
                            .resources
                            .keys()
                            .any(|key| key.eq_ignore_ascii_case(&format!("Level_{level:02}")))
                    })
                })
        })
        .map(|p| background::SkyScene {
            pack: &p.pack,
            level: if g.fit_guest_viewport {
                active_level(p).unwrap_or(p.level)
            } else {
                p.level
            },
            assets_path: &g.options.assets,
            live: scene
                .as_deref()
                .map(|scene| (scene, g.scene_objects.skies.as_slice())),
        });
    g.sky.sync(
        &mut g.view,
        sky,
        g.viewport.width() / g.viewport.height(),
        main.single().ok(),
        camera
            .single_mut()
            .ok()
            .map(|(transform, projection)| (transform.into_inner(), projection.into_inner())),
        &mut commands,
        RenderAssets {
            meshes: &mut meshes,
            materials: &mut materials,
            images: &mut images,
        },
    );
}
