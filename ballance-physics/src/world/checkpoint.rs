//! Restorable Rust solver state. Collision geometry remains shared.
use super::{
    Body, EventQueue, FastMap, PhysicsWorld, Result, math::Aabb, motion::MotionCacheSnapshot,
};
use crate::Error;
use std::collections::BTreeMap;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU64, Ordering},
};

/// Immutable, `Arc`-shareable snapshot of a single physics body plus its lock-free pose caches.
pub(super) struct BodySnapshot {
    body: Body,
    cache: MotionCacheSnapshot,
}

// SAFETY: `BodySnapshot` is immutable once placed in an `Arc` inside a
// `PhysicsCheckpoint`. No crate-internal pose-caching methods (`pose_at`,
// `object_pose`, `query_pose`) are ever invoked on `self.body`, so the
// `Cell` pose caches inside `Body::motion` are strictly read-only across threads.
unsafe impl Sync for BodySnapshot {}

impl BodySnapshot {
    fn from_body(body: &Body, cache: MotionCacheSnapshot) -> Self {
        Self {
            body: body.clone(),
            cache,
        }
    }

    fn matches(&self, live: &Body, live_cache: &MotionCacheSnapshot) -> bool {
        same_unchanged_body(&self.body, live) && self.cache.same_bits(live_cache)
    }

    fn clone_body(&self, pose_time_code: &Arc<AtomicU64>) -> Body {
        let mut cloned = self.body.clone();
        cloned
            .motion
            .restore_from(&self.body.motion, pose_time_code, Some(self.cache));
        cloned
    }
}

/// An independent in-memory checkpoint of the native Rust physics solver.
pub struct PhysicsCheckpoint {
    /// Solver metadata and caches; `world.bodies` holds only the ID lookup index
    /// while body records live in `bodies` for CoW sharing across checkpoints.
    world: PhysicsWorld,
    /// Per-body CoW snapshots aligned with the world's sorted body table.
    bodies: Vec<Arc<BodySnapshot>>,
    /// Lock-free copy of cached exact sphere-convex face roots (usually empty).
    convex_face_roots: Vec<((u32, u32), Option<f64>)>,
}

// SAFETY: `PhysicsCheckpoint` stores an empty `world.bodies` entry table (all
// live bodies are stored as immutable `Arc<BodySnapshot>` in `self.bodies`) and
// only performs read-only cloning of shell metadata through `&PhysicsCheckpoint`.
unsafe impl Sync for PhysicsCheckpoint {}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PhysicsCheckpoint>();
};

impl PhysicsCheckpoint {
    /// Resume this checkpoint as a separate world.
    pub fn into_world(mut self) -> PhysicsWorld {
        let pose_time_code = Arc::clone(&self.world.pose_time_code);
        let entries = self
            .bodies
            .into_iter()
            .map(|snap| match Arc::try_unwrap(snap) {
                Ok(mut owned) => {
                    owned.body.motion.rebind_pose_clock(&pose_time_code);
                    owned.body
                }
                Err(shared) => shared.clone_body(&pose_time_code),
            })
            .collect();
        self.world.bodies.set_entries(entries);
        let roots = self.world.convex_face_roots.get_mut().unwrap();
        roots.clear();
        roots.extend(self.convex_face_roots);
        self.world
    }

    /// Clone a fresh physics world from this reusable checkpoint without consuming it.
    pub fn clone_world(&self) -> Result<PhysicsWorld> {
        let mut world = self.world.copy_checkpoint_shell()?;
        let pose_time_code = Arc::clone(&world.pose_time_code);
        let entries = self
            .bodies
            .iter()
            .map(|snap| snap.clone_body(&pose_time_code))
            .collect();
        world.bodies.set_entries(entries);
        *world.body_snap_cache.get_mut().unwrap() = self.bodies.clone();
        if !self.convex_face_roots.is_empty() {
            world
                .convex_face_roots
                .get_mut()
                .unwrap()
                .extend(self.convex_face_roots.iter().copied());
        }
        Ok(world)
    }

    /// Duplicate this checkpoint.
    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            world: self.world.copy_checkpoint_shell()?,
            bodies: self.bodies.clone(),
            convex_face_roots: self.convex_face_roots.clone(),
        })
    }
}

fn option_aabb_bits_eq(a: &Option<Aabb>, b: &Option<Aabb>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.min.map(f64::to_bits) == b.min.map(f64::to_bits)
                && a.max.map(f64::to_bits) == b.max.map(f64::to_bits)
        }
        _ => false,
    }
}

fn same_unchanged_body(dst: &Body, src: &Body) -> bool {
    dst.id == src.id
        && dst.creation_epoch == src.creation_epoch
        && dst.fixed == src.fixed
        && dst.sleeping == src.sleeping
        && dst.entity_address == src.entity_address
        && dst.query_revision == src.query_revision
        && dst.clock_revision == src.clock_revision
        && dst.query_quiet == src.query_quiet
        && dst.collision_enabled == src.collision_enabled
        && dst.position.map(f64::to_bits) == src.position.map(f64::to_bits)
        && dst.orientation.map(f64::to_bits) == src.orientation.map(f64::to_bits)
        && dst.velocity.map(f32::to_bits) == src.velocity.map(f32::to_bits)
        && dst.angular_velocity.map(f32::to_bits) == src.angular_velocity.map(f32::to_bits)
        && dst.material.friction.to_bits() == src.material.friction.to_bits()
        && dst.material.elasticity.to_bits() == src.material.elasticity.to_bits()
        && dst.center_offset.map(f64::to_bits) == src.center_offset.map(f64::to_bits)
        && dst.mass.to_bits() == src.mass.to_bits()
        && dst.inverse_mass.to_bits() == src.inverse_mass.to_bits()
        && dst.inverse_inertia.map(f64::to_bits) == src.inverse_inertia.map(f64::to_bits)
        && dst.surface_deviation.to_bits() == src.surface_deviation.to_bits()
        && dst.collision_radius.to_bits() == src.collision_radius.to_bits()
        && dst.damping[0].0.to_bits() == src.damping[0].0.to_bits()
        && dst.damping[0].1.map(f32::to_bits) == src.damping[0].1.map(f32::to_bits)
        && dst.damping[1].0.to_bits() == src.damping[1].0.to_bits()
        && dst.damping[1].1.map(f32::to_bits) == src.damping[1].1.map(f32::to_bits)
        && dst.forces.is_empty()
        && src.forces.is_empty()
        && dst.rebuilt_force_count == src.rebuilt_force_count
        && dst.rebuild_force_order == src.rebuild_force_order
        && dst.driver_pose.is_none()
        && src.driver_pose.is_none()
        && dst.query_stamp == src.query_stamp
        && option_aabb_bits_eq(&dst.fixed_contact_bounds, &src.fixed_contact_bounds)
        && dst.movement.same_bits(&src.movement)
        && dst.motion.same_bits(&src.motion)
}

fn same_unchanged_fixed_body(dst: &Body, src: &Body) -> bool {
    dst.fixed
        && src.fixed
        && dst.creation_epoch == src.creation_epoch
        && dst.entity_address == src.entity_address
        && dst.position.map(f64::to_bits) == src.position.map(f64::to_bits)
        && dst.orientation.map(f64::to_bits) == src.orientation.map(f64::to_bits)
        && dst.velocity.map(f32::to_bits) == src.velocity.map(f32::to_bits)
        && dst.angular_velocity.map(f32::to_bits) == src.angular_velocity.map(f32::to_bits)
        && dst.sleeping == src.sleeping
        && dst.collision_enabled == src.collision_enabled
        && dst.query_revision == src.query_revision
        && dst.query_quiet == src.query_quiet
        && dst.query_stamp == src.query_stamp
        && dst.material.friction.to_bits() == src.material.friction.to_bits()
        && dst.material.elasticity.to_bits() == src.material.elasticity.to_bits()
        && dst.center_offset.map(f64::to_bits) == src.center_offset.map(f64::to_bits)
        && dst.collision_radius.to_bits() == src.collision_radius.to_bits()
        && dst.surface_deviation.to_bits() == src.surface_deviation.to_bits()
        && dst.forces.is_empty()
        && src.forces.is_empty()
        && dst.driver_pose.is_none()
        && src.driver_pose.is_none()
        && option_aabb_bits_eq(&dst.fixed_contact_bounds, &src.fixed_contact_bounds)
        && dst.motion.same_fixed_anchors(&src.motion)
}

fn restore_body_in_place(
    dst: &mut Body,
    src: &Body,
    pose_time_code: &Arc<AtomicU64>,
    cached: Option<MotionCacheSnapshot>,
) {
    if same_unchanged_fixed_body(dst, src) {
        return;
    }
    if dst.sleeping && src.sleeping && same_unchanged_body(dst, src) {
        if let Some(caches) = cached {
            dst.motion.restore_caches_from(pose_time_code, caches);
        }
        return;
    }
    if dst.creation_epoch == src.creation_epoch {
        dst.entity_address = src.entity_address;
        dst.query_stamp = src.query_stamp.clone();
        dst.query_quiet = src.query_quiet;
        dst.query_revision = src.query_revision;
        dst.clock_revision = src.clock_revision;
        dst.position = src.position;
        dst.orientation = src.orientation;
        dst.velocity = src.velocity;
        dst.angular_velocity = src.angular_velocity;
        dst.sleeping = src.sleeping;
        dst.material = src.material;
        dst.fixed = src.fixed;
        dst.collision_enabled = src.collision_enabled;
        dst.center_offset = src.center_offset;
        dst.fixed_contact_bounds = src.fixed_contact_bounds;
        dst.mass = src.mass;
        dst.inverse_mass = src.inverse_mass;
        dst.inverse_inertia = src.inverse_inertia;
        dst.surface_deviation = src.surface_deviation;
        dst.collision_radius = src.collision_radius;
        dst.damping = src.damping;
        dst.linear_damping_f64 = src.linear_damping_f64;
        dst.forces.clone_from(&src.forces);
        dst.rebuilt_force_count = src.rebuilt_force_count;
        dst.rebuild_force_order = src.rebuild_force_order;
        dst.movement = src.movement.clone();
        dst.driver_pose.clone_from(&src.driver_pose);
        dst.motion.restore_from(&src.motion, pose_time_code, cached);
    } else {
        *dst = src.clone();
        dst.motion.rebind_pose_clock(pose_time_code);
    }
}

fn restore_once_lock_arc<T: ?Sized>(dst: &mut OnceLock<Arc<T>>, src: &OnceLock<Arc<T>>) {
    match (dst.get_mut(), src.get()) {
        (Some(d), Some(s)) => {
            if !Arc::ptr_eq(d, s) {
                *d = s.clone();
            }
        }
        (None, Some(s)) => {
            let _ = dst.set(s.clone());
        }
        (Some(_), None) => {
            dst.take();
        }
        (None, None) => {}
    }
}

#[inline]
fn restore_fast_map<K: Eq + std::hash::Hash + Clone, V: Clone>(
    dst: &mut FastMap<K, V>,
    src: &FastMap<K, V>,
) {
    if dst.is_empty() && src.is_empty() {
        return;
    }
    if src.is_empty() {
        dst.clear();
        return;
    }
    dst.clone_from(src);
}

#[inline]
fn restore_btree_map<K: Ord + Clone, V: Clone>(dst: &mut BTreeMap<K, V>, src: &BTreeMap<K, V>) {
    if dst.is_empty() && src.is_empty() {
        return;
    }
    if src.is_empty() {
        dst.clear();
        return;
    }
    dst.clone_from(src);
}

#[inline]
fn restore_btree_set<K: Ord + Clone>(
    dst: &mut std::collections::BTreeSet<K>,
    src: &std::collections::BTreeSet<K>,
) {
    if dst.is_empty() && src.is_empty() {
        return;
    }
    if src.is_empty() {
        dst.clear();
        return;
    }
    dst.clone_from(src);
}

#[inline]
fn restore_vec<T: Clone>(dst: &mut Vec<T>, src: &Vec<T>) {
    if dst.is_empty() && src.is_empty() {
        return;
    }
    dst.clone_from(src);
}

impl PhysicsWorld {
    /// Capture the solver at the boundary between physics frames.
    pub fn checkpoint(&self) -> Result<PhysicsCheckpoint> {
        let world = self.copy_checkpoint_shell()?;
        let live = self.bodies.as_slice();
        let mut cache = self.body_snap_cache.lock().unwrap();
        let mut bodies = Vec::with_capacity(live.len());
        let same_layout = cache.len() == live.len()
            && cache
                .iter()
                .zip(live)
                .all(|(snap, body)| snap.body.id == body.id);
        if same_layout {
            for (slot, body) in cache.iter_mut().zip(live) {
                let motion_cache = body.motion.snapshot_caches();
                if slot.matches(body, &motion_cache) {
                    bodies.push(Arc::clone(slot));
                } else {
                    let fresh = Arc::new(BodySnapshot::from_body(body, motion_cache));
                    *slot = Arc::clone(&fresh);
                    bodies.push(fresh);
                }
            }
        } else {
            for body in live {
                let motion_cache = body.motion.snapshot_caches();
                bodies.push(Arc::new(BodySnapshot::from_body(body, motion_cache)));
            }
            *cache = bodies.clone();
        }
        drop(cache);
        let convex_face_roots = {
            let roots = self.convex_face_roots.lock().unwrap();
            if roots.is_empty() {
                Vec::new()
            } else {
                roots.iter().map(|(&k, &v)| (k, v)).collect()
            }
        };
        Ok(PhysicsCheckpoint {
            world,
            bodies,
            convex_face_roots,
        })
    }

    /// Replace the current Rust solver state in place and retain the checkpoint for reuse.
    pub fn restore_checkpoint(&mut self, checkpoint: &PhysicsCheckpoint) -> Result<()> {
        if self.driver.is_some() {
            return Err(Error(
                "external physics drivers cannot restore a Rust checkpoint".into(),
            ));
        }
        let src = &checkpoint.world;
        self.pose_time_code.store(
            src.pose_time_code.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        if !Arc::ptr_eq(&self.inertia_cache, &src.inertia_cache) {
            self.inertia_cache = src.inertia_cache.clone();
        }
        self.driver_commands.clear();
        let mut body_layout_changed = false;
        if self.bodies.as_slice().len() == checkpoint.bodies.len()
            && self
                .bodies
                .as_slice()
                .iter()
                .zip(&checkpoint.bodies)
                .all(|(d, s)| d.id == s.body.id)
        {
            for (dst_body, src_snap) in self
                .bodies
                .as_mut_slice()
                .iter_mut()
                .zip(&checkpoint.bodies)
            {
                restore_body_in_place(
                    dst_body,
                    &src_snap.body,
                    &self.pose_time_code,
                    Some(src_snap.cache),
                );
            }
        } else {
            body_layout_changed = true;
            self.bodies.retain(|id, _| src.bodies.contains_key(id));
            for src_snap in &checkpoint.bodies {
                let id = src_snap.body.id;
                if let Some(dst_body) = self.bodies.get_mut(&id) {
                    restore_body_in_place(
                        dst_body,
                        &src_snap.body,
                        &self.pose_time_code,
                        Some(src_snap.cache),
                    );
                } else {
                    self.bodies
                        .insert(id, src_snap.clone_body(&self.pose_time_code));
                }
            }
        }
        // A removed body can return under the same ID with a different fixed flag.
        // Restoring its fields in place bypasses BodyMap::insert's slot rebuild.
        self.bodies.restore_movable_slots(&src.bodies);
        self.contacts.restore_from(&src.contacts);
        self.contact_partners.take();
        restore_fast_map(&mut self.friction_easing, &src.friction_easing);
        self.unit_components.take();
        self.friction_systems.take();
        self.core_vectors.clone_from(&src.core_vectors);
        restore_vec(&mut self.friction_order, &src.friction_order);
        self.friction_order_dirty = true;
        restore_vec(&mut self.friction_pairs, &src.friction_pairs);
        restore_vec(&mut self.friction_cores, &src.friction_cores);
        restore_btree_set(
            &mut self.pending_friction_disconnects,
            &src.pending_friction_disconnects,
        );
        restore_btree_set(
            &mut self.deferred_friction_disconnects,
            &src.deferred_friction_disconnects,
        );
        restore_btree_map(
            &mut self.transferred_friction_rows,
            &src.transferred_friction_rows,
        );
        restore_fast_map(&mut self.friction_energy, &src.friction_energy);
        restore_vec(&mut self.collisions, &src.collisions);
        restore_btree_map(&mut self.joints, &src.joints);
        restore_btree_map(&mut self.springs, &src.springs);
        if self.joint_order.is_some() || src.joint_order.is_some() {
            self.joint_order.clone_from(&src.joint_order);
        }
        self.next_constraint = src.next_constraint;
        self.clock = src.clock;
        self.random_seed = src.random_seed;
        self.gravity = src.gravity;
        self.environment_gravity = src.environment_gravity;
        self.gravity_length = src.gravity_length;
        self.psi = src.psi;
        self.inverse_psi = src.inverse_psi;
        self.angular_speed_limit = src.angular_speed_limit;
        self.friction_energy_damping = src.friction_energy_damping;
        self.next_psi = src.next_psi;
        self.next_psi_nominal = src.next_psi_nominal;
        self.prepared_horizon = src.prepared_horizon;
        self.event_queue.clear();
        self.time_factor = src.time_factor;
        self.checks = src.checks;
        self.next_body_serial = src.next_body_serial;
        restore_vec(&mut self.pending_revivals, &src.pending_revivals);
        // `bounds_cache` self-validates each entry against `bounds_pose(body)`
        // (including `creation_epoch`). Prune removed body IDs whenever body
        // layout changed or the cache grew past the current body count.
        if body_layout_changed || self.bounds_cache.len() > self.bodies.as_slice().len() {
            self.bounds_cache
                .retain(|id, _| self.bodies.contains_key(id));
        }
        restore_once_lock_arc(&mut self.collider_bounds, &src.collider_bounds);
        if !Arc::ptr_eq(&self.movable_ids, &src.movable_ids) {
            self.movable_ids = Arc::clone(&src.movable_ids);
        }
        self.fixed_states_valid = src.fixed_states_valid;
        self.fixed_query_stamps_dirty = src.fixed_query_stamps_dirty;
        self.any_deferred_orientation = false;
        self.any_rebuild_force_order = src.any_rebuild_force_order;
        self.sphere_queries
            .restore_from_with(&src.sphere_queries, super::proximity::Queries::restore_from);
        let dst_roots = self.convex_face_roots.get_mut().unwrap();
        if !dst_roots.is_empty() || !checkpoint.convex_face_roots.is_empty() {
            dst_roots.clear();
            dst_roots.extend(checkpoint.convex_face_roots.iter().copied());
        }
        self.caches
            .sphere_compounds
            .restore_from(&src.caches.sphere_compounds);
        self.caches
            .convex_compounds
            .restore_from(&src.caches.convex_compounds);
        if body_layout_changed {
            self.caches.convex_walks.clear();
        }
        self.broadphase.restore_from(&src.broadphase);
        self.proximity_serial = src.proximity_serial;
        self.caches.poly_queue.restore_from(&src.caches.poly_queue);
        restore_btree_map(&mut self.caches.invalid_convex, &src.caches.invalid_convex);
        restore_vec(&mut self.failed_convex_events, &src.failed_convex_events);
        restore_vec(&mut self.exhausted_impacts, &src.exhausted_impacts);
        self.caches
            .poly_features
            .restore_from(&src.caches.poly_features);
        self.caches.poly_serial = src.caches.poly_serial;
        self.caches.surface_serial = src.caches.surface_serial;
        Ok(())
    }

    fn copy_checkpoint_shell(&self) -> Result<Self> {
        if self.driver.is_some() {
            return Err(Error(
                "external physics drivers do not support checkpoints".into(),
            ));
        }
        let pose_time_code = Arc::new(AtomicU64::new(self.pose_time_code.load(Ordering::Relaxed)));
        Ok(Self {
            pose_time_code,
            inertia_cache: self.inertia_cache.clone(),
            driver: None,
            driver_commands: Vec::new(),
            bodies: self.bodies.clone_index_only(),
            contacts: self.contacts.clone(),
            contact_partners: OnceLock::new(),
            contact_rows: Vec::new(),
            contact_pairs: Vec::new(),
            contact_members: Vec::new(),
            friction_easing: self.friction_easing.clone(),
            unit_components: OnceLock::new(),
            friction_systems: OnceLock::new(),
            core_vectors: self.core_vectors.clone(),
            friction_order: self.friction_order.clone(),
            friction_order_index: FastMap::default(),
            friction_order_dirty: true,
            friction_pairs: self.friction_pairs.clone(),
            friction_cores: self.friction_cores.clone(),
            pending_friction_disconnects: self.pending_friction_disconnects.clone(),
            deferred_friction_disconnects: self.deferred_friction_disconnects.clone(),
            transferred_friction_rows: self.transferred_friction_rows.clone(),
            friction_energy: self.friction_energy.clone(),
            friction_gap_energy: Vec::new(),
            friction_geometry: Vec::new(),
            pressure_scratch: Default::default(),
            contact_response_scratch: Default::default(),
            psi_scratch: Default::default(),
            collisions: self.collisions.clone(),
            joints: self.joints.clone(),
            springs: self.springs.clone(),
            joint_order: self.joint_order.clone(),
            next_constraint: self.next_constraint,
            clock: self.clock,
            random_seed: self.random_seed,
            gravity: self.gravity,
            environment_gravity: self.environment_gravity,
            gravity_length: self.gravity_length,
            psi: self.psi,
            inverse_psi: self.inverse_psi,
            angular_speed_limit: self.angular_speed_limit,
            friction_energy_damping: self.friction_energy_damping,
            next_psi: self.next_psi,
            next_psi_nominal: self.next_psi_nominal,
            prepared_horizon: self.prepared_horizon,
            event_queue: EventQueue::default(),
            time_factor: self.time_factor,
            checks: self.checks,
            next_body_serial: self.next_body_serial,
            pending_revivals: self.pending_revivals.clone(),
            bounds_cache: FastMap::default(),
            collider_bounds: self.collider_bounds.clone(),
            movable_ids: Arc::clone(&self.movable_ids),
            fixed_states_valid: self.fixed_states_valid,
            fixed_query_stamps_dirty: self.fixed_query_stamps_dirty,
            any_deferred_orientation: false,
            any_rebuild_force_order: self.any_rebuild_force_order,
            sphere_queries: self.sphere_queries.clone(),
            convex_face_roots: std::sync::Mutex::new(FastMap::default()),
            broadphase: self.broadphase.clone(),
            proximity_serial: self.proximity_serial,
            failed_convex_events: self.failed_convex_events.clone(),
            exhausted_impacts: self.exhausted_impacts.clone(),
            caches: Box::new(super::QueryCaches {
                sphere_compounds: self.caches.sphere_compounds.clone(),
                convex_compounds: self.caches.convex_compounds.clone(),
                convex_walks: super::polyhedron::ConvexWalks::default(),
                poly_queue: self.caches.poly_queue.clone(),
                invalid_convex: self.caches.invalid_convex.clone(),
                poly_features: self.caches.poly_features.clone(),
                poly_serial: self.caches.poly_serial,
                surface_serial: self.caches.surface_serial,
            }),
            body_snap_cache: std::sync::Mutex::new(Vec::new()),
        })
    }
}
