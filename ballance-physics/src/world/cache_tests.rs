use super::collision::CollisionMesh;
use super::events::ScheduledEvent;
use super::*;

#[test]
fn pressure_uses_the_native_gravity_length_store_after_setting_globals() {
    let gravity = [
        f32::from_bits(0x3f80_0000),
        f64::from_bits(0x3f30_00b5_2000_0000) as f32,
        f64::from_bits(0x3f2f_fe95_c000_0000) as f32,
    ];
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity,
        ..Default::default()
    })
    .unwrap();
    assert_eq!(world.gravity_length.to_bits(), 0x3f80_0001);
    world.set_globals([0., -2., 0.], 1.).unwrap();
    assert_eq!(world.gravity_length, 2.);
    world.set_globals(gravity, 1.).unwrap();
    assert_eq!(world.gravity_length.to_bits(), 0x3f80_0001);
}

#[test]
fn psi_events_reuse_the_environment_reciprocal() {
    let world = PhysicsWorld::new(WorldConfig {
        psi_seconds: f64::from_bits(0x3f99_6d46_2e47_b13a),
        ..Default::default()
    })
    .unwrap();
    assert_eq!(
        super::super::numerics::store_double(world.inverse_psi).to_bits(),
        0x4044_22dd_8a3a_00ea,
    );
}

fn cube(id: u32, size: f64) -> BodyDefinition {
    let points = (0..8)
        .map(|m| std::array::from_fn(|i| if m & (1 << i) == 0 { -size } else { size }))
        .collect::<Vec<_>>();
    BodyDefinition {
        id,
        body: BodyParameters::default(),
        shape: Shape::Convex(Arc::new(CollisionMesh::convex(&points).unwrap())),
        material: Material {
            friction: 0.8,
            elasticity: 0.2,
        },
        fixed: true,
        frozen: false,
        collision_enabled: true,
        group: String::new(),
    }
}
fn ball() -> BodyDefinition {
    let mut body = cube(2, 1.);
    body.fixed = false;
    body.shape = Shape::Sphere(0.5);
    body.body.position = [0., 2.4, 0.];
    body
}

#[test]
fn queued_force_callbacks_keep_separate_controllers_across_restore() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(ball()).unwrap();
    let first = ForceController::from_direction(99, [0.; 3], [1., 0., 0.], 1.).unwrap();
    let next = ForceController::from_direction(99, [0.; 3], [0., 0., 1.], 1.).unwrap();
    world.force(2, first).unwrap();
    world.force(2, first).unwrap();
    assert_eq!(&world.bodies[&2].forces[..], &[first]);
    world.attach_force(2, next).unwrap();
    let saved = world.checkpoint().unwrap();
    world.remove_force(2, 99).unwrap();
    assert_eq!(&world.bodies[&2].forces[..], &[first]);
    world.restore_checkpoint(&saved).unwrap();
    assert_eq!(&world.bodies[&2].forces[..], &[first, next]);
}

#[test]
fn sphere_inside_a_movable_hull_waits_for_a_separating_recheck() {
    for [sphere, hull] in [[1, 2], [2, 1]] {
        let mut world = PhysicsWorld::new(WorldConfig {
            gravity: [0., -20., 0.],
            ..Default::default()
        })
        .unwrap();
        let mut box_body = cube(hull, 1.);
        box_body.fixed = false;
        let mut point = ball();
        point.id = sphere;
        point.body.position = [0.18, 0.24, 0.32];
        for definition in [box_body, point] {
            let id = definition.id;
            world.insert(definition).unwrap();
            world.bodies.get_mut(&id).unwrap().sleeping = false;
            world.broadphase.queue_revival(id);
        }
        world.refresh_proximities(world.psi);
        let key =
            polyhedron::LedgePair::sphere_convex(&world.bodies[&sphere], &world.bodies[&hull]);
        assert!(world.caches.invalid_convex.contains_key(&key));
        let pending =
            |w: &PhysicsWorld| [sphere, hull].map(|id| w.bodies[&id].motion.impact_velocity_change);
        let pushes = pending(&world);
        assert!(pushes[0][2] > 0. && pushes[1][2] < 0.);
        // Rebuilding other pairs during the same PSI must not apply the
        // initial correction to the intruding sphere a second time.
        world.refresh_proximities(world.psi);
        assert_eq!(pending(&world), pushes);
        assert!(world.first_event(world.psi).is_none());
        let saved = world.checkpoint().unwrap();
        world.remove(sphere).unwrap();
        assert!(world.caches.invalid_convex.is_empty());
        world.restore_checkpoint(&saved).unwrap();
        assert!(world.caches.invalid_convex.contains_key(&key));
        assert_eq!(pending(&world), pushes);

        // The center has left the hull but the sphere's surface still
        // overlaps it. The queued query recovers without a bulk impulse.
        let body = world.bodies.get_mut(&sphere).unwrap();
        body.position = [0.18, 0.24, 1.15];
        body.reset_mass_center_motion();
        polyhedron::recheck_invalid_convex(&mut world, key).unwrap();
        assert!(world.caches.invalid_convex.is_empty());
        assert!(
            world
                .detect_contacts(None, None, &[])
                .iter()
                .any(|c| c.penetration > 0.)
        );
        world.solve_contacts(None).unwrap();
        assert!(world.contacts().next().is_none());
    }
}

#[test]
fn checkpoint_restores_an_active_contact_and_can_be_reused() {
    let mut continuous = PhysicsWorld::new(WorldConfig::default()).unwrap();
    continuous.insert(cube(1, 1.)).unwrap();
    continuous.insert(ball()).unwrap();
    let delta = DeltaTime::from_millis(1000. / 120.).unwrap();
    for _ in 0..240 {
        continuous.advance(delta).unwrap();
        if continuous.contacts().next().is_some() {
            break;
        }
    }
    assert!(continuous.contacts().next().is_some());
    let saved_progress = continuous.progress();
    let checkpoint = continuous.checkpoint().unwrap();
    let mut restored = PhysicsWorld::new(WorldConfig::default()).unwrap();
    restored.restore_checkpoint(&checkpoint).unwrap();
    assert!(!Arc::ptr_eq(
        &continuous.pose_time_code,
        &restored.pose_time_code
    ));

    for world in [&mut continuous, &mut restored] {
        let point = world.body(2).unwrap().origin();
        world.impulse(2, point, [0.1, 0., 0.]).unwrap();
    }
    for _ in 0..48 {
        continuous.advance(delta).unwrap();
        restored.advance(delta).unwrap();
        assert_eq!(continuous.progress(), restored.progress());
        for id in [1, 2] {
            let a = continuous.body(id).unwrap();
            let b = restored.body(id).unwrap();
            assert_eq!(
                a.matrix().map(|row| row.map(f32::to_bits)),
                b.matrix().map(|row| row.map(f32::to_bits))
            );
            assert_eq!(a.velocity.map(f32::to_bits), b.velocity.map(f32::to_bits));
            assert_eq!(
                a.angular_velocity.map(f32::to_bits),
                b.angular_velocity.map(f32::to_bits)
            );
            assert_eq!(a.sleeping, b.sleeping);
        }
        let contacts = |world: &PhysicsWorld| {
            world
                .contacts()
                .map(|c| {
                    (
                        c.key,
                        c.normal_impulse.to_bits(),
                        c.friction_impulse.map(f64::to_bits),
                    )
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(contacts(&continuous), contacts(&restored));
    }
    restored.restore_checkpoint(&checkpoint).unwrap();
    assert_eq!(restored.progress(), saved_progress);
}

#[test]
fn ball_contact_uses_unsigned_entity_addresses_with_a_stable_public_key() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let first = ball();
    let mut second = first.clone();
    second.id = 7;
    second.body.position[0] += 0.9;
    world.insert(first).unwrap();
    world.insert(second).unwrap();
    world.set_entity_address(2, 0xf000_0000).unwrap();
    world.set_entity_address(7, 0x7100_0000).unwrap();
    let mut rows = Vec::new();
    let mut caches = std::mem::take(&mut world.caches);
    let mut scan = contacts::ContactScanCtx {
        caches: &mut caches,
        scheduled: None,
        prepared: &[],
        out: &mut rows,
    };
    world.append_leaf_contacts(
        &mut scan,
        (&world.bodies[&2], &world.bodies[&2].shape),
        (&world.bodies[&7], &world.bodies[&7].shape),
        0,
    );
    world.caches = caches;
    assert_eq!((rows[0].key.a, rows[0].key.b), (2, 7));
    assert_eq!(rows[0].friction.as_ref().unwrap().body_id(), 2);
    assert_eq!(
        friction::Friction::spheres(&world.bodies[&7], &world.bodies[&2], 0.).body_id(),
        2
    );
}

#[test]
fn fusion_and_split_keep_shared_support_in_each_native_core_vector() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    for id in [5, 9, 2, 8, 3] {
        let mut body = ball();
        body.id = id;
        body.fixed = id == 5 || id == 8;
        world.insert(body).unwrap();
    }
    let systems = &mut world.core_vectors;
    for (a, b) in [(9, 5), (5, 2), (2, 8), (3, 2)] {
        systems.connect(a, b, &world.bodies);
    }
    assert_eq!(systems.order(9), &[9, 5]);
    assert_eq!(systems.order(2), &[5, 2, 8, 3]);
    systems.connect(9, 2, &world.bodies);
    assert_eq!(systems.order(9), &[9, 5, 3, 8, 2]);
    systems.split(
        &BTreeSet::from([3, 2]),
        &BTreeSet::from([(5, 9), (2, 5), (2, 8), (2, 3)]),
    );
    assert_eq!(systems.order(9), &[9, 5]);
    assert_eq!(systems.order(2), &[2, 8, 3, 5]);
}

#[test]
fn failed_timed_convex_query_pushes_before_the_manager_moves_its_synapses() {
    #[derive(serde::Deserialize)]
    struct Ledge {
        points: Vec<V>,
        faces: Vec<[u16; 3]>,
        origin: V,
        basis: M,
    }

    #[derive(serde::Deserialize)]
    struct Fixture {
        geometry: [Ledge; 2],
        edges: [usize; 2],
        scale: f64,
        linear_pushes: [[f32; 3]; 2],
    }

    // Archived HS12 ledges with the second core moved toward the first.
    // The retail timer runs the minimizer and writes the expected
    // asynchronous pushes before the exact-query manager runs.
    let fixture: Fixture = serde_json::from_str(include_str!(
        "../../tests/fixtures/timed_convex_mindist.json"
    ))
    .unwrap();
    let [a, b] = fixture.geometry.each_ref().map(|ledge| ledge.origin);
    let shifted = |scale| std::array::from_fn(|axis| a[axis] + (b[axis] - a[axis]) * scale);
    let exact_order = |world: &PhysicsWorld| {
        polyhedron::exact_convex_order(
            &world.caches,
            polyhedron::LedgePair::new(&world.bodies[&1], &world.bodies[&2]),
        )
    };
    let failed_event_setup = || {
        let mut world = PhysicsWorld::new(WorldConfig {
            gravity: [0., -20., 0.],
            ..WorldConfig::default()
        })
        .unwrap();
        for ((id, ledge), origin) in [1, 2]
            .into_iter()
            .zip(&fixture.geometry)
            .zip([a, shifted(0.999)])
        {
            let mut body = cube(id, 1.);
            body.fixed = false;
            body.body.mass = 2.;
            body.body.position = origin;
            body.shape = Shape::Convex(Arc::new(
                CollisionMesh::new(&ledge.points, &ledge.faces).unwrap(),
            ));
            world.insert(body).unwrap();
            let body = world.bodies.get_mut(&id).unwrap();
            body.sleeping = false;
            body.motion
                .cache_publication_basis(body.orientation, ledge.basis);
            world.broadphase.queue_revival(id);
        }
        world.refresh_proximities(world.psi);
        let pair = polyhedron::LedgePair::new(&world.bodies[&1], &world.bodies[&2]);
        assert_eq!(world.broadphase.pair_owner(1, 2), Some(1));
        let handles = std::array::from_fn(|side| poly_query::Handle {
            kind: 0,
            edge: fixture.edges[side],
            first: side == 0,
        });
        let seed = polyhedron::Tracked { handles, serial: 0 };
        world.caches.poly_features.insert((pair, 0), seed);
        world.first_event(world.psi);
        let initial_order = exact_order(&world);
        assert!(initial_order.is_some());

        world.clock.time_seconds = world.psi * 0.25;
        let body = world.bodies.get_mut(&2).unwrap();
        body.position = shifted(fixture.scale);
        body.reset_mass_center_motion();
        world.caches.poly_features.insert((pair, 0), seed);
        let event = ScheduledEvent {
            elapsed: 0.,
            queued: world.clock.time_seconds as f32,
            updated: 0.,
            priority: 0,
            key: ContactKey {
                a: 1,
                b: 2,
                feature: 0,
                region: ContactRegion::Face,
            },
            collision: true,
            poly_query: Some((pair, 0)),
        };
        (world, pair, event, initial_order)
    };
    let (mut world, pair, event, initial_order) = failed_event_setup();
    assert!(polyhedron::rescue_failed_convex_event(&mut world, event).unwrap());
    let pushes =
        |world: &PhysicsWorld| [1, 2].map(|id| world.bodies[&id].motion.impact_velocity_change);
    assert_eq!(pushes(&world), fixture.linear_pushes);
    assert_eq!(
        world.bodies[&1].motion.impact_angular_change[0],
        world.psi as f32
    );
    assert_eq!(exact_order(&world), initial_order);
    assert!(world.caches.invalid_convex.is_empty());
    assert!(!polyhedron::rescue_failed_convex_event(&mut world, event).unwrap());
    assert!(world.failed_convex_events == [pair]);
    assert!(world.first_event(world.psi).is_none());

    // A different dispatched impact may have the same numeric timestamp.
    // The first affected endpoint rechecks, and the second skips it.
    polyhedron::recheck_failed_convex_after_impact(&mut world, &[3]).unwrap();
    assert_eq!(pushes(&world), fixture.linear_pushes);
    polyhedron::recheck_failed_convex_after_impact(&mut world, &[1, 2]).unwrap();
    assert_eq!(
        pushes(&world),
        fixture.linear_pushes.map(|push| push.map(|axis| 2. * axis))
    );
    assert_eq!(exact_order(&world), initial_order);
    assert!(world.caches.invalid_convex.is_empty());

    world.clock.time_seconds = world.psi;
    polyhedron::refresh_failed_convex_events(&mut world).unwrap();
    assert!(world.failed_convex_events.is_empty());
    assert!(world.caches.invalid_convex.contains_key(&pair));
    assert!(exact_order(&world).is_none());
    assert_eq!(
        pushes(&world),
        fixture.linear_pushes.map(|push| push.map(|axis| 3. * axis))
    );

    let (mut world, _, event, initial_order) = failed_event_setup();
    assert!(polyhedron::rescue_failed_convex_event(&mut world, event).unwrap());
    let body = world.bodies.get_mut(&2).unwrap();
    body.position = shifted(0.999);
    body.reset_mass_center_motion();
    polyhedron::recheck_failed_convex_after_impact(&mut world, &[2]).unwrap();
    assert_eq!(pushes(&world), fixture.linear_pushes);
    assert!(world.failed_convex_events.is_empty());
    assert_eq!(exact_order(&world), initial_order);
    assert!(world.caches.invalid_convex.is_empty());
}

#[test]
fn physics_wake_request_waits_for_the_next_psi() {
    let short = DeltaTime::from_millis(1.).unwrap();
    let mut world = PhysicsWorld::new(WorldConfig {
        initial_average_delta: short,
        ..WorldConfig::default()
    })
    .unwrap();
    let mut body = ball();
    body.frozen = true;
    world.insert(body).unwrap();
    world.advance(short).unwrap();
    let step = world.clock.psi_steps;

    world.ensure_in_simulation(2).unwrap();
    world.ensure_in_simulation(2).unwrap();
    assert_eq!(world.pending_revivals, [2]);
    world.advance(short).unwrap();
    assert_eq!(world.clock.psi_steps, step);
    assert!(world.body(2).unwrap().sleeping);

    world
        .advance(DeltaTime::from_millis(100.).unwrap())
        .unwrap();
    assert!(world.clock.psi_steps > step);
    assert!(!world.body(2).unwrap().sleeping);
}

#[test]
fn moving_a_fixed_mass_center_refreshes_its_query_stamp() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut body = cube(1, 1.);
    body.fixed = true;
    world.insert(body).unwrap();
    world.refresh_proximities(world.psi);
    let revision = world.body(1).unwrap().query_revision;
    assert!(world.body(1).unwrap().query_stamp.is_some());

    world.refresh_proximities(world.psi);
    assert_eq!(world.body(1).unwrap().query_revision, revision);

    world.override_mass_center(1, [0.25, 0., 0.]).unwrap();
    world.refresh_proximities(world.psi);
    assert!(world.body(1).unwrap().query_stamp.is_some());
    assert_eq!(world.body(1).unwrap().query_revision, revision + 1);
}

#[test]
fn reset_simulation_clock_refreshes_fixed_query_stamps_and_remove_cleans_stale_entries() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut fixed = cube(1, 1.);
    fixed.fixed = true;
    world.insert(fixed).unwrap();
    let mut movable = cube(2, 1.);
    movable.body.position[0] = 3.;
    world.insert(movable).unwrap();
    world
        .advance(DeltaTime::from_millis(50.).unwrap())
        .unwrap();
    let rev_before = world.body(1).unwrap().query_revision;
    assert!(world.body(1).unwrap().query_stamp.is_some());

    // Rebasing the clock clears query_stamp on all bodies; fixed bodies must
    // be marked dirty so their stamps are rebuilt on the next proximity refresh.
    world.reset_simulation_clock(DeltaTime::from_millis(16.).unwrap());
    assert!(world.body(1).unwrap().query_stamp.is_none());
    world.refresh_proximities(world.psi);
    assert!(world.body(1).unwrap().query_stamp.is_some());
    assert_eq!(world.body(1).unwrap().query_revision, rev_before + 1);

    // Removing a missing body must return Err without clearing prepared_horizon.
    world.prepared_horizon = Some((1, 2));
    assert!(world.remove(999).is_err());
    assert_eq!(world.prepared_horizon, Some((1, 2)));

    // Removing an existing body must also drop stale failed_convex_events and exhausted_impacts.
    let pair = polyhedron::LedgePair::new(world.body(1).unwrap(), world.body(2).unwrap());
    let key = ContactKey {
        a: 1,
        b: 2,
        feature: 0,
        region: ContactRegion::Face,
    };
    world.failed_convex_events.push(pair);
    world.exhausted_impacts.push(key);
    world.remove(2).unwrap();
    assert!(world.failed_convex_events.is_empty());
    assert!(world.exhausted_impacts.is_empty());
}

#[test]
fn removing_an_overlap_retires_only_its_ledge_queries() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    for (id, x) in [(1, 0.), (2, 2.04), (3, -2.04)] {
        let mut body = cube(id, 1.);
        body.fixed = id != 1;
        body.body.position[0] = x;
        world.insert(body).unwrap();
    }
    world.psi().unwrap();
    world.refresh_proximities(world.psi);
    world.first_event(world.psi);
    let removed = polyhedron::LedgePair::new(world.body(1).unwrap(), world.body(2).unwrap());
    let retained = polyhedron::LedgePair::new(world.body(1).unwrap(), world.body(3).unwrap());
    let feature_serial = |world: &PhysicsWorld, pair| {
        world
            .caches
            .poly_features
            .get(&(pair, 0))
            .map(|entry| entry.serial)
    };
    let old_removed = feature_serial(&world, removed).unwrap();
    let old_retained = feature_serial(&world, retained).unwrap();

    world.bodies.get_mut(&2).unwrap().collision_enabled = false;
    world.broadphase.remove(2);
    world.refresh_proximities(world.psi);
    assert!(!world.caches.poly_queue.contains_key(&removed));
    assert_eq!(feature_serial(&world, removed), None);
    assert_eq!(feature_serial(&world, retained), Some(old_retained));

    world.bodies.get_mut(&2).unwrap().collision_enabled = true;
    world.broadphase.queue_enable(2);
    world.refresh_proximities(world.psi);
    world.first_event(world.psi);
    assert!(feature_serial(&world, removed).unwrap() > old_removed);
    assert_eq!(feature_serial(&world, retained), Some(old_retained));
}

#[test]
fn unshifted_object_cache_copies_signed_core_translation() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut body = cube(1, 1.);
    body.body.position = [-0.; 3];
    body.body.orientation = [0., 1., 0., 0.];
    world.insert(body).unwrap();
    let body = world.bodies.get_mut(&1).unwrap();
    body.cache_revived_object_pose(0.);
    assert_eq!(body.origin().map(f64::to_bits), [(-0_f64).to_bits(); 3]);
    assert_eq!(
        body.query_pose(0., false).0.map(f64::to_bits),
        [(-0_f64).to_bits(); 3],
    );
}

#[test]
fn tied_events_refresh_moving_object_pose_after_the_time_code_changes() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut body = cube(1, 1.);
    body.fixed = false;
    // Original HS12 core used by the offline get_cache_object check.
    let old = [773.8487578232128, -81.03691009609587, -20.516342359364273];
    let new = [774.8487578232128, -81.03691009609587, -20.516342359364273];
    body.body.position = old;
    world.insert(body).unwrap();
    let time = 285.5;
    assert_eq!(world.bodies[&1].object_pose(time).0, old);
    world.bodies.get_mut(&1).unwrap().position = new;
    assert_eq!(world.bodies[&1].object_pose(time).0, old);

    world.begin_pose_time_code();
    assert_eq!(world.bodies[&1].object_pose(time).0, new);
    assert_eq!(world.bodies[&1].query_pose(time, false).0, new);
}

#[test]
fn a_compound_rechecks_a_sleeping_ball_if_its_first_range_expires_during_wake() {
    // The same impulse leaves 0.32 or 0.48 units of travel in this PSI.
    // Only the latter passes the compound's share of the resting range.
    for (remaining, renewed) in [(0.010, false), (0.015, true)] {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        let mut block = cube(1, 1.);
        block.fixed = false;
        block.shape = Shape::Compound(vec![block.shape]);
        let mut sphere = ball();
        sphere.body.position = [0., 1.6, 0.];
        sphere.frozen = true;
        world.insert(block).unwrap();
        world.insert(sphere).unwrap();
        let body = world.bodies.get_mut(&1).unwrap();
        body.sleeping = false;
        body.velocity = [32., 0., 0.];
        world.broadphase.queue_revival(1);
        world.broadphase.prepare(
            &world.bodies,
            &world.movable_ids,
            0.,
            world.psi,
            remaining,
        );
        assert_eq!(world.broadphase.pair_revived_at(1, 2), Some(0.));

        let mut watcher = mindist::Lifecycle::<()>::default();
        let scan = |watcher: &mut mindist::Lifecycle<()>| {
            watcher.compound_scan_range(world.query_context(), &world.bodies[&1], &world.bodies[&2])
        };
        let distance = scan(&mut watcher).unwrap();
        let expected = if renewed { 3.2 } else { 0.8 };
        assert!((distance - expected).abs() < 1e-6);
        assert_eq!(scan(&mut watcher), None);
    }
}

#[test]
fn the_first_pending_revival_owns_a_new_overlap() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    for id in [1, 2] {
        let mut body = cube(id, 1.);
        body.fixed = false;
        body.body.position[0] = f64::from(id) * 2.;
        world.insert(body).unwrap();
        world.broadphase.queue_revival(id);
        world.bodies.get_mut(&id).unwrap().sleeping = false;
    }

    world
        .broadphase
        .prepare(&world.bodies, &world.movable_ids, 0., world.psi, world.psi);
    assert_eq!(world.broadphase.pair_owner(1, 2), Some(1));
    assert!(world.broadphase.neighbors(1).eq([2]));
    assert!(world.broadphase.neighbors(2).eq([1]));

    world.remove(1).unwrap();
    assert!(!world.broadphase.contains(1, 2));
    assert_eq!(world.broadphase.neighbors(1).next(), None);
    assert_eq!(world.broadphase.neighbors(2).next(), None);
}

#[test]
fn a_contact_restored_before_the_psi_keeps_existing_friction_pairs() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    for id in 1..=4 {
        let mut definition = ball();
        definition.id = id;
        definition.body.position[0] = f64::from(id);
        world.insert(definition).unwrap();
    }
    let contact = |world: &PhysicsWorld, a, b| {
        let (a, b) = (&world.bodies[&a], &world.bodies[&b]);
        let mut row = world.contact(a, b, 0, a.position, [-1., 0., 0.], 0.);
        row.friction = Some(friction::Friction::spheres(a, b, 0.));
        row
    };
    let bridge = contact(&world, 2, 3);
    let remaining = [contact(&world, 1, 2), contact(&world, 3, 4)];
    world.contacts = remaining
        .iter()
        .cloned()
        .chain([bridge.clone()])
        .map(|row| (row.key, row))
        .collect();
    world.split_friction_rows(&remaining, true, None);
    world.contacts.remove(&bridge.key);
    world.friction_order = remaining.iter().map(|row| row.key).collect();
    world.friction_order_dirty = true;
    world.friction_easing.insert((1, 2), 4);

    let systems = friction::systems(
        &world.bodies,
        remaining.iter(),
        &world.pending_friction_disconnects,
    );
    assert_eq!([1, 2, 3, 4].map(|id| systems.row_count(id)), [2; 4]);
    world.transfer_friction_rows(std::slice::from_ref(&bridge));
    assert_eq!(world.friction_easing.get(&(1, 2)), Some(&4));
    assert!(world.transferred_friction_rows.is_empty());

    world.split_friction_rows(&remaining, false, None);
    let systems = friction::systems(
        &world.bodies,
        remaining.iter(),
        &world.pending_friction_disconnects,
    );
    assert_eq!([1, 2, 3, 4].map(|id| systems.row_count(id)), [1; 4]);
    world.transfer_friction_rows(std::slice::from_ref(&bridge));
    assert_eq!(world.friction_easing.get(&(1, 2)), Some(&1));
}

#[test]
fn a_new_core_keeps_creation_anchors_until_its_first_psi() {
    let mut world = PhysicsWorld::new(WorldConfig {
        psi_seconds: 0.02,
        gravity: [0., -20., 0.],
        initial_average_delta: DeltaTime::from_millis(1.).unwrap(),
        ..Default::default()
    })
    .unwrap();
    world.clock.time_seconds = 0.01;
    world.next_psi = 0.02;
    world.next_psi_nominal = 0.02;
    world.insert(ball()).unwrap();
    let born = world.body(2).unwrap().integration_state();
    assert!(world.body(2).unwrap().sleeping);
    assert_eq!(born.last_psi_time, 0.);
    assert_eq!(born.inverse_interpolation_duration, 100.);
    world.advance(DeltaTime::from_millis(1.).unwrap()).unwrap();
    let waiting = world.body(2).unwrap().integration_state();
    assert_eq!(waiting.last_psi_time, 0.);
    assert_eq!(waiting.last_psi_position, born.last_psi_position);
    assert_eq!(world.body(2).unwrap().position, born.last_psi_position);
    assert!(world.body(2).unwrap().sleeping);
    world.advance(DeltaTime::from_millis(40.).unwrap()).unwrap();
    let awake = world.body(2).unwrap().integration_state();
    assert_eq!(awake.last_psi_time, 0.02);
    assert_eq!(awake.inverse_interpolation_duration, 50.);
    assert!(awake.velocity[1] < 0.);
    assert!(!world.body(2).unwrap().sleeping);
}
#[test]
fn recycled_body_ids_invalidate_geometry_and_bounds() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(cube(1, 1.)).unwrap();
    world.insert(ball()).unwrap();
    world.wake(2).unwrap();
    assert!(world.detect_contacts(None, None, &[]).is_empty());
    world.remove(1).unwrap();
    world.insert(cube(1, 2.)).unwrap();
    let actual = world.detect_contacts(None, None, &[]);
    let mut fresh = PhysicsWorld::new(WorldConfig::default()).unwrap();
    fresh.insert(cube(1, 2.)).unwrap();
    fresh.insert(ball()).unwrap();
    fresh.wake(2).unwrap();
    let expected = fresh.detect_contacts(None, None, &[]);
    assert!(!actual.is_empty());
    assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
    world.reset(WorldConfig::default()).unwrap();
    assert!(world.bounds_cache.is_empty());
}
#[test]
fn contact_iterations_wake_a_sleeping_chain_in_the_same_pass() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    for id in 1..=3 {
        let mut b = ball();
        b.id = id;
        b.body.position = [f64::from(id - 1), 0., 0.];
        world.insert(b).unwrap();
        world.wake(id).unwrap();
    }
    world.contacts = world
        .detect_contacts(None, None, &[])
        .into_iter()
        .map(|c| (c.key, c))
        .collect();
    world.bodies.get_mut(&1).unwrap().velocity = [10., 0., 0.];
    world.bodies.get_mut(&2).unwrap().sleeping = true;
    world.bodies.get_mut(&3).unwrap().sleeping = true;
    world.solve_contacts(None).unwrap();
    assert!(!world.body(3).unwrap().sleeping);
    assert!(world.body(3).unwrap().velocity[0] > 0.);
}

#[test]
fn a_convex_impact_grows_the_first_exact_contact_of_a_sleeping_stack() {
    // The lower block triggers the impact. The upper block is almost touching
    // the moving hull, so its earlier revival can admit one more friction row.
    let hits_upper = |upper_x: f64, upper_first: bool| {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for (id, position) in [
            (1, [-1.508, 0.1, -0.2]),
            (2, [0., -1., 0.]),
            (3, [upper_x, 1.01, 0.]),
        ] {
            let mut body = cube(id, if id == 1 { 0.5 } else { 1. });
            body.fixed = false;
            body.frozen = id != 1;
            body.body.position = position;
            world.insert(body).unwrap();
        }
        world.wake(1).unwrap();
        let body = world.bodies.get_mut(&1).unwrap();
        body.velocity = [5., 0., 0.];
        body.update_interpolation(0., world.psi, &world.angular_speed_limit, false)
            .unwrap();
        world.refresh_proximities(world.psi);
        world.first_event(world.psi);
        let pair = polyhedron::LedgePair::new(&world.bodies[&1], &world.bodies[&3]);
        assert!(polyhedron::exact_convex_order(&world.caches, pair).is_some());

        // Model the connected component just before the stack wakes.
        world.unit_components = Default::default();
        world.unit_components.set(vec![vec![1], vec![2, 3]]).unwrap();
        world.bodies.get_mut(&2).unwrap().movement.unit_rank = usize::from(!upper_first);
        world.bodies.get_mut(&3).unwrap().movement.unit_rank = usize::from(upper_first);
        let key = ContactKey {
            a: 1,
            b: 2,
            feature: 0,
            region: ContactRegion::Face,
        };
        assert!(world.solve_contacts(Some(key)).unwrap());
        assert!(world.contact_partners(1).contains(&2));
        world.contact_partners(1).contains(&3)
    };
    assert!(hits_upper(0.017, true));
    assert!(!hits_upper(0.017, false));
    assert!(!hits_upper(0.040, true));
}

#[test]
fn first_impact_makes_a_sleeping_core_predict_its_new_trajectory() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut moving = ball();
    moving.id = 1;
    moving.body.position = [-1.005, 0., 0.];
    let mut resting = ball();
    resting.body.position = [0.; 3];
    resting.frozen = true;
    world.insert(moving).unwrap();
    world.insert(resting).unwrap();
    world.wake(1).unwrap();
    world.bodies.get_mut(&1).unwrap().velocity = [5., 0., 0.];

    let key = ContactKey {
        a: 1,
        b: 2,
        feature: 0,
        region: ContactRegion::Face,
    };
    assert!(world.solve_contacts(Some(key)).unwrap());
    let body = world.body(2).unwrap();
    assert!(!body.sleeping);
    assert!(body.velocity[0] > 0.);
    assert!(body.pose_at(world.psi * 0.5).0[0] > body.origin()[0]);
}

#[test]
fn a_delayed_impact_revives_its_core_before_the_next_psi() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut moving = ball();
    moving.id = 1;
    moving.body.position = [-1.005, 0., 0.];
    moving.body.mass = 0.2;
    let mut resting = ball();
    resting.body.position = [0.; 3];
    resting.body.mass = 10.;
    resting.frozen = true;
    world.insert(moving).unwrap();
    world.insert(resting).unwrap();
    world.wake(1).unwrap();
    world.bodies.get_mut(&1).unwrap().velocity = [5., 0., 0.];

    let key = ContactKey {
        a: 1,
        b: 2,
        feature: 0,
        region: ContactRegion::Face,
    };
    assert!(world.solve_contacts(Some(key)).unwrap());
    let body = world.body(2).unwrap();
    assert!(!body.sleeping);
    assert_eq!(body.velocity[0], 0.);
    assert!(body.integration_state().velocity_change[0] > 0.);

    world.psi().unwrap();
    let body = world.body(2).unwrap();
    assert!(body.velocity[0] > 0.);
    assert_eq!(body.integration_state().velocity_change, [0.; 3]);
}

#[test]
fn impact_revives_an_unpushed_neighbor_at_the_same_time() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut moving = ball();
    moving.id = 1;
    moving.body.position = [-1.005, 0., 0.];
    let mut resting = ball();
    resting.body.position = [0.; 3];
    resting.frozen = true;
    let mut neighbor = ball();
    neighbor.id = 3;
    neighbor.body.position = [0., 1.018, 0.];
    neighbor.frozen = true;
    world.insert(moving).unwrap();
    world.insert(resting).unwrap();
    world.insert(neighbor).unwrap();
    let mut contacts = Vec::new();
    let mut caches = std::mem::take(&mut world.caches);
    let mut scan = contacts::ContactScanCtx {
        caches: &mut caches,
        scheduled: None,
        prepared: &[],
        out: &mut contacts,
    };
    world.append_leaf_contacts(
        &mut scan,
        (&world.bodies[&2], &world.bodies[&2].shape),
        (&world.bodies[&3], &world.bodies[&3].shape),
        0,
    );
    world.caches = caches;
    assert_eq!(contacts.len(), 1);
    world
        .contacts
        .extend(contacts.into_iter().map(|c| (c.key, c)));
    world.wake(1).unwrap();
    world.bodies.get_mut(&1).unwrap().velocity = [5., 0., 0.];
    world.clock.time_seconds = world.psi * 0.25;

    let key = ContactKey {
        a: 1,
        b: 2,
        feature: 0,
        region: ContactRegion::Face,
    };
    assert!(world.solve_contacts(Some(key)).unwrap());
    let body = world.body(3).unwrap();
    let state = body.integration_state();
    assert!(!body.sleeping);
    assert_eq!(state.last_psi_time, world.clock.time_seconds);
    assert_eq!(state.last_psi_position, [0., 1.018, 0.]);
    assert_eq!(state.velocity, [0.; 3]);
    assert_eq!(state.velocity_change, [0.; 3]);
}

#[test]
fn waking_an_assembly_grows_only_the_first_nearby_exact_contact() {
    fn strike(link: bool, offset: f64, reverse: bool) -> ([f32; 3], bool) {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for (id, center) in [(1, [0., -1., 0.]), (3, [offset, 1., 0.])] {
            let mut block = cube(id, 1.);
            block.fixed = false;
            block.frozen = true;
            block.body.position = center;
            world.insert(block).unwrap();
        }
        let mut sphere = ball();
        sphere.body.position = [-1.505, -0.02, 0.1];
        world.insert(sphere).unwrap();
        if link {
            let mut joint = BallJoint {
                a: 3,
                b: 1,
                anchor_a: [-offset, -1., 0.],
                anchor_b: [0., 1., 0.],
            };
            if reverse {
                std::mem::swap(&mut joint.a, &mut joint.b);
                std::mem::swap(&mut joint.anchor_a, &mut joint.anchor_b);
            }
            world.add_joint(joint).unwrap();
        }
        world.wake(2).unwrap();
        let body = world.bodies.get_mut(&2).unwrap();
        body.velocity = [10., 0., 0.];
        body.update_interpolation(0., world.psi, &world.angular_speed_limit, false)
            .unwrap();
        world.refresh_proximities(world.psi);
        assert!(world.body(1).unwrap().sleeping && world.body(3).unwrap().sleeping);
        let key = world
            .detect_contacts(None, None, &[])
            .into_iter()
            .find(|c| (c.key.a, c.key.b) == (1, 2))
            .unwrap()
            .key;
        assert!(world.solve_contacts(Some(key)).unwrap());
        let touched = world
            .contacts
            .values()
            .any(|c| (c.key.a, c.key.b) == (2, 3));
        (world.body(3).unwrap().velocity, touched)
    }
    let (velocity, touched) = strike(true, 0.019, false);
    assert!(touched && velocity[0] > 0.);
    assert_eq!(strike(true, 0.019, true), ([0.; 3], false));
    assert_eq!(strike(false, 0.019, false), ([0.; 3], false));
    assert_eq!(strike(true, 0.06, false), ([0.; 3], false));
}

#[test]
fn sphere_keeps_exact_hull_until_the_next_psi_after_slowing_down() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut block = cube(1, 1.);
    block.fixed = false;
    block.frozen = true;
    let mut sphere = ball();
    sphere.body.position = [-1.55, 0.1, -0.2];
    world.insert(block).unwrap();
    world.insert(sphere).unwrap();
    world.wake(2).unwrap();

    // Start within one step of the face, then slow down due to a different
    // impact. The smaller speed bound no longer covers the original gap.
    let psi = world.psi;
    let mut refresh = |time: f64, last_psi: f64, speed: f32| {
        world.clock.time_seconds = time;
        world.clock.last_psi_seconds = last_psi;
        world.next_psi_nominal = last_psi + psi;
        let body = world.bodies.get_mut(&2).unwrap();
        body.velocity = [speed, 0., 0.];
        let remaining = last_psi + psi - time;
        body.update_interpolation(time, remaining, &world.angular_speed_limit, false)
            .unwrap();
        world.refresh_proximities(remaining);
        world.sphere_hull_is_exact(2, 1)
    };
    assert!(refresh(0., 0., 10.));
    assert!(refresh(0.1 * psi, 0., 0.1));
    assert!(!refresh(psi, psi, 0.2));
}

#[test]
fn sleeping_hull_waits_for_its_terminal_query_even_with_exact_triangles() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut block = cube(1, 1.);
    block.fixed = false;
    block.frozen = true;
    let mut sphere = ball();
    sphere.body.position = [-1.55, 0.1, -0.2];
    world.insert(block).unwrap();
    world.insert(sphere).unwrap();
    world.wake(2).unwrap();
    let body = world.bodies.get_mut(&2).unwrap();
    body.velocity = [10., 0., 0.];
    body.update_interpolation(0., world.psi, &world.angular_speed_limit, false)
        .unwrap();
    world.refresh_proximities(world.psi);
    assert!(world.body(1).unwrap().sleeping);
    assert!(world.sphere_hull_is_exact(2, 1));
    // Preserve provisional triangle data while retiring the single
    // terminal ledge. Only a new exact terminal query can restore the event.
    let query = world.sphere_queries.get_mut(&(2, 1)).unwrap();
    let exact = std::mem::take(query);
    assert!(!exact.exact.is_empty());
    query.exact = exact.exact.clone();
    query.tracked = exact.tracked.clone();
    assert!(world.first_event(world.psi).is_none());
    *world.sphere_queries.get_mut(&(2, 1)).unwrap() = exact;
    let event = world.first_event(world.psi).unwrap();
    assert!(event.collision);
    assert!((event.elapsed - 0.004).abs() < 1e-7);
}

#[test]
fn mid_psi_sphere_insertion_queues_the_first_overlap_without_a_retry() {
    for (position, kind) in [
        ([1.35, 0.1, -0.2], 2),
        ([1.25, 1.25, -0.2], 1),
        ([1.2, 1.2, 1.2], 0),
    ] {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        let mut hull = cube(1, 1.);
        hull.fixed = false;
        world.insert(hull).unwrap();
        world.wake(1).unwrap();
        world.bodies.get_mut(&1).unwrap().velocity = [1., 0., 0.];
        world.advance(DeltaTime::from_millis(10.).unwrap()).unwrap();
        assert!(world.clock.time_seconds > world.clock.last_psi_seconds);
        let mut sphere = ball();
        sphere.body.position = position;
        sphere.frozen = true;
        world.insert(sphere).unwrap();
        world.refresh_proximities(world.psi);
        assert_eq!(world.tracked_sphere_hull(2, 1).unwrap().0.kind, kind);
        let saved = world.checkpoint().unwrap();
        for _ in 0..2 {
            let hit = world.first_event(world.psi * 0.25).expect("first overlap");
            assert!(hit.collision);
            assert_eq!(hit.elapsed, 0.);
            polyhedron::consume(&mut world, hit, true);
            world.refresh_proximities(world.psi);
            let retry = world.first_event(world.psi * 0.25).expect("rejected overlap");
            assert!(retry.elapsed > 0.);
            world.restore_checkpoint(&saved).unwrap();
        }
    }
}

#[test]
fn equal_time_compound_sectors_each_recheck_once() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut block = cube(1, 1.);
    block.fixed = false;
    block.frozen = true;
    // Independently built ledges have separate queries even when their
    // sector planes coincide.
    block.shape = Shape::Compound(vec![block.shape, cube(1, 1.).shape]);
    let mut sphere = ball();
    sphere.body.position = [-1.55, 1.04, -0.2];
    world.insert(block).unwrap();
    world.insert(sphere).unwrap();
    world.wake(2).unwrap();
    let body = world.bodies.get_mut(&2).unwrap();
    body.velocity = [5., -10., 0.];
    body.update_interpolation(0., world.psi, &world.angular_speed_limit, false)
        .unwrap();
    world.refresh_proximities(world.psi);

    let first = world.first_event(world.psi).unwrap();
    assert!(!first.collision);
    let now = f64::from(first.queued);
    assert!((now - 0.0041).abs() < 1e-7);
    world.clock.time_seconds = now;
    world
        .bodies
        .get_mut(&2)
        .unwrap()
        .sample_motion(now, false)
        .unwrap();
    polyhedron::consume(&mut world, first, false);
    let remaining = world.psi - now;
    world.refresh_proximities(remaining);

    let second = world.first_event(remaining).unwrap();
    assert!(!second.collision);
    assert_ne!(second.key.feature, first.key.feature);
    assert_eq!(second.queued, first.queued);
    assert_eq!(second.elapsed, 0.);
    polyhedron::consume(&mut world, second, false);
    world.refresh_proximities(remaining);

    let hit = world.first_event(remaining).unwrap();
    assert!(hit.collision);
    assert!((hit.queued - 0.008).abs() < 1e-7);
}

#[test]
fn sleeping_hull_rechecks_edge_sector_before_face_impact() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut block = cube(1, 1.);
    block.fixed = false;
    block.frozen = true;
    let mut sphere = ball();
    sphere.body.position = [-1.55, 1.04, -0.2];
    world.insert(block).unwrap();
    world.insert(sphere).unwrap();
    world.wake(2).unwrap();
    let body = world.bodies.get_mut(&2).unwrap();
    body.velocity = [5., -10., 0.];
    body.update_interpolation(0., world.psi, &world.angular_speed_limit, false)
        .unwrap();
    world.refresh_proximities(world.psi);
    assert!(world.body(1).unwrap().sleeping);
    assert_eq!(world.tracked_sphere_hull(2, 1).unwrap().0.kind, 1);
    let event = world.first_event(world.psi).unwrap();
    // The sector threshold is -0.001. Face impact follows at 0.008 s.
    assert!(!event.collision);
    assert!(event.poly_query.is_some());
    assert!((event.elapsed - 0.0041).abs() < 1e-7);
    assert!(world.body(1).unwrap().sleeping);
}

#[test]
fn awake_convex_pair_waits_for_impact_before_starting_separated_friction() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut block = cube(1, 1.);
    block.fixed = false;
    let mut sphere = ball();
    sphere.body.position = [-1.508, 0.1, -0.2];
    world.insert(block).unwrap();
    world.insert(sphere).unwrap();
    world.wake(1).unwrap();
    world.wake(2).unwrap();
    world.bodies.get_mut(&2).unwrap().velocity = [0.32, 0., 0.];
    world.refresh_proximities(world.psi);
    let candidates = world.detect_contacts(None, None, &[]);
    assert_eq!(candidates.len(), 1);
    let candidate = &candidates[0];
    assert!(candidate.penetration < 0.);
    world.solve_contacts(None).unwrap();
    assert_eq!(world.contacts.len(), 0);
    assert_eq!(world.body(2).unwrap().velocity[0], 0.32);
    assert!(world.solve_contacts(Some(candidate.key)).unwrap());
    assert!(world.body(1).unwrap().velocity[0] > 0.);
}

#[test]
fn moving_mesh_predicts_contact_with_a_sleeping_sphere() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut moving = cube(1, 1.);
    moving.fixed = false;
    moving.body.position = [-1.55, 0., 0.];
    let mut resting = ball();
    resting.frozen = true;
    resting.body.position = [0.; 3];
    world.insert(moving).unwrap();
    world.insert(resting).unwrap();
    world.wake(1).unwrap();

    let body = world.bodies.get_mut(&1).unwrap();
    body.velocity = [10., 0., 0.];
    body.update_interpolation(0., world.psi, &world.angular_speed_limit, false)
        .unwrap();
    world.refresh_proximities(world.psi);

    assert!(world.body(2).unwrap().sleeping);
    let event = world.first_event(world.psi).unwrap();
    assert!(event.collision);
    assert_eq!((event.key.a, event.key.b), (1, 2));
    assert!((event.elapsed - 0.004).abs() < 1e-7);
}

#[test]
fn saturated_static_triangle_retires_without_dropping_its_sibling() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut floor = cube(1, 1.);
    floor.shape = Shape::TriangleMesh(Arc::new(
        CollisionMesh::new(
            &[[-8., 0., -8.], [0., 0., 8.], [8., 0., -8.]],
            &[[0, 1, 2], [0, 1, 2]],
        )
        .unwrap(),
    ));
    let mut sphere = ball();
    sphere.body.position = [0., 0.51, 0.];
    world.insert(floor).unwrap();
    world.insert(sphere).unwrap();
    world.wake(2).unwrap();
    let body = world.bodies.get_mut(&2).unwrap();
    body.velocity = [0., -2., 0.];
    body.update_interpolation(0., world.psi, &world.angular_speed_limit, false)
        .unwrap();
    world.refresh_proximities(world.psi);
    let trigger = ContactKey {
        a: 1,
        b: 2,
        feature: 0,
        region: ContactRegion::Face,
    };
    assert!(world.sphere_query_is_exact(2, 1, 0));
    assert!(world.sphere_query_is_exact(2, 1, 1));
    let saved = world.checkpoint().unwrap();
    world.exhausted_impacts.push(trigger);
    world.discard_saturated_triangle(trigger);
    assert!(world.exhausted_impacts.is_empty());
    assert!(world.tracked_proximity(2, 1, 0).is_none());
    assert!(!world.sphere_query_is_exact(2, 1, 0));
    assert!(world.sphere_query_is_exact(2, 1, 1));
    world.restore_checkpoint(&saved).unwrap();
    assert!(world.sphere_query_is_exact(2, 1, 0));
    assert!(world.tracked_proximity(2, 1, 0).is_some());
}

#[test]
fn static_mesh_refresh_only_visits_persistent_contacts() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut floor = cube(1, 1.);
    floor.shape = Shape::TriangleMesh(Arc::new(
        CollisionMesh::new(
            &[[-8., 0., -8.], [0., 0., 8.], [8., 0., -8.]],
            &[[0, 1, 2], [0, 1, 2]],
        )
        .unwrap(),
    ));
    let mut sphere = ball();
    sphere.body.position = [0., 0.49, 0.];
    world.insert(floor.clone()).unwrap();
    world.insert(sphere).unwrap();
    world.wake(2).unwrap();
    let trigger = ContactKey {
        a: 1,
        b: 2,
        feature: 1,
        region: ContactRegion::Face,
    };
    assert!(world.detect_contacts(None, None, &[]).is_empty());
    let mut impact = world.detect_contacts(Some(trigger), None, &[]);
    assert_eq!(impact.len(), 2);
    let retained = impact.pop().unwrap();
    assert_eq!(retained.key, trigger);
    world.contacts.insert(trigger, retained);
    let refresh = world.detect_contacts(None, None, &[]);
    assert_eq!(refresh.len(), 1);
    assert_eq!(refresh[0].key, trigger);

    // More fixed meshes than contact pairs selects the sparse refresh.
    // A second overlapping mesh cannot add a row, but a fixed sphere can.
    floor.id = 3;
    world.insert(floor).unwrap();
    let mut obstacle = ball();
    obstacle.id = 4;
    obstacle.fixed = true;
    obstacle.body.position = [0., 1.3, 0.];
    world.insert(obstacle).unwrap();
    let refresh = world.detect_contacts(None, None, &[]);
    assert_eq!(refresh.len(), 2);
    assert_eq!(refresh[0].key, trigger);
    assert_eq!((refresh[1].key.a, refresh[1].key.b), (2, 4));
}

#[test]
fn two_spheres_can_hit_a_face_at_the_same_queue_time() {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0.; 3],
        initial_average_delta: DeltaTime::from_millis(8.).unwrap(),
        ..Default::default()
    })
    .unwrap();
    let mut floor = cube(1, 1.);
    floor.shape = Shape::TriangleMesh(Arc::new(
        CollisionMesh::new(&[[-8., 0., -8.], [0., 0., 8.], [8., 0., -8.]], &[[0, 1, 2]]).unwrap(),
    ));
    world.insert(floor).unwrap();
    for (id, x) in [(2, -2.), (3, 2.)] {
        let mut falling = ball();
        falling.id = id;
        falling.body.position = [x, 0.55, 0.];
        falling.body.velocity = [0., -10., 0.];
        world.insert(falling).unwrap();
    }

    world.advance(DeltaTime::from_millis(8.).unwrap()).unwrap();
    let hits = world.collisions();
    assert_eq!(hits.len(), 2, "{hits:?}");
    assert_ne!(hits[0].b, hits[1].b);
    assert_eq!(hits[0].time_seconds, hits[1].time_seconds);
}

#[test]
fn shifted_body_origin_uses_the_native_transform_stores() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(cube(1, 2.)).unwrap();
    let body = world.bodies.get_mut(&1).unwrap();
    body.position = [
        0xc083_0461_460d_7f94,
        0xc04e_cd62_30a1_cfc0,
        0xc082_ab42_e4a3_ada3,
    ]
    .map(f64::from_bits);
    body.center_offset =
        [0xc0d0_2282, 0x415c_b6ff, 0x3e45_1c6a].map(|bits| f64::from(f32::from_bits(bits)));
    let matrix = [
        [
            0x3fd8_aba2_1264_29ac,
            0xbfdc_e475_a811_98e4,
            0x3fe9_c06e_806a_d1c6,
        ],
        [
            0xbfe9_c056_90c3_8e04,
            0x3fd0_c883_ff8f_15f0,
            0x3fe1_0ae7_63cc_48c8,
        ],
        [
            0xbfdc_e4ca_fd9f_6a78,
            0xbfeb_4ae9_a528_f10a,
            0xbfd0_c7f1_1509_bbcc,
        ],
    ]
    .map(|row| row.map(f64::from_bits));
    assert_eq!(
        body.origin_with_matrix(|| matrix).map(f64::to_bits),
        [
            0xc082_bfbd_c578_7d37,
            0xc051_a3c1_b718_7aa7,
            0xc082_6439_c3e7_8bd1
        ],
    );
}

#[test]
fn shifted_mass_centers_invalidate_cached_bounds() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(cube(1, 2.)).unwrap();
    world.insert(ball()).unwrap();
    world.wake(2).unwrap();
    let before = world.detect_contacts(None, None, &[]);
    world.set_mass_center(1, [0.5, 0.3, -0.2]).unwrap();
    let after = world.detect_contacts(None, None, &[]);
    assert_eq!(format!("{before:?}"), format!("{after:?}"));
    let fixed = world.body(1).unwrap();
    let cached = fixed.fixed_contact_bounds.unwrap();
    let current = fixed.bounds();
    assert_eq!(cached.min.map(f64::to_bits), current.min.map(f64::to_bits));
    assert_eq!(cached.max.map(f64::to_bits), current.max.map(f64::to_bits));
}

#[test]
fn transfer_friction_rows_handles_same_step_new_contact_merged_between_movables() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    // Fixed floor 1, movable sphere 3 resting on floor 1, movable sphere 2 touching both floor 1 and sphere 3.
    let mut floor = ball();
    floor.id = 1;
    floor.shape = Shape::Sphere(5.0);
    floor.body.position = [0.0, 0.0, 0.0];
    floor.fixed = true;
    world.insert(floor).unwrap();
    let mut s2 = ball();
    s2.id = 2;
    s2.body.position = [0.0, 5.49, 0.0];
    s2.frozen = false;
    world.insert(s2).unwrap();
    let mut s3 = ball();
    s3.id = 3;
    s3.body.position = [0.99, 5.49, 0.0];
    s3.frozen = false;
    world.insert(s3).unwrap();

    let make_contact = |a: u32, b: u32, first: u32, second: u32| Contact {
        key: ContactKey {
            a,
            b,
            feature: 0,
            region: ContactRegion::Face,
        },
        point: [0.0, 5.0, 0.0],
        normal: [0.0, 1.0, 0.0],
        penetration: 0.01,
        normal_impulse: 0.0,
        friction_impulse: [0.0; 3],
        first_seen: 0.0,
        last_seen: 0.0,
        target_velocity: 0.0,
        friction: Some(friction::Friction::spheres(
            &world.bodies[&first],
            &world.bodies[&second],
            0.0,
        )),
        exact_convex_order: None,
    };

    // Establish initial contact between floor 1 and sphere 3 only.
    let c13 = make_contact(1, 3, 3, 1);
    world.contacts.insert(c13.key, c13.clone());
    world.friction_order.push(c13.key);

    // Same step introduces BOTH (1, 2) and (2, 3) (first=3, second=2) so (1, 2) is retired
    // during the merge while not yet present in `previous`.
    let c12 = make_contact(1, 2, 2, 1);
    let c23 = make_contact(2, 3, 3, 2);
    let contacts = [c13, c12, c23];
    let newly_added = world.transfer_friction_rows(&contacts);
    assert_eq!(newly_added.len(), 2);
    assert!(world.friction_energy.contains_key(&(1, 2)));
}

#[test]
fn sphere_face_root_is_isolated_across_checkpoint_branches() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(cube(1, 2.0)).unwrap();
    world.insert(ball()).unwrap();
    let cp = world.checkpoint().unwrap();

    // Branch A populates a cached root without mutating the checkpoint.
    let branch_a = world.sphere_face_root(2, 1, || Some(1.25));
    assert_eq!(branch_a, Some(1.25));

    // Restoring the checkpoint must not leak Branch A's cached root into Branch B.
    world.restore_checkpoint(&cp).unwrap();
    let branch_b = world.sphere_face_root(2, 1, || Some(2.75));
    assert_eq!(branch_b, Some(2.75));

    // Cloning a fresh world from the checkpoint must also see an empty cache.
    let cloned = cp.clone_world().unwrap();
    assert_eq!(cloned.sphere_face_root(2, 1, || Some(3.5)), Some(3.5));
}

#[test]
fn bounds_cache_does_not_serve_stale_aabb_after_body_replacement_and_restore() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(cube(1, 2.0)).unwrap();
    let mut small = ball();
    small.id = 2;
    small.shape = Shape::Sphere(0.5);
    small.body.position = [0.0, 3.0, 0.0];
    small.frozen = false;
    world.insert(small).unwrap();
    let cp = world.checkpoint().unwrap();

    // Replace body 2 with a much larger sphere at the exact same pose and populate bounds_cache.
    world.remove(2).unwrap();
    let mut large = ball();
    large.id = 2;
    large.shape = Shape::Sphere(5.0);
    large.body.position = [0.0, 3.0, 0.0];
    large.frozen = false;
    world.insert(large).unwrap();
    world.wake(2).unwrap();
    let _ = world.detect_contacts(None, None, &[]);
    assert!(world.bounds_cache.contains_key(&2));

    // Restoring the checkpoint brings back the r=0.5 sphere; bounds_pose must distinguish its creation_epoch.
    world.restore_checkpoint(&cp).unwrap();
    let restored = world.body(2).unwrap();
    let cached = world.bounds_cache.get(&2);
    assert!(
        cached.is_none_or(|(pose, _)| *pose != bounds_pose(restored)),
        "restored smaller sphere must not hit stale larger-sphere bounds_cache entry"
    );
}

#[test]
fn wake_on_fixed_body_does_not_revive_sleeping_bodies_resting_on_it() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(cube(1, 5.0)).unwrap();
    let mut sleeper = ball();
    sleeper.id = 2;
    sleeper.body.position = [0.0, 5.49, 0.0];
    sleeper.frozen = true;
    world.insert(sleeper).unwrap();

    // Link sleeping body 2 to fixed body 1 via a contact.
    world.contacts.insert(
        ContactKey {
            a: 1,
            b: 2,
            feature: 0,
            region: ContactRegion::Face,
        },
        Contact {
            key: ContactKey {
                a: 1,
                b: 2,
                feature: 0,
                region: ContactRegion::Face,
            },
            point: [0.0, 5.0, 0.0],
            normal: [0.0, 1.0, 0.0],
            penetration: 0.01,
            normal_impulse: 0.0,
            friction_impulse: [0.0; 3],
            first_seen: 0.0,
            last_seen: 0.0,
            target_velocity: 0.0,
            friction: None,
            exact_convex_order: None,
        },
    );
    assert!(world.body(2).unwrap().sleeping);
    world.wake(1).unwrap();
    assert!(
        world.body(2).unwrap().sleeping,
        "waking a fixed floor must not wake sleeping bodies resting on it"
    );
}

#[test]
fn reset_simulation_clock_mid_run_rebases_timestamps_and_clears_caches() {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0., -20., 0.],
        initial_average_delta: DeltaTime::from_hz(264.).unwrap(),
        ..Default::default()
    })
    .unwrap();
    let mut b = ball();
    b.id = 1;
    b.body.position = [0.0, 10.0, 0.0];
    b.frozen = false;
    world.insert(b).unwrap();

    let dt = DeltaTime::from_millis(8.0).unwrap();
    for _ in 0..10 {
        world.advance(dt).unwrap();
    }
    let y_before_reset = world.body(1).unwrap().position[1];
    let vy_before_reset = world.body(1).unwrap().velocity[1];
    assert!(world.progress().time_seconds > 0.05);
    assert!(vy_before_reset < 0.0);

    world.sphere_face_root(1, 99, || Some(0.5));
    world.reset_simulation_clock(dt);
    assert!(world.convex_face_roots.lock().unwrap().is_empty());

    // Advancing a small step right after clock reset must continue falling (no negative-dt upward jump).
    world.advance(DeltaTime::from_millis(2.0).unwrap()).unwrap();
    let y_after = world.body(1).unwrap().position[1];
    assert!(
        y_after <= y_before_reset,
        "body jumped backwards after clock reset: {y_before_reset} -> {y_after}"
    );
}

#[test]
fn remove_and_re_enable_proxy_in_same_prepare_retires_old_mindist_caches() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(cube(1, 2.0)).unwrap();
    let mut b = ball();
    b.id = 2;
    b.body.position = [0.0, 2.6, 0.0];
    b.frozen = false;
    world.insert(b).unwrap();
    world.advance(DeltaTime::from_millis(8.0).unwrap()).unwrap();
    assert!(world.broadphase.contains(1, 2));
    assert!(world.sphere_queries.contains_key(&(2, 1)));

    // Simulate collision disable + re-enable before the next prepare pass:
    // broadphase rebuilds proxy 2 with a fresh clock (`resets.len() == 0`) and
    // immediately re-adds (1, 2) to `pairs`.
    world.broadphase.remove(2);
    world.broadphase.queue_enable(2);
    world.refresh_proximities(0.0);
    assert!(world.broadphase.contains(1, 2));
    // Advancing further must not panic even if the old proxy had accumulated hull resets.
    world.advance(DeltaTime::from_millis(8.0).unwrap()).unwrap();
}

#[test]
fn checkpoint_restores_mobility_when_an_id_is_reused() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(ball()).unwrap();
    let movable = world.checkpoint().unwrap();
    world.remove(2).unwrap();
    world.insert(cube(2, 1.)).unwrap();
    let fixed = world.checkpoint().unwrap();
    world.restore_checkpoint(&movable).unwrap();
    assert_eq!(world.movable_bodies().next().unwrap().id, 2);
    world.restore_checkpoint(&fixed).unwrap();
    assert!(world.movable_bodies().next().is_none());
}

#[test]
fn fixed_hull_waits_for_its_terminal_query_even_with_exact_triangles() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let block = cube(1, 1.);
    assert!(block.fixed);
    let mut sphere = ball();
    sphere.body.position = [-1.55, 0.1, -0.2];
    world.insert(block).unwrap();
    world.insert(sphere).unwrap();
    world.wake(2).unwrap();
    let body = world.bodies.get_mut(&2).unwrap();
    body.velocity = [10., 0., 0.];
    body.update_interpolation(0., world.psi, &world.angular_speed_limit, false)
        .unwrap();
    world.refresh_proximities(world.psi);
    assert!(world.sphere_hull_is_exact(2, 1));
    // Preserve provisional triangle data while retiring the single
    // terminal ledge. Only a new exact terminal query can restore the event.
    let query = world.sphere_queries.get_mut(&(2, 1)).unwrap();
    let exact = std::mem::take(query);
    assert!(!exact.exact.is_empty());
    query.exact = exact.exact.clone();
    query.tracked = exact.tracked.clone();
    assert!(world.first_event(world.psi).is_none());
    *world.sphere_queries.get_mut(&(2, 1)).unwrap() = exact;
    let event = world.first_event(world.psi).unwrap();
    assert!(event.collision);
    assert!(event.poly_query.is_some());
    assert!((event.elapsed - 0.004).abs() < 1e-7);
}

#[test]
fn fixed_hull_face_event_walks_seam_without_neighbor_sector_interrupt() {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0., 0., 0.],
        ..Default::default()
    })
    .unwrap();
    let mut block = cube(1, 1.);
    block.material = Material {
        friction: 0.0,
        elasticity: 0.4,
    };
    let mut sphere = ball();
    sphere.material = Material {
        friction: 0.0,
        elasticity: 0.4,
    };
    // Start inside one triangle of the -x face (y=+0.1, z=0) and cross the
    // face diagonal onto the adjacent coplanar triangle (y=-0.1, z=0) before
    // reaching the collision shell at x=-1.51 (dt=0.004s).
    sphere.body.position = [-1.55, 0.1, 0.0];
    world.insert(block).unwrap();
    world.insert(sphere).unwrap();
    world.wake(2).unwrap();
    let body = world.bodies.get_mut(&2).unwrap();
    body.velocity = [10., -50., 0.];
    body.update_interpolation(0., world.psi, &world.angular_speed_limit, false)
        .unwrap();
    world.refresh_proximities(world.psi);

    let (start_handle, _) = world.tracked_sphere_hull(2, 1).unwrap();
    assert_eq!(start_handle.kind, 2);
    let start_tri = (start_handle.edge / 3) as u64;

    // A single-ledge convex mindist must schedule the face collision directly
    // rather than an unrelated per-triangle sector event on the neighboring face.
    let event = world.first_event(world.psi).unwrap();
    assert!(event.collision, "unexpected non-collision sector interrupt");
    assert!(event.poly_query.is_some());
    assert_eq!(event.key.feature, start_tri);
    assert!((event.elapsed - 0.004).abs() < 1e-6);

    let mut impacts = Vec::new();
    while world.progress().time_seconds < 0.005 {
        world
            .advance(DeltaTime::from_millis(8.0).unwrap())
            .unwrap();
        impacts.extend(world.collisions.iter().cloned());
    }
    assert_eq!(impacts.len(), 1, "expected a single walked face impact");
    assert!((impacts[0].normal[0].abs() - 1.0).abs() < 1e-5);
    assert!(world.body(2).unwrap().velocity[0] < 0.0);

    let face_contacts: Vec<_> = world
        .contacts
        .values()
        .filter(|c| c.key.a == 1 && c.key.b == 2)
        .collect();
    assert_eq!(face_contacts.len(), 1);
    assert_eq!(face_contacts[0].key.region, ContactRegion::Face);
    assert_ne!(face_contacts[0].key.feature, start_tri);
}

#[test]
fn a_resting_link_can_advance_a_neighbor_in_the_revival_queue() {
    for (x, owner) in [(-1.45, 1), (-1.90, 3)] {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        let mut box_a = cube(1, 1.);
        box_a.fixed = false;
        let mut box_b = cube(3, 1.);
        box_b.fixed = false;
        box_b.body.position = [2.1, 0., 0.];
        let mut sphere = ball();
        sphere.body.position = [x, 0.2, 0.1];
        for definition in [box_a, box_b, sphere] {
            world.insert(definition).unwrap();
        }
        // The sphere wakes first. Only when it touches the first box
        // does that box wake ahead of the second box.
        world.pending_revivals = vec![1, 3, 2];
        world.psi().unwrap();
        assert_eq!(world.broadphase.pair_owner(1, 3), Some(owner));
    }
}

#[test]
fn three_waking_spheres_use_the_first_cores_two_contacts() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    for (id, position) in [(1, [0., 0., 0.]), (2, [0.7, 0., 0.]), (3, [0.3, 0., 0.6])] {
        let mut body = ball();
        body.id = id;
        body.body.position = position;
        body.frozen = true;
        world.insert(body).unwrap();
    }
    world.pending_revivals = vec![3, 2, 1];
    world.psi().unwrap();
    assert_eq!(world.friction_pairs, [(1, 3), (1, 2)]);
    assert!(!world.contact_partners(2).contains(&3));
    world.psi().unwrap();
    assert!(!world.contact_partners(2).contains(&3));
}

#[test]
fn sphere_is_the_impulse_origin_when_a_movable_hull_overlaps_it() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut hull = cube(1, 2.);
    hull.fixed = false;
    let mut sphere = ball();
    sphere.body.position = [0.373, -0.261, 0.812];
    world.insert(sphere).unwrap();
    world.insert(hull).unwrap();
    world.wake(1).unwrap();
    world.wake(2).unwrap();
    let psi = world.psi;
    world
        .broadphase
        .prepare(&world.bodies, &world.movable_ids, 0., psi, psi);
    let pair = polyhedron::LedgePair::sphere_convex(&world.bodies[&2], &world.bodies[&1]);
    polyhedron::queue_movable_rescue(&mut world, pair).unwrap();
    let motion = &world.bodies[&2].motion;
    assert_ne!(motion.impact_velocity_change, [0.; 3]);
    assert_eq!(motion.impact_angular_change, [psi as f32, 0., 0.]);
}

#[test]
fn waking_contacts_preserve_the_first_neighbors_unit() {
    // A single box wakes next to two spheres on opposite sides.
    for [first, second] in [[2, 3], [3, 2]] {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        let mut hull = cube(1, 1.);
        hull.fixed = false;
        world.insert(hull).unwrap();
        for (id, height) in [(2, 1.45), (3, -1.45)] {
            let mut sphere = ball();
            sphere.id = id;
            sphere.body.position = [0.2, height, 0.1];
            world.insert(sphere).unwrap();
        }
        // The revival queue drains from its tail.
        world.pending_revivals = vec![1, second, first];
        world.psi().unwrap();
        let serial = world.bodies[&first].movement.serial;
        for (rank, id) in [first, 1, second].into_iter().enumerate() {
            let movement = &world.bodies[&id].movement;
            assert_eq!(movement.serial, serial);
            assert_eq!(movement.unit_rank, rank);
        }
        assert_eq!(world.friction_pairs.len(), 2);
    }
}

#[test]
fn newly_awakened_intrusion_waits_until_the_next_movement_check() {
    for reverse in [false, true] {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        let mut hull = cube(1, 1.);
        hull.fixed = false;
        let mut sphere = ball();
        sphere.body.position = [0.18, 0.24, 0.32];
        let mut bodies = [hull, sphere];
        if reverse {
            bodies.reverse();
        }
        for definition in bodies {
            world.insert(definition).unwrap();
        }

        world.psi().unwrap();
        assert_eq!(world.caches.invalid_convex.len(), 1);
        for id in [1, 2] {
            assert_eq!(world.bodies[&id].velocity[0], 0.);
            assert_eq!(world.bodies[&id].motion.impact_velocity_change, [0.; 3]);
        }

        world.clock.time_seconds += world.psi;
        world.psi().unwrap();
        for id in [1, 2] {
            let body = &world.bodies[&id];
            assert!(body.velocity[0] != 0. || body.motion.impact_velocity_change[0] != 0.);
        }
    }
}

#[test]
fn simultaneous_revival_counts_an_overlapping_sphere_and_hull_once() {
    for (distance, count) in [(1.45, 1), (1.9, 2)] {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        let mut hull = cube(1, 1.);
        hull.fixed = false;
        let mut sphere = ball();
        sphere.body.position = [0.2, distance, 0.1];
        world.insert(hull).unwrap();
        world.insert(sphere).unwrap();
        world.checks = 12;
        world.psi().unwrap();
        assert_eq!(world.checks, 12 - count);
        assert_eq!(world.friction_pairs.len(), usize::from(2 - count));
    }
}

#[test]
fn a_fixed_hull_rechecks_the_face_predicted_by_the_static_sweep() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    world.insert(cube(1, 1.)).unwrap();
    let mut sphere = ball();
    sphere.body.position = [-1.51, 0.25, -0.1];
    world.insert(sphere).unwrap();
    world.sphere_queries.entry_or_default((2, 1));
    let hull = &world.bodies[&1];
    let Shape::Convex(mesh) = &hull.shape else {
        unreachable!()
    };
    let (face, _) = world
        .sphere_hull_feature(&world.bodies[&2], hull, mesh)
        .unwrap();
    assert_eq!(face.kind, 2);
    let expected = (face.edge / 3) as u64;
    // The sphere crossed the diagonal of the same side of the cube after
    // the plane event was scheduled. Only the static sweep tracked it.
    let previous = mesh
        .triangles()
        .iter()
        .find(|t| u64::from(t.feature) != expected && t.vertices.iter().all(|v| v[0] == -1.))
        .unwrap()
        .feature;
    let key = ContactKey {
        a: 1,
        b: 2,
        feature: u64::from(previous),
        region: ContactRegion::Edge(0),
    };
    assert_eq!(world.rechecked_convex_face(key), None);
    world
        .sphere_queries
        .entry_or_default((2, 1))
        .tracked
        .insert(
            previous,
            proximity::Tracked {
                feature: proximity::Feature::Face(0),
                serial: 1,
                event_base: 0.,
                sector_serial: 1,
                last_collision: None,
                static_root: None,
                collision_roots: None,
                face_sector: None,
                geometry: None,
            },
        );
    assert_eq!(world.rechecked_convex_face(key), Some(expected));
}

#[test]
fn coincident_sector_callbacks_reverse_the_next_collision_tie() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let key = |feature| ContactKey {
        a: 1,
        b: 2,
        feature,
        region: ContactRegion::Edge(0),
    };
    for (feature, serial) in [(3, 1), (4, 2)] {
        world
            .sphere_queries
            .entry_or_default((1, 2))
            .tracked
            .insert(
                feature,
                proximity::Tracked {
                    feature: proximity::Feature::Vertex(0),
                    serial,
                    event_base: 0.,
                    sector_serial: 0,
                    last_collision: None,
                    static_root: None,
                    collision_roots: None,
                    face_sector: None,
                    geometry: None,
                },
            );
    }
    world.proximity_serial = 2;
    let winner = |world: &PhysicsWorld| {
        let mut best = None;
        for feature in [4, 3] {
            let entry = world.tracked_proximity(1, 2, feature).unwrap();
            ScheduledEvent::consider(
                &mut best,
                ScheduledEvent {
                    elapsed: 0.005,
                    queued: 0.009,
                    updated: entry.event_base,
                    priority: entry.queue_priority(),
                    key: key(u64::from(feature)),
                    collision: true,
                    poly_query: None,
                },
            );
        }
        best.unwrap().key.feature
    };
    assert_eq!(winner(&world), 3);
    world.clock.time_seconds = 0.004;
    world.recheck_sphere_triangle(key(3), true);
    world.recheck_sphere_triangle(key(4), true);
    assert_eq!(winner(&world), 4);
    world.recheck_sphere_triangle(key(3), true);
    assert_eq!(winner(&world), 3);
    world.recheck_sphere_triangle(key(3), false);
    world.recheck_sphere_triangle(key(4), false);
    assert_eq!(winner(&world), 3);
}

#[test]
fn a_contact_preserves_the_core_order_of_a_jointed_unit() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    for id in 1..=3 {
        let mut sphere = ball();
        sphere.id = id;
        sphere.body.position = [f64::from(id), 0., 0.];
        world.insert(sphere).unwrap();
    }
    // The second anchor retains its unit when the constraint is created.
    world
        .add_joint(BallJoint {
            a: 1,
            b: 2,
            anchor_a: [0.5, 0., 0.],
            anchor_b: [-0.5, 0., 0.],
        })
        .unwrap();
    world.merge_contact_units([(3, 2)].into_iter().collect());
    assert_eq!(
        [2, 1, 3].map(|id| world.bodies[&id].movement.unit_rank),
        [0, 1, 2]
    );
}

#[test]
fn a_pending_split_follows_the_surviving_unit_at_impact() {
    for retain_previous in [true, false] {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for id in 1..=3 {
            let mut part = cube(id, 1.);
            part.fixed = false;
            part.body.position[0] = f64::from(id) * 3.;
            world.insert(part).unwrap();
            let body = world.bodies.get_mut(&id).unwrap();
            body.sleeping = false;
            let movement = &mut body.movement;
            if id != 3 {
                movement.serial = 1;
                movement.unit_rank = id as usize - 1;
            }
        }

        // Cores 1 and 2 have lost their last shared friction point. Before
        // the manager can split them, a third unit collides with core 1.
        let link = if retain_previous { (3, 1) } else { (1, 3) };
        world.merge_contact_units([link].into_iter().collect());
        let same = |w: &PhysicsWorld| {
            (2..=3).all(|id| w.bodies[&id].movement.serial == w.bodies[&1].movement.serial)
        };
        assert!(same(&world));
        world.split_units(None);
        assert_eq!(same(&world), !retain_previous);
        if !retain_previous {
            world.bodies.get_mut(&1).unwrap().movement.defer_split = false;
            world.split_units(None);
            assert!(!same(&world));
        }
    }
}

#[test]
fn a_sleeping_neighbor_keeps_its_exact_query_until_the_next_psi() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    for id in 1..=2 {
        let mut part = cube(id, 1.);
        part.fixed = false;
        part.frozen = id == 2;
        part.body.position[0] = f64::from(id) * 2.15;
        world.insert(part).unwrap();
    }
    let mut lifecycle = super::mindist::Lifecycle::<()>::default();
    world.bodies.get_mut(&1).unwrap().sleeping = false;
    for bulk in [false, false, true] {
        let next = lifecycle.update_terminal(
            world.query_context(),
            &world.bodies[&1],
            &world.bodies[&2],
            bulk,
            || {
                Some(super::polyhedron::Closest {
                    a: super::polyhedron::Feature::Point([0.; 3]),
                    b: super::polyhedron::Feature::Point([0.; 3]),
                    points: [[0.; 3]; 2],
                    distance: 0.15,
                    first: 0,
                    plane: Some([1., 0., 0.]),
                })
            },
        );
        assert!(next.is_none());
        assert_eq!(lifecycle.is_exact(0), !bulk);
    }
}

#[test]
fn a_spring_on_a_shifted_core_uses_the_object_origin() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut part = cube(1, 1.);
    part.fixed = false;
    part.body.position = [2202.529296875, -2160.161865234375, -827.5036010742188];
    part.body.orientation = [
        4.999999987374959e-7,
        0.9999999999997491,
        4.999999987374959e-7,
        -4.371138828672696e-8,
    ];
    world.insert(part).unwrap();
    world.override_mass_center(1, [0., 2., 0.]).unwrap();
    let point = [2202.529296875, -2153.16015625, -827.5036010742188];
    let anchor = world.bodies[&1].script_spring_anchor(point);
    assert_eq!(
        anchor.map(|v| v as f32),
        [7.0017086e-6, 5.001709, 7.0017095e-6]
    );
}

#[test]
fn overlapping_convex_child_waits_for_its_own_impact() {
    let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
    let mut block = cube(1, 1.);
    block.fixed = false;
    let mut sphere = ball();
    sphere.body.position = [0.23, 1.49925, 0.47];
    let Shape::Convex(mesh) = &block.shape else {
        unreachable!()
    };
    let face = mesh
        .triangles()
        .iter()
        .find(|t| {
            t.vertices.iter().all(|p| p[1] == 1.) && t.contains_projection(sphere.body.position)
        })
        .unwrap();
    let trigger = ContactKey {
        a: 1,
        b: 2,
        feature: u64::from(face.feature),
        region: ContactRegion::Face,
    };
    block.shape = Shape::Compound(vec![block.shape]);
    world.insert(block).unwrap();
    world.insert(sphere).unwrap();
    world.wake(1).unwrap();
    world.wake(2).unwrap();
    world.bodies.get_mut(&2).unwrap().velocity = [0., -10., 0.];
    world.refresh_proximities(world.psi);
    world.solve_contacts(None).unwrap();
    assert_eq!(world.contacts.len(), 0);
    assert_eq!(world.body(2).unwrap().velocity[1], -10.);
    assert!(world.solve_contacts(Some(trigger)).unwrap());
    assert!(world.body(1).unwrap().velocity[1] < 0.);
}

#[test]
fn a_sleeping_compound_queues_the_child_query_for_its_first_hit() {
    for fixed in [false, true] {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        let mut block = cube(1, 1.);
        block.fixed = fixed;
        block.frozen = !fixed;
        block.shape = Shape::Compound(vec![block.shape]);
        let mut sphere = ball();
        sphere.body.position = [0.23, 1.55, 0.47];
        world.insert(block).unwrap();
        world.insert(sphere).unwrap();
        world.wake(2).unwrap();
        let b = world.bodies.get_mut(&2).unwrap();
        b.velocity = [0., -10., 0.];
        b.update_interpolation(0., world.psi, &world.angular_speed_limit, false)
            .unwrap();
        world.refresh_proximities(world.psi);
        let event = world.first_event(world.psi).unwrap();
        assert!(event.collision);
        assert_eq!((event.key.a, event.key.b), (1, 2));
        assert!(event.poly_query.is_some());
        assert!((event.elapsed - 0.004).abs() < 1e-7);
    }
}

#[test]
fn friction_fusion_does_not_copy_the_retired_split_flag() {
    for retire_split_system in [true, false] {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for id in 1..=6 {
            let mut def = ball();
            def.id = id;
            def.body.position[0] = f64::from(id);
            world.insert(def).unwrap();
            // Spheres use the higher entity address as their first core.
            world.bodies.get_mut(&id).unwrap().entity_address = 7 - id;
        }
        let contact = |a: u32, b: u32| {
            let (a, b) = (&world.bodies[&a], &world.bodies[&b]);
            let mut row = world.contact(a, b, 0, a.position, [-1., 0., 0.], 0.);
            row.friction = Some(friction::Friction::spheres(a, b, 0.));
            row
        };
        let mut rows = vec![contact(1, 2), contact(3, 4), contact(5, 6)];
        let (lost, join) = if retire_split_system {
            (contact(4, 5), contact(2, 3))
        } else {
            (contact(2, 3), contact(4, 5))
        };
        world.contacts = rows
            .iter()
            .cloned()
            .chain([lost.clone()])
            .map(|row| (row.key, row))
            .collect();
        world.split_friction_rows(&rows, true, None);
        world.contacts.remove(&lost.key);
        world.friction_order = rows.iter().map(|r| r.key).collect();
        world.friction_order_dirty = true;
        world.friction_pairs = vec![(1, 2), (3, 4), (5, 6)];
        assert_eq!(join.friction.as_ref().unwrap().body_id(), join.key.a);
        world.transfer_friction_rows(std::slice::from_ref(&join));
        world.contacts.insert(join.key, join.clone());
        rows.push(join);
        let saved = world.checkpoint().unwrap();
        let mut restored = PhysicsWorld::new(WorldConfig::default()).unwrap();
        restored.restore_checkpoint(&saved).unwrap();
        let link = (lost.key.a, lost.key.b);
        for sim in [&mut world, &mut restored] {
            sim.split_friction_rows(&rows, false, None);
            assert_eq!(
                sim.pending_friction_disconnects.contains(&link),
                retire_split_system
            );
            // The transferred controller keeps both sides in one unit.
            assert_eq!(
                sim.connected_units().len(),
                if retire_split_system { 1 } else { 2 }
            );
            sim.friction_easing.insert((5, 6), 4);
            sim.transfer_friction_rows(std::slice::from_ref(&lost));
            if retire_split_system {
                assert_eq!(sim.friction_easing[&(5, 6)], 4);
            }
            let mut reunited = rows.clone();
            reunited.push(lost.clone());
            sim.split_friction_rows(&reunited, false, None);
            assert!(sim.pending_friction_disconnects.is_empty());
            assert!(sim.deferred_friction_disconnects.is_empty());
        }
    }
}

#[test]
fn losing_the_last_support_point_releases_only_its_deferred_unit() {
    for impact in [false, true] {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for id in 1..=5 {
            let mut def = ball();
            def.id = id;
            def.fixed = id == 5;
            def.body.position[0] = f64::from(id);
            world.insert(def).unwrap();
        }
        let contact = |a, b, feature| {
            let (a, b) = (&world.bodies[&a], &world.bodies[&b]);
            let mut row = world.contact(a, b, feature, a.position, [-1., 0., 0.], 0.);
            row.friction = Some(friction::Friction::spheres(a, b, 0.));
            row
        };
        let rows = [
            contact(1, 2, 0),
            contact(3, 5, 0),
            contact(2, 5, 0),
            contact(2, 5, 1),
            contact(4, 5, 0),
        ];
        for (a, b) in [(1, 2), (2, 3), (3, 5), (2, 5), (4, 5)] {
            world.core_vectors.connect(a, b, &world.bodies);
        }
        world.contacts = rows.iter().cloned().map(|row| (row.key, row)).collect();
        world.pending_friction_disconnects.insert((2, 3));
        world.deferred_friction_disconnects.insert((2, 3));
        assert_eq!(world.connected_units().len(), 2);

        // Another system leaves the same floor and one of two points on
        // this system drops out. Neither requests a split of this unit.
        world.split_friction_rows(&rows[..3], impact, None);
        world.contacts.remove(&rows[4].key);
        world.contacts.remove(&rows[3].key);
        assert_eq!(world.connected_units().len(), 2);
        assert!(world.deferred_friction_disconnects.contains(&(2, 3)));

        world.split_friction_rows(&rows[..2], impact, None);
        assert!(world.deferred_friction_disconnects.is_empty());
        assert_eq!(world.pending_friction_disconnects.contains(&(2, 3)), impact);
        assert_eq!(world.connected_units().len(), 3);
    }
}
