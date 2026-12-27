//! Restorable Rust solver state. Collision geometry remains shared.
use super::{
    Body, BodyMap, CollisionEvent, ConstraintId, ContactKey, ContactMap, ContactResponseScratch,
    CowFastMap, DriverBody, EventQueue, FastMap, ForceController, InertiaCache, Joint, Material,
    PhysicsProgress, PhysicsWorld, PsiScratch, QueryCaches, Result, Shape, Spring,
    broadphase, contacts, friction, friction_cores,
    math::{Aabb, V},
    motion::{Motion, MotionSnapshot},
    polyhedron, proximity, sleep,
    types::BodyIndex,
};
use crate::{Error, numerics::Extended, rotation::AngularSpeedLimit};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicU64, Ordering},
};

/// Immutable, naturally `Send + Sync`, `Arc`-shareable snapshot of a single
/// physics body. Holds `MotionSnapshot` (pure value state + plain cache values)
/// instead of interior-mutable `Cell` caches.
pub(super) struct BodySnapshot {
    id: u32,
    creation_epoch: u64,
    entity_address: u32,
    query_stamp: Option<polyhedron::CoreStamp>,
    query_quiet: bool,
    query_revision: u64,
    clock_revision: u64,
    position: V,
    orientation: [f64; 4],
    velocity: [f32; 3],
    angular_velocity: [f32; 3],
    sleeping: bool,
    shape: Shape,
    material: Material,
    fixed: bool,
    collision_enabled: bool,
    group: String,
    center_offset: V,
    fixed_contact_bounds: Option<Aabb>,
    mass: f32,
    inverse_mass: f64,
    inverse_inertia: V,
    surface_deviation: f32,
    collision_radius: f32,
    convex_ledge_order: Arc<[usize]>,
    damping: [(Extended, [f32; 3]); 2],
    linear_damping_f64: [f64; 2],
    forces: Vec<ForceController>,
    rebuilt_force_count: usize,
    rebuild_force_order: bool,
    movement: sleep::Movement,
    driver_pose: Option<Box<DriverBody>>,
    motion: MotionSnapshot,
}

impl BodySnapshot {
    fn from_body(body: &Body) -> Self {
        let Body {
            id,
            creation_epoch,
            entity_address,
            query_stamp,
            query_quiet,
            query_revision,
            clock_revision,
            position,
            orientation,
            velocity,
            angular_velocity,
            sleeping,
            shape,
            material,
            fixed,
            collision_enabled,
            group,
            center_offset,
            fixed_contact_bounds,
            mass,
            inverse_mass,
            inverse_inertia,
            surface_deviation,
            collision_radius,
            convex_ledge_order,
            damping,
            linear_damping_f64,
            forces,
            rebuilt_force_count,
            rebuild_force_order,
            movement,
            driver_pose,
            motion,
        } = body;
        Self {
            id: *id,
            creation_epoch: *creation_epoch,
            entity_address: *entity_address,
            query_stamp: query_stamp.clone(),
            query_quiet: *query_quiet,
            query_revision: *query_revision,
            clock_revision: *clock_revision,
            position: *position,
            orientation: *orientation,
            velocity: *velocity,
            angular_velocity: *angular_velocity,
            sleeping: *sleeping,
            shape: shape.clone(),
            material: *material,
            fixed: *fixed,
            collision_enabled: *collision_enabled,
            group: group.clone(),
            center_offset: *center_offset,
            fixed_contact_bounds: *fixed_contact_bounds,
            mass: *mass,
            inverse_mass: *inverse_mass,
            inverse_inertia: *inverse_inertia,
            surface_deviation: *surface_deviation,
            collision_radius: *collision_radius,
            convex_ledge_order: Arc::clone(convex_ledge_order),
            damping: *damping,
            linear_damping_f64: *linear_damping_f64,
            forces: forces.clone(),
            rebuilt_force_count: *rebuilt_force_count,
            rebuild_force_order: *rebuild_force_order,
            movement: movement.clone(),
            driver_pose: driver_pose.clone(),
            motion: motion.snapshot(),
        }
    }

    fn matches(&self, live: &Body) -> bool {
        same_unchanged_body(live, self) && live.motion.same_pose_caches(&self.motion)
    }

    fn into_body_with_pose_clock(self, pose_time_code: &Arc<AtomicU64>) -> Body {
        let Self {
            id,
            creation_epoch,
            entity_address,
            query_stamp,
            query_quiet,
            query_revision,
            clock_revision,
            position,
            orientation,
            velocity,
            angular_velocity,
            sleeping,
            shape,
            material,
            fixed,
            collision_enabled,
            group,
            center_offset,
            fixed_contact_bounds,
            mass,
            inverse_mass,
            inverse_inertia,
            surface_deviation,
            collision_radius,
            convex_ledge_order,
            damping,
            linear_damping_f64,
            forces,
            rebuilt_force_count,
            rebuild_force_order,
            movement,
            driver_pose,
            motion,
        } = self;
        Body {
            id,
            creation_epoch,
            entity_address,
            query_stamp,
            query_quiet,
            query_revision,
            clock_revision,
            position,
            orientation,
            velocity,
            angular_velocity,
            sleeping,
            shape,
            material,
            fixed,
            collision_enabled,
            group,
            center_offset,
            fixed_contact_bounds,
            mass,
            inverse_mass,
            inverse_inertia,
            surface_deviation,
            collision_radius,
            convex_ledge_order,
            damping,
            linear_damping_f64,
            forces,
            rebuilt_force_count,
            rebuild_force_order,
            movement,
            driver_pose,
            motion: Motion::from_snapshot(&motion, pose_time_code),
        }
    }

    fn clone_with_pose_clock(&self, pose_time_code: &Arc<AtomicU64>) -> Body {
        let Self {
            id,
            creation_epoch,
            entity_address,
            query_stamp,
            query_quiet,
            query_revision,
            clock_revision,
            position,
            orientation,
            velocity,
            angular_velocity,
            sleeping,
            shape,
            material,
            fixed,
            collision_enabled,
            group,
            center_offset,
            fixed_contact_bounds,
            mass,
            inverse_mass,
            inverse_inertia,
            surface_deviation,
            collision_radius,
            convex_ledge_order,
            damping,
            linear_damping_f64,
            forces,
            rebuilt_force_count,
            rebuild_force_order,
            movement,
            driver_pose,
            motion,
        } = self;
        Body {
            id: *id,
            creation_epoch: *creation_epoch,
            entity_address: *entity_address,
            query_stamp: query_stamp.clone(),
            query_quiet: *query_quiet,
            query_revision: *query_revision,
            clock_revision: *clock_revision,
            position: *position,
            orientation: *orientation,
            velocity: *velocity,
            angular_velocity: *angular_velocity,
            sleeping: *sleeping,
            shape: shape.clone(),
            material: *material,
            fixed: *fixed,
            collision_enabled: *collision_enabled,
            group: group.clone(),
            center_offset: *center_offset,
            fixed_contact_bounds: *fixed_contact_bounds,
            mass: *mass,
            inverse_mass: *inverse_mass,
            inverse_inertia: *inverse_inertia,
            surface_deviation: *surface_deviation,
            collision_radius: *collision_radius,
            convex_ledge_order: Arc::clone(convex_ledge_order),
            damping: *damping,
            linear_damping_f64: *linear_damping_f64,
            forces: forces.clone(),
            rebuilt_force_count: *rebuilt_force_count,
            rebuild_force_order: *rebuild_force_order,
            movement: movement.clone(),
            driver_pose: driver_pose.clone(),
            motion: Motion::from_snapshot(motion, pose_time_code),
        }
    }
}

/// Naturally `Send + Sync` snapshot of all non-body solver state.
#[derive(Clone)]
struct WorldSnapshot {
    pose_time_code: u64,
    inertia_cache: Arc<InertiaCache>,
    body_index: BodyIndex,
    contacts: ContactMap,
    friction_easing: FastMap<(u32, u32), u8>,
    core_vectors: friction_cores::CoreVectors,
    friction_order: Vec<ContactKey>,
    friction_pairs: Vec<(u32, u32)>,
    friction_cores: Vec<u32>,
    pending_friction_disconnects: BTreeSet<(u32, u32)>,
    deferred_friction_disconnects: BTreeSet<(u32, u32)>,
    transferred_friction_rows: BTreeMap<(u32, u32), Vec<ContactKey>>,
    friction_energy: FastMap<(u32, u32), friction::PairEnergy>,
    collisions: Vec<CollisionEvent>,
    joints: BTreeMap<ConstraintId, Joint>,
    springs: BTreeMap<ConstraintId, Spring>,
    joint_order: Option<Vec<ConstraintId>>,
    next_constraint: u64,
    clock: PhysicsProgress,
    random_seed: u32,
    gravity: [f32; 3],
    environment_gravity: V,
    gravity_length: f32,
    psi: f64,
    inverse_psi: Extended,
    angular_speed_limit: AngularSpeedLimit,
    friction_energy_damping: f32,
    next_psi: f64,
    next_psi_nominal: f64,
    prepared_horizon: Option<(u64, u64)>,
    time_factor: f32,
    checks: u16,
    next_body_serial: u64,
    pending_revivals: Vec<u32>,
    collider_bounds: Option<Arc<contacts::FixedColliders>>,
    movable_ids: Arc<Vec<u32>>,
    fixed_states_valid: bool,
    fixed_query_stamps_dirty: bool,
    any_rebuild_force_order: bool,
    sphere_queries: CowFastMap<(u32, u32), proximity::Queries>,
    broadphase: broadphase::Broadphase,
    proximity_serial: u64,
    failed_convex_events: Vec<polyhedron::LedgePair>,
    exhausted_impacts: Vec<ContactKey>,
    caches: Box<QueryCaches>,
}

impl WorldSnapshot {
    fn from_world(world: &PhysicsWorld) -> Result<Self> {
        if world.driver.is_some() {
            return Err(Error(
                "external physics drivers do not support checkpoints".into(),
            ));
        }
        Ok(Self {
            pose_time_code: world.pose_time_code.load(Ordering::Relaxed),
            inertia_cache: world.inertia_cache.clone(),
            body_index: world.bodies.clone_index(),
            contacts: world.contacts.clone(),
            friction_easing: world.friction_easing.clone(),
            core_vectors: world.core_vectors.clone(),
            friction_order: world.friction_order.clone(),
            friction_pairs: world.friction_pairs.clone(),
            friction_cores: world.friction_cores.clone(),
            pending_friction_disconnects: world.pending_friction_disconnects.clone(),
            deferred_friction_disconnects: world.deferred_friction_disconnects.clone(),
            transferred_friction_rows: world.transferred_friction_rows.clone(),
            friction_energy: world.friction_energy.clone(),
            collisions: world.collisions.clone(),
            joints: world.joints.clone(),
            springs: world.springs.clone(),
            joint_order: world.joint_order.clone(),
            next_constraint: world.next_constraint,
            clock: world.clock,
            random_seed: world.random_seed,
            gravity: world.gravity,
            environment_gravity: world.environment_gravity,
            gravity_length: world.gravity_length,
            psi: world.psi,
            inverse_psi: world.inverse_psi,
            angular_speed_limit: world.angular_speed_limit,
            friction_energy_damping: world.friction_energy_damping,
            next_psi: world.next_psi,
            next_psi_nominal: world.next_psi_nominal,
            prepared_horizon: world.prepared_horizon,
            time_factor: world.time_factor,
            checks: world.checks,
            next_body_serial: world.next_body_serial,
            pending_revivals: world.pending_revivals.clone(),
            collider_bounds: world.collider_bounds.get().cloned(),
            movable_ids: Arc::clone(&world.movable_ids),
            fixed_states_valid: world.fixed_states_valid,
            fixed_query_stamps_dirty: world.fixed_query_stamps_dirty,
            any_rebuild_force_order: world.any_rebuild_force_order,
            sphere_queries: world.sphere_queries.clone(),
            broadphase: world.broadphase.clone(),
            proximity_serial: world.proximity_serial,
            failed_convex_events: world.failed_convex_events.clone(),
            exhausted_impacts: world.exhausted_impacts.clone(),
            caches: Box::new(QueryCaches {
                sphere_compounds: world.caches.sphere_compounds.clone(),
                convex_compounds: world.caches.convex_compounds.clone(),
                convex_walks: polyhedron::ConvexWalks::default(),
                poly_queue: world.caches.poly_queue.clone(),
                invalid_convex: world.caches.invalid_convex.clone(),
                poly_features: world.caches.poly_features.clone(),
                poly_serial: world.caches.poly_serial,
                surface_serial: world.caches.surface_serial,
            }),
        })
    }

    fn into_physics_world(
        self,
        pose_time_code: Arc<AtomicU64>,
        entries: Vec<Body>,
        convex_face_roots: Vec<((u32, u32), Option<f64>)>,
        body_snap_cache: Vec<Arc<BodySnapshot>>,
    ) -> PhysicsWorld {
        let collider_bounds = OnceLock::new();
        if let Some(bounds) = self.collider_bounds {
            let _ = collider_bounds.set(bounds);
        }
        let mut roots = FastMap::default();
        if !convex_face_roots.is_empty() {
            roots.extend(convex_face_roots);
        }
        PhysicsWorld {
            pose_time_code,
            inertia_cache: self.inertia_cache,
            driver: None,
            driver_commands: Vec::new(),
            bodies: BodyMap::from_index(self.body_index, entries),
            contacts: self.contacts,
            contact_partners: OnceLock::new(),
            contact_rows: Vec::new(),
            contact_pairs: Vec::new(),
            contact_members: Vec::new(),
            friction_easing: self.friction_easing,
            unit_components: OnceLock::new(),
            friction_systems: OnceLock::new(),
            core_vectors: self.core_vectors,
            friction_order: self.friction_order,
            friction_order_index: FastMap::default(),
            friction_order_dirty: true,
            friction_pairs: self.friction_pairs,
            friction_cores: self.friction_cores,
            pending_friction_disconnects: self.pending_friction_disconnects,
            deferred_friction_disconnects: self.deferred_friction_disconnects,
            transferred_friction_rows: self.transferred_friction_rows,
            friction_energy: self.friction_energy,
            friction_gap_energy: Vec::new(),
            friction_geometry: Vec::new(),
            pressure_scratch: Default::default(),
            contact_response_scratch: ContactResponseScratch::default(),
            psi_scratch: PsiScratch::default(),
            collisions: self.collisions,
            joints: self.joints,
            springs: self.springs,
            joint_order: self.joint_order,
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
            pending_revivals: self.pending_revivals,
            bounds_cache: FastMap::default(),
            collider_bounds,
            movable_ids: self.movable_ids,
            fixed_states_valid: self.fixed_states_valid,
            fixed_query_stamps_dirty: self.fixed_query_stamps_dirty,
            any_deferred_orientation: false,
            any_rebuild_force_order: self.any_rebuild_force_order,
            sphere_queries: self.sphere_queries,
            convex_face_roots: std::sync::Mutex::new(roots),
            broadphase: self.broadphase,
            proximity_serial: self.proximity_serial,
            failed_convex_events: self.failed_convex_events,
            exhausted_impacts: self.exhausted_impacts,
            caches: self.caches,
            body_snap_cache: std::sync::Mutex::new(body_snap_cache),
        }
    }
}

/// An independent in-memory checkpoint of the native Rust physics solver.
pub struct PhysicsCheckpoint {
    /// Solver metadata and caches without `!Sync` live body entries.
    world: WorldSnapshot,
    /// Per-body CoW snapshots aligned with the world's sorted body table.
    bodies: Vec<Arc<BodySnapshot>>,
    /// Lock-free copy of cached exact sphere-convex face roots (usually empty).
    convex_face_roots: Vec<((u32, u32), Option<f64>)>,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<BodySnapshot>();
    assert_send_sync::<PhysicsCheckpoint>();
};

impl PhysicsCheckpoint {
    /// Resume this checkpoint as a separate world.
    pub fn into_world(self) -> PhysicsWorld {
        let Self {
            world,
            bodies,
            convex_face_roots,
        } = self;
        let pose_time_code = Arc::new(AtomicU64::new(world.pose_time_code));
        let entries = bodies
            .into_iter()
            .map(|snap| match Arc::try_unwrap(snap) {
                Ok(owned) => owned.into_body_with_pose_clock(&pose_time_code),
                Err(shared) => shared.clone_with_pose_clock(&pose_time_code),
            })
            .collect();
        world.into_physics_world(pose_time_code, entries, convex_face_roots, Vec::new())
    }

    /// Clone a fresh physics world from this reusable checkpoint without consuming it.
    pub fn clone_world(&self) -> Result<PhysicsWorld> {
        let pose_time_code = Arc::new(AtomicU64::new(self.world.pose_time_code));
        let entries = self
            .bodies
            .iter()
            .map(|snap| snap.clone_with_pose_clock(&pose_time_code))
            .collect();
        Ok(self.world.clone().into_physics_world(
            pose_time_code,
            entries,
            self.convex_face_roots.clone(),
            self.bodies.clone(),
        ))
    }

    /// Duplicate this checkpoint.
    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            world: self.world.clone(),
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

fn same_unchanged_body(dst: &Body, src: &BodySnapshot) -> bool {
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
        && dst.motion.same_state_and_speeds(&src.motion)
}

fn same_unchanged_fixed_body(dst: &Body, src: &BodySnapshot) -> bool {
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
        && dst.clock_revision == src.clock_revision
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
    src: &BodySnapshot,
    pose_time_code: &Arc<AtomicU64>,
) {
    if same_unchanged_fixed_body(dst, src) {
        return;
    }
    if dst.sleeping && src.sleeping && same_unchanged_body(dst, src) {
        dst.motion.restore_caches_from(pose_time_code, &src.motion);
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
        dst.motion.restore_from(&src.motion, pose_time_code);
    } else {
        *dst = src.clone_with_pose_clock(pose_time_code);
    }
}

fn restore_once_lock_opt_arc<T: ?Sized>(dst: &mut OnceLock<Arc<T>>, src: &Option<Arc<T>>) {
    match (dst.get_mut(), src.as_ref()) {
        (Some(d), Some(s)) => {
            if !Arc::ptr_eq(d, s) {
                *d = Arc::clone(s);
            }
        }
        (None, Some(s)) => {
            let _ = dst.set(Arc::clone(s));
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
    dst: &mut BTreeSet<K>,
    src: &BTreeSet<K>,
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
        let world = WorldSnapshot::from_world(self)?;
        let live = self.bodies.as_slice();
        let mut cache = self.body_snap_cache.lock().unwrap();
        let mut bodies = Vec::with_capacity(live.len());
        let same_layout = cache.len() == live.len()
            && cache
                .iter()
                .zip(live)
                .all(|(snap, body)| snap.id == body.id);
        if same_layout {
            for (slot, body) in cache.iter_mut().zip(live) {
                if slot.matches(body) {
                    bodies.push(Arc::clone(slot));
                } else {
                    let fresh = Arc::new(BodySnapshot::from_body(body));
                    *slot = Arc::clone(&fresh);
                    bodies.push(fresh);
                }
            }
        } else {
            for body in live {
                bodies.push(Arc::new(BodySnapshot::from_body(body)));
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
        self.pose_time_code
            .store(src.pose_time_code, Ordering::Relaxed);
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
                .all(|(d, s)| d.id == s.id)
        {
            for (dst_body, src_snap) in self
                .bodies
                .as_mut_slice()
                .iter_mut()
                .zip(&checkpoint.bodies)
            {
                restore_body_in_place(dst_body, src_snap, &self.pose_time_code);
            }
        } else {
            body_layout_changed = true;
            self.bodies
                .retain(|id, _| src.body_index.contains_key(id));
            for src_snap in &checkpoint.bodies {
                let id = src_snap.id;
                if let Some(dst_body) = self.bodies.get_mut(&id) {
                    restore_body_in_place(dst_body, src_snap, &self.pose_time_code);
                } else {
                    self.bodies
                        .insert(id, src_snap.clone_with_pose_clock(&self.pose_time_code));
                }
            }
        }
        // A removed body can return under the same ID with a different fixed flag.
        // Restoring its fields in place bypasses BodyMap::insert's slot rebuild.
        self.bodies.restore_movable_slots(&src.body_index);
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
        restore_once_lock_opt_arc(&mut self.collider_bounds, &src.collider_bounds);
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        BodyParameters, DeltaTime,
        world::{BodyDefinition, WorldConfig, collision::CollisionMesh},
    };

    fn test_world() -> PhysicsWorld {
        let floor = Arc::new(
            CollisionMesh::new(
                &[[-10., 0., -10.], [10., 0., -10.], [0., 0., 10.]],
                &[[0, 1, 2]],
            )
            .unwrap(),
        );
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        world
            .insert(BodyDefinition {
                id: 1,
                body: BodyParameters::default(),
                shape: Shape::TriangleMesh(floor),
                material: Material {
                    friction: 0.5,
                    elasticity: 0.2,
                },
                fixed: true,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        world
            .insert(BodyDefinition {
                id: 2,
                body: BodyParameters {
                    position: [0., 2., 0.],
                    velocity: [1.5, 0., -0.5],
                    angular_velocity: [0.5, -1.0, 0.25],
                    mass: 2.0,
                    ..Default::default()
                },
                shape: Shape::Sphere(0.5),
                material: Material {
                    friction: 0.4,
                    elasticity: 0.3,
                },
                fixed: false,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        world
            .insert(BodyDefinition {
                id: 3,
                body: BodyParameters {
                    position: [4., 2., 0.],
                    mass: 1.5,
                    ..Default::default()
                },
                shape: Shape::Sphere(0.5),
                material: Material {
                    friction: 0.4,
                    elasticity: 0.3,
                },
                fixed: false,
                frozen: true,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        world
    }

    fn body_state_bits(world: &PhysicsWorld, id: u32) -> ([u64; 3], [u64; 4], [u32; 3], [u32; 3]) {
        let b = world.body(id).unwrap();
        (
            b.position.map(f64::to_bits),
            b.orientation.map(f64::to_bits),
            b.velocity.map(f32::to_bits),
            b.angular_velocity.map(f32::to_bits),
        )
    }

    #[test]
    fn shared_checkpoint_restores_and_clones_bit_exact_across_threads() {
        let mut world = test_world();
        let dt = DeltaTime::from_millis(10.0).unwrap();
        for _ in 0..8 {
            world.advance(dt).unwrap();
        }
        // Populate pose caches before taking the checkpoint.
        let now = world.progress().time_seconds;
        let _ = world.body(2).unwrap().object_pose(now);
        let _ = world.body(3).unwrap().object_pose(now);
        let checkpoint = world.checkpoint().unwrap();

        // Advance reference world from the checkpoint.
        let mut expected = checkpoint.clone_world().unwrap();
        for _ in 0..12 {
            expected.advance(dt).unwrap();
        }
        let expected_active = body_state_bits(&expected, 2);
        let expected_sleeping = body_state_bits(&expected, 3);

        // Concurrently clone and restore from the same `&PhysicsCheckpoint`.
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let cp = &checkpoint;
                scope.spawn(move || {
                    let mut cloned = cp.clone_world().unwrap();
                    for _ in 0..12 {
                        cloned.advance(dt).unwrap();
                    }
                    assert_eq!(body_state_bits(&cloned, 2), expected_active);
                    assert_eq!(body_state_bits(&cloned, 3), expected_sleeping);

                    // Restore in-place over diverged state (exercising fixed & sleeping fast skips).
                    cloned.restore_checkpoint(cp).unwrap();
                    for _ in 0..12 {
                        cloned.advance(dt).unwrap();
                    }
                    assert_eq!(body_state_bits(&cloned, 2), expected_active);
                    assert_eq!(body_state_bits(&cloned, 3), expected_sleeping);
                });
            }
        });

        // Verify `into_world` uniquely-owned unwrap path also matches bit-for-bit.
        let mut resumed = checkpoint.into_world();
        for _ in 0..12 {
            resumed.advance(dt).unwrap();
        }
        assert_eq!(body_state_bits(&resumed, 2), expected_active);
        assert_eq!(body_state_bits(&resumed, 3), expected_sleeping);
    }
}
