use super::*;
use crate::{
    BodyParameters, DeltaTime,
    world::{BallJoint, BodyDefinition, JointDefinition, JointKind, Material, Shape, WorldConfig},
};

#[test]
fn fast_core_classification_keeps_the_native_threshold_and_sum_order() {
    let small = 2.0_f32.powi(-32);
    assert!(core_is_fast([1., small * 2., 0.]));
    assert!(!core_is_fast([1., small, small]));
    assert!(core_is_fast([small, small, 1.]));
    assert!(core_is_fast([0., -2., 0.]));
    assert!(!core_is_fast([0.5, 0., 0.]));
}

fn body(id: u32, position: V, velocity: [f32; 3], angular: [f32; 3]) -> BodyDefinition {
    BodyDefinition {
        id,
        body: BodyParameters {
            position,
            velocity,
            angular_velocity: angular,
            ..Default::default()
        },
        shape: Shape::Sphere(0.5),
        material: Material {
            friction: 0.8,
            elasticity: 0.2,
        },
        fixed: false,
        frozen: false,
        collision_enabled: false,
        group: String::new(),
    }
}

fn advance(world: &mut PhysicsWorld, frames: usize) {
    for _ in 0..frames {
        world.advance(DeltaTime::from_hz(264.).unwrap()).unwrap();
    }
}

#[test]
fn a_fast_psi_preserves_the_slowdown_flag() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(body(1, [0.; 3], [0.; 3], [0.; 3])).unwrap();
    let unit = [vec![1]];
    let fast: FastSet<u32> = [1].into_iter().collect();
    let slow = FastSet::default();

    world.classify_units(&unit, &fast);
    world.classify_units(&unit, &slow);
    world.classify_units(&unit, &fast);
    assert!(world.bodies[&1].movement.just_slowed);

    world.classify_units(&unit, &slow);
    world.classify_units(&unit, &slow);
    assert!(!world.bodies[&1].movement.just_slowed);
}

#[test]
fn four_disconnected_components_extract_the_second_before_the_first() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    for id in 1..=4 {
        world
            .insert(body(id, [f64::from(id), 0., 0.], [0.; 3], [0.; 3]))
            .unwrap();
        let body = world.bodies.get_mut(&id).unwrap();
        body.sleeping = false;
        body.movement.serial = 1;
        body.movement.unit_rank = id as usize - 1;
        body.movement.fast = true;
    }

    world.split_units(None);

    let serial = [2, 1, 3, 4].map(|id| world.bodies[&id].movement.serial);
    assert!(
        serial[3] == 1 && serial[3] < serial[0] && serial[0] < serial[1] && serial[1] < serial[2]
    );
    assert!([1, 2, 3].iter().all(|id| !world.bodies[id].movement.fast));
    assert!(world.bodies[&4].movement.fast);
}

#[test]
fn a_small_drift_sleeps_but_a_rotating_body_does_not() {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0.; 3],
        ..Default::default()
    })
    .unwrap();
    // The old instantaneous speed test could never sleep this small drift.
    world
        .insert(body(1, [1., 2., 3.], [0.001, 0., 0.], [0.; 3]))
        .unwrap();
    world
        .insert(body(2, [10., 2., 3.], [0.; 3], [0., 2., 0.]))
        .unwrap();
    advance(&mut world, 528);
    assert!(world.body(1).unwrap().sleeping);
    assert!(!world.body(2).unwrap().sleeping);
    let before = serde_json::to_value(world.body(1).unwrap().integration_state()).unwrap();
    advance(&mut world, 264);
    assert_eq!(
        before,
        serde_json::to_value(world.body(1).unwrap().integration_state()).unwrap()
    );
}

#[test]
fn a_sleeping_joint_island_stays_asleep_and_wakes_together() {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0.; 3],
        ..Default::default()
    })
    .unwrap();
    world
        .insert(body(1, [1., 2., 3.], [0.; 3], [0.; 3]))
        .unwrap();
    world
        .insert(body(2, [2., 2., 3.], [0.; 3], [0.; 3]))
        .unwrap();
    world
        .insert(body(3, [20., 2., 3.], [0.; 3], [0.; 3]))
        .unwrap();
    world
        .add_constraint(JointDefinition {
            anchors: BallJoint {
                a: 1,
                b: 2,
                anchor_a: [0.5, 0., 0.],
                anchor_b: [-0.5, 0., 0.],
            },
            kind: JointKind::Ball,
        })
        .unwrap();
    advance(&mut world, 528);
    assert!(world.bodies().all(|b| b.sleeping));
    let before =
        [1, 2].map(|id| serde_json::to_value(world.body(id).unwrap().integration_state()).unwrap());
    advance(&mut world, 264);
    assert_eq!(
        before,
        [1, 2].map(|id| serde_json::to_value(world.body(id).unwrap().integration_state()).unwrap())
    );
    world.impulse(1, [1., 2., 3.], [0., 0.1, 0.]).unwrap();
    assert!(!world.body(1).unwrap().sleeping);
    assert!(!world.body(2).unwrap().sleeping);
    assert!(world.body(3).unwrap().sleeping);
}

#[test]
fn an_impact_delta_is_committed_before_psi_damping() {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0.; 3],
        ..Default::default()
    })
    .unwrap();
    let mut definition = body(1, [1., 2., 3.], [0.; 3], [0.; 3]);
    definition.body.linear_damping = 0.8;
    definition.body.angular_damping = [0.8; 3];
    world.insert(definition).unwrap();
    {
        let b = world.bodies.get_mut(&1).unwrap();
        b.motion.impact_velocity_change = [2., 0., 0.];
        b.motion.impact_angular_change = [0., 2., 0.];
    }
    world.psi().unwrap();
    let b = world.body(1).unwrap();
    assert!(b.velocity[0] < 2.);
    assert!(b.integration_state().angular_velocity_core[1] < 2.);
    assert_eq!(b.integration_state().velocity_change, [0.; 3]);
    assert_eq!(b.integration_state().angular_velocity_change_core, [0.; 3]);
}

#[test]
fn friction_energy_uses_the_captured_environment_coefficient() {
    // Physics_RT env+0x148 in the independent original-world captures.
    let world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    assert_eq!(
        f64::from(world.friction_energy_damping).to_bits(),
        0.9984049201011658_f64.to_bits()
    );

    let psi_seconds = 1. / 240.;
    let world = PhysicsWorld::new(WorldConfig {
        psi_seconds,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        world.friction_energy_damping.to_bits(),
        crate::numerics::friction_energy_damping(psi_seconds).to_bits()
    );
}

#[test]
fn sleeping_queries_use_frozen_anchors_without_overwriting_the_psi_cache() {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0.; 3],
        ..Default::default()
    })
    .unwrap();
    world
        .insert(body(1, [1., 2., 3.], [2., 0., 0.], [0., 0.25, 0.]))
        .unwrap();
    advance(&mut world, 31);
    let now = world.clock.time_seconds;
    let b = world.bodies.get_mut(&1).unwrap();
    let before = b.integration_state();
    assert_ne!(b.position, before.last_psi_position);
    b.freeze_motion(now, 1. / 66.);
    let frozen = b.integration_state();
    assert_eq!(frozen.last_psi_matrix, before.last_psi_matrix);
    assert_eq!(frozen.last_psi_position, before.last_psi_position);
    let pose = b.pose_at(now + 30.);
    assert_eq!(pose.0, before.last_psi_position);
    assert_ne!(pose.1, frozen.last_psi_matrix);
    assert_eq!(pose, b.pose_at(now + 300.));
}

#[test]
fn queued_revivals_and_the_saved_tail_determine_the_movement_check() {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0.; 3],
        ..Default::default()
    })
    .unwrap();
    for id in 1..=14 {
        world
            .insert(body(id, [10. * f64::from(id), 2., 3.], [0.; 3], [0.; 3]))
            .unwrap();
    }
    assert!(world.bodies().all(|b| b.sleeping));
    world.psi().unwrap();
    // The retail dispatcher visits 1..11,14,13,12. Its initial environment
    // counter is ten, so this PSI classifies core 10, not core 5 or core 12.
    for id in 1..=14 {
        assert_eq!(
            world.bodies[&id].movement.position[0],
            if id == 10 { [100., 2., 3.] } else { [0.; 3] }
        );
    }
}

#[test]
fn a_disconnected_unit_splits_after_its_movement_check() {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0.; 3],
        ..Default::default()
    })
    .unwrap();
    for id in 1..=2 {
        world
            .insert(body(id, [10. * f64::from(id), 0., 0.], [0.; 3], [0.; 3]))
            .unwrap();
        world.wake(id).unwrap();
    }
    // A contact has joined the cores, but its row is gone by the next PSI.
    world.merge_contact_units([(1, 2)].into_iter().collect());
    world.checks = 5;

    world.psi().unwrap();
    assert_eq!(world.checks, 4);
    assert_ne!(
        world.bodies[&1].movement.serial,
        world.bodies[&2].movement.serial
    );
    world.psi().unwrap();
    assert_eq!(world.checks, 2);
}
