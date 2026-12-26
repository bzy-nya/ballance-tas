//! Multi-body rigid collision world, PSI scheduler, and constraint solver.
mod broadphase;
#[cfg(test)]
mod cache_tests;
mod ccd;
mod checkpoint;
pub use checkpoint::PhysicsCheckpoint;
pub mod collision;
mod constraints;
mod contacts;
mod driver;
pub use driver::{DriverBody, DriverOutput, PhysicsDriver, WorldCommand};
mod events;
mod friction;
mod friction_cores;
mod hull;
mod impact;
mod lcp;
mod ledge_order;
mod mass;
pub use mass::{InertiaCache, InertiaImage};
pub(crate) mod math;
mod mindist;
mod mindist_rescue;
mod motion;
pub use motion::IntegrationState;
mod poly_query;
mod polyhedron;
#[cfg(feature = "physics-profile")]
pub mod profiling;
mod proximity;
mod psi;
mod sleep;
mod trace;
mod types;

pub use constraints::{BallJoint, JointDefinition, JointKind, Spring};
pub use types::{
    Body, BodyDefinition, CollisionEvent, ConstraintId, Contact, ContactKey, ContactRegion,
    Material, PhysicsProgress, Shape, WorldConfig,
};

use super::numerics::{Extended, add_single, load, spill_double};
use super::rotation::AngularSpeedLimit;
use super::{BodyParameters, ForceController};
use crate::DeltaTime;
use crate::{Error, Result};
use constraints::Joint;
use events::{EventQueue, QueryCaches, QueryContext, ScheduledEvent};
use math::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, OnceLock};
use types::{
    BodyMap, BoundsPose, COLLISION_DISTANCE, ContactMap, ContactResponseScratch, CowFastMap,
    PsiScratch,
    FastMap, FastSet, body_pair_mut, bounds_pose, next_body_epoch,
    stored_gravity_length, with_triangle_scratch,
};

pub struct PhysicsWorld {
    pose_time_code: Arc<AtomicU64>,
    inertia_cache: std::sync::Arc<InertiaCache>,
    driver: Option<Box<dyn PhysicsDriver>>,
    driver_commands: Vec<WorldCommand>,
    bodies: BodyMap,
    contacts: ContactMap,
    contact_partners: OnceLock<FastMap<u32, Vec<u32>>>,
    contact_rows: Vec<Contact>,
    contact_pairs: Vec<(u32, u32)>,
    contact_members: Vec<u32>,
    friction_easing: FastMap<(u32, u32), u8>,
    unit_components: std::sync::OnceLock<Vec<Vec<u32>>>,
    friction_systems: OnceLock<friction::FrictionSystems>,
    core_vectors: friction_cores::CoreVectors,
    friction_order: Vec<ContactKey>,
    friction_order_index: FastMap<ContactKey, usize>,
    friction_order_dirty: bool,
    friction_pairs: Vec<(u32, u32)>,
    friction_cores: Vec<u32>,
    pending_friction_disconnects: BTreeSet<(u32, u32)>,
    deferred_friction_disconnects: BTreeSet<(u32, u32)>,
    transferred_friction_rows: BTreeMap<(u32, u32), Vec<ContactKey>>,
    friction_energy: FastMap<(u32, u32), friction::PairEnergy>,
    friction_gap_energy: Vec<((u32, u32), f32)>,
    friction_geometry: Vec<(ContactKey, friction::ContactGeometry)>,
    pressure_scratch: friction::PressureScratch,
    contact_response_scratch: ContactResponseScratch,
    psi_scratch: PsiScratch,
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
    event_queue: EventQueue,
    time_factor: f32,
    checks: u16,
    next_body_serial: u64,
    pending_revivals: Vec<u32>,
    bounds_cache: FastMap<u32, (BoundsPose, Aabb)>,
    collider_bounds: OnceLock<Arc<contacts::FixedColliders>>,
    movable_ids: Arc<Vec<u32>>,
    fixed_states_valid: bool,
    fixed_query_stamps_dirty: bool,
    any_deferred_orientation: bool,
    any_rebuild_force_order: bool,
    sphere_queries: CowFastMap<(u32, u32), proximity::Queries>,
    convex_face_roots: std::sync::Mutex<FastMap<(u32, u32), Option<f64>>>,
    broadphase: broadphase::Broadphase,
    proximity_serial: u64,
    failed_convex_events: Vec<polyhedron::LedgePair>,
    exhausted_impacts: Vec<ContactKey>,
    caches: Box<QueryCaches>,
    body_snap_cache: std::sync::Mutex<Vec<Arc<checkpoint::BodySnapshot>>>,
}

impl PhysicsWorld {
    pub fn new(config: WorldConfig) -> Result<Self> {
        let WorldConfig {
            gravity,
            psi_seconds: psi,
            time_factor,
            random_seed,
            initial_average_delta,
        } = config;
        if gravity.iter().any(|v| !v.is_finite())
            || !psi.is_finite()
            || psi <= 0.0
            || !time_factor.is_finite()
            || time_factor < 0.0
        {
            return Err(Error("invalid physics world clock or gravity".into()));
        }
        // IVP_Environment stores the x87 quotient as f64 (0x1001325e).
        let inverse_psi = spill_double(load(1.) / load(psi));
        // The standard gravity controller separately stores f32 values.
        let environment_gravity = if gravity == [0., -9.81, 0.] {
            [0., -9.81, 0.]
        } else {
            gravity.map(f64::from)
        };
        Ok(Self {
            pose_time_code: Arc::new(AtomicU64::new(1)),
            inertia_cache: Default::default(),
            driver: None,
            driver_commands: vec![],
            bodies: BodyMap::default(),
            contacts: ContactMap::default(),
            contact_partners: OnceLock::new(),
            contact_rows: Vec::new(),
            contact_pairs: Vec::new(),
            contact_members: Vec::new(),
            friction_easing: FastMap::default(),
            friction_systems: Default::default(),
            unit_components: Default::default(),
            core_vectors: Default::default(),
            friction_order: Vec::new(),
            friction_order_index: FastMap::default(),
            friction_order_dirty: false,
            friction_pairs: Vec::new(),
            friction_cores: Vec::new(),
            pending_friction_disconnects: BTreeSet::new(),
            deferred_friction_disconnects: BTreeSet::new(),
            transferred_friction_rows: BTreeMap::new(),
            friction_energy: FastMap::default(),
            friction_gap_energy: Vec::new(),
            friction_geometry: Vec::new(),
            collisions: Vec::new(),
            joints: BTreeMap::new(),
            springs: BTreeMap::new(),
            joint_order: None,
            pressure_scratch: friction::PressureScratch::default(),
            contact_response_scratch: ContactResponseScratch::default(),
            psi_scratch: PsiScratch::default(),
            next_constraint: 0,
            clock: PhysicsProgress {
                time_seconds: 0.0,
                last_psi_seconds: 0.0,
                psi_steps: 0,
                averaged_delta_ms: initial_average_delta.millis(),
                last_physics_delta_seconds: 0.0,
            },
            random_seed,
            gravity,
            environment_gravity,
            gravity_length: stored_gravity_length(environment_gravity),
            psi,
            inverse_psi,
            angular_speed_limit: AngularSpeedLimit::new(inverse_psi),
            // IVP_Environment::set_delta_PSI_time stores the coefficient
            // for every friction pair to read (retail 0x100130e2).
            friction_energy_damping: super::numerics::friction_energy_damping(psi),
            next_psi: 0.0,
            next_psi_nominal: 0.0,
            prepared_horizon: None,
            event_queue: EventQueue::default(),
            time_factor,
            checks: 10,
            next_body_serial: 0,
            pending_revivals: Vec::new(),
            bounds_cache: FastMap::default(),
            collider_bounds: OnceLock::new(),
            movable_ids: Arc::default(),
            fixed_states_valid: true,
            fixed_query_stamps_dirty: false,
            any_deferred_orientation: false,
            any_rebuild_force_order: false,
            sphere_queries: CowFastMap::default(),
            convex_face_roots: std::sync::Mutex::new(FastMap::default()),
            broadphase: Default::default(),
            proximity_serial: 0,
            failed_convex_events: Vec::new(),
            exhausted_impacts: Vec::new(),
            caches: Box::default(),
            body_snap_cache: std::sync::Mutex::new(Vec::new()),
        })
    }
    #[inline]
    pub fn set_inertia_cache(&mut self, cache: Arc<InertiaCache>) {
        self.inertia_cache = cache;
    }

    /// Read the current solver clock and the most recent effective step duration.
    pub fn progress(&self) -> PhysicsProgress {
        self.clock
    }

    pub fn bodies(&self) -> impl Iterator<Item = &Body> {
        self.bodies.values()
    }
    /// Iterate all movable bodies in stable ID order, including sleeping bodies.
    pub fn movable_bodies(&self) -> impl Iterator<Item = &Body> {
        self.bodies
            .movable_slots()
            .iter()
            .map(|&slot| self.bodies.by_slot(slot))
    }
    /// Iterate movable bodies whose poses are ready to publish to a scene.
    pub fn awake_bodies(&self) -> impl Iterator<Item = &Body> {
        self.movable_bodies().filter(|b| !b.sleeping)
    }
    pub fn body(&self, id: u32) -> Result<&Body> {
        self.bodies
            .get(&id)
            .ok_or_else(|| Error(format!("missing physics body {id}")))
    }
    pub fn collisions(&self) -> &[CollisionEvent] {
        &self.collisions
    }
    /// Supply the 32-bit CK3dEntity address from a native host before
    /// creating sphere mindists. Standalone worlds use their entity handles.
    pub fn set_entity_address(&mut self, id: u32, address: u32) -> Result<()> {
        let body = self
            .bodies
            .get_mut(&id)
            .ok_or_else(|| Error("missing physics entity".into()))?;
        if body.entity_address != address {
            body.entity_address = address;
            body.query_revision += 1;
            self.prepared_horizon = None;
            self.event_queue.mark_body_dirty(id);
        }
        Ok(())
    }
    /// Supply native sphere addresses for collision ordering without exposing a scene to the world.
    pub fn bind_sphere_addresses<E>(
        &mut self,
        mut lookup: impl FnMut(u32) -> std::result::Result<Option<u32>, E>,
    ) -> std::result::Result<(), E> {
        let mut updated = Vec::new();
        for body in self
            .bodies
            .values_mut()
            .filter(|body| matches!(body.shape, Shape::Sphere(_)))
        {
            if let Some(address) = lookup(body.id)?
                && body.entity_address != address
            {
                body.entity_address = address;
                body.query_revision += 1;
                self.prepared_horizon = None;
                updated.push(body.id);
            }
        }
        for id in updated {
            self.event_queue.mark_body_dirty(id);
        }
        Ok(())
    }
    pub fn contacts(&self) -> impl Iterator<Item = &Contact> {
        self.contacts.values()
    }
    pub fn insert(&mut self, definition: BodyDefinition) -> Result<()> {
        self.prepared_horizon = None;
        let command = self
            .driver
            .as_ref()
            .map(|_| WorldCommand::Insert(definition.clone()));
        let BodyDefinition {
            id,
            body,
            shape,
            material,
            fixed,
            frozen,
            collision_enabled,
            group,
        } = definition;
        material.validate()?;
        body.validate()?;
        if self.bodies.contains_key(&id) {
            return Err(Error("duplicate physics entity".into()));
        }
        let mut leaves = Vec::new();
        shape.leaves(&mut leaves);
        if leaves.is_empty() {
            return Err(Error("empty collision shape".into()));
        }
        for &leaf in &leaves {
            if let Shape::Sphere(r) = leaf
                && (!r.is_finite() || *r <= 0.0)
            {
                return Err(Error("invalid sphere radius".into()));
            }
        }
        let mass = if f64::from(body.mass) < 1e-8 {
            1.0
        } else {
            body.mass
        };
        let inertia = body.inertia.unwrap_or_else(|| match &shape {
            Shape::Sphere(r) => [0.4_f32 * mass * (*r as f32) * (*r as f32); 3],
            _ => self.inertia_cache.inertia(&shape, mass),
        });
        let (radius, surface_deviation) = mass::extent(&shape, [0.; 3]);
        // Creation keeps zero-time anchors until the queued revival runs.
        // The initial interpolation inverse uses the remaining PSI interval.
        let orientation = super::rotation::initial_orientation(body.orientation);
        let mut motion = motion::Motion::new(
            &body,
            inertia,
            radius,
            (self.next_psi_nominal - self.clock.time_seconds).max(f64::from(1e-10_f32)),
            Arc::clone(&self.pose_time_code),
        );
        if fixed {
            motion.cache_fixed_basis(orientation)?;
        }
        self.next_body_serial += 1;
        let convex_ledge_order =
            if leaves.len() > 1 && leaves.iter().all(|leaf| matches!(leaf, Shape::Convex(_))) {
                ledge_order::compact_ledge_order(leaves.iter().map(|leaf| leaf.local_bounds()))
            } else {
                Vec::new()
            };
        self.unit_components.take();
        self.collider_bounds.take();
        if fixed {
            self.fixed_states_valid = false;
            self.fixed_query_stamps_dirty |= collision_enabled;
        } else {
            let movable = Arc::make_mut(&mut self.movable_ids);
            let pos = movable.partition_point(|&body| body < id);
            movable.insert(pos, id);
        }
        let damping = [0., 0.1_f32].map(|extra| {
            (
                super::numerics::linear_damping_scale(
                    f64::from(body.linear_damping) + f64::from(extra),
                    self.psi,
                ),
                super::numerics::angular_damping_scale(
                    if extra == 0. {
                        body.angular_damping
                    } else {
                        body.angular_damping.map(|value| add_single(value, extra))
                    },
                    self.psi,
                ),
            )
        });
        let linear_damping_f64 = [
            super::numerics::store_double(damping[0].0),
            super::numerics::store_double(damping[1].0),
        ];
        self.bodies.insert(
            id,
            Body {
                id,
                creation_epoch: next_body_epoch(),
                entity_address: id,
                query_stamp: None,
                query_quiet: false,
                query_revision: 0,
                clock_revision: 0,
                position: body.position,
                orientation,
                velocity: body.velocity,
                angular_velocity: body.angular_velocity,
                // Even an initially moving core remains in the still list
                // until the next PSI drains the environment revival queue.
                sleeping: true,
                shape,
                material,
                fixed,
                collision_enabled,
                group,
                center_offset: [0.0; 3],
                fixed_contact_bounds: None,
                mass,
                // IVP stores these reciprocals in the core's float fields.
                // Promoting an unrounded binary64 reciprocal changes joint
                // response and impulses for unequal masses/inertias.
                inverse_mass: if fixed {
                    0.0
                } else {
                    f64::from(1.0_f32 / mass)
                },
                inverse_inertia: inertia.map(|v| {
                    if fixed {
                        0.0
                    } else {
                        f64::from(1.0_f32 / v.max(1e-10))
                    }
                }),
                surface_deviation,
                collision_radius: radius,
                convex_ledge_order: convex_ledge_order.into(),
                damping,
                linear_damping_f64,

                forces: vec![],
                rebuilt_force_count: 0,
                rebuild_force_order: false,
                movement: sleep::Movement::new(self.clock.time_seconds, self.next_body_serial),
                driver_pose: None,
                motion,
            },
        );
        self.bounds_cache.remove(&id);
        if collision_enabled {
            if fixed {
                // IVP stores the registered fixed bounds with the overlap
                // element and retains its tree node (0x1002ed26–0x1002ed2d).
                let body = self.bodies.get_mut(&id).unwrap();
                body.fixed_contact_bounds = Some(body.bounds());
            }
            self.broadphase.queue_enable(id);
        }
        if !fixed && !frozen {
            self.pending_revivals.push(id);
        }
        if let Some(command) = command {
            self.record(command);
        }
        Ok(())
    }
    /// Keep geometry in object space while integrating about the requested COM.
    pub fn set_mass_center(&mut self, id: u32, offset: V) -> Result<()> {
        if offset.iter().any(|v| !v.is_finite()) {
            return Err(Error("invalid mass center".into()));
        }
        let b = self
            .bodies
            .get_mut(&id)
            .ok_or_else(|| Error("missing physics body".into()))?;
        if !b.fixed {
            for i in 0..3 {
                let old =
                    b.center_offset[(i + 1) % 3].powi(2) + b.center_offset[(i + 2) % 3].powi(2);
                let new = offset[(i + 1) % 3].powi(2) + offset[(i + 2) % 3].powi(2);
                let inertia = 1.0 / b.inverse_inertia[i] + f64::from(b.mass) * (new - old);
                if !inertia.is_finite() || inertia <= 0.0 {
                    return Err(Error("invalid shifted inertia".into()));
                }
                b.inverse_inertia[i] = 1.0 / inertia;
            }
        }
        let position = add(b.origin(), transform(b.orientation_basis(), offset));
        self.place_mass_center(id, offset, position)
    }

    /// Physicalization supplies an IVP template center override. The surface
    /// manager's inertia is retained, independently of that center.
    pub fn override_mass_center(&mut self, id: u32, offset: V) -> Result<()> {
        use crate::numerics::{load, store_double};

        if offset.iter().any(|v| !v.is_finite()) {
            return Err(Error("invalid mass center".into()));
        }
        let b = self.body(id)?;
        let origin = b.origin();
        // transform_PSI_matrizes_core composes the original core matrix
        // (0x1000d286), then copies its translation to the anchor. mmult4
        // spills the rotated offset before adding the original translation.
        let shift = compact_vector(b.motion.core_matrix(), offset, false);
        let position = std::array::from_fn(|i| store_double(load(origin[i]) + load(shift[i])));
        self.place_mass_center(id, offset, position)
    }

    fn place_mass_center(&mut self, id: u32, offset: V, position: V) -> Result<()> {
        self.prepared_horizon = None;
        let b = self
            .bodies
            .get_mut(&id)
            .ok_or_else(|| Error("missing physics body".into()))?;
        if b.center_offset != offset {
            (b.collision_radius, b.surface_deviation) = mass::extent(&b.shape, offset);
            self.broadphase.remove(id);
            if b.collision_enabled {
                self.broadphase.queue_enable(id);
            }
            self.sphere_queries.retain(|(a, b), _| *a != id && *b != id);
            self.convex_face_roots
                .get_mut()
                .unwrap()
                .retain(|&(a, b), _| a != id && b != id);
            self.caches
                .sphere_compounds
                .retain(|(a, b), _| *a != id && *b != id);
            self.caches
                .convex_compounds
                .retain(|(a, b), _| *a != id && *b != id);
            self.caches.poly_queue.retain_body_not(id);
            self.caches
                .invalid_convex
                .retain(|pair, _| !pair.contains(id));
            self.caches.poly_features.retain_body_not(id);
            self.caches.convex_walks.remove_body(id);
            self.failed_convex_events.retain(|pair| !pair.contains(id));
            self.exhausted_impacts
                .retain(|key| key.a != id && key.b != id);
            self.event_queue.clear();
        }
        b.center_offset = offset;
        b.position = position;
        self.fixed_states_valid &= !b.fixed;
        b.reset_mass_center_motion();
        b.query_stamp = None;
        if b.fixed && b.collision_enabled {
            self.fixed_query_stamps_dirty = true;
            b.fixed_contact_bounds = Some(b.bounds());
        }
        self.collider_bounds.take();
        self.bounds_cache.remove(&id);
        self.record(WorldCommand::MassCenter(id, offset));
        Ok(())
    }
    pub fn remove(&mut self, id: u32) -> Result<()> {
        let removed = self
            .bodies
            .remove(&id)
            .ok_or_else(|| Error("missing physics body".into()))?;
        self.prepared_horizon = None;
        self.broadphase.remove(id);
        self.record(WorldCommand::Remove(id));
        self.pending_revivals.retain(|&pending| pending != id);
        if !removed.fixed {
            let movable = Arc::make_mut(&mut self.movable_ids);
            let pos = movable.binary_search(&id).unwrap();
            movable.remove(pos);
            // Deleting a movable bridge leaves its surviving neighbors in the
            // old friction system until the static controller partitions it.
            let neighbors = self
                .friction_pairs
                .iter()
                .chain(&self.pending_friction_disconnects)
                .filter_map(|&(a, b)| {
                    let other = if a == id {
                        b
                    } else if b == id {
                        a
                    } else {
                        return None;
                    };
                    (!self.bodies[&other].fixed).then_some(other)
                })
                .collect::<BTreeSet<_>>();
            if let Some(&first) = neighbors.first() {
                self.pending_friction_disconnects
                    .extend(neighbors.iter().skip(1).map(|&other| (first, other)));
            }
        }
        self.collider_bounds.take();
        self.bounds_cache.remove(&id);
        self.friction_systems.take();
        self.contact_partners.take();
        self.contacts.retain(|k, _| k.a != id && k.b != id);
        self.core_vectors.prune(
            self.contacts.values().filter(|c| c.friction.is_some()),
            &self.bodies,
        );
        self.friction_order.retain(|key| key.a != id && key.b != id);
        self.friction_order_dirty = true;
        self.friction_cores.retain(|&core| core != id);
        self.friction_pairs.retain(|&(a, b)| a != id && b != id);
        self.friction_easing.retain(|&(a, b), _| a != id && b != id);
        self.friction_energy.retain(|&(a, b), _| a != id && b != id);
        self.pending_friction_disconnects
            .retain(|&(a, b)| a != id && b != id);
        self.deferred_friction_disconnects
            .retain(|&(a, b)| a != id && b != id);
        self.transferred_friction_rows
            .retain(|&(a, b), _| a != id && b != id);
        self.sphere_queries.retain(|(a, b), _| *a != id && *b != id);
        self.convex_face_roots
            .get_mut()
            .unwrap()
            .retain(|&(a, b), _| a != id && b != id);
        self.caches
            .sphere_compounds
            .retain(|(a, b), _| *a != id && *b != id);
        self.caches
            .convex_compounds
            .retain(|(a, b), _| *a != id && *b != id);
        self.caches.convex_walks.remove_body(id);
        self.caches.poly_queue.retain_body_not(id);
        self.caches
            .invalid_convex
            .retain(|pair, _| !pair.contains(id));
        self.caches.poly_features.retain_body_not(id);
        self.failed_convex_events.retain(|pair| !pair.contains(id));
        self.exhausted_impacts
            .retain(|key| key.a != id && key.b != id);
        self.event_queue.clear();
        self.joints
            .retain(|_, j| j.anchors.a != id && j.anchors.b != id);
        self.springs
            .retain(|_, j| j.anchors.a != id && j.anchors.b != id);
        self.unit_components.take();
        self.joint_order = None;
        Ok(())
    }
    pub fn add_joint(&mut self, joint: BallJoint) -> Result<ConstraintId> {
        self.add_constraint(JointDefinition {
            anchors: joint,
            kind: JointKind::Ball,
        })
    }
    fn validate_anchors(&self, joint: &BallJoint) -> Result<()> {
        self.body(joint.a)?;
        self.body(joint.b)?;
        if joint.a == joint.b
            || joint
                .anchor_a
                .iter()
                .chain(&joint.anchor_b)
                .any(|v| !v.is_finite())
        {
            return Err(Error("invalid ball joint".into()));
        }
        Ok(())
    }
    pub fn add_constraint(&mut self, definition: JointDefinition) -> Result<ConstraintId> {
        self.validate_anchors(&definition.anchors)?;
        let valid_axis = |v: V| v.iter().all(|v| v.is_finite()) && length(v) > 1e-12;
        match &definition.kind {
            JointKind::Hinge { axis_a, axis_b } if !valid_axis(*axis_a) || !valid_axis(*axis_b) => {
                return Err(Error("invalid hinge axis".into()));
            }
            JointKind::Slider { axis_a } if !valid_axis(*axis_a) => {
                return Err(Error("invalid slider axis".into()));
            }
            _ => (),
        }
        let a = rotation(self.body(definition.anchors.a)?.orientation);
        let b = rotation(self.body(definition.anchors.b)?.orientation);
        let relative = std::array::from_fn(|i| {
            std::array::from_fn(|j| (0..3).map(|k| a[k][i] * b[k][j]).sum())
        });
        let id = self.constraint_id()?;
        if self.driver.is_some() {
            self.record(WorldCommand::Joint(id, definition.clone()));
        }
        self.joints.insert(
            id,
            Joint {
                anchors: definition.anchors,
                kind: definition.kind,
                relative,
                script_frames: None,
                limits: None,
            },
        );
        self.unit_components.take();
        self.joint_order = None;
        Ok(id)
    }
    pub fn add_script_constraint(
        &mut self,
        mut definition: JointDefinition,
        world_axis: Option<(V, V)>,
    ) -> Result<ConstraintId> {
        let a = definition.anchors.a;
        let b = definition.anchors.b;
        self.validate_anchors(&definition.anchors)?;
        let frames = world_axis.map(|(anchor, axis)| {
            let (frames, [anchor_a, anchor_b]) =
                self.script_axis_frames(&definition.anchors, anchor, axis);
            definition.anchors.anchor_a = anchor_a;
            definition.anchors.anchor_b = anchor_b;
            frames
        });
        let id = self.add_constraint(definition)?;
        if let Some(frames) = frames {
            self.joints.get_mut(&id).unwrap().script_frames = Some(frames);
        } else {
            let matrix = |id| self.bodies[&id].motion.core_matrix();
            let (a, b) = (matrix(a), matrix(b));
            self.joints
                .get_mut(&id)
                .unwrap()
                .initialize_script_frame(a, b);
        }
        Ok(id)
    }
    pub fn add_spring(&mut self, spring: Spring) -> Result<ConstraintId> {
        self.validate_anchors(&spring.anchors)?;
        if [
            spring.rest_length,
            spring.stiffness,
            spring.damping,
            spring.global_damping,
        ]
        .iter()
        .any(|v| !v.is_finite() || *v < 0.0)
        {
            return Err(Error("invalid spring parameters".into()));
        }
        let id = self.constraint_id()?;
        if self.driver.is_some() {
            self.record(WorldCommand::Spring(id, spring.clone()));
        }
        self.springs.insert(id, spring);
        self.unit_components.take();
        self.joint_order = None;
        Ok(id)
    }
    fn constraint_id(&mut self) -> Result<ConstraintId> {
        self.next_constraint = self
            .next_constraint
            .checked_add(1)
            .ok_or_else(|| Error("constraint identity overflow".into()))?;
        Ok(ConstraintId(self.next_constraint))
    }
    pub fn remove_constraint(&mut self, id: ConstraintId) {
        self.record(WorldCommand::RemoveConstraint(id));
        self.joints.remove(&id);
        self.springs.remove(&id);
        self.unit_components.take();
        self.joint_order = None;
    }
    pub fn has_constraint(&self, id: ConstraintId) -> bool {
        self.joints.contains_key(&id) || self.springs.contains_key(&id)
    }
    pub fn constraint_count(&self) -> usize {
        self.joints.len() + self.springs.len()
    }
    pub fn set_constraint_limits(
        &mut self,
        id: ConstraintId,
        lower: f64,
        upper: f64,
    ) -> Result<()> {
        if !lower.is_finite() || !upper.is_finite() || lower > upper {
            return Err(Error("invalid constraint limits".into()));
        }
        let joint = self
            .joints
            .get_mut(&id)
            .ok_or_else(|| Error("missing joint".into()))?;
        if !matches!(
            joint.kind,
            JointKind::Hinge { .. } | JointKind::Slider { .. }
        ) {
            return Err(Error("only hinge and slider have axis limits".into()));
        }
        joint.limits = Some((lower, upper));
        self.record(WorldCommand::Limits(id, lower, upper));
        Ok(())
    }
    pub fn ensure_in_simulation(&mut self, id: u32) -> Result<()> {
        let body = self
            .bodies
            .get_mut(&id)
            .ok_or_else(|| Error(format!("missing physics body {id}")))?;
        if self.driver.is_none() {
            // IVP_Real_Object::ensure_in_simulation (0x1000a460)
            // queues a sleeping core, or resets the awake core's clocks.
            if !body.fixed && body.sleeping {
                if !self.pending_revivals.contains(&id) {
                    self.pending_revivals.push(id);
                }
            } else {
                body.movement.reset_reference_times(self.clock.time_seconds);
            }
        }
        self.record(WorldCommand::Wake(id));
        Ok(())
    }

    pub fn wake(&mut self, id: u32) -> Result<()> {
        let body = self.body(id)?;
        let fixed = body.fixed;
        let sleeping = body.sleeping;
        self.pending_revivals.retain(|&pending| pending != id);
        self.record(WorldCommand::Wake(id));
        if fixed {
            return Ok(());
        }
        if !sleeping {
            // EnsureInSimulation advances the awake target's reference
            // clocks without changing any core's movement classification.
            self.bodies
                .get_mut(&id)
                .unwrap()
                .movement
                .reset_reference_times(self.clock.time_seconds);
            return Ok(());
        }
        self.prepared_horizon = None;
        let mut connected = BTreeSet::from([id]);
        loop {
            let old = connected.len();
            for k in self.contacts.keys() {
                if connected.contains(&k.a) || connected.contains(&k.b) {
                    for b in [k.a, k.b] {
                        if !self.bodies[&b].fixed {
                            connected.insert(b);
                        }
                    }
                }
            }
            for j in self
                .joints
                .values()
                .map(|j| &j.anchors)
                .chain(self.springs.values().map(|j| &j.anchors))
            {
                if connected.contains(&j.a) || connected.contains(&j.b) {
                    for b in [j.a, j.b] {
                        if !self.bodies[&b].fixed {
                            connected.insert(b);
                        }
                    }
                }
            }
            if old == connected.len() {
                break;
            }
        }
        // Revival removes a sleeping unit from the still list and prepends it
        // to the moving list (0x10011f80). Creation order is no longer its
        // scheduling order after authored groups revive their frozen bodies.
        let revived = connected
            .iter()
            .any(|id| !self.bodies[id].fixed && self.bodies[id].sleeping);
        if revived {
            self.next_body_serial += 1;
        }
        let mut connected: Vec<_> = connected.into_iter().collect();
        connected.sort_by_key(|id| std::cmp::Reverse(self.bodies[id].movement.unit_rank));
        for id in connected {
            let b = self.bodies.get_mut(&id).unwrap();
            if !b.fixed {
                if b.sleeping {
                    self.broadphase.queue_revival(id);
                }
                if revived {
                    b.movement.serial = self.next_body_serial;
                }
                b.sleeping = false;
                b.movement.revive(self.clock.time_seconds);
            }
        }
        Ok(())
    }
    pub fn force(&mut self, id: u32, force: ForceController) -> Result<()> {
        if self.has_force(id, force.id) {
            return force.validate();
        }
        self.attach_force(id, force)
    }

    /// Install one controller per activation. Multiple callbacks queued by
    /// the same block before a body exists keep separate IVP controllers.
    pub fn attach_force(&mut self, id: u32, force: ForceController) -> Result<()> {
        force.validate()?;
        let b = self
            .bodies
            .get_mut(&id)
            .ok_or_else(|| Error("force target is not physicalized".into()))?;
        b.forces.push(force);
        self.record(WorldCommand::Force(id, force));
        Ok(())
    }
    pub fn remove_force(&mut self, id: u32, handle: u32) -> Result<()> {
        let b = self
            .bodies
            .get_mut(&id)
            .ok_or_else(|| Error("force target is not physicalized".into()))?;
        // The block stores only the last controller returned to it.
        if let Some(index) = b.forces.iter().rposition(|f| f.id == handle) {
            b.forces.remove(index);
            if index < b.rebuilt_force_count {
                b.rebuilt_force_count -= 1;
            }
        }
        self.record(WorldCommand::RemoveForce(id, handle));
        Ok(())
    }
    pub fn has_force(&self, id: u32, handle: u32) -> bool {
        self.bodies
            .get(&id)
            .is_some_and(|b| b.forces.iter().any(|f| f.id == handle))
    }
    pub fn impulse(&mut self, id: u32, point: V, impulse: V) -> Result<()> {
        self.prepared_horizon = None;
        if point.iter().chain(&impulse).any(|v| !v.is_finite()) {
            return Err(Error("non-finite impulse".into()));
        }
        self.wake(id)?;
        self.bodies.get_mut(&id).unwrap().push(point, impulse);
        self.record(WorldCommand::Impulse(id, point, impulse));
        Ok(())
    }
    pub fn set_globals(&mut self, gravity: [f32; 3], factor: f32) -> Result<()> {
        if gravity.iter().any(|v| !v.is_finite()) || !factor.is_finite() || factor < 0.0 {
            return Err(Error("invalid physics globals".into()));
        }
        self.record(WorldCommand::Globals(gravity));
        self.gravity = gravity;
        self.environment_gravity = gravity.map(f64::from);
        self.gravity_length = stored_gravity_length(self.environment_gravity);
        self.time_factor = factor;
        Ok(())
    }
    /// Inspect the rest-check countdown and its generator without advancing either.
    #[cfg(feature = "physics-trace")]
    pub fn movement_schedule(&self) -> (u16, u32) {
        (self.checks, self.random_seed)
    }
    /// Restore the pending movement checks and random sequence at a replay anchor.
    pub fn set_movement_schedule(&mut self, checks_remaining: u16, random_seed: u32) {
        self.checks = checks_remaining;
        self.random_seed = random_seed;
    }
    /// Explicitly reset the manager clock and smoothed delta, retaining bodies.
    /// Callers choose whether and at which execution phase to request this.
    pub fn reset_simulation_clock(&mut self, delta: DeltaTime) {
        let old_time = self.clock.time_seconds;
        let old_last_psi = self.clock.last_psi_seconds;
        let rebase = old_time != 0.0 || old_last_psi != 0.0;
        self.prepared_horizon = None;
        self.event_queue.clear();
        self.caches.convex_walks.clear();
        self.convex_face_roots.get_mut().unwrap().clear();
        // Cached roots use the previous absolute clock and PSI horizon.
        for query in self.sphere_queries.values_mut() {
            if rebase {
                query.rebase_clock(old_time);
            } else {
                query.sweep_cache.invalidate();
                for tracked in query.tracked.values_mut() {
                    tracked.invalidate_predictions();
                }
            }
        }
        if rebase {
            for body in self.bodies.values_mut() {
                body.motion.rebase_clock(old_time);
                body.movement.rebase_clock(old_time);
                body.query_stamp = None;
            }
            self.fixed_query_stamps_dirty = true;
            self.broadphase.rebase_clock(old_time);
            for contact in self.contacts.values_mut() {
                contact.first_seen = (contact.first_seen - old_time).min(0.0);
                contact.last_seen = (contact.last_seen - old_time).min(0.0);
                if let Some(friction) = &mut contact.friction {
                    friction.rebase_clock(old_time);
                }
            }
            self.caches.poly_queue.rebase_clock(old_time);
            for compound in self.caches.sphere_compounds.values_mut() {
                compound.rebase_clock(old_time);
            }
            for compound in self.caches.convex_compounds.values_mut() {
                compound.rebase_clock(old_time);
            }
        }
        // The manager resets the event queue's base, retaining the queued
        // f32 offset. Replacing it with an unrounded PSI interval moves a PSI
        // just before an exact frame boundary and advances newly created bodies
        // one input frame late.
        self.next_psi = f64::from((self.next_psi - old_last_psi) as f32);
        self.next_psi_nominal = self.psi;
        self.clock.time_seconds = 0.0;
        self.clock.last_psi_seconds = 0.0;
        self.clock.psi_steps = 0;
        self.clock.averaged_delta_ms = delta.millis();
        self.begin_pose_time_code();
        self.record(WorldCommand::ResetClock);
    }
}
