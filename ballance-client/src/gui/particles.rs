use super::*;
use crate::render::RenderAssets;
pub(super) use crate::render::particles::ParticleView;

pub fn render<R: ReplaySource>(
    trace: Option<Res<super::trace::Trace>>,
    mut g: NonSendMut<Gui<R>>,
    mut commands: Commands,
    mut meshes: ResMut<Assets<Mesh>>,
    mut materials: ResMut<Assets<fixed::FixedMaterial>>,
    mut images: ResMut<Assets<Image>>,
    camera: Query<&Transform, With<ViewCamera>>,
) {
    let _span = trace.as_deref().and_then(|t| t.span("particles"));
    let g = &mut *g;
    g.particles.reset(g.revision, g.live_view, &mut commands);
    let Some(player) = g
        .player
        .as_ref()
        .filter(|p| g.live_view && p.error.is_none())
    else {
        return;
    };
    let (Some(shared), Some(parameters), Ok(camera)) = (
        player.presentation_scene(),
        player.presentation_parameters(),
        camera.single(),
    ) else {
        return;
    };
    g.particles.render(
        &mut g.view,
        &shared.borrow(),
        &parameters,
        player.observation().map_or(0., |o| o.delta.millis()),
        camera,
        &mut commands,
        RenderAssets {
            meshes: &mut meshes,
            materials: &mut materials,
            images: &mut images,
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_recording::TestRecording as Recording;
    type Gui = super::Gui<Recording>;
    type Player = crate::player::Player<Recording>;
    use crate::render::particles::GameParticle;
    #[test]
    fn disabled_callbacks_remove_draws_while_frozen_and_stopping_emitters_remain_visible() {
        let pack = ResourcePack::decode([(
            "test.nmo".into(),
            include_bytes!("../../../fixtures/assets/two-nodes.nmo").to_vec(),
        )])
        .unwrap();
        let mut player = Player::new(
            pack,
            SimulationConfig {
                entry_resource: "test".into(),
                ..default()
            },
        );
        player.restart(false).unwrap();
        let shared = player.simulation.as_ref().unwrap().session().scene();
        let owner = shared
            .borrow_mut()
            .create(33, b"emitter".to_vec(), "test", true)
            .unwrap();
        shared.borrow_mut().emitters.insert(
            owner,
            virtools_runtime::particles::Emitter {
                owner,
                visible: true,
                frozen: true,
                render_mode: 3,
                source_blend: 5,
                destination_blend: 2,
                particles: vec![virtools_runtime::particles::Particle {
                    position: [10., 20., -30.],
                    velocity: [1., 0., 0.],
                    color: [1.; 4],
                    size: 2.,
                    life_ms: 100.,
                    color_delta: [0.; 4],
                    size_delta: 0.,
                    angle: 0.,
                    angular_speed: 0.,
                    texture_frame: 5,
                    texture_time: 0.,
                    texture_interval: 0.,
                }],
                ..default()
            },
        );
        let mut gui = Gui::empty(Options::default());
        gui.player = Some(player);
        gui.live_view = true;
        let mut app = App::new();
        app.insert_non_send(gui)
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<fixed::FixedMaterial>>()
            .init_resource::<Assets<Image>>()
            .add_systems(Update, render::<Recording>);
        app.world_mut().spawn((ViewCamera, Transform::IDENTITY));
        app.update();
        let mut particles = app
            .world_mut()
            .query_filtered::<Entity, With<GameParticle>>();
        let first = particles.single(app.world()).unwrap();
        shared
            .borrow_mut()
            .emitters
            .get_mut(&owner)
            .unwrap()
            .visible = false;
        app.update();
        assert!(particles.iter(app.world()).next().is_none());
        assert!(app.world().get_entity(first).is_err());
        shared
            .borrow_mut()
            .emitters
            .get_mut(&owner)
            .unwrap()
            .visible = true;
        app.update();
        assert_eq!(particles.iter(app.world()).count(), 1);
        shared
            .borrow_mut()
            .emitters
            .get_mut(&owner)
            .unwrap()
            .particles
            .clear();
        app.update();
        assert!(particles.iter(app.world()).next().is_none());
    }
}
