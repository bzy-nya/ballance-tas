use ballance_physics::DeltaTime;
use ballance_physics::{
    BodyParameters,
    world::{
        BallJoint, BodyDefinition, JointDefinition, JointKind, Material, PhysicsWorld, Shape,
        Spring, collision::CollisionMesh,
    },
};
use std::sync::Arc;

fn sphere(id: u32, position: [f64; 3], velocity: [f32; 3]) -> BodyDefinition {
    BodyDefinition {
        id,
        body: BodyParameters {
            position,
            velocity,
            ..Default::default()
        },
        shape: Shape::Sphere(0.5),
        material: Material {
            friction: 0.8,
            elasticity: 0.2,
        },
        fixed: false,
        frozen: false,
        collision_enabled: true,
        group: String::new(),
    }
}
fn ground() -> BodyDefinition {
    let p = [
        [-500.0, 0.0, -500.0],
        [-500.0, 0.0, 500.0],
        [500.0, 0.0, 500.0],
        [500.0, 0.0, -500.0],
    ];
    BodyDefinition {
        id: 1,
        body: BodyParameters {
            position: [0.0; 3],
            velocity: [0.0; 3],
            ..Default::default()
        },
        shape: Shape::TriangleMesh(Arc::new(
            CollisionMesh::new(&p, &[[0, 1, 2], [0, 2, 3]]).unwrap(),
        )),
        material: Material {
            friction: 0.8,
            elasticity: 0.3,
        },
        fixed: true,
        frozen: false,
        collision_enabled: true,
        group: "floor".into(),
    }
}
fn advance(world: &mut PhysicsWorld, frames: usize) {
    for _ in 0..frames {
        world
            .advance(DeltaTime::from_millis(1000.0 / 264.0).unwrap())
            .unwrap();
    }
}
#[test]
fn a_distant_impact_does_not_refresh_another_balls_friction_spring() {
    let config = ballance_physics::world::WorldConfig {
        gravity: [0., -20., 0.],
        ..Default::default()
    };
    let mut isolated = PhysicsWorld::new(config.clone()).unwrap();
    let mut shared = PhysicsWorld::new(config).unwrap();
    for world in [&mut isolated, &mut shared] {
        world.insert(ground()).unwrap();
        world
            .insert(sphere(2, [-20., 0.51, 20.], [1., 0., 0.]))
            .unwrap();
    }
    shared
        .insert(sphere(3, [100., 3.1, 20.], [0., -4., 0.]))
        .unwrap();
    let mut distant_impact = false;
    for frame in 0..264 {
        advance(&mut isolated, 1);
        advance(&mut shared, 1);
        distant_impact |= shared.collisions().iter().any(|c| c.a == 3 || c.b == 3);
        let a = serde_json::to_value(isolated.body(2).unwrap().integration_state()).unwrap();
        let b = serde_json::to_value(shared.body(2).unwrap().integration_state()).unwrap();
        assert_eq!(a, b, "independent body changed at input {frame}");
    }
    assert!(distant_impact);
}

#[test]
fn a_distant_impact_does_not_step_an_unconnected_hinge() {
    let config = ballance_physics::world::WorldConfig {
        gravity: [0., -20., 0.],
        ..Default::default()
    };
    let mut isolated = PhysicsWorld::new(config.clone()).unwrap();
    let mut shared = PhysicsWorld::new(config).unwrap();
    for world in [&mut isolated, &mut shared] {
        world.insert(ground()).unwrap();
        let mut pivot = sphere(4, [-20., 5., 20.], [0.; 3]);
        pivot.fixed = true;
        pivot.collision_enabled = false;
        world.insert(pivot).unwrap();
        let mut plank = sphere(5, [-19., 5., 20.], [0., 0.5, 0.]);
        plank.collision_enabled = false;
        plank.body.angular_velocity = [0., 0., 0.5];
        world.insert(plank).unwrap();
        world
            .add_constraint(JointDefinition {
                anchors: BallJoint {
                    a: 4,
                    b: 5,
                    anchor_a: [0.; 3],
                    anchor_b: [-1., 0., 0.],
                },
                kind: JointKind::Hinge {
                    axis_a: [0., 0., 1.],
                    axis_b: [0., 0., 1.],
                },
            })
            .unwrap();
    }
    shared
        .insert(sphere(3, [100., 3.1, 20.], [0., -4., 0.]))
        .unwrap();
    let mut distant_impact = false;
    for frame in 0..264 {
        advance(&mut isolated, 1);
        advance(&mut shared, 1);
        distant_impact |= shared.collisions().iter().any(|c| c.a == 3 || c.b == 3);
        let a = serde_json::to_value(isolated.body(5).unwrap().integration_state()).unwrap();
        let b = serde_json::to_value(shared.body(5).unwrap().integration_state()).unwrap();
        assert_eq!(a, b, "independent hinge changed at input {frame}");
    }
    assert!(distant_impact);
}

#[test]
fn joint_impulses_at_each_mass_center_do_not_create_torque() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.; 3],
        ..Default::default()
    })
    .unwrap();
    for (id, x, vy) in [(1, 0., 1.), (2, 1., -1.)] {
        let mut body = sphere(id, [x, 0., 0.], [0., vy, 0.]);
        body.collision_enabled = false;
        world.insert(body).unwrap();
    }
    world
        .add_joint(BallJoint {
            a: 1,
            b: 2,
            anchor_a: [0.; 3],
            anchor_b: [0.; 3],
        })
        .unwrap();
    advance(&mut world, 8);
    for id in [1, 2] {
        assert_eq!(world.body(id).unwrap().angular_velocity, [0.; 3]);
    }
}
#[test]
fn falling_sphere_keeps_a_persistent_support_contact() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.0, -20.0, 0.0],
        ..Default::default()
    })
    .unwrap();
    world.insert(ground()).unwrap();
    world.insert(sphere(2, [0.0, 5.0, 0.0], [0.0; 3])).unwrap();
    advance(&mut world, 2640);
    let b = world.body(2).unwrap();
    assert!((b.position[1] - 0.5).abs() < 0.025, "{:?}", b.position);
    assert!(b.velocity[1].abs() < 0.01);
    assert!(
        world
            .contacts()
            .any(|c| c.key.a == 1 && c.key.b == 2 && c.first_seen < c.last_seen)
    );
}
#[test]
fn sliding_friction_transfers_translation_to_rolling_without_adding_energy() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.0, -20.0, 0.0],
        ..Default::default()
    })
    .unwrap();
    world.insert(ground()).unwrap();
    world
        .insert(sphere(2, [0.0, 0.5, 0.0], [10.0, 0.0, 0.0]))
        .unwrap();
    advance(&mut world, 264);
    let b = world.body(2).unwrap();
    let v = f64::from(b.velocity[0]);
    let w = f64::from(b.angular_velocity[2]);
    assert!(v > 5.0 && v < 9.0, "v={v}, w={w}");
    assert!((v + 0.5 * w).abs() < 0.05, "v={v}, w={w}");
    assert!(0.5 * v * v + 0.05 * w * w < 50.01);
}
#[test]
fn continuous_collision_transfers_momentum_between_fast_spheres() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.0; 3],
        ..Default::default()
    })
    .unwrap();
    let mut a = sphere(1, [-5.0, 0.0, 0.0], [1000.0, 0.0, 0.0]);
    a.material.elasticity = 1.0;
    let mut b = sphere(2, [0.0; 3], [0.0; 3]);
    b.material.elasticity = 1.0;
    world.insert(a).unwrap();
    world.insert(b).unwrap();
    advance(&mut world, 10);
    assert!(world.body(1).unwrap().velocity[0].abs() < 0.01);
    assert!((world.body(2).unwrap().velocity[0] - 1000.0).abs() < 0.01);
}
#[test]
fn ball_joint_preserves_its_shared_anchor() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.0, -20.0, 0.0],
        ..Default::default()
    })
    .unwrap();
    let mut a = sphere(1, [0.0; 3], [0.0; 3]);
    a.fixed = true;
    a.collision_enabled = false;
    let mut b = sphere(2, [0.0, -2.0, 0.0], [1.0, 0.0, 0.0]);
    b.collision_enabled = false;
    world.insert(a).unwrap();
    world.insert(b).unwrap();
    world
        .add_joint(BallJoint {
            a: 1,
            b: 2,
            anchor_a: [0.0; 3],
            anchor_b: [0.0, 2.0, 0.0],
        })
        .unwrap();
    advance(&mut world, 1000);
    let b = world.body(2).unwrap();
    let m = b.matrix();
    let anchor = std::array::from_fn::<_, 3, _>(|i| f64::from(2.0 * m[1][i]) + b.position[i]);
    let distance = anchor.iter().map(|v| v * v).sum::<f64>().sqrt();
    assert!(distance < 0.15, "anchor error {distance}");
}

#[test]
fn convex_box_lands_and_supports_a_second_dynamic_body() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.0, -20.0, 0.0],
        ..Default::default()
    })
    .unwrap();
    world.insert(ground()).unwrap();
    let points: Vec<_> = (0..8)
        .map(|m| std::array::from_fn(|i| if m & (1 << i) == 0 { -1.0 } else { 1.0 }))
        .collect();
    let mut box_body = sphere(2, [0.0, 3.0, 0.0], [0.0; 3]);
    box_body.shape = Shape::Convex(Arc::new(CollisionMesh::convex(&points).unwrap()));
    world.insert(box_body).unwrap();
    world.insert(sphere(3, [0.0, 7.0, 0.0], [0.0; 3])).unwrap();
    advance(&mut world, 1320);
    let box_body = world.body(2).unwrap();
    let ball = world.body(3).unwrap();
    assert!(
        (box_body.position[1] - 1.0).abs() < 0.1,
        "box {:?}",
        box_body.position
    );
    assert!(
        (ball.position[1] - 2.5).abs() < 0.1,
        "ball {:?}",
        ball.position
    );
    assert!(box_body.velocity[1].abs() < 0.1 && ball.velocity[1].abs() < 0.1);
}

#[test]
fn fixed_hinge_and_slider_lock_only_their_constrained_degrees_of_freedom() {
    for kind in [
        JointKind::Fixed,
        JointKind::Hinge {
            axis_a: [0.0, 1.0, 0.0],
            axis_b: [0.0, 1.0, 0.0],
        },
        JointKind::Slider {
            axis_a: [0.0, 1.0, 0.0],
        },
    ] {
        let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
            gravity: [0.0; 3],
            ..Default::default()
        })
        .unwrap();
        let mut a = sphere(1, [0.0; 3], [0.0; 3]);
        a.fixed = true;
        a.collision_enabled = false;
        let mut b = sphere(2, [0.0; 3], [1.0, 2.0, 3.0]);
        b.body.angular_velocity = [1.0, 2.0, 3.0];
        b.collision_enabled = false;
        world.insert(a).unwrap();
        world.insert(b).unwrap();
        world
            .add_constraint(JointDefinition {
                anchors: BallJoint {
                    a: 1,
                    b: 2,
                    anchor_a: [0.0; 3],
                    anchor_b: [0.0; 3],
                },
                kind: kind.clone(),
            })
            .unwrap();
        advance(&mut world, 528);
        let b = world.body(2).unwrap();
        match kind {
            JointKind::Fixed => {
                assert!(b.position.iter().all(|v| v.abs() < 1e-4));
                assert!(b.angular_velocity.iter().all(|v| v.abs() < 1e-4));
            }
            JointKind::Hinge { .. } => {
                assert!(b.position.iter().all(|v| v.abs() < 1e-4));
                assert!(b.angular_velocity[0].abs() < 1e-4 && b.angular_velocity[2].abs() < 1e-4);
                assert!((b.angular_velocity[1] - 2.0).abs() < 1e-4);
            }
            JointKind::Slider { .. } => {
                assert!(b.position[0].abs() < 1e-4 && b.position[2].abs() < 1e-4);
                assert!(b.position[1] > 3.5);
                assert!(b.angular_velocity.iter().all(|v| v.abs() < 1e-4));
            }
            _ => unreachable!(),
        }
    }
}

#[test]
fn damped_spring_relaxes_and_is_removed_with_its_body() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.0; 3],
        ..Default::default()
    })
    .unwrap();
    let mut a = sphere(1, [0.0; 3], [0.0; 3]);
    a.fixed = true;
    a.collision_enabled = false;
    let mut b = sphere(2, [2.0, 0.0, 0.0], [0.0; 3]);
    b.collision_enabled = false;
    world.insert(a).unwrap();
    world.insert(b).unwrap();
    world
        .add_spring(Spring {
            anchors: BallJoint {
                a: 1,
                b: 2,
                anchor_a: [0.0; 3],
                anchor_b: [0.0; 3],
            },
            rest_length: 1.0,
            stiffness: 50.0,
            damping: 10.0,
            global_damping: 0.0,
        })
        .unwrap();
    advance(&mut world, 1056);
    assert!((world.body(2).unwrap().position[0] - 1.0).abs() < 0.01);
    world.remove(2).unwrap();
    advance(&mut world, 264);
}

#[test]
fn compound_meshes_keep_separate_ledges_and_support_contacts() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.0, -20.0, 0.0],
        ..Default::default()
    })
    .unwrap();
    let mut floor = ground();
    let cube = |x: f64| {
        let points: Vec<_> = (0..8)
            .map(|mask| {
                [
                    x + if mask & 1 == 0 { -1.0 } else { 1.0 },
                    if mask & 2 == 0 { -1.0 } else { 0.0 },
                    if mask & 4 == 0 { -1.0 } else { 1.0 },
                ]
            })
            .collect();
        Shape::Convex(Arc::new(CollisionMesh::convex(&points).unwrap()))
    };
    floor.shape = Shape::Compound(vec![cube(-3.0), cube(3.0)]);
    world.insert(floor).unwrap();
    world.insert(sphere(2, [-3.0, 3.0, 0.0], [0.0; 3])).unwrap();
    world.insert(sphere(3, [0.0, 3.0, 0.0], [0.0; 3])).unwrap();
    let mut block = sphere(4, [3.0, 1.05, 0.0], [0.0; 3]);
    block.shape = cube(0.0);
    world.insert(block).unwrap();
    advance(&mut world, 60);
    // The distant first leaf is culled. The second still starts at 12 faces + 1.
    let right: Vec<_> = world
        .contacts()
        .filter(|c| (c.key.a, c.key.b) == (1, 4))
        .map(|c| c.key.feature)
        .collect();
    assert!(!right.is_empty() && right.iter().all(|&feature| feature == 13));
    advance(&mut world, 204);
    assert!((world.body(2).unwrap().position[1] - 0.5).abs() < 0.025);
    assert!(
        world.body(3).unwrap().position[1] < -5.0,
        "gap must remain open"
    );
}
#[test]
fn mass_center_override_preserves_geometry_pose_and_changes_torque_arm() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.0; 3],
        ..Default::default()
    })
    .unwrap();
    let mut b = sphere(1, [10.0, 0.0, 0.0], [0.0; 3]);
    b.collision_enabled = false;
    world.insert(b).unwrap();
    let matrix = world.body(1).unwrap().matrix();
    world.set_mass_center(1, [0.0, 1.0, 0.0]).unwrap();
    assert_eq!(world.body(1).unwrap().matrix(), matrix);
    assert_eq!(world.body(1).unwrap().position, [10.0, 1.0, 0.0]);
    world.impulse(1, [10.0, 0.0, 0.0], [1.0, 0.0, 0.0]).unwrap();
    assert!(world.body(1).unwrap().angular_velocity[2] > 0.0);
    assert!((world.body(1).unwrap().angular_velocity[2] - 1.0 / 1.1).abs() < 1e-6);
}
#[test]
fn slider_limits_bound_motion_and_handles_remove_only_the_selected_constraint() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.0; 3],
        ..Default::default()
    })
    .unwrap();
    let mut a = sphere(1, [0.0; 3], [0.0; 3]);
    a.fixed = true;
    a.collision_enabled = false;
    let mut b = sphere(2, [0.0; 3], [5.0, 0.0, 0.0]);
    b.collision_enabled = false;
    world.insert(a).unwrap();
    world.insert(b).unwrap();
    let handle = world
        .add_constraint(JointDefinition {
            anchors: BallJoint {
                a: 1,
                b: 2,
                anchor_a: [0.0; 3],
                anchor_b: [0.0; 3],
            },
            kind: JointKind::Slider {
                axis_a: [1.0, 0.0, 0.0],
            },
        })
        .unwrap();
    world.set_constraint_limits(handle, -0.5, 0.5).unwrap();
    advance(&mut world, 264);
    assert!(world.body(2).unwrap().position[0].abs() < 0.51);
    assert!(world.has_constraint(handle));
    world.remove_constraint(handle);
    assert!(!world.has_constraint(handle));
    world.impulse(2, [0.0; 3], [5.0, 0.0, 0.0]).unwrap();
    advance(&mut world, 264);
    assert!(world.body(2).unwrap().position[0] > 1.0);
}

#[test]
fn collision_events_capture_pre_impulse_velocity_and_are_scoped_to_one_frame() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.0; 3],
        ..Default::default()
    })
    .unwrap();
    let mut fixed = sphere(1, [0.0; 3], [0.0; 3]);
    fixed.fixed = true;
    world.insert(fixed).unwrap();
    world
        .insert(sphere(2, [2.0, 0.0, 0.0], [-10.0, 0.0, 0.0]))
        .unwrap();
    let mut hit = None;
    for _ in 0..80 {
        world.advance(DeltaTime::from_hz(264.0).unwrap()).unwrap();
        if let Some(event) = world.collisions().first() {
            hit = Some(event.clone());
            break;
        }
    }
    let hit = hit.expect("moving sphere must impact the fixed sphere");
    assert_eq!((hit.a, hit.b), (1, 2));
    assert!((hit.relative_velocity[0] - 10.0).abs() < 0.01);
    assert!(hit.time_seconds > 0.0);
    assert!(world.body(2).unwrap().velocity[0] > -1.0);
    world.advance(DeltaTime::from_millis(0.0).unwrap()).unwrap();
    assert!(world.collisions().is_empty());
}

#[test]
fn elasticity_combines_energy_fractions_before_converting_to_velocity() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0.; 3],
        initial_average_delta: DeltaTime::from_hz(264.).unwrap(),
        ..Default::default()
    })
    .unwrap();
    let mut wall = sphere(1, [0.; 3], [0.; 3]);
    wall.fixed = true;
    wall.material.elasticity = 0.25;
    wall.material.friction = 0.;
    let mut ball = sphere(2, [2., 0., 0.], [-10., 0., 0.]);
    ball.material.elasticity = 0.25;
    ball.material.friction = 0.;
    world.insert(wall).unwrap();
    world.insert(ball).unwrap();
    advance(&mut world, 80);
    // Energy ratio .25 * .25 = .0625; velocity ratio sqrt(.0625) = .25.
    assert!((world.body(2).unwrap().velocity[0] - 2.5).abs() < 1e-6);
}

#[test]
fn clock_reset_preserves_the_pending_zero_time_psi() {
    let mut world = PhysicsWorld::new(ballance_physics::world::WorldConfig {
        gravity: [0., -20., 0.],
        initial_average_delta: DeltaTime::from_hz(264.).unwrap(),
        ..Default::default()
    })
    .unwrap();
    world.insert(sphere(1, [0., 5., 0.], [0.; 3])).unwrap();
    world.reset_simulation_clock(DeltaTime::from_hz(264.).unwrap());
    advance(&mut world, 1);
    assert_eq!(world.progress().psi_steps, 1);
    assert!(world.body(1).unwrap().velocity[1] < 0.);
}
