//! Opt-in checks for the locally built, process-isolated native IVP driver.
use ballance_core::{
    backend::{BodyParameters, world::*},
    utility::DeltaTime,
};
use ballance_tas::reference::PhysicsProcess;
use std::{path::Path, sync::Arc};
mod support;

#[test]
#[ignore = "requires local IVP runtime library and Python bridge"]
fn native_session_matches_original_sr04_birth_and_first_contact() {
    use ballance_core::{Simulation, input::InputFrame};
    use ballance_tas::{
        compat::{BmlCompatibility, player_hotfix, sr_timer::SrTimerVersion},
        tas::{KeyBindings, KeyboardSemantics, Recording},
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let reference = support::reference_json("trajectory.json");
    let (mut pack, config) = ballance_tas::environment::load(&root.join("assets"), b"..").unwrap();
    for resource in pack.entries() {
        assert_eq!(
            reference["resources"][&resource.path], resource.sha256,
            "reference resource changed: {}",
            resource.path
        );
    }
    player_hotfix::skip_opening(&mut pack).unwrap();
    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 4).unwrap();
    let mut s = Simulation::with_physics_driver(pack, config, hooks, driver()).unwrap();
    let neutral = InputFrame {
        delta: DeltaTime::from_hz(264.).unwrap(),
        state: Default::default(),
    };
    for _ in 0..20_000 {
        if s.hooks().ready() {
            break;
        }
        s.step(&neutral).unwrap();
    }
    assert!(s.hooks().ready());
    let movie =
        Recording::decode(include_bytes!("../../fixtures/tas/SR04_315944aed766.tas")).unwrap();
    // This is the independently captured birth/first-contact regression window.
    // Full replay still diverges: first velocity difference at input 980,
    // first position difference at 988. This test does not claim whole-level parity.
    let mut compared = 0;
    for (i, input) in movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .take(980)
        .enumerate()
    {
        let o = s.step(&input).unwrap();
        if i < 907 {
            continue;
        }
        let ball = o
            .ball
            .as_ref()
            .expect("original ball has already physicalized");
        let expected = &reference["frames"][i + 1];
        for (key, values) in [("position", ball.position), ("velocity", ball.velocity)] {
            let expected: [f64; 3] = serde_json::from_value(expected[key].clone()).unwrap();
            assert_eq!(
                values.map(|v| f64::from(v).to_bits()),
                expected.map(f64::to_bits),
                "input {i}, {key}"
            );
        }
        compared += 1;
    }
    assert_eq!(compared, 73);
}

fn driver() -> Box<dyn PhysicsDriver> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    Box::new(
        PhysicsProcess::ivp(
            &root.join("local/tools/reference/ivp/runtime.py"),
            &root.join("local/ivp-reference/libivp-runtime.dylib"),
        )
        .unwrap(),
    )
}
fn sphere(id: u32, position: [f64; 3]) -> BodyDefinition {
    BodyDefinition {
        id,
        body: BodyParameters {
            position,
            ..Default::default()
        },
        shape: Shape::Sphere(0.5),
        material: Material {
            friction: 0.8,
            elasticity: 0.0,
        },
        fixed: false,
        frozen: false,
        collision_enabled: true,
        group: String::new(),
    }
}
#[test]
#[ignore = "requires local IVP runtime library and Python bridge"]
fn native_driver_resolves_contacts_and_remaps_events_to_scene_ids() {
    let mut world = PhysicsWorld::with_driver(
        WorldConfig {
            gravity: [0.0, -20.0, 0.0],
            ..Default::default()
        },
        driver(),
    )
    .unwrap();
    let mut ground = sphere(400, [0.0; 3]);
    ground.fixed = true;
    ground.shape = Shape::TriangleMesh(Arc::new(
        collision::CollisionMesh::new(
            &[
                [-10.0, 0.0, -10.0],
                [-10.0, 0.0, 10.0],
                [10.0, 0.0, 10.0],
                [10.0, 0.0, -10.0],
            ],
            &[[0, 1, 2], [0, 2, 3]],
        )
        .unwrap(),
    ));
    world.insert(ground).unwrap();
    world.insert(sphere(900, [0.17, 2.0, 0.31])).unwrap();
    let mut impact = false;
    let mut contact = false;
    for _ in 0..528 {
        world.advance(DeltaTime::from_hz(264.0).unwrap()).unwrap();
        impact |= world
            .collisions()
            .iter()
            .any(|c| [c.a, c.b].contains(&400) && [c.a, c.b].contains(&900));
        contact |= world
            .contacts()
            .any(|c| [c.key.a, c.key.b].contains(&400) && [c.key.a, c.key.b].contains(&900));
    }
    assert!(impact && contact);
    assert!((world.body(900).unwrap().origin()[1] - 0.5).abs() < 0.02);
    assert!(world.body(900).unwrap().velocity[1].abs() < 0.01);
}
