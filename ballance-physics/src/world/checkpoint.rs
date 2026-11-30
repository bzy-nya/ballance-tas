//! Restorable Rust solver state. Collision geometry remains shared.
use super::{Body, FastMap, PhysicsWorld, Result, math::Aabb, polyhedron};
use crate::Error;
use std::collections::BTreeMap;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicU64, Ordering},
};

/// An independent in-memory checkpoint of the native Rust physics solver.
/// Query caches that live behind `Mutex` on a live `PhysicsWorld` are stored
/// lock-free here so parallel Rayon workers restore without mutex contention.
pub struct PhysicsCheckpoint {
    world: PhysicsWorld,
    sphere_compounds: FastMap<(u32, u32), polyhedron::SphereCompound>,
    convex_compounds: FastMap<(u32, u32), polyhedron::ConvexCompound>,
    convex_walks: polyhedron::ConvexWalks,
    poly_queue: FastMap<polyhedron::LedgePair, polyhedron::Queue>,
    invalid_convex: BTreeMap<polyhedron::LedgePair, u64>,
    poly_features: FastMap<(polyhedron::LedgePair, u32), polyhedron::Tracked>,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PhysicsCheckpoint>();
};

impl PhysicsCheckpoint {
    /// Resume this checkpoint as a separate world.
    pub fn into_world(mut self) -> PhysicsWorld {
        *self.world.sphere_compounds.get_mut().unwrap() = self.sphere_compounds;
        *self.world.convex_compounds.get_mut().unwrap() = self.convex_compounds;
        *self.world.convex_walks.get_mut().unwrap() = self.convex_walks;
        *self.world.poly_queue.get_mut().unwrap() = self.poly_queue;
        *self.world.invalid_convex.get_mut().unwrap() = self.invalid_convex;
        *self.world.poly_features.get_mut().unwrap() = self.poly_features;
        self.world
    }

    /// Clone a fresh physics world from this reusable checkpoint without consuming it.
    pub fn clone_world(&self) -> Result<PhysicsWorld> {
        let mut world = self.world.copy_checkpoint_body()?;
        *world.sphere_compounds.get_mut().unwrap() = self.sphere_compounds.clone();
        *world.convex_compounds.get_mut().unwrap() = self.convex_compounds.clone();
        *world.convex_walks.get_mut().unwrap() = self.convex_walks.clone();
        *world.poly_queue.get_mut().unwrap() = self.poly_queue.clone();
        *world.invalid_convex.get_mut().unwrap() = self.invalid_convex.clone();
        *world.poly_features.get_mut().unwrap() = self.poly_features.clone();
        Ok(world)
    }

    /// Duplicate this checkpoint.
    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            world: self.world.copy_checkpoint_body()?,
            sphere_compounds: self.sphere_compounds.clone(),
            convex_compounds: self.convex_compounds.clone(),
            convex_walks: self.convex_walks.clone(),
            poly_queue: self.poly_queue.clone(),
            invalid_convex: self.invalid_convex.clone(),
            poly_features: self.poly_features.clone(),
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

fn restore_body_in_place(dst: &mut Body, src: &Body, pose_time_code: &Arc<AtomicU64>) {
    if same_unchanged_fixed_body(dst, src) {
        return;
    }
    if dst.creation_epoch == src.creation_epoch {
        dst.entity_address = src.entity_address;
        dst.query_stamp = src.query_stamp.clone();
        dst.query_quiet = src.query_quiet;
        dst.query_revision = src.query_revision;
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
        dst.forces.clone_from(&src.forces);
        dst.rebuilt_force_count = src.rebuilt_force_count;
        dst.rebuild_force_order = src.rebuild_force_order;
        dst.movement = src.movement.clone();
        dst.driver_pose.clone_from(&src.driver_pose);
        dst.motion.restore_from(&src.motion, pose_time_code);
    } else {
        *dst = src.clone();
        dst.motion.rebind_pose_clock(pose_time_code);
    }
}

fn restore_once_lock<T: Clone>(dst: &mut OnceLock<T>, src: &OnceLock<T>) {
    match (dst.get_mut(), src.get()) {
        (Some(d), Some(s)) => d.clone_from(s),
        (None, Some(s)) => {
            let _ = dst.set(s.clone());
        }
        (Some(_), None) => {
            dst.take();
        }
        (None, None) => {}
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
fn restore_btree_map<K: Ord + Clone, V: Clone>(
    dst: &mut BTreeMap<K, V>,
    src: &BTreeMap<K, V>,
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
        Ok(PhysicsCheckpoint {
            world: self.copy_checkpoint_body()?,
            sphere_compounds: clone_locked_inner(&self.sphere_compounds)?,
            convex_compounds: clone_locked_inner(&self.convex_compounds)?,
            convex_walks: clone_locked_inner(&self.convex_walks)?,
            poly_queue: clone_locked_inner(&self.poly_queue)?,
            invalid_convex: clone_locked_inner(&self.invalid_convex)?,
            poly_features: clone_locked_inner(&self.poly_features)?,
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
        self.pose_time_code
            .store(src.pose_time_code.load(Ordering::Relaxed), Ordering::Relaxed);
        if !Arc::ptr_eq(&self.inertia_cache, &src.inertia_cache) {
            self.inertia_cache = src.inertia_cache.clone();
        }
        self.driver_commands.clear();
        if self.bodies.as_slice().len() == src.bodies.as_slice().len()
            && self
                .bodies
                .as_slice()
                .iter()
                .zip(src.bodies.as_slice())
                .all(|(d, s)| d.id == s.id)
        {
            for (dst_body, src_body) in self
                .bodies
                .as_mut_slice()
                .iter_mut()
                .zip(src.bodies.as_slice())
            {
                restore_body_in_place(dst_body, src_body, &self.pose_time_code);
            }
        } else {
            self.bodies.retain(|id, _| src.bodies.contains_key(id));
            for (&id, src_body) in src.bodies.iter() {
                if let Some(dst_body) = self.bodies.get_mut(&id) {
                    restore_body_in_place(dst_body, src_body, &self.pose_time_code);
                } else {
                    let mut cloned = src_body.clone();
                    cloned.motion.rebind_pose_clock(&self.pose_time_code);
                    self.bodies.insert(id, cloned);
                }
            }
        }
        self.contacts.clone_from(&src.contacts);
        restore_once_lock(&mut self.contact_partners, &src.contact_partners);
        restore_vec(&mut self.contact_rows, &src.contact_rows);
        restore_vec(&mut self.contact_pairs, &src.contact_pairs);
        restore_vec(&mut self.contact_members, &src.contact_members);
        restore_fast_map(&mut self.friction_easing, &src.friction_easing);
        restore_once_lock(&mut self.unit_components, &src.unit_components);
        restore_once_lock(&mut self.friction_systems, &src.friction_systems);
        self.core_vectors.clone_from(&src.core_vectors);
        restore_vec(&mut self.friction_order, &src.friction_order);
        restore_vec(&mut self.friction_pairs, &src.friction_pairs);
        restore_vec(&mut self.friction_cores, &src.friction_cores);
        restore_btree_set(
            &mut self.pending_friction_disconnects,
            &src.pending_friction_disconnects,
        );
        restore_btree_map(
            &mut self.transferred_friction_rows,
            &src.transferred_friction_rows,
        );
        restore_fast_map(&mut self.friction_energy, &src.friction_energy);
        restore_vec(&mut self.friction_refresh_rows, &src.friction_refresh_rows);
        restore_vec(&mut self.friction_gap_energy, &src.friction_gap_energy);
        restore_vec(&mut self.friction_geometry, &src.friction_geometry);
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
        self.queued_leaf_event = src.queued_leaf_event;
        self.time_factor = src.time_factor;
        self.checks = src.checks;
        self.next_body_serial = src.next_body_serial;
        restore_vec(&mut self.pending_revivals, &src.pending_revivals);
        restore_fast_map(&mut self.bounds_cache, &src.bounds_cache);
        restore_once_lock_arc(&mut self.collider_bounds, &src.collider_bounds);
        if self.movable_ids != src.movable_ids {
            self.movable_ids.clone_from(&src.movable_ids);
        }
        self.fixed_states_valid = src.fixed_states_valid;
        self.fixed_query_stamps_dirty = src.fixed_query_stamps_dirty;
        restore_fast_map(&mut self.sphere_queries, &src.sphere_queries);
        restore_fast_map(
            self.sphere_compounds
                .get_mut()
                .map_err(|_| Error("physics checkpoint encountered a poisoned solver lock".into()))?,
            &checkpoint.sphere_compounds,
        );
        restore_fast_map(
            self.convex_compounds
                .get_mut()
                .map_err(|_| Error("physics checkpoint encountered a poisoned solver lock".into()))?,
            &checkpoint.convex_compounds,
        );
        self.convex_walks
            .get_mut()
            .map_err(|_| Error("physics checkpoint encountered a poisoned solver lock".into()))?
            .clone_from(&checkpoint.convex_walks);
        self.broadphase.restore_from(&src.broadphase);
        self.proximity_serial = src.proximity_serial;
        restore_fast_map(
            self.poly_queue
                .get_mut()
                .map_err(|_| Error("physics checkpoint encountered a poisoned solver lock".into()))?,
            &checkpoint.poly_queue,
        );
        restore_btree_map(
            self.invalid_convex
                .get_mut()
                .map_err(|_| Error("physics checkpoint encountered a poisoned solver lock".into()))?,
            &checkpoint.invalid_convex,
        );
        restore_vec(&mut self.failed_convex_events, &src.failed_convex_events);
        restore_fast_map(
            self.poly_features
                .get_mut()
                .map_err(|_| Error("physics checkpoint encountered a poisoned solver lock".into()))?,
            &checkpoint.poly_features,
        );
        *self.poly_serial.get_mut() = src.poly_serial.load(Ordering::Relaxed);
        Ok(())
    }

    fn copy_checkpoint_body(&self) -> Result<Self> {
        if self.driver.is_some() {
            return Err(Error(
                "external physics drivers do not support checkpoints".into(),
            ));
        }
        let pose_time_code = Arc::new(AtomicU64::new(self.pose_time_code.load(Ordering::Relaxed)));
        let mut bodies = self.bodies.clone();
        for body in bodies.values_mut() {
            body.motion.rebind_pose_clock(&pose_time_code);
        }
        Ok(Self {
            pose_time_code,
            inertia_cache: self.inertia_cache.clone(),
            driver: None,
            driver_commands: Vec::new(),
            bodies,
            contacts: self.contacts.clone(),
            contact_partners: self.contact_partners.clone(),
            contact_rows: self.contact_rows.clone(),
            contact_pairs: self.contact_pairs.clone(),
            contact_members: self.contact_members.clone(),
            friction_easing: self.friction_easing.clone(),
            unit_components: self.unit_components.clone(),
            friction_systems: self.friction_systems.clone(),
            core_vectors: self.core_vectors.clone(),
            friction_order: self.friction_order.clone(),
            friction_pairs: self.friction_pairs.clone(),
            friction_cores: self.friction_cores.clone(),
            pending_friction_disconnects: self.pending_friction_disconnects.clone(),
            transferred_friction_rows: self.transferred_friction_rows.clone(),
            friction_energy: self.friction_energy.clone(),
            friction_refresh_rows: self.friction_refresh_rows.clone(),
            friction_gap_energy: self.friction_gap_energy.clone(),
            friction_geometry: self.friction_geometry.clone(),
            pressure_scratch: Default::default(),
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
            queued_leaf_event: self.queued_leaf_event,
            time_factor: self.time_factor,
            checks: self.checks,
            next_body_serial: self.next_body_serial,
            pending_revivals: self.pending_revivals.clone(),
            bounds_cache: self.bounds_cache.clone(),
            collider_bounds: self.collider_bounds.clone(),
            movable_ids: self.movable_ids.clone(),
            fixed_states_valid: self.fixed_states_valid,
            fixed_query_stamps_dirty: self.fixed_query_stamps_dirty,
            sphere_queries: self.sphere_queries.clone(),
            sphere_compounds: Mutex::default(),
            convex_compounds: Mutex::default(),
            convex_walks: Mutex::default(),
            broadphase: self.broadphase.clone(),
            proximity_serial: self.proximity_serial,
            poly_queue: Mutex::default(),
            invalid_convex: Mutex::default(),
            failed_convex_events: self.failed_convex_events.clone(),
            poly_features: Mutex::default(),
            poly_serial: AtomicU64::new(self.poly_serial.load(Ordering::Relaxed)),
        })
    }
}

fn clone_locked_inner<T: Clone>(state: &Mutex<T>) -> Result<T> {
    let state = state
        .lock()
        .map_err(|_| Error("physics checkpoint encountered a poisoned solver lock".into()))?;
    Ok(state.clone())
}
