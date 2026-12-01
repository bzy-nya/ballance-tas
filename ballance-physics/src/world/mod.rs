//! Functional multi-body collision world. This is the first contact solver;
//! bitwise compatibility with IVP's impact/friction implementation is pending.
mod ccd;
mod checkpoint;
pub use checkpoint::PhysicsCheckpoint;
mod broadphase;
pub mod collision;
mod constraints;
mod friction;
mod friction_cores;
mod lcp;
mod impact;
mod hull;
mod ledge_order;
mod motion;
mod sleep;
mod mass;
pub use mass::{InertiaCache, InertiaImage};
mod mindist;
mod mindist_rescue;
mod proximity;
mod polyhedron;
mod poly_query;
#[cfg(feature = "physics-profile")]
pub mod profiling;
mod trace;
pub use motion::IntegrationState;
pub(crate) mod math;
use constraints::Joint;
pub use constraints::{BallJoint, JointDefinition, JointKind, Spring};

use super::numerics::{
    Extended, add_scaled_single, add_single, load, mul, spill_double, square_root,
    store_single,
};
use super::rotation::AngularSpeedLimit;
use super::{BodyParameters, ForceController};
use crate::DeltaTime;
use crate::{Error, Result};
use collision::CollisionMesh;
use math::*;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub(super) struct FxHasher(u64);

impl Hasher for FxHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517cc1b727220a95);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(i)).wrapping_mul(0x517cc1b727220a95);
    }
    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.0 = (self.0.rotate_left(5) ^ i).wrapping_mul(0x517cc1b727220a95);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.0 = (self.0.rotate_left(5) ^ (i as u64)).wrapping_mul(0x517cc1b727220a95);
    }
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

pub(super) type FastMap<K, V> = HashMap<K, V, BuildHasherDefault<FxHasher>>;
pub(super) type FastSet<K> = HashSet<K, BuildHasherDefault<FxHasher>>;

thread_local! {
    static TRIANGLE_SCRATCH: std::cell::Cell<Vec<collision::Triangle>> = const { std::cell::Cell::new(Vec::new()) };
}

pub(super) fn with_triangle_scratch<R>(f: impl FnOnce(&mut Vec<collision::Triangle>) -> R) -> R {
    TRIANGLE_SCRATCH.with(|cell| {
        let mut buf = cell.take();
        buf.clear();
        let result = f(&mut buf);
        buf.clear();
        cell.set(buf);
        result
    })
}

const DENSE_BODY_LIMIT: u32 = 65_536;

/// Contiguous, ID-sorted body storage with O(1) dense lookup for runtime IDs.
#[derive(Debug, Clone, Default)]
pub(super) struct BodyMap {
    entries: Vec<Body>,
    index: Vec<u32>,
    overflow: FastMap<u32, usize>,
}

impl BodyMap {
    #[inline]
    fn slot(&self, id: u32) -> Option<usize> {
        if id < DENSE_BODY_LIMIT {
            let slot = *self.index.get(id as usize)?;
            (slot != u32::MAX).then_some(slot as usize)
        } else {
            self.overflow.get(&id).copied()
        }
    }

    fn set_slot(&mut self, id: u32, slot: usize) {
        if id < DENSE_BODY_LIMIT {
            let idx = id as usize;
            if idx >= self.index.len() {
                self.index.resize(idx + 1, u32::MAX);
            }
            self.index[idx] = slot as u32;
        } else {
            self.overflow.insert(id, slot);
        }
    }

    fn clear_slot(&mut self, id: u32) {
        if id < DENSE_BODY_LIMIT {
            if let Some(slot) = self.index.get_mut(id as usize) {
                *slot = u32::MAX;
            }
        } else {
            self.overflow.remove(&id);
        }
    }

    #[inline]
    pub(super) fn get(&self, &id: &u32) -> Option<&Body> {
        let slot = self.slot(id)?;
        self.entries.get(slot)
    }

    #[inline]
    pub(super) fn get_key_value(&self, &id: &u32) -> Option<(&u32, &Body)> {
        let body = self.get(&id)?;
        Some((&body.id, body))
    }

    #[inline]
    pub(super) fn get_mut(&mut self, &id: &u32) -> Option<&mut Body> {
        let slot = self.slot(id)?;
        self.entries.get_mut(slot)
    }

    #[inline]
    pub(super) fn contains_key(&self, id: &u32) -> bool {
        self.slot(*id).is_some()
    }

    #[inline]
    pub(super) fn values(&self) -> std::slice::Iter<'_, Body> {
        self.entries.iter()
    }

    #[inline]
    pub(super) fn values_mut(&mut self) -> std::slice::IterMut<'_, Body> {
        self.entries.iter_mut()
    }

    #[inline]
    pub(super) fn iter(&self) -> impl Iterator<Item = (&u32, &Body)> {
        self.entries.iter().map(|b| (&b.id, b))
    }

    #[inline]
    pub(super) fn as_slice(&self) -> &[Body] {
        &self.entries
    }

    #[inline]
    pub(super) fn as_mut_slice(&mut self) -> &mut [Body] {
        &mut self.entries
    }

    pub(super) fn insert(&mut self, id: u32, body: Body) -> Option<Body> {
        if let Some(slot) = self.slot(id) {
            return Some(std::mem::replace(&mut self.entries[slot], body));
        }
        let pos = self.entries.partition_point(|b| b.id < id);
        self.entries.insert(pos, body);
        for slot in pos..self.entries.len() {
            let entry_id = self.entries[slot].id;
            self.set_slot(entry_id, slot);
        }
        None
    }

    pub(super) fn remove(&mut self, &id: &u32) -> Option<Body> {
        let slot = self.slot(id)?;
        let removed = self.entries.remove(slot);
        self.clear_slot(id);
        for i in slot..self.entries.len() {
            let entry_id = self.entries[i].id;
            self.set_slot(entry_id, i);
        }
        Some(removed)
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&u32, &mut Body) -> bool) {
        let mut write = 0;
        for read in 0..self.entries.len() {
            let id = self.entries[read].id;
            if keep(&id, &mut self.entries[read]) {
                if write != read {
                    self.entries.swap(write, read);
                }
                write += 1;
            } else {
                self.clear_slot(id);
            }
        }
        if write < self.entries.len() {
            self.entries.truncate(write);
            for slot in 0..self.entries.len() {
                let entry_id = self.entries[slot].id;
                self.set_slot(entry_id, slot);
            }
        }
    }

    #[inline]
    pub(super) fn pair_mut(&mut self, a: u32, b: u32) -> (&mut Body, &mut Body) {
        let ia = self.slot(a).expect("missing first body");
        let ib = self.slot(b).expect("missing second body");
        assert_ne!(ia, ib, "duplicate body pair");
        if ia < ib {
            let (left, right) = self.entries.split_at_mut(ib);
            (&mut left[ia], &mut right[0])
        } else {
            let (left, right) = self.entries.split_at_mut(ia);
            (&mut right[0], &mut left[ib])
        }
    }
}

impl std::ops::Index<&u32> for BodyMap {
    type Output = Body;
    #[inline]
    fn index(&self, id: &u32) -> &Self::Output {
        self.get(id).expect("missing physics body")
    }
}
mod driver;
pub use driver::{DriverBody, DriverOutput, PhysicsDriver, WorldCommand};

// Physics_RT starts collision events before the geometric surfaces intersect.
// Keep this separate from the wider distance used to retain existing contacts.
const COLLISION_DISTANCE: f64 = 0.01_f32 as f64;

fn stored_gravity_length(gravity: V) -> f32 {
    // set_gravity stores the x87 length (0x1000dd20) to env+0xf0
    // at 0x100136c4. The warm pressure check reads that f32 at 0x100360e6.
    let [x, y, z] = gravity.map(load);
    store_single(square_root((mul(x, x) + mul(y, y)) + mul(z, z)))
}

#[derive(Debug, Clone, Copy)]
pub struct Material {
    pub friction: f32,
    /// Fraction of normal impact energy retained by this material. The pair's
    /// energy fraction is the product; its velocity ratio is the square root.
    pub elasticity: f32,
}
impl Material {
    fn validate(self) -> Result<()> {
        if !self.friction.is_finite()
            || self.friction < 0.0
            || !self.elasticity.is_finite()
            || !(0.0..=1.0).contains(&self.elasticity)
        {
            return Err(Error("invalid collision material".into()));
        }
        Ok(())
    }
}
#[derive(Debug, Clone)]
pub enum Shape {
    Sphere(f64),
    TriangleMesh(Arc<CollisionMesh>),
    Convex(Arc<CollisionMesh>),
    /// Separate ledges sharing the same object-space origin.
    Compound(Vec<Shape>),
}
impl Shape {
    fn leaves<'a>(&'a self, out: &mut Vec<&'a Shape>) {
        match self {
            Self::Compound(parts) => {
                for part in parts {
                    part.leaves(out)
                }
            }
            leaf => out.push(leaf),
        }
    }
    fn local_bounds(&self) -> Aabb {
        match self {
            Self::Sphere(r) => Aabb::point([0.0; 3]).expanded(*r),
            Self::TriangleMesh(m) | Self::Convex(m) => m.bounds,
            Self::Compound(parts) => parts
                .iter()
                .fold(Aabb::empty(), |b, p| b.union(p.local_bounds())),
        }
    }
}
#[derive(Debug, Clone)]
pub struct BodyDefinition {
    pub id: u32,
    pub body: BodyParameters,
    pub shape: Shape,
    pub material: Material,
    pub fixed: bool,
    pub frozen: bool,
    pub collision_enabled: bool,
    pub group: String,
}
static NEXT_BODY_EPOCH: AtomicU64 = AtomicU64::new(1);

fn next_body_epoch() -> u64 {
    NEXT_BODY_EPOCH.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone)]
pub struct Body {
    pub id: u32,
    creation_epoch: u64,
    entity_address: u32,
    query_stamp: Option<polyhedron::CoreStamp>,
    query_quiet: bool,
    query_revision: u64,
    clock_revision: u64,
    pub position: V,
    pub orientation: [f64; 4],
    pub velocity: [f32; 3],
    /// Angular velocity in world coordinates, radians/second.
    pub angular_velocity: [f32; 3],
    pub sleeping: bool,
    pub shape: Shape,
    pub material: Material,
    pub fixed: bool,
    pub collision_enabled: bool,
    pub group: String,
    center_offset: V,
    fixed_contact_bounds: Option<Aabb>,
    mass: f32,
    inverse_mass: f64,
    inverse_inertia: V,
    surface_deviation: f32,
    collision_radius: f32,
    convex_ledge_order: Arc<[usize]>,
    damping: [(Extended, [f32; 3]); 2],
    forces: Vec<ForceController>,
    rebuilt_force_count: usize,
    rebuild_force_order: bool,
    movement: sleep::Movement,
    driver_pose: Option<Box<DriverBody>>,
    motion: motion::Motion,
}
impl Body {
    pub fn origin(&self) -> V {
        self.origin_with_matrix(|| self.orientation_basis())
    }
    pub(super) fn orientation_basis(&self) -> M {
        self.motion.publication_basis(self.orientation)
    }
    fn origin_with_matrix(&self, matrix: impl FnOnce() -> M) -> V {
        match &self.driver_pose {
            Some(pose) => pose.position,
            None => self.origin_from_core(self.position, matrix),
        }
    }
    fn origin_from_core(&self, position: V, matrix: impl FnOnce() -> M) -> V {
        if self.center_offset == [0.; 3] {
            return position;
        }
        // Both calc_at_matrix (0x10009e25) and update_cache_object
        // (0x10018bda) apply the object shift through 0x1000f5f0.
        compact_vertex_world(position, matrix(), self.center_offset.map(|value| -value))
    }
    pub fn matrix(&self) -> [[f32; 4]; 4] {
        if let Some(matrix) = self.driver_pose.as_ref().and_then(|p| p.object_matrix) {
            return matrix;
        }
        // Physics_RT publishes calc_at_matrix's x87 quaternion basis through
        // the f32 world matrix (0x10009e0d and 0x10006f13).
        let r = self.orientation_basis();
        let origin = self.origin_with_matrix(|| r);
        let mut m = [[0.0; 4]; 4];
        for i in 0..3 {
            for j in 0..3 {
                m[i][j] = r[j][i] as f32;
            }
        }
        m[3] = [origin[0] as f32, origin[1] as f32, origin[2] as f32, 1.0];
        m
    }
    fn inertia(&self, v: V) -> V {
        self.inertia_at(self.orientation_basis(), v)
    }
    fn inertia_at(&self, r: M, v: V) -> V {
        let local = inverse(r, v);
        transform(
            r,
            std::array::from_fn(|i| local[i] * self.inverse_inertia[i]),
        )
    }
    pub fn point_to_core(&self, point: V) -> V {
        if let Some(matrix) = self.driver_pose.as_ref().and_then(|p| p.core_matrix) {
            let p: V = std::array::from_fn(|i| point[i] - matrix[3][i]);
            return std::array::from_fn(|i| {
                (matrix[i][0] * p[0] + matrix[i][1] * p[1]) + matrix[i][2] * p[2]
            });
        }
        inverse(self.orientation_basis(), sub(point, self.position))
    }
    fn speed_at(&self, p: V) -> V {
        add(
            self.velocity.map(f64::from),
            cross(self.angular_velocity.map(f64::from), sub(p, self.position)),
        )
    }
    fn response(&self, p: V, axis: V) -> f64 {
        self.response_at(self.orientation_basis(), p, axis)
    }
    fn response_at(&self, r: M, p: V, axis: V) -> f64 {
        if self.fixed {
            return 0.0;
        }
        let offset = sub(p, self.position);
        self.inverse_mass + dot(axis, cross(self.inertia_at(r, cross(offset, axis)), offset))
    }
    fn push(&mut self, p: V, impulse: V) {
        self.push_at(self.orientation_basis(), p, impulse)
    }
    fn push_at(&mut self, r: M, p: V, impulse: V) {
        if self.fixed {
            return;
        }
        if self.sleeping {
            self.movement.revive(self.motion_time());
        }
        self.sleeping = false;
        self.velocity = std::array::from_fn(|i| {
            (f64::from(self.velocity[i]) + impulse[i] * self.inverse_mass) as f32
        });
        let w = self.inertia_at(r, cross(sub(p, self.position), impulse));
        self.angular_velocity =
            std::array::from_fn(|i| (f64::from(self.angular_velocity[i]) + w[i]) as f32);
        self.adjust_impulse_angular();
    }
    fn radius(&self) -> f64 {
        f64::from(self.collision_radius)
    }
    fn bounds(&self) -> Aabb {
        let basis = self.orientation_basis();
        let origin = self.origin_with_matrix(|| basis);
        let bounds = self.shape.local_bounds().projected(basis);
        Aabb { min: add(origin, bounds.min), max: add(origin, bounds.max) }
    }
    fn mesh_bounds(&self, mesh: &CollisionMesh) -> Aabb {
        let basis = self.orientation_basis();
        let origin = self.origin_with_matrix(|| basis);
        let bounds = mesh.bounds.projected(basis);
        Aabb { min: add(origin, bounds.min), max: add(origin, bounds.max) }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContactRegion {
    Face,
    Edge(u8),
    Vertex(u8),
    Polyhedron {a:u64,b:u64},
}
impl From<proximity::Feature> for ContactRegion {
    fn from(feature: proximity::Feature) -> Self {
        match feature {
            proximity::Feature::Face(_) => Self::Face,
            proximity::Feature::Edge(i) => Self::Edge(i as u8),
            proximity::Feature::Vertex(i) => Self::Vertex((i%3) as u8),
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ContactKey {
    pub a: u32,
    pub b: u32,
    pub feature: u64,
    /// Separate constraints can coexist on the same triangle's edge and face.
    pub region: ContactRegion,
}
impl ContactKey {
    fn pair_range((a, b): (u32, u32)) -> std::ops::RangeInclusive<Self> {
        Self { a, b, feature: 0, region: ContactRegion::Face }
            ..=Self {
                a,
                b,
                feature: u64::MAX,
                region: ContactRegion::Polyhedron { a: u64::MAX, b: u64::MAX },
            }
    }
}
#[derive(Clone, Copy)]
struct ScheduledEvent {
    elapsed: f64,
    queued: f32,
    updated: f64,
    priority: u64,
    key: ContactKey,
    collision: bool,
    /// Unencoded leaf-local queue identity, retained when a compound shape
    /// namespaces the public contact feature number.
    poly_query: Option<(polyhedron::LedgePair,u32)>,
}
impl ScheduledEvent {
    fn consider(best: &mut Option<Self>, candidate: Self) {
        if best.is_none_or(|best| {
            candidate.queued < best.queued
                || (candidate.queued == best.queued
                    && (candidate.updated > best.updated
                        || (candidate.updated == best.updated && candidate.priority < best.priority)))
        }) {
            *best = Some(candidate);
        }
    }

    fn consider_ordered(best: &mut Option<Self>, candidate: Self) {
        if best.is_none_or(|best| {
            candidate.queued < best.queued
                || (candidate.queued == best.queued
                    && (candidate.updated > best.updated
                        || (candidate.updated == best.updated
                            && (candidate.priority < best.priority
                                || (candidate.priority == best.priority
                                    && (candidate.key.a, candidate.key.b) < (best.key.a, best.key.b))))))
        }) {
            *best = Some(candidate);
        }
    }
}

#[derive(Clone, Copy)]
struct QueryContext<'a> {
    time_seconds: f64,
    last_psi_seconds: f64,
    psi: f64,
    next_psi_nominal: f64,
    gravity: [f32; 3],
    broadphase: &'a broadphase::Broadphase,
}

#[derive(Clone)]
struct QueryCaches {
    sphere_compounds: FastMap<(u32, u32), polyhedron::SphereCompound>,
    convex_compounds: FastMap<(u32, u32), polyhedron::ConvexCompound>,
    convex_walks: polyhedron::ConvexWalks,
    poly_queue: polyhedron::PolyQueueMap,
    invalid_convex: BTreeMap<polyhedron::LedgePair, u64>,
    poly_features: polyhedron::PolyFeatureMap,
    poly_serial: u64,
}

impl Default for QueryCaches {
    fn default() -> Self {
        Self {
            sphere_compounds: FastMap::default(),
            convex_compounds: FastMap::default(),
            convex_walks: Default::default(),
            poly_queue: Default::default(),
            invalid_convex: BTreeMap::new(),
            poly_features: Default::default(),
            poly_serial: 1,
        }
    }
}

impl QueryCaches {
    #[inline]
    pub(super) fn next_serial(&mut self) -> u64 {
        let serial = self.poly_serial;
        self.poly_serial += 1;
        serial
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
struct PairEventStamp {
    last_psi: u64,
    next_psi: u64,
    revs: [u64; 2],
    clock_revs: [u64; 2],
    revival: Option<u64>,
}

struct CachedPairSlot {
    aid: u32,
    bid: u32,
    is_compound: bool,
    dirty: bool,
    stamp: PairEventStamp,
    computed_at: f64,
    generation: u64,
    event: Option<(f64, ScheduledEvent)>,
}

#[derive(Clone, Copy)]
struct HeapEntry {
    slot: usize,
    pair: (u32, u32),
    generation: u64,
    abs_time: f64,
    event: ScheduledEvent,
}

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}
impl Eq for HeapEntry {}
impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for HeapEntry {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other.event.queued.total_cmp(&self.event.queued)
            .then_with(|| self.event.updated.total_cmp(&other.event.updated))
            .then_with(|| other.event.priority.cmp(&self.event.priority))
            .then_with(|| other.pair.cmp(&self.pair))
            .then_with(|| other.generation.cmp(&self.generation))
    }
}

#[derive(Default)]
struct EventQueue {
    active_pairs_gen: u64,
    last_psi_bits: u64,
    next_psi_bits: u64,
    any_dirty: bool,
    cached_pairs: Vec<CachedPairSlot>,
    window_pairs: Vec<(u32, u32)>,
    pair_to_slot: FastMap<(u32, u32), usize>,
    body_to_slots: FastMap<u32, Vec<usize>>,
    dirty_slots: Vec<usize>,
    rescues: Vec<(u32, [f32; 3])>,
    heap: BinaryHeap<HeapEntry>,
    next_generation: u64,
}

impl EventQueue {
    pub(super) fn clear(&mut self) {
        self.active_pairs_gen = 0;
        self.last_psi_bits = 0;
        self.next_psi_bits = 0;
        self.any_dirty = false;
        self.cached_pairs.clear();
        self.window_pairs.clear();
        self.pair_to_slot.clear();
        self.body_to_slots.clear();
        self.dirty_slots.clear();
        self.rescues.clear();
        self.heap.clear();
    }

    #[inline]
    pub(super) fn mark_dirty(&mut self, a: u32, b: u32) {
        let key = (a.min(b), a.max(b));
        if let Some(&slot) = self.pair_to_slot.get(&key) {
            let entry = &mut self.cached_pairs[slot];
            if !entry.dirty {
                entry.dirty = true;
                self.dirty_slots.push(slot);
            }
            self.any_dirty = true;
        }
    }

    #[inline]
    pub(super) fn mark_body_dirty(&mut self, body_id: u32) {
        if let Some(slots) = self.body_to_slots.get(&body_id) {
            for &slot in slots {
                let entry = &mut self.cached_pairs[slot];
                if !entry.dirty {
                    entry.dirty = true;
                    self.dirty_slots.push(slot);
                }
            }
            self.any_dirty = true;
        }
    }

    #[inline]
    fn alloc_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        self.next_generation
    }

    fn compact_heap(&mut self) {
        self.heap.clear();
        for (slot_idx, slot) in self.cached_pairs.iter().enumerate() {
            if let Some((abs_time, event)) = slot.event {
                self.heap.push(HeapEntry {
                    slot: slot_idx,
                    pair: (slot.aid, slot.bid),
                    generation: slot.generation,
                    abs_time,
                    event,
                });
            }
        }
    }
}
/// A resolved impact from the current input frame, sampled before impulses.
#[derive(Debug, Clone)]
pub struct CollisionEvent {
    pub a: u32,
    pub b: u32,
    pub point: [f64; 3],
    pub normal: [f64; 3],
    pub relative_velocity: [f64; 3],
    pub time_seconds: f64,
}
#[derive(Debug, Clone)]
pub struct Contact {
    pub key: ContactKey,
    pub point: V,
    pub normal: V,
    pub penetration: f64,
    pub normal_impulse: f64,
    pub friction_impulse: V,
    pub first_seen: f64,
    pub last_seen: f64,
    target_velocity: f64,
    friction: Option<friction::Friction>,
    exact_convex_order: Option<u64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConstraintId(u64);

type BoundsPose = ([u64; 3], [u64; 4], [u64; 3]);

fn bounds_pose(body: &Body) -> BoundsPose {
    (
        body.position.map(f64::to_bits),
        body.orientation.map(f64::to_bits),
        body.center_offset.map(f64::to_bits),
    )
}

#[inline]
fn body_pair_mut(
    bodies: &mut BodyMap,
    a: u32,
    b: u32,
) -> (&mut Body, &mut Body) {
    bodies.pair_mut(a, b)
}

/// Read-only diagnostics of the physics clock, independent of input time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhysicsProgress {
    pub time_seconds: f64,
    pub last_psi_seconds: f64,
    pub psi_steps: u64,
    pub averaged_delta_ms: f32,
    pub last_physics_delta_seconds: f32,
}

/// Compact key-sorted contact storage (`contacts_max` is typically <= 30),
/// replacing `BTreeMap` node allocations with contiguous slice storage.
#[derive(Debug, Default)]
pub(super) struct ContactMap {
    entries: Vec<(ContactKey, Contact)>,
}

impl Clone for ContactMap {
    fn clone(&self) -> Self {
        Self {
            entries: self.entries.clone(),
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.entries.clone_from(&source.entries);
    }
}

impl ContactMap {
    #[inline]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[inline]
    pub(super) fn get(&self, key: &ContactKey) -> Option<&Contact> {
        let idx = self.entries.binary_search_by_key(key, |(k, _)| *k).ok()?;
        Some(&self.entries[idx].1)
    }

    #[inline]
    pub(super) fn get_mut(&mut self, key: &ContactKey) -> Option<&mut Contact> {
        let idx = self.entries.binary_search_by_key(key, |(k, _)| *k).ok()?;
        Some(&mut self.entries[idx].1)
    }

    #[inline]
    pub(super) fn contains_key(&self, key: &ContactKey) -> bool {
        self.entries.binary_search_by_key(key, |(k, _)| *k).is_ok()
    }

    #[inline]
    pub(super) fn insert(&mut self, key: ContactKey, value: Contact) {
        if let Some((last_key, _)) = self.entries.last()
            && key > *last_key
        {
            self.entries.push((key, value));
            return;
        }
        match self.entries.binary_search_by_key(&key, |(k, _)| *k) {
            Ok(idx) => self.entries[idx].1 = value,
            Err(idx) => self.entries.insert(idx, (key, value)),
        }
    }

    #[cfg(test)]
    pub(super) fn remove(&mut self, key: &ContactKey) -> Option<Contact> {
        let idx = self.entries.binary_search_by_key(key, |(k, _)| *k).ok()?;
        Some(self.entries.remove(idx).1)
    }

    #[inline]
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&ContactKey, &mut Contact) -> bool) {
        self.entries.retain_mut(|(k, v)| keep(k, v));
    }

    #[inline]
    pub(super) fn keys(&self) -> impl Iterator<Item = &ContactKey> {
        self.entries.iter().map(|(k, _)| k)
    }

    #[inline]
    pub(super) fn values(&self) -> impl Iterator<Item = &Contact> {
        self.entries.iter().map(|(_, v)| v)
    }

    #[inline]
    pub(super) fn range(
        &self,
        bounds: std::ops::RangeInclusive<ContactKey>,
    ) -> impl Iterator<Item = (&ContactKey, &Contact)> {
        let start = self.entries.partition_point(|(k, _)| k < bounds.start());
        let end = self.entries[start..].partition_point(|(k, _)| k <= bounds.end()) + start;
        self.entries[start..end].iter().map(|(k, v)| (k, v))
    }
}

impl std::ops::Index<&ContactKey> for ContactMap {
    type Output = Contact;

    #[inline]
    fn index(&self, key: &ContactKey) -> &Self::Output {
        self.get(key).expect("missing contact")
    }
}

impl Extend<(ContactKey, Contact)> for ContactMap {
    fn extend<T: IntoIterator<Item = (ContactKey, Contact)>>(&mut self, iter: T) {
        for (k, v) in iter {
            self.insert(k, v);
        }
    }
}

impl FromIterator<(ContactKey, Contact)> for ContactMap {
    fn from_iter<T: IntoIterator<Item = (ContactKey, Contact)>>(iter: T) -> Self {
        let mut map = Self::default();
        map.extend(iter);
        map
    }
}

#[derive(Default)]
struct ContactResponseScratch {
    impacts: Vec<(ContactKey, CollisionEvent)>,
    impact_keys: FastSet<ContactKey>,
    impacted: FastSet<u32>,
    resolved: FastSet<ContactKey>,
    impact_recheck_order: Vec<u32>,
    impacted_sorted: Vec<u32>,
    reachable: FastSet<u32>,
    in_friction: Vec<bool>,
    active: Vec<usize>,
    pair_indices: Vec<usize>,
    pair_groups: Vec<((u32, u32), std::ops::Range<usize>)>,
    pair_group_used: Vec<bool>,
    ordered_groups: Vec<usize>,
    system_entries: Vec<(u32, usize)>,
    system_indices: Vec<usize>,
}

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
    friction_pairs:Vec<(u32,u32)>,
    friction_cores: Vec<u32>,
    pending_friction_disconnects: BTreeSet<(u32, u32)>,
    transferred_friction_rows: BTreeMap<(u32, u32), Vec<ContactKey>>,
    friction_energy: FastMap<(u32, u32), friction::PairEnergy>,
    friction_refresh_rows: Vec<ContactKey>,
    friction_gap_energy: Vec<((u32, u32), f32)>,
    friction_geometry: Vec<(ContactKey, friction::ContactGeometry)>,
    pressure_scratch: friction::PressureScratch,
    contact_response_scratch: ContactResponseScratch,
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
    collider_bounds: OnceLock<Arc<[(u32, Aabb)]>>,
    movable_ids: Vec<u32>,
    fixed_states_valid: bool,
    fixed_query_stamps_dirty: bool,
    sphere_queries: FastMap<(u32, u32), proximity::Queries>,
    broadphase:broadphase::Broadphase,
    proximity_serial: u64,
    failed_convex_events: Vec<polyhedron::LedgePair>,
    caches: QueryCaches,
}
#[derive(Debug, Clone)]
pub struct WorldConfig {
    pub gravity: [f32; 3],
    pub psi_seconds: f64,
    pub time_factor: f32,
    pub random_seed: u32,
    pub initial_average_delta: DeltaTime,
}
impl Default for WorldConfig {
    fn default() -> Self {
        Self {
            gravity: [0.0, -9.81, 0.0],
            psi_seconds: 1.0 / 66.0,
            time_factor: 1.0,
            random_seed: 1,
            initial_average_delta: DeltaTime::from_millis(0.0).unwrap(),
        }
    }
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
            friction_pairs:Vec::new(),
            friction_cores: Vec::new(),
            pending_friction_disconnects: BTreeSet::new(),
            transferred_friction_rows: BTreeMap::new(),
            friction_energy: FastMap::default(),
            friction_refresh_rows: Vec::new(),
            friction_gap_energy: Vec::new(),
            friction_geometry: Vec::new(),
            collisions: Vec::new(),
            joints: BTreeMap::new(),
            springs: BTreeMap::new(),
            joint_order: None,
            pressure_scratch: friction::PressureScratch::default(),
            contact_response_scratch: ContactResponseScratch::default(),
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
            movable_ids: Vec::new(),
            fixed_states_valid: true,
            fixed_query_stamps_dirty: false,
            sphere_queries: FastMap::default(),
            broadphase:Default::default(),
            proximity_serial: 0,
            failed_convex_events: Vec::new(),
            caches: QueryCaches::default(),
        })
    }
    #[inline]
    fn query_context(&self) -> QueryContext<'_> {
        QueryContext {
            time_seconds: self.clock.time_seconds,
            last_psi_seconds: self.clock.last_psi_seconds,
            psi: self.psi,
            next_psi_nominal: self.next_psi_nominal,
            gravity: self.gravity,
            broadphase: &self.broadphase,
        }
    }
    /// Share the prepared inertia factors associated with the loaded resources.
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
        self.movable_ids.iter().map(|id| &self.bodies[id])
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
        let body = self.bodies.get_mut(&id).ok_or_else(|| Error("missing physics entity".into()))?;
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
        for body in self.bodies.values_mut().filter(|body| matches!(body.shape, Shape::Sphere(_))) {
            if let Some(address) = lookup(body.id)? && body.entity_address != address {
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
        let command = self.driver.as_ref().map(|_| WorldCommand::Insert(definition.clone()));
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
            // Fixed cores retain their pose while the environment advances.
            // Keep the direct quaternion matrix used by update_cache_object
            // (ivp_cache_object.cxx, 0x10018bba) available for collision reads.
            motion.cache_publication_basis(orientation, rotation(orientation));
        }
        self.next_body_serial += 1;
        let convex_ledge_order = if leaves.len() > 1
            && leaves.iter().all(|leaf| matches!(leaf, Shape::Convex(_)))
        {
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
            self.movable_ids.insert(self.movable_ids.partition_point(|&body| body < id), id);
        }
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
                inverse_mass: if fixed { 0.0 } else { f64::from(1.0_f32 / mass) },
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
                damping: [0., 0.1_f32].map(|extra| (
                    super::numerics::linear_damping_scale(f64::from(body.linear_damping) + f64::from(extra), self.psi),
                    super::numerics::angular_damping_scale(if extra == 0. { body.angular_damping }
                        else { body.angular_damping.map(|value| add_single(value, extra)) }, self.psi),
                )),

                forces: vec![],
                rebuilt_force_count: 0,
                rebuild_force_order: false,
                movement: sleep::Movement::new(self.clock.time_seconds, self.next_body_serial),
                driver_pose: None,
                motion,
            },
        );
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
        let b = self.bodies.get_mut(&id).ok_or_else(|| Error("missing physics body".into()))?;
        if b.center_offset != offset {
            (b.collision_radius, b.surface_deviation) = mass::extent(&b.shape, offset);
            self.broadphase.remove(id);
            if b.collision_enabled {
                self.broadphase.queue_enable(id);
            }
            self.sphere_queries.retain(|(a, b), _| *a != id && *b != id);
            self.caches.sphere_compounds.retain(|(a, b), _| *a != id && *b != id);
            self.caches.convex_compounds.retain(|(a, b), _| *a != id && *b != id);
            self.caches.poly_queue.retain_body_not(id);
            self.caches.invalid_convex.retain(|pair, _| !pair.contains(id));
            self.caches.poly_features.retain_body_not(id);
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
        self.prepared_horizon = None;
        self.broadphase.remove(id);
        self.record(WorldCommand::Remove(id));
        self.pending_revivals.retain(|&pending| pending != id);
        let removed = self.bodies.remove(&id).ok_or_else(|| Error("missing physics body".into()))?;
        if !removed.fixed {
            self.movable_ids.remove(self.movable_ids.binary_search(&id).unwrap());
            // Deleting a movable bridge leaves its surviving neighbors in the
            // old friction system until the static controller partitions it.
            let neighbors = self.friction_pairs.iter().chain(&self.pending_friction_disconnects)
                .filter_map(|&(a, b)| {
                    let other = if a == id { b } else if b == id { a } else { return None; };
                    (!self.bodies[&other].fixed).then_some(other)
                }).collect::<BTreeSet<_>>();
            if let Some(&first) = neighbors.first() {
                self.pending_friction_disconnects.extend(neighbors.iter().skip(1).map(|&other| (first, other)));
            }
        }
        self.collider_bounds.take();
        self.bounds_cache.remove(&id);
        self.friction_systems.take();
        self.contact_partners.take();
        self.contacts.retain(|k, _| k.a != id && k.b != id);
        self.core_vectors.prune(self.contacts.values().filter(|c| c.friction.is_some()), &self.bodies);
        self.friction_order.retain(|key| key.a != id && key.b != id);
        self.friction_order_dirty = true;
        self.friction_cores.retain(|&core| core != id);
        self.friction_pairs.retain(|&(a,b)| a != id && b != id);
        self.friction_easing.retain(|&(a,b), _| a != id && b != id);
        self.friction_energy.retain(|&(a,b), _| a != id && b != id);
        self.pending_friction_disconnects.retain(|&(a, b)| a != id && b != id);
        self.transferred_friction_rows.retain(|&(a, b), _| a != id && b != id);
        self.sphere_queries.retain(|(a,b),_|*a!=id&&*b!=id);
        self.caches.sphere_compounds.retain(|(a, b), _| *a != id && *b != id);
        self.caches.convex_compounds.retain(|(a, b), _| *a != id && *b != id);
        self.caches.convex_walks.remove_body(id);
        self.caches.poly_queue.retain_body_not(id);
        self.caches.invalid_convex.retain(|pair, _| !pair.contains(id));
        self.caches.poly_features.retain_body_not(id);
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
            self.joints.get_mut(&id).unwrap().initialize_script_frame(a, b);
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
        let body = self.bodies.get_mut(&id)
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
        let sleeping = self.body(id)?.sleeping;
        self.pending_revivals.retain(|&pending| pending != id);
        self.record(WorldCommand::Wake(id));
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
        let revived = connected.iter().any(|id| !self.bodies[id].fixed && self.bodies[id].sleeping);
        if revived { self.next_body_serial += 1; }
        let mut connected: Vec<_> = connected.into_iter().collect();
        connected.sort_by_key(|id| std::cmp::Reverse(self.bodies[id].movement.unit_rank));
        for id in connected {
            let b = self.bodies.get_mut(&id).unwrap();
            if !b.fixed {
                if b.sleeping { self.broadphase.queue_revival(id); }
                if revived { b.movement.serial = self.next_body_serial; }
                b.sleeping = false;
                b.movement.revive(self.clock.time_seconds);
            }
        }
        Ok(())
    }
    pub fn force(&mut self, id: u32, force: ForceController) -> Result<()> {
        force.validate()?;
        let b = self
            .bodies
            .get_mut(&id)
            .ok_or_else(|| Error("force target is not physicalized".into()))?;
        if !b.forces.iter().any(|f| f.id == force.id) {
            b.forces.push(force);
            self.record(WorldCommand::Force(id, force));
        }
        Ok(())
    }
    pub fn remove_force(&mut self, id: u32, handle: u32) -> Result<()> {
        let b = self
            .bodies
            .get_mut(&id)
            .ok_or_else(|| Error("force target is not physicalized".into()))?;
        if let Some(index) = b.forces.iter().position(|f| f.id == handle) {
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
    /// Restore the pending movement checks and random sequence at a replay anchor.
    pub fn set_movement_schedule(&mut self, checks_remaining: u16, random_seed: u32) {
        self.checks = checks_remaining;
        self.random_seed = random_seed;
    }
    /// Explicitly reset the manager clock and smoothed delta, retaining bodies.
    /// Callers choose whether and at which execution phase to request this.
    pub fn reset_simulation_clock(&mut self, delta: DeltaTime) {
        self.prepared_horizon = None;
        // Cached roots use the previous absolute clock and PSI horizon.
        for query in self.sphere_queries.values_mut() {
            for tracked in query.tracked.values_mut() {
                tracked.invalidate_predictions();
            }
        }
        // The manager resets the event queue's base, retaining the queued
        // f32 offset. Replacing it with an unrounded PSI interval moves a PSI
        // just before an exact frame boundary and advances newly created bodies
        // one input frame late.
        self.next_psi = f64::from((self.next_psi - self.clock.last_psi_seconds) as f32);
        self.next_psi_nominal = self.psi;
        self.clock.time_seconds = 0.0;
        self.clock.last_psi_seconds = 0.0;
        self.clock.psi_steps = 0;
        self.clock.averaged_delta_ms = delta.millis();
        self.begin_pose_time_code();
        self.record(WorldCommand::ResetClock);
    }
    fn begin_pose_time_code(&self) {
        // set_current_time increments the cache time code even when
        // separate events share a numeric timestamp (0x100138f0).
        self.pose_time_code.fetch_add(1, Ordering::Relaxed);
    }
    pub fn advance(&mut self, delta: DeltaTime) -> Result<()> {
        let _pc64 = crate::numerics::Pc64Guard::enter();
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::WorldAdvance);
        self.collisions.clear();
        let avg =
            (f64::from(self.clock.averaged_delta_ms) * 3.0 + f64::from(delta.millis())) * 0.25;
        self.clock.averaged_delta_ms = avg as f32;
        let dt = (avg * f64::from(self.time_factor * 0.001_f32)) as f32;
        self.clock.last_physics_delta_seconds = dt;
        if !dt.is_finite() {
            return Err(Error("non-finite physics delta".into()));
        }
        if self.driver.is_some() {
            return self.advance_driver(if dt <= 1e-6_f32 { 0.0 } else { dt });
        }
        if f64::from(dt) <= 1e-6_f32 as f64 {
            return Ok(());
        }
        let target = self.clock.time_seconds + f64::from(dt);
        let mut work = 0;
        while self.clock.time_seconds < target {
            work += 1;
            if work > 8192 {
                return Err(Error("collision event work limit exceeded".into()));
            }
            let stepped_psi = self.next_psi <= self.clock.time_seconds;
            if stepped_psi {
                self.psi()?;
                self.clock.last_psi_seconds = self.next_psi;
                self.clock.psi_steps += 1;
                self.next_psi_nominal = self.next_psi + self.psi;
                self.next_psi += f64::from(self.psi as f32);
            }
            let end = target.min(self.next_psi);
            let available = end - self.clock.time_seconds;
            // Sampling a trajectory at an input boundary leaves the CCD
            // anchors and hull prediction horizon unchanged until the next
            // PSI, a delivered event, or an external change to a core.
            let now = self.clock.time_seconds;
            let horizon = now + (self.next_psi_nominal - now).max(0.);
            let stamp = (self.clock.last_psi_seconds.to_bits(), horizon.to_bits());
            let reuse_queue = !stepped_psi && self.prepared_horizon == Some(stamp);
            if !reuse_queue {
                self.refresh_proximities(available);
                self.prepared_horizon = Some(stamp);
            }
            if stepped_psi && !self.failed_convex_events.is_empty() {
                polyhedron::refresh_failed_convex_events(self)?;
            }
            let impact = self.first_event_in_window(available, reuse_queue, true);
            if impact.is_some() {
                self.prepared_horizon = None;
            }
            self.broadphase.finish(self.clock.time_seconds);
            for id in self.broadphase.drain_clock_updates() {
                if let Some(body) = self.bodies.get_mut(&id) {
                    body.clock_revision += 1;
                    self.event_queue.mark_body_dirty(id);
                }
            }
            let elapsed = impact.map_or(available, |event| {
                let elapsed = event.elapsed;
                let absolute = self.clock.time_seconds + elapsed;
                let event = self.clock.last_psi_seconds
                    + f64::from((absolute - self.clock.last_psi_seconds) as f32);
                // Multiple mindists can share one queue timestamp. Process
                // them at that time even after the first one has fired.
                if event >= self.clock.time_seconds {
                    (event - self.clock.time_seconds).min(available)
                } else {
                    elapsed
                }
            });
            if elapsed < 0.0 || (elapsed == 0. && impact.is_none()) {
                return Err(Error("collision clock did not advance".into()));
            }
            for id in &self.movable_ids {
                let body = self.bodies.get_mut(id).unwrap();
                if !body.sleeping {
                    body.sample_motion(self.clock.time_seconds + elapsed)?;
                }
            }
            self.clock.time_seconds += elapsed;
            self.begin_pose_time_code();
            if let Some(event) = impact
                && polyhedron::rescue_failed_convex_event(self, event)?
            {
                continue;
            }
            if let Some(event)=impact.filter(|event|event.collision) {
                let ContactKey { a, b, feature, .. } = event.key;
                if let Ok(feature) = u32::try_from(feature) {
                    let pair = if matches!(self.bodies[&a].shape, Shape::Sphere(_)) {
                        (a, b, feature)
                    } else {
                        (b, a, feature)
                    };
                    self.consume_sphere_face_root(pair.0, pair.1);
                    let now = self.clock.time_seconds;
                    if let Some(queries) = self.sphere_queries.get_mut(&(pair.0, pair.1)) {
                        queries.sweep_cache.invalidate();
                        if let Some(query) = queries.tracked.get_mut(&pair.2) {
                            query.sector_recheck = false;
                            query.last_collision = Some(now);
                        }
                    }
                }
                let key = if event.poly_query.is_some() {
                    polyhedron::rechecked_compound_sphere_impact(self, event)
                        .unwrap_or_else(|| self.rechecked_sphere_hull_impact(event.key))
                } else {
                    event.key
                };
                let accepted = self.solve_contacts(Some(key))?;
                polyhedron::consume(self, event, !accepted);
            } else if let Some(event)=impact {
                polyhedron::consume(self, event, false);
                self.recheck_sphere_triangle(event.key, true);
            }
        }
        let invalid = |body: &Body| {
            body.position.iter().chain(&body.orientation).any(|v| !v.is_finite())
                || body.velocity.iter().chain(&body.angular_velocity).any(|v| !v.is_finite())
        };
        // Fixed poses are immutable between registration and a mass-center
        // change. Check them on the first advance after either operation.
        let invalid_state = if self.fixed_states_valid {
            self.movable_ids.iter().any(|id| invalid(&self.bodies[id]))
        } else {
            self.bodies.values().any(invalid)
        };
        if invalid_state {
            return Err(Error("non-finite collision world state".into()));
        }
        self.fixed_states_valid = true;
        Ok(())
    }
    fn psi(&mut self) -> Result<()> {
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::Psi);
        self.begin_pose_time_code();
        // 0x1000b590 drains env+0x104 from its last element. Each revived
        // unit is prepended to the manager's moving list by 0x10011f80.
        let pending = std::mem::take(&mut self.pending_revivals);
        let revived=!pending.is_empty();
        for id in pending.into_iter().rev() {
            if self.bodies.contains_key(&id) {
                self.wake(id)?;
            }
        }
        if revived {
            self.refresh_proximities(0.);
            self.initialize_revived_convex_watchers();
        }
        let units = self.moving_units();
        for (unit_order, ids) in units.iter().enumerate() {
            for id in ids {
                let movement = &mut self.bodies.get_mut(id).unwrap().movement;
                // Simulated units append touched cores in reverse unit rank.
                // The reverse integrator pass (0x1001ea50) and reverse hull
                // commit (0x1001eb10) deliver the same order to listeners.
                movement.hull_psi_order = (unit_order, std::cmp::Reverse(movement.unit_rank));
            }
        }
        // Invalid synapses are rechecked at the end of their first
        // simulated unit (0x1001242d). Its partners in later units receive
        // the async push before their own 0x1000cbd0 commit.
        let dispatch = polyhedron::invalid_convex_dispatch(self, &units);
        if dispatch.is_empty() {
            self.psi_batch(&units, None)?;
            self.split_units(None);
        } else {
            let mut first = 0;
            for (last, pairs) in dispatch {
                let batch = &units[first..=last];
                let scope = (first != 0 || last + 1 != units.len())
                    .then(|| batch.iter().flatten().copied().collect());
                self.psi_batch(batch, scope.as_ref())?;
                for pair in pairs {
                    polyhedron::recheck_invalid_convex(self, pair)?;
                }
                self.split_units(scope.as_ref());
                first = last + 1;
            }
            if first < units.len() {
                let batch = &units[first..];
                let scope = batch.iter().flatten().copied().collect();
                self.psi_batch(batch, Some(&scope))?;
                self.split_units(Some(&scope));
            }
        }
        Ok(())
    }
    fn psi_batch(&mut self, units: &[Vec<u32>], scope: Option<&BTreeSet<u32>>) -> Result<()> {
        let includes = |id| scope.is_none_or(|ids| ids.contains(&id));
        for id in self.movable_ids.iter().rev() {
            let body = self.bodies.get_mut(id).unwrap();
            if body.sleeping || !includes(body.id) {
                continue;
            }
            body.begin_psi(self.clock.time_seconds);
        }
        // The simulation unit's speed classification covers all movable
        // contact partners, including a slow support under a fast object.
        let mut fast = self.movable_ids.iter().map(|id| &self.bodies[id])
            .filter(|b| includes(b.id) && sleep::core_is_fast(b.velocity))
            .map(|b| b.id)
            .collect::<BTreeSet<_>>();
        // Each core belongs to one disjoint unit in this dispatch.
        for ids in units {
            if ids.iter().any(|id| fast.contains(id)) {
                fast.extend(ids);
            }
        }
        let mut gap_energy = std::mem::take(&mut self.friction_gap_energy);
        let mut rows = std::mem::take(&mut self.friction_refresh_rows);
        self.friction_geometry.clear();
        // fs_recalc_all_contact_points walks the pair vector and then each
        // pair's rows, storing energy to f32 after every addition (0x1000b190).
        for &(a, b) in self.friction_pairs.iter().rev() {
            if !includes(a) && !includes(b) {
                continue;
            }
            let body_a = &self.bodies[&a];
            let body_b = &self.bodies[&b];
            if (body_a.fixed || body_a.sleeping) && (body_b.fixed || body_b.sleeping) {
                continue;
            }
            rows.extend(
                self.contacts
                    .range(ContactKey::pair_range((a, b)))
                    .filter_map(|(&key, row)| row.friction.is_some().then_some(key)),
            );
            if rows.is_empty() {
                continue;
            }
            rows.sort_unstable_by(|left, right| {
                self.compare_friction_rows(&self.contacts[left], &self.contacts[right])
            });
            let now = self.clock.time_seconds;
            body_a.object_pose(now);
            body_b.object_pose(now);
            let mut sum = 0.;
            for key in rows.drain(..) {
                let row = self.contacts.get_mut(&key).unwrap();
                let (energy, geometry) = friction::prepare(body_a, body_b, row, now);
                if let Some(geometry) = geometry {
                    self.friction_geometry.push((key, geometry));
                }
                sum = crate::numerics::store_single(
                    crate::numerics::load(f64::from(sum)) + energy,
                );
            }
            gap_energy.push(((a, b), sum));
        }
        self.friction_refresh_rows = rows;
        let mut pending=BTreeMap::<u32,friction::EnergyPush>::new();
        let trace_energy=trace::settings().normal.is_some_and(|time|self.clock.time_seconds>=time&&self.clock.time_seconds<time+0.001);
        let systems = self.friction_systems.get_or_init(|| friction::systems(
            &self.bodies,
            self.contacts.values().filter(|contact| contact.friction.is_some()),
            &self.pending_friction_disconnects,
        ));
        let slowed = units.iter().filter(|ids| {
            let fast_now = ids.iter().any(|id| fast.contains(id));
            // The fast branch of simulate_single_sim_unit_psi (0x1001234e)
            // leaves just_slowed_down set. The energy controller still
            // clears its cache on that branch (0x1001d638).
            ids.iter().any(|id| {
                let movement = &self.bodies[id].movement;
                if fast_now { movement.just_slowed } else { movement.fast }
            })
        }).flatten().copied().collect::<BTreeSet<_>>();
        // The energy controller only skips a one-contact system. A pair with
        // one contact still participates when its system has other contacts.
        for ((a, b), energy) in gap_energy.drain(..) {
            if ![a, b].into_iter().any(|id| systems.row_count(id) > 1) {
                continue;
            }
            let state = self.friction_energy.get_mut(&(a, b)).unwrap();
            if energy>0. {state.integrated=add_single(state.integrated,energy);}
            // The speed transition belongs to the unit and occurs even
            // while a contact pair is temporarily handled as a singleton.
            if slowed.contains(&a) || slowed.contains(&b) {
                state.integrated = 0.;
            }
            if trace_energy {eprintln!("ENERGY_INPUT time={} pair={a},{b} state={state:?} fast={} bodies={:?}",self.clock.time_seconds,fast.contains(&a)||fast.contains(&b),[self.bodies[&a].integration_state(),self.bodies[&b].integration_state()]);}
            let second = if state.first == a { b } else { a };
            friction::reduce_energy(
                &self.bodies[&state.first],
                &self.bodies[&second],
                state,
                self.friction_energy_damping,
                fast.contains(&a) || fast.contains(&b),
                &mut pending,
            );
            if trace_energy {
                let pushes = [a, b].map(|id| pending.get(&id).copied().unwrap_or_default());
                eprintln!("ENERGY_RESULT pair={a},{b} pending={pushes:?} state={state:?}");
            }
        }
        self.friction_gap_energy = gap_energy;
        // Actuators read the speeds at the start of the PSI and queue
        // impulses for gravity's controller to commit after damping.
        for spring in self.springs.values().rev() {
            let j = &spring.anchors;
            if includes(j.a) || includes(j.b) {
                spring.accumulate([&self.bodies[&j.a], &self.bodies[&j.b]], &mut pending, self.psi);
            }
        }
        for id in self.movable_ids.iter().rev() {
            let body = self.bodies.get_mut(id).unwrap();
            if body.sleeping || !includes(body.id) {
                continue;
            }
            // Both slow and calm cores are damped while the unit is active.
            let slow = matches!(body.movement.state, 2 | 3);
            // Physics_RT adds the slow-state term before storing the linear
            // damping argument as a double. The angular factors use floats.
            let (linear, angular) = body.damping[usize::from(slow)];
            for value in &mut body.velocity {
                *value = super::numerics::store_single(super::numerics::load_single(*value) * linear);
            }
            body.damp_motion(angular)?;
            let energy=pending.get(&body.id).copied().unwrap_or_default();
            let mut v = std::array::from_fn::<_,3,_>(|i|add_single(body.motion.impact_velocity_change[i],energy.linear[i]));
            let mut w = std::array::from_fn::<_,3,_>(|i|add_single(body.motion.impact_angular_change[i],energy.angular[i]));
            body.motion.impact_velocity_change=[0.;3];
            body.motion.impact_angular_change=[0.;3];
            // A rebuilt unit registers existing core controllers in reverse.
            // Later additions append to the unit vector, which dispatches
            // equal-priority controllers from its end.
            if !body.forces.is_empty() {
                let matrix = body.force_frame(self.clock.time_seconds)?;
                let (rebuilt, added) = body.forces.split_at(body.rebuilt_force_count);
                for force in added.iter().rev().chain(rebuilt) {
                    let (linear, angular) = force.delta(
                        matrix,
                        1.0 / body.mass,
                        body.inverse_inertia.map(|x| x as f32),
                    )?;
                    for i in 0..3 {
                        v[i] = add_single(v[i], linear[i]);
                        w[i] = add_single(w[i], angular[i]);
                    }
                }
            }
            body.add_core_angular(w)?;
            for i in 0..3 {
                body.velocity[i] = add_scaled_single(
                    add_single(body.velocity[i], v[i]),
                    self.gravity[i],
                    self.psi,
                );
            }
        }
        // Native recalculation stores the anchors in the contact record
        // (0x1000b1d0 → 0x1001f860). Pressure setup reads that record
        // (0x100366c4–0x10036733). The intervening controllers update speeds.
        let mut geometry = std::mem::take(&mut self.friction_geometry);
        geometry.sort_unstable_by_key(|row| row.0);
        let result = self.solve_contacts_in(None, scope, Some(&geometry));
        self.friction_geometry = geometry;
        result?;
        let rebuild: BTreeSet<_> = self.movable_ids.iter().map(|id| &self.bodies[id])
            .filter(|b| includes(b.id) && b.rebuild_force_order)
            .map(|b| b.movement.serial)
            .collect();
        if !rebuild.is_empty() {
            for id in &self.movable_ids {
                let body = self.bodies.get_mut(id).unwrap();
                if rebuild.contains(&body.movement.serial) {
                    body.rebuilt_force_count = body.forces.len();
                    body.rebuild_force_order = false;
                }
            }
        }
        self.classify_units(units, &fast);
        for id in &self.movable_ids {
            let body = self.bodies.get_mut(id).unwrap();
            if !body.sleeping && includes(body.id) {
                body.update_interpolation(
                    self.clock.time_seconds, self.psi, &self.angular_speed_limit, false,
                )?;
            }
        }
        Ok(())
    }
    fn sync_event_queue(&mut self) {
        let bp_gen = self.broadphase.active_pairs_gen();
        let old_slots = std::mem::take(&mut self.event_queue.cached_pairs);
        let mut new_slots = Vec::with_capacity(old_slots.len().max(16));
        self.event_queue.window_pairs.clear();
        self.event_queue.pair_to_slot.clear();
        for slots in self.event_queue.body_to_slots.values_mut() {
            slots.clear();
        }
        self.event_queue.dirty_slots.clear();

        fn has_sphere(shape: &Shape) -> bool {
            match shape {
                Shape::Sphere(_) => true,
                Shape::Compound(parts) => parts.iter().any(has_sphere),
                _ => false,
            }
        }
        let swept = |body: &Body| {
            matches!(body.shape, Shape::Sphere(_) | Shape::Compound(_) | Shape::Convex(_))
        };

        let mut old_iter = old_slots.into_iter().peekable();
        for (aid, bid) in self.broadphase.active_pairs() {
            let a = &self.bodies[&aid];
            let b = &self.bodies[&bid];
            if !a.collision_enabled || !b.collision_enabled || !(swept(a) || swept(b)) {
                continue;
            }
            if (a.fixed || a.sleeping) && (b.fixed || b.sleeping) {
                continue;
            }
            if !a.group.is_empty() && a.group == b.group {
                continue;
            }
            let is_compound = matches!(a.shape, Shape::Compound(_)) || matches!(b.shape, Shape::Compound(_));
            let is_bucket_a = if is_compound {
                !has_sphere(&a.shape) && !has_sphere(&b.shape)
            } else {
                matches!(
                    (&a.shape, &b.shape),
                    (Shape::Sphere(_), Shape::Sphere(_))
                        | (Shape::Convex(_), Shape::Convex(_) | Shape::TriangleMesh(_))
                        | (Shape::TriangleMesh(_), Shape::Convex(_))
                )
            };
            if !is_bucket_a {
                self.event_queue.window_pairs.push((aid, bid));
                continue;
            }
            let revival = self.broadphase.pair_revived_at(aid, bid).map(f64::to_bits);
            while old_iter.peek().is_some_and(|s| (s.aid, s.bid) < (aid, bid)) {
                old_iter.next();
            }
            let slot = if old_iter.peek().is_some_and(|s| (s.aid, s.bid) == (aid, bid) && s.is_compound == is_compound) {
                let mut reused = old_iter.next().unwrap();
                if reused.stamp.revival != revival {
                    reused.dirty = true;
                }
                reused
            } else {
                CachedPairSlot {
                    aid,
                    bid,
                    is_compound,
                    dirty: true,
                    stamp: PairEventStamp { revival, ..Default::default() },
                    computed_at: f64::NEG_INFINITY,
                    generation: 0,
                    event: None,
                }
            };
            let slot_idx = new_slots.len();
            if slot.dirty {
                self.event_queue.any_dirty = true;
                self.event_queue.dirty_slots.push(slot_idx);
            }
            self.event_queue.pair_to_slot.insert((aid, bid), slot_idx);
            self.event_queue
                .body_to_slots
                .entry(aid)
                .or_default()
                .push(slot_idx);
            self.event_queue
                .body_to_slots
                .entry(bid)
                .or_default()
                .push(slot_idx);
            new_slots.push(slot);
        }
        self.event_queue.cached_pairs = new_slots;
        self.event_queue.active_pairs_gen = bp_gen;
        self.event_queue.compact_heap();
    }

    fn evaluate_bucket_a_pair<'s>(
        ctx: QueryContext<'_>,
        caches: &mut QueryCaches,
        a: &'s Body,
        b: &'s Body,
        is_compound: bool,
        aa: &mut Vec<&'s Shape>,
        bb: &mut Vec<&'s Shape>,
        rescues: &mut Vec<(u32, [f32; 3])>,
    ) -> Option<ScheduledEvent> {
        if !is_compound {
            return match (&a.shape, &b.shape) {
                (Shape::Sphere(ra), Shape::Sphere(rb)) => {
                    polyhedron::sweep_spheres(ctx, caches, a, b, *ra as f32 + *rb as f32, f64::INFINITY)
                }
                (Shape::Convex(hull), Shape::TriangleMesh(surface)) => {
                    polyhedron::sweep(ctx, caches, a, hull, b, surface, f64::INFINITY, rescues)
                }
                (Shape::TriangleMesh(surface), Shape::Convex(hull)) => {
                    polyhedron::sweep(ctx, caches, b, hull, a, surface, f64::INFINITY, rescues)
                }
                (Shape::Convex(hull_a), Shape::Convex(hull_b)) => {
                    polyhedron::sweep_convex(ctx, caches, a, hull_a, b, hull_b, f64::INFINITY)
                }
                _ => None,
            };
        }
        aa.clear();
        bb.clear();
        a.shape.leaves(aa);
        b.shape.leaves(bb);
        let stride = aa
            .iter()
            .chain(bb.iter())
            .map(|s| match s {
                Shape::TriangleMesh(m) | Shape::Convex(m) => m.triangle_count() as u64 + 1,
                _ => 1,
            })
            .max()
            .unwrap_or(1);
        let convex_pair = aa.iter().chain(bb.iter()).all(|leaf| matches!(leaf, Shape::Convex(_)));
        if convex_pair {
            let watcher = caches.convex_compounds.entry((a.id, b.id)).or_default();
            watcher.update(
                ctx,
                &mut caches.poly_queue,
                &mut caches.poly_features,
                &mut caches.invalid_convex,
                a,
                b,
                [aa.as_slice(), bb.as_slice()],
            );
        }
        let ledge_index = |body: &Body, slot: usize| {
            if convex_pair && !body.convex_ledge_order.is_empty() {
                body.convex_ledge_order[body.convex_ledge_order.len() - 1 - slot]
            } else {
                slot
            }
        };
        let mut pair_best = None;
        for i in (0..aa.len()).map(|i| ledge_index(a, i)) {
            for j in (0..bb.len()).map(|j| ledge_index(b, j)) {
                if convex_pair {
                    let pair = polyhedron::LedgePair::from_leaves([a.id, b.id], [aa[i], bb[j]]);
                    if !caches.convex_compounds[&(a.id, b.id)].pairs.contains(&pair) {
                        continue;
                    }
                    if let Some(cached) = polyhedron::cached_terminal_event(ctx, &caches.poly_queue, a, b, pair, f64::INFINITY) {
                        if let Some(mut event) = cached {
                            event.key.feature += (i * bb.len() + j) as u64 * stride;
                            ScheduledEvent::consider(&mut pair_best, event);
                        }
                        continue;
                    }
                } else {
                    let oriented = match (aa[i], bb[j]) {
                        (Shape::Convex(_), Shape::TriangleMesh(_)) => Some((a, b, [aa[i], bb[j]])),
                        (Shape::TriangleMesh(_), Shape::Convex(_)) => Some((b, a, [bb[j], aa[i]])),
                        _ => None,
                    };
                    if let Some((hull, mesh, leaves)) = oriented {
                        let pair = polyhedron::LedgePair::from_leaves([hull.id, mesh.id], leaves);
                        if let Some(cached) = polyhedron::cached_surface_event(ctx, &caches.poly_queue, hull, mesh, pair, f64::INFINITY) {
                            if let Some(mut event) = cached {
                                event.key.feature += (i * bb.len() + j) as u64 * stride;
                                ScheduledEvent::consider(&mut pair_best, event);
                            }
                            continue;
                        }
                    }
                }
                let candidate = match (aa[i], bb[j]) {
                    (Shape::Convex(hull), Shape::TriangleMesh(surface)) => {
                        polyhedron::sweep(ctx, caches, a, hull, b, surface, f64::INFINITY, rescues)
                    }
                    (Shape::TriangleMesh(surface), Shape::Convex(hull)) => {
                        polyhedron::sweep(ctx, caches, b, hull, a, surface, f64::INFINITY, rescues)
                    }
                    (Shape::Convex(hull_a), Shape::Convex(hull_b)) => {
                        polyhedron::sweep_convex(ctx, caches, a, hull_a, b, hull_b, f64::INFINITY)
                    }
                    _ => None,
                };
                if let Some(mut candidate) = candidate {
                    candidate.key.feature += (i * bb.len() + j) as u64 * stride;
                    ScheduledEvent::consider(&mut pair_best, candidate);
                }
            }
        }
        pair_best
    }

    #[cfg(test)]
    fn first_event(&mut self, max_time: f64) -> Option<ScheduledEvent> {
        self.first_event_in_window(max_time, false, false)
    }
    fn first_event_in_window(
        &mut self,
        max_time: f64,
        reuse_queue: bool,
        incremental: bool,
    ) -> Option<ScheduledEvent> {
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::FirstEvent);
        let mut best = None::<ScheduledEvent>;
        let now = self.clock.time_seconds;
        let last_psi = self.clock.last_psi_seconds;
        let last_psi_bits = last_psi.to_bits();
        let next_psi_bits = self.next_psi_nominal.to_bits();
        let bp_gen = self.broadphase.active_pairs_gen();

        let mut rescues = std::mem::take(&mut self.event_queue.rescues);
        rescues.clear();
        let mut aa = Vec::new();
        let mut bb = Vec::new();

        let fast_reuse = reuse_queue
            && self.event_queue.active_pairs_gen == bp_gen
            && !self.event_queue.any_dirty
            && self.event_queue.last_psi_bits == last_psi_bits
            && self.event_queue.next_psi_bits == next_psi_bits;

        if !fast_reuse {
            let bp_changed = self.event_queue.active_pairs_gen != bp_gen;
            if bp_changed {
                self.sync_event_queue();
            }
            let same_psi_window = incremental
                && !bp_changed
                && self.event_queue.last_psi_bits == last_psi_bits
                && self.event_queue.next_psi_bits == next_psi_bits;
            let ctx = QueryContext {
                time_seconds: now,
                last_psi_seconds: last_psi,
                psi: self.psi,
                next_psi_nominal: self.next_psi_nominal,
                gravity: self.gravity,
                broadphase: &self.broadphase,
            };
            let bodies = &self.bodies;
            let caches = &mut self.caches;
            let eq = &mut self.event_queue;
            let mut dirty_slots = std::mem::take(&mut eq.dirty_slots);
            let slot_count = if same_psi_window {
                dirty_slots.len()
            } else {
                dirty_slots.clear();
                eq.cached_pairs.len()
            };
            for iter_idx in 0..slot_count {
                let slot_idx = if same_psi_window {
                    dirty_slots[iter_idx]
                } else {
                    iter_idx
                };
                let (aid, bid, is_compound) = {
                    let slot = &eq.cached_pairs[slot_idx];
                    (slot.aid, slot.bid, slot.is_compound)
                };
                let a = &bodies[&aid];
                let b = &bodies[&bid];
                if !a.collision_enabled
                    || !b.collision_enabled
                    || ((a.fixed || a.sleeping) && (b.fixed || b.sleeping))
                {
                    let slot = &mut eq.cached_pairs[slot_idx];
                    slot.dirty = false;
                    if slot.event.is_some() {
                        eq.next_generation = eq.next_generation.wrapping_add(1).max(1);
                        let generation = eq.next_generation;
                        slot.event = None;
                        slot.generation = generation;
                    }
                    continue;
                }
                let is_clean = {
                    let slot = &eq.cached_pairs[slot_idx];
                    !slot.dirty
                        && slot.stamp.last_psi == last_psi_bits
                        && slot.stamp.next_psi == next_psi_bits
                        && slot.stamp.revs == [a.query_revision, b.query_revision]
                        && slot.stamp.clock_revs == [a.clock_revision, b.clock_revision]
                        && now >= slot.computed_at
                        && slot.event.is_none_or(|(abs_time, _)| abs_time >= now)
                };
                if is_clean {
                    continue;
                }
                let event = Self::evaluate_bucket_a_pair(
                    ctx, caches, a, b, is_compound, &mut aa, &mut bb, &mut rescues,
                );
                let revival = ctx.broadphase.pair_revived_at(aid, bid).map(f64::to_bits);
                eq.next_generation = eq.next_generation.wrapping_add(1).max(1);
                let generation = eq.next_generation;
                let entry_event = event.map(|e| (last_psi + f64::from(e.queued), e));
                let slot = &mut eq.cached_pairs[slot_idx];
                slot.stamp = PairEventStamp {
                    last_psi: last_psi_bits,
                    next_psi: next_psi_bits,
                    revs: [a.query_revision, b.query_revision],
                    clock_revs: [a.clock_revision, b.clock_revision],
                    revival,
                };
                slot.computed_at = now;
                slot.dirty = false;
                slot.generation = generation;
                slot.event = entry_event;
                if let Some((abs_time, e)) = entry_event {
                    eq.heap.push(HeapEntry {
                        slot: slot_idx,
                        pair: (aid, bid),
                        generation,
                        abs_time,
                        event: e,
                    });
                }
            }
            dirty_slots.clear();
            eq.dirty_slots = dirty_slots;
            eq.any_dirty = false;
            eq.last_psi_bits = last_psi_bits;
            eq.next_psi_bits = next_psi_bits;
            if eq.heap.len() > eq.cached_pairs.len() * 4 + 64 {
                eq.compact_heap();
            }
        }

        // Peek min-heap for best Bucket A event in [now, now + max_time].
        loop {
            let Some(&top) = self.event_queue.heap.peek() else {
                break;
            };
            let valid = self.event_queue.cached_pairs.get(top.slot)
                .is_some_and(|s| s.generation == top.generation);
            if !valid {
                self.event_queue.heap.pop();
                continue;
            }
            if top.abs_time < now {
                self.event_queue.heap.pop();
                let ctx = QueryContext {
                    time_seconds: now,
                    last_psi_seconds: last_psi,
                    psi: self.psi,
                    next_psi_nominal: self.next_psi_nominal,
                    gravity: self.gravity,
                    broadphase: &self.broadphase,
                };
                let (aid, bid, is_compound) = {
                    let s = &self.event_queue.cached_pairs[top.slot];
                    (s.aid, s.bid, s.is_compound)
                };
                let a = &self.bodies[&aid];
                let b = &self.bodies[&bid];
                let event = Self::evaluate_bucket_a_pair(
                    ctx, &mut self.caches, a, b, is_compound, &mut aa, &mut bb, &mut rescues,
                );
                let generation = self.event_queue.alloc_generation();
                let entry_event = event.map(|e| (last_psi + f64::from(e.queued), e));
                let slot = &mut self.event_queue.cached_pairs[top.slot];
                slot.computed_at = now;
                slot.dirty = false;
                slot.generation = generation;
                slot.event = entry_event;
                if let Some((abs_time, e)) = entry_event {
                    self.event_queue.heap.push(HeapEntry {
                        slot: top.slot,
                        pair: (aid, bid),
                        generation,
                        abs_time,
                        event: e,
                    });
                }
                continue;
            }
            let elapsed = top.abs_time - now;
            if elapsed <= max_time {
                let mut event = top.event;
                event.elapsed = elapsed;
                ScheduledEvent::consider_ordered(&mut best, event);
            }
            break;
        }

        // Evaluate Bucket B (window-dependent sphere-mesh / sphere-convex / sphere-compound pairs).
        let window_count = self.event_queue.window_pairs.len();
        for idx in 0..window_count {
            let (aid, bid) = self.event_queue.window_pairs[idx];
            let a = &self.bodies[&aid];
            let b = &self.bodies[&bid];
            if !a.collision_enabled
                || !b.collision_enabled
                || ((a.fixed || a.sleeping) && (b.fixed || b.sleeping))
            {
                continue;
            }
            if matches!(a.shape, Shape::Compound(_)) || matches!(b.shape, Shape::Compound(_)) {
                let mut caches = std::mem::take(&mut self.caches);
                {
                    let a = &self.bodies[&aid];
                    let b = &self.bodies[&bid];
                    aa.clear();
                    bb.clear();
                    a.shape.leaves(&mut aa);
                    b.shape.leaves(&mut bb);
                    let ctx = self.query_context();
                    let sphere_and_compound = match (&a.shape, &b.shape) {
                        (Shape::Sphere(_), Shape::Compound(_)) => Some((a, b, &bb)),
                        (Shape::Compound(_), Shape::Sphere(_)) => Some((b, a, &aa)),
                        _ => None,
                    };
                    if let Some((sphere, compound, leaves)) = sphere_and_compound {
                        caches.sphere_compounds
                            .entry((sphere.id, compound.id))
                            .or_default()
                            .update(ctx, &mut caches.poly_serial, sphere, compound, leaves);
                    }
                    let stride = aa
                        .iter()
                        .chain(&bb)
                        .map(|s| match s {
                            Shape::TriangleMesh(m) | Shape::Convex(m) => {
                                m.triangle_count() as u64 + 1
                            }
                            _ => 1,
                        })
                        .max()
                        .unwrap_or(1);
                    let mut pair_best = None;
                    for i in 0..aa.len() {
                        for j in 0..bb.len() {
                            if let Some(mut candidate) = self.leaf_event(
                                &mut caches, a, aa[i], b, bb[j], max_time, &mut rescues,
                            ) {
                                candidate.key.feature += (i * bb.len() + j) as u64 * stride;
                                ScheduledEvent::consider(&mut pair_best, candidate);
                            }
                        }
                    }
                    if let Some(candidate) = pair_best {
                        ScheduledEvent::consider_ordered(&mut best, candidate);
                    }
                }
                self.caches = caches;
                continue;
            }
            let candidate = if matches!((&a.shape, &b.shape), (Shape::Sphere(_), Shape::TriangleMesh(_)))
                && b.fixed
                && a.center_offset == [0.; 3]
            {
                let clock = ccd::SweepClock::from_world(self);
                let mut pair_best = None;
                if let Some(queries) = self.sphere_queries.get_mut(&(aid, bid)) {
                    let sphere = self.bodies.get(&aid).unwrap();
                    let body = self.bodies.get(&bid).unwrap();
                    exact_sphere_mesh_sweep(clock, sphere, body, queries, max_time, &mut pair_best);
                }
                pair_best
            } else if matches!((&a.shape, &b.shape), (Shape::TriangleMesh(_), Shape::Sphere(_)))
                && a.fixed
                && b.center_offset == [0.; 3]
            {
                let clock = ccd::SweepClock::from_world(self);
                let mut pair_best = None;
                if let Some(queries) = self.sphere_queries.get_mut(&(bid, aid)) {
                    let sphere = self.bodies.get(&bid).unwrap();
                    let body = self.bodies.get(&aid).unwrap();
                    exact_sphere_mesh_sweep(clock, sphere, body, queries, max_time, &mut pair_best);
                }
                pair_best
            } else {
                let mut caches = std::mem::take(&mut self.caches);
                let candidate = {
                    let a = &self.bodies[&aid];
                    let b = &self.bodies[&bid];
                    self.leaf_event(&mut caches, a, &a.shape, b, &b.shape, max_time, &mut rescues)
                };
                self.caches = caches;
                candidate
            };
            if let Some(candidate) = candidate.filter(|e| e.elapsed >= 0. && e.elapsed <= max_time) {
                ScheduledEvent::consider_ordered(&mut best, candidate);
            }
        }
        // async_add_speed_object_ws (0x1000a350) queues the correction
        // separately from the core's current interpolation velocity.
        for (id, delta) in rescues.drain(..) {
            let pending = &mut self.bodies.get_mut(&id).unwrap().motion.impact_velocity_change;
            for (value, change) in pending.iter_mut().zip(delta) {
                *value = add_single(*value, change);
            }
        }
        self.event_queue.rescues = rescues;
        best
    }
    fn leaf_event(
        &self,
        caches: &mut QueryCaches,
        a: &Body,
        a_shape: &Shape,
        b: &Body,
        b_shape: &Shape,
        time: f64,
        rescues: &mut Vec<(u32, [f32; 3])>,
    ) -> Option<ScheduledEvent> {
        let velocity = |b: &Body| {
            if b.sleeping {
                [0.0; 3]
            } else {
                b.velocity.map(f64::from)
            }
        };
        let va = velocity(a);
        let vb = velocity(b);
        let mut best = None;
        let ctx = self.query_context();
        match (a_shape, b_shape) {
            (Shape::Sphere(ra), Shape::Sphere(rb)) => {
                best = polyhedron::sweep_spheres(ctx, caches, a, b, *ra as f32 + *rb as f32, time);
            }
            (Shape::Sphere(r), Shape::Convex(m) | Shape::TriangleMesh(m)) => mesh_sweep(
                a,
                a_shape,
                sub(va, vb),
                *r + COLLISION_DISTANCE,
                b,
                b_shape,
                m,
                time,
                &mut best,
                self,
                caches,
            ),
            (Shape::Convex(m) | Shape::TriangleMesh(m), Shape::Sphere(r)) => mesh_sweep(
                b,
                b_shape,
                sub(vb, va),
                *r + COLLISION_DISTANCE,
                a,
                a_shape,
                m,
                time,
                &mut best,
                self,
                caches,
            ),
            (Shape::Convex(hull),Shape::TriangleMesh(surface)) => best=polyhedron::sweep(ctx,caches,a,hull,b,surface,time,rescues),
            (Shape::TriangleMesh(surface),Shape::Convex(hull)) => best=polyhedron::sweep(ctx,caches,b,hull,a,surface,time,rescues),
            (Shape::Convex(hull_a),Shape::Convex(hull_b)) => best=polyhedron::sweep_convex(ctx,caches,a,hull_a,b,hull_b,time),
            _ => (),
        }
        best
    }
    fn append_leaf_contacts(
        &self,
        caches: &mut QueryCaches,
        a: &Body,
        a_shape: &Shape,
        b: &Body,
        b_shape: &Shape,
        scheduled: Option<ContactKey>,
        feature_offset: u64,
        prepared: &[(ContactKey, friction::ContactGeometry)],
        out: &mut Vec<Contact>,
    ) {
        match (a_shape, b_shape) {
            (Shape::Sphere(ra), Shape::Sphere(rb)) => {
                let d = sub(a.origin(), b.origin());
                let len = length(d);
                if len <= ra + rb + 0.02 {
                    let n = unit(d);
                    let mut contact = self.contact(
                        a, b, feature_offset, sub(a.origin(), scale(n, *ra)), n, ra + rb - len,
                    );
                    if contact.friction.is_none() {
                        contact.friction = Some(friction::Friction::spheres(a, b, self.clock.time_seconds));
                    }
                    out.push(contact);
                }
            }
            (Shape::Sphere(r), Shape::TriangleMesh(m) | Shape::Convex(m)) => {
                self.mesh_contacts(caches, a, *r, b, b_shape, m, false, feature_offset, scheduled, out)
            }
            (Shape::TriangleMesh(m) | Shape::Convex(m), Shape::Sphere(r)) => {
                self.mesh_contacts(caches, b, *r, a, a_shape, m, true, feature_offset, scheduled, out)
            }
            (Shape::Convex(hull), Shape::TriangleMesh(mesh)) => {
                self.convex_mesh_contacts(caches, a, hull, b, mesh, scheduled, feature_offset, prepared, out);
            }
            (Shape::TriangleMesh(mesh), Shape::Convex(hull)) => {
                self.convex_mesh_contacts(caches, b, hull, a, mesh, scheduled, feature_offset, prepared, out);
            }
            (Shape::Convex(ma), Shape::Convex(mb)) => {
                let pair = polyhedron::LedgePair::from_leaves([a.id, b.id], [a_shape, b_shape]);
                self.convex_pair_contacts(caches, a, ma, b, mb, pair, feature_offset, scheduled, prepared, out);
            }
            _ => (),
        }
    }
    /// One partner per managed contact, in the same order as the public rows.
    pub fn contact_partners(&self, id: u32) -> &[u32] {
        let neighbors = self.contact_partners.get_or_init(|| {
            let mut neighbors = FastMap::<u32, Vec<u32>>::default();
            for key in self.contacts.keys() {
                neighbors.entry(key.a).or_default().push(key.b);
                neighbors.entry(key.b).or_default().push(key.a);
            }
            neighbors
        });
        neighbors.get(&id).map_or(&[], Vec::as_slice)
    }
    fn impact_island(&self, key: ContactKey) -> BTreeSet<u32> {
        let mut bodies = BTreeSet::new();
        let mut pending = Vec::new();
        for id in [key.a, key.b] {
            if !self.bodies[&id].fixed {
                bodies.insert(id);
                pending.push(id);
            }
        }
        while let Some(id) = pending.pop() {
            for &other in self.contact_partners(id) {
                if !self.bodies[&other].fixed && bodies.insert(other) {
                    pending.push(other);
                }
            }
        }
        bodies
    }
    fn detect_contacts(
        &mut self,
        scheduled: Option<ContactKey>,
        affected: Option<&BTreeSet<u32>>,
        prepared: &[(ContactKey, friction::ContactGeometry)],
    ) -> Vec<Contact> {
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::ContactDetection);
        let mut contacts = std::mem::take(&mut self.contact_rows);
        let mut pairs = Vec::new();
        if let Some(trigger) = scheduled {
            // Only an existing pair or the trigger itself can contribute
            // rows at impact. Reuse the island's contact adjacency to avoid
            // scanning unrelated contacts and restore the original ID order.
            let mut add_pair = |a: u32, b: u32| {
                pairs.push((&self.bodies[&a.min(b)], &self.bodies[&a.max(b)]));
            };
            if let Some(ids) = affected {
                for &id in ids {
                    for &other in self.contact_partners(id) {
                        add_pair(id, other);
                    }
                }
            } else {
                for key in self.contacts.keys() {
                    add_pair(key.a, key.b);
                }
            }
            if affected.is_none_or(|ids| ids.contains(&trigger.a) || ids.contains(&trigger.b)) {
                add_pair(trigger.a, trigger.b);
            }
            pairs.sort_unstable_by_key(|(a, b)| (a.id, b.id));
            pairs.dedup_by_key(|(a, b)| (a.id, b.id));
        }
        let mut bounds_for = |body: &Body| {
            if let Some(bounds) = body.fixed_contact_bounds {
                return bounds;
            }
            let pose = bounds_pose(body);
            let cached = self.bounds_cache.entry(body.id).or_insert_with(|| (pose, body.bounds()));
            if cached.0 != pose {
                *cached = (pose, body.bounds());
            }
            cached.1
        };
        if scheduled.is_some() {
            pairs.retain(|(a, b)| {
                a.collision_enabled
                    && b.collision_enabled
                    && (!(a.fixed || a.sleeping) || !(b.fixed || b.sleeping))
                    && (a.group.is_empty() || a.group != b.group)
                    && bounds_for(a).expanded(0.045).overlaps(bounds_for(b))
            });
        } else {
            let fixed = self.collider_bounds.get_or_init(|| {
                self.bodies
                    .values()
                    .filter_map(|body| body.fixed_contact_bounds.map(|bounds| (body.id, bounds)))
                    .collect::<Vec<_>>()
                    .into()
            });
            let movable = &self.movable_ids;
            let mut moving = movable.iter().map(|id| &self.bodies[id]).filter(|b| b.collision_enabled && !b.sleeping);
            let Some(one) = moving.next() else { return contacts };
            if moving.next().is_none() {
                let bounds = bounds_for(one);
                let expanded = bounds.expanded(0.045);
                let mut include = |id, other_bounds: Aabb| {
                    let overlaps = if one.id < id { expanded.overlaps(other_bounds) }
                        else { other_bounds.expanded(0.045).overlaps(bounds) };
                    if !overlaps { return; }
                    let other = &self.bodies[&id];
                    if !other.collision_enabled || (!one.group.is_empty() && one.group == other.group)
                        || affected.is_some_and(|set| !set.contains(&one.id) && !set.contains(&id)) {
                        return;
                    }
                    pairs.push(if one.id < id { (one, other) } else { (other, one) });
                };
                for &(id, bounds) in fixed.iter() { include(id, bounds); }
                for &id in movable {
                    if id != one.id && self.bodies[&id].collision_enabled { include(id, bounds_for(&self.bodies[&id])); }
                }
                pairs.sort_unstable_by_key(|(a,b)| (a.id,b.id));
            } else {
                // Only movable bodies need fresh bounds; fixed colliders stay in `collider_bounds`.
                let mut movable_entries: Vec<(&Body, Aabb, bool)> =
                    Vec::with_capacity(movable.len());
                for &id in movable {
                    let body = &self.bodies[&id];
                    if body.collision_enabled {
                        movable_entries.push((body, bounds_for(body), !body.sleeping));
                    }
                }
                for (mi, &(a, a_bounds, a_awake)) in movable_entries.iter().enumerate() {
                    if !a_awake {
                        continue;
                    }
                    let a_expanded = a_bounds.expanded(0.045);
                    for &(fid, f_bounds) in fixed.iter() {
                        let overlaps = if a.id < fid {
                            a_expanded.overlaps(f_bounds)
                        } else {
                            f_bounds.expanded(0.045).overlaps(a_bounds)
                        };
                        if !overlaps {
                            continue;
                        }
                        let other = &self.bodies[&fid];
                        if !other.collision_enabled
                            || (!a.group.is_empty() && a.group == other.group)
                            || affected.is_some_and(|set| !set.contains(&a.id) && !set.contains(&fid))
                        {
                            continue;
                        }
                        pairs.push(if a.id < fid { (a, other) } else { (other, a) });
                    }
                    for (mj, &(b, b_bounds, b_awake)) in movable_entries.iter().enumerate() {
                        if mj == mi || (b_awake && mj < mi) {
                            continue;
                        }
                        let overlaps = if a.id < b.id {
                            a_expanded.overlaps(b_bounds)
                        } else {
                            b_bounds.expanded(0.045).overlaps(a_bounds)
                        };
                        if !overlaps {
                            continue;
                        }
                        if (!a.group.is_empty() && a.group == b.group)
                            || affected.is_some_and(|set| !set.contains(&a.id) && !set.contains(&b.id))
                        {
                            continue;
                        }
                        pairs.push(if a.id < b.id { (a, b) } else { (b, a) });
                    }
                }
                pairs.sort_unstable_by_key(|(a, b)| (a.id, b.id));
            }
        }
        let mut caches = std::mem::take(&mut self.caches);
        let early_return = {
            let mut solve_pair = |(a, b): (&Body, &Body), out: &mut Vec<Contact>| {
                match (&a.shape, &b.shape) {
                    (Shape::Compound(_), _) | (_, Shape::Compound(_)) => {
                        let mut aa = Vec::new();
                        let mut bb = Vec::new();
                        a.shape.leaves(&mut aa);
                        b.shape.leaves(&mut bb);
                        let stride = aa
                            .iter()
                            .chain(&bb)
                            .map(|s| match s {
                                Shape::Convex(m) | Shape::TriangleMesh(m) => {
                                    m.triangle_count() as u64 + 1
                                }
                                _ => 1,
                            })
                            .max()
                            .unwrap_or(1);
                        for (i, sa) in aa.iter().enumerate() {
                            for (j, sb) in bb.iter().enumerate() {
                                let offset = (i * bb.len() + j) as u64 * stride;
                                if let (Shape::Convex(ma), Shape::Convex(mb)) = (sa, sb) {
                                    // Contact probes do not publish an object pose. The
                                    // compound's core can be borrowed by every leaf.
                                    let pair = polyhedron::LedgePair::from_leaves([a.id, b.id], [sa, sb]);
                                    self.convex_pair_contacts(&mut caches, a, ma, b, mb, pair, offset, scheduled, prepared, out);
                                    continue;
                                }
                                self.append_leaf_contacts(&mut caches, a, sa, b, sb, scheduled, offset, prepared, out);
                            }
                        }
                    }
                    _ => self.append_leaf_contacts(&mut caches, a, &a.shape, b, &b.shape, scheduled, 0, prepared, out),
                }
            };
            let mut early = false;
            if let Some(trigger) = scheduled
                && let Some(index) = pairs.iter().position(|(a, b)| (a.id, b.id) == (trigger.a, trigger.b))
            {
                solve_pair(pairs.remove(index), &mut contacts);
                // An out-of-range trigger cannot build an impact system.
                // Other pairs only contribute after this precise recheck.
                let first = contacts.iter().filter(|row| row.key.feature == trigger.feature)
                    .min_by_key(|row| row.key);
                if first.is_none_or(|row| -row.penetration >= f64::from(0.01_f32 + 0.01_f32 * 0.1_f32)) {
                    contacts.sort_by_key(|row| row.key);
                    early = true;
                }
            }
            if !early {
                for pair in pairs {
                    solve_pair(pair, &mut contacts);
                }
            }
            early
        };
        self.caches = caches;
        if early_return {
            return contacts;
        }
        contacts.retain(|c| {
            c.penetration >= -COLLISION_DISTANCE - 1e-8
                || scheduled.is_some_and(|k| {
                    k.a == c.key.a && k.b == c.key.b
                        && (k.feature == c.key.feature || c.exact_convex_order.is_some())
                })
                || self.contacts.contains_key(&c.key)
        });
        contacts.sort_by_key(|c| c.key);
        contacts
    }
    fn contact(
        &self,
        a: &Body,
        b: &Body,
        feature: u64,
        point: V,
        normal: V,
        penetration: f64,
    ) -> Contact {
        let key = ContactKey {
            a: a.id,
            b: b.id,
            feature,
            region: ContactRegion::Face,
        };
        self.contact_with_key(a, b, key, point, normal, penetration)
    }
    fn contact_with_key(
        &self,
        a: &Body,
        b: &Body,
        key: ContactKey,
        point: V,
        normal: V,
        penetration: f64,
    ) -> Contact {
        let speed = dot(sub(a.speed_at(point), b.speed_at(point)), normal);
        let restitution =
            (f64::from(a.material.elasticity) * f64::from(b.material.elasticity)).sqrt();
        Contact {
            key,
            point,
            normal,
            penetration,
            normal_impulse: 0.0,
            friction_impulse: [0.0; 3],
            first_seen: self
                .contacts
                .get(&key)
                .map_or(self.clock.time_seconds, |c| c.first_seen),
            last_seen: self.clock.time_seconds,
            friction: self.contacts.get(&key).and_then(|c| c.friction.clone()),
            exact_convex_order: None,
            target_velocity: if speed < -1.0 {
                -speed * restitution
            } else {
                0.0
            },
        }
    }

    fn convex_mesh_contacts(
        &self,
        caches: &mut QueryCaches,
        a: &Body,
        hull: &CollisionMesh,
        b: &Body,
        mb: &CollisionMesh,
        scheduled: Option<ContactKey>,
        feature_offset: u64,
        prepared: &[(ContactKey, friction::ContactGeometry)],
        out: &mut Vec<Contact>,
    ) {
        let bounds = a.mesh_bounds(hull).expanded(0.02);
        let r = b.orientation_basis();
        let origin = b.origin();
        let centered = Aabb { min: sub(bounds.min, origin), max: sub(bounds.max, origin) };
        let query = centered.projected(std::array::from_fn(|i| r.map(|row| row[i])));
        let ctx = self.query_context();
        mb.query_each(query, &mut |triangle| {
            // This overlap scan precedes the PSI commit. An unused candidate
            // must not publish its old interpolated pose or feature handles.
            let Some(query) = polyhedron::closest(ctx, caches, a, hull, b, mb, triangle, false) else {
                return;
            };
            if query.distance <= 0.045 {
                let key = ContactKey {
                    a: a.id.min(b.id),
                    b: a.id.max(b.id),
                    feature: u64::from(triangle.feature) + feature_offset,
                    region: polyhedron::region(&query, hull, triangle),
                };
                let triggered = scheduled.is_some_and(|k| {
                    k.a == key.a && k.b == key.b && k.feature == key.feature
                });
                if query.distance > COLLISION_DISTANCE + 1e-8
                    && !triggered
                    && !self.contacts.contains_key(&key)
                {
                    return;
                }
                out.push(self.poly_contact(a, b, key, query, prepared));
            }
        });
    }
    fn poly_contact(&self, a: &Body, b: &Body, key: ContactKey, query: polyhedron::Closest,
        prepared: &[(ContactKey, friction::ContactGeometry)]) -> Contact {
        let primary = if query.first == 0 { a } else { b };
        let retained = self.contacts.get(&key).and_then(|row| row.friction.as_ref());
        // The PSI preparation published these same object poses. Reuse its
        // anchor only if the directed features (including winding) agree.
        let cached = !prepared.is_empty() && retained.is_some_and(|state|
            state.matches_polyhedron(primary.id, &query))
            && prepared.binary_search_by_key(&key, |g| g.0).is_ok();
        let fresh = (!cached).then(|| friction::Friction::polyhedron(a, b, query, self.clock.time_seconds));
        let state = fresh.as_ref().or(retained).unwrap();
        let (normal, point) = state.surface_contact(primary);
        let n = normal.map(|v| f64::from(if primary.id == a.id { -v } else { v }));
        let mut contact = if a.id > b.id {
            self.contact_with_key(b, a, key, point, scale(n, -1.), -query.distance)
        } else {
            self.contact_with_key(a, b, key, point, n, -query.distance)
        };
        if contact.friction.is_none() { contact.friction = fresh; }
        contact
    }
    fn convex_pair_contacts(&self,caches:&mut QueryCaches,a:&Body,ma:&CollisionMesh,b:&Body,mb:&CollisionMesh,pair:polyhedron::LedgePair,feature_offset:u64,scheduled:Option<ContactKey>,prepared:&[(ContactKey, friction::ContactGeometry)],out:&mut Vec<Contact>) {
        let ctx = self.query_context();
        let Some(query)=polyhedron::closest_convex(ctx,caches,pair,a,ma,b,mb)else {return;};
        if query.distance>0.045 {return;}
        let key=ContactKey {a:a.id,b:b.id,feature:feature_offset,region:polyhedron::convex_region(&query,ma,mb)};
        let trigger_pair = scheduled.is_some_and(|k| (k.a, k.b) == (a.id, b.id));
        if !trigger_pair && !self.contacts.contains_key(&key)
            && (scheduled.is_some() || query.distance > 0.) {
            return;
        }
        let mut contact = self.poly_contact(a, b, key, query, prepared);
        if a.sleeping != b.sleeping && !a.fixed && !b.fixed {
            contact.exact_convex_order = polyhedron::exact_convex_order(caches, pair);
        }
        out.push(contact);
    }
    fn mesh_contacts(
        &self,
        caches: &mut QueryCaches,
        sphere: &Body,
        radius: f64,
        mesh_body: &Body,
        mesh_shape: &Shape,
        mesh: &CollisionMesh,
        reverse: bool,
        feature_offset: u64,
        scheduled: Option<ContactKey>,
        out: &mut Vec<Contact>,
    ) {
        let matrix = mesh_body.orientation_basis();
        let origin = mesh_body.origin();
        let center = inverse(matrix, sub(sphere.origin(), origin));
        let leaf_feature = std::cell::OnceCell::new();
        let terminal_hull = matches!(self.bodies[&mesh_body.id].shape, Shape::Convex(_));
        let is_convex_leaf = matches!(mesh_shape, Shape::Convex(_));
        let ctx = self.query_context();
        let caches_cell = std::cell::RefCell::new(caches);
        let closest_leaf = || {
            *leaf_feature.get_or_init(|| {
                if terminal_hull {
                    self.sphere_hull_feature(sphere, mesh_body, mesh).map(|(handle, _)| handle)
                } else if is_convex_leaf {
                    polyhedron::sphere_convex(ctx, *caches_cell.borrow_mut(), sphere, mesh_body, mesh, false)
                } else {
                    None
                }
            })
        };
        let is_compound = matches!(self.bodies[&mesh_body.id].shape, Shape::Compound(_));
        let compound_info = std::cell::OnceCell::new();
        let get_compound_info = || {
            *compound_info.get_or_init(|| {
                if is_convex_leaf && is_compound {
                    caches_cell
                        .borrow()
                        .sphere_compounds
                        .get(&(sphere.id, mesh_body.id))
                        .map_or((None, None, None), |query| {
                            // The waking core walks its exact synapses, including
                            // other child ledges of the same compound (0x1001d4d0).
                            let exact_contact = (sphere.sleeping || mesh_body.sleeping)
                                .then(|| query.exact_contact(sphere, mesh_body, mesh, self.clock.time_seconds))
                                .flatten();
                            (query.edge(mesh), query.exact_face(mesh), exact_contact)
                        })
                } else {
                    (None, None, None)
                }
            })
        };
        let query_tracked = self
            .sphere_queries
            .get(&(sphere.id, mesh_body.id))
            .map(|q| &q.tracked);
        let trigger = scheduled.filter(|key| {
            [key.a, key.b] == [sphere.id.min(mesh_body.id), sphere.id.max(mesh_body.id)]
                && (feature_offset..feature_offset + mesh.triangle_count() as u64).contains(&key.feature)
        });
        let is_fixed_mesh = mesh_body.fixed
            && matches!(self.bodies[&mesh_body.id].shape, Shape::TriangleMesh(_));
        mesh.query_each(Aabb::point(center).expanded(radius + 0.045), &mut |triangle| {
            let (directed_edge, compound_face, exact_contact) = get_compound_info();
            let (q, region) = triangle.closest_feature(center);
            let d = sub(center, q);
            let distance = length(d);
            if distance > radius + 0.045 {
                return;
            }
            let key = ContactKey {
                a: sphere.id.min(mesh_body.id),
                b: sphere.id.max(mesh_body.id),
                feature: u64::from(triangle.feature) + feature_offset,
                region: region.into(),
            };
            if scheduled.is_none() && is_fixed_mesh && distance > radius
                && !self.contacts.contains_key(&key)
            {
                return;
            }
            let normal = transform(
                matrix,
                if distance > 1e-12 {
                    scale(d, 1.0 / distance)
                } else {
                    triangle.normal()
                },
            );
            // Contact response uses the sphere surface point, retaining the
            // separation gap to the other surface rather than extending the arm.
            let point = sub(
                sphere.origin(),
                scale(normal.map(|v| f64::from(v as f32)), radius),
            );
            let mut contact = if reverse {
                self.contact_with_key(
                    mesh_body,
                    sphere,
                    key,
                    point,
                    scale(normal, -1.0),
                    radius - distance,
                )
            } else {
                self.contact_with_key(sphere, mesh_body, key, point, normal, radius - distance)
            };
            if let Some((handle, order)) = exact_contact {
                // Growth and impact reuse the same mindist for the trigger
                // ledge (ivp_impact.cxx, 0x10023d43). Its adjacent triangles
                // must not create a second row during the wake-up.
                let matches_ledge = trigger.map_or_else(
                    || handle.edge / 3 == triangle.feature as usize && match region {
                        proximity::Feature::Vertex(_) => handle.kind == 0,
                        proximity::Feature::Edge(_) => handle.kind == 1,
                        proximity::Feature::Face(_) => handle.kind == 2,
                    },
                    |trigger| trigger.feature == key.feature,
                );
                if matches_ledge {
                    contact.exact_convex_order = Some(order);
                }
            }
            if contact.friction.is_none() {
                let hull_edge = (terminal_hull && matches!(region, proximity::Feature::Edge(_)))
                    .then(closest_leaf)
                    .flatten()
                    .filter(|handle| handle.kind == 1)
                    .map(|handle| mesh.topology().edge_vertices(handle.edge));
                // IVP_Contact_Point copies the impact mindist's synapse edge
                // (ivp_friction.cxx, 0x1001a8b0). PF uses that directed
                // edge to build the friction basis (0x1001f003–0x1001f036).
                let hull_face = || {
                    if !matches!(region, proximity::Feature::Face(_)) {
                        return None;
                    }
                    let matching_face = |h: &poly_query::Handle| {
                        h.kind == 2 && h.edge / 3 == triangle.feature as usize
                    };
                    let handle = compound_face
                        .map(|(handle, _)| handle)
                        .filter(matching_face)
                        .or_else(|| closest_leaf().filter(matching_face))?;
                    Some(proximity::Feature::Face(handle.edge % 3))
                };
                let hint = hull_edge
                    .and_then(|edge| region.with_edge_direction(triangle, edge))
                    .or_else(hull_face)
                    .or_else(|| query_tracked
                        .and_then(|map| map.get(&triangle.feature))
                        .map(|p| p.feature))
                    .or_else(|| directed_edge.and_then(|edge| region.with_edge_direction(triangle, edge)));
                contact.friction = Some(friction::Friction::triangle(
                    triangle,
                    mesh_body,
                    sphere,
                    normal,
                    self.clock.time_seconds,
                    hint,
                ));
            }
            out.push(contact);
        });
    }
    fn solve_contacts(&mut self, scheduled: Option<ContactKey>) -> Result<bool> {
        self.solve_contacts_in(scheduled, None, None)
    }
    fn solve_contacts_in(
        &mut self,
        scheduled: Option<ContactKey>,
        scope: Option<&BTreeSet<u32>>,
        prepared: Option<&[(ContactKey, friction::ContactGeometry)]>,
    ) -> Result<bool> {
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::ContactSolve);
        let geometry = prepared.unwrap_or_default();
        let scheduled = scheduled.map(|key| {
            self.rechecked_convex_face(key).map_or(key, |feature| ContactKey { feature, ..key })
        });
        let impact = scheduled.is_some();
        let impact_bodies = scheduled.map(|key| self.impact_island(key));
        let mut contacts = self.detect_contacts(scheduled, impact_bodies.as_ref().or(scope), geometry);
        #[cfg(feature = "physics-profile")]
        let _response = profiling::span(profiling::Component::ContactResponse);
        // PSI preparation visited every awake persistent row before the
        // controllers changed velocities. An isolated singleton needs no
        // scan of the disconnected sleeping pairs.
        if !impact && scope.is_none() && prepared.is_some() && geometry.len() <= 1
            && self.pending_friction_disconnects.is_empty() && contacts.len() <= 1
            && self.friction_systems.get().is_some_and(|s| s.total_rows == self.contacts.len())
            && contacts.iter().all(|row| geometry.first().is_some_and(|g| g.0 == row.key))
            && self.joints.values().map(|j| &j.anchors).chain(self.springs.values().map(|s| &s.anchors))
                .all(|j| [j.a,j.b].into_iter().all(|id| self.bodies[&id].fixed || self.bodies[&id].sleeping))
        {
            if geometry.is_empty() {
                self.contact_rows = contacts;
                return Ok(true);
            }
            let (key, cached) = geometry[0];
            let a = &self.bodies[&key.a];
            let b = &self.bodies[&key.b];
            if (a.fixed || b.fixed || a.sleeping == b.sleeping)
                && friction::persistent(contacts.first().unwrap_or(&self.contacts[&key]))
            {
                if let Some(fresh) = contacts.pop() {
                    *self.contacts.get_mut(&key).unwrap() = fresh;
                }
                let row = self.contacts.get_mut(&key).unwrap();
                let (a, b) = body_pair_mut(&mut self.bodies, key.a, key.b);
                friction::solve_tangent(a, b, row, self.psi, self.inverse_psi, None, Some(cached));
                friction::solve_normal(a, b, row, self.inverse_psi, Some(cached));
                self.contact_rows = contacts;
                return Ok(true);
            }
        }
        let in_scope = |key: ContactKey| {
            scope.is_none_or(|ids| {
                let ends = [key.a, key.b];
                ends.iter().any(|id| ids.contains(id))
                    && ends.iter().all(|id| {
                        let body = &self.bodies[id];
                        body.fixed || body.sleeping || ids.contains(id)
                    })
            })
        };
        // A sleeping island without an edge to the active solve keeps its
        // contact rows in place. A new collision or a joint to a sleeping
        // partner can wake the island within this call.
        let inactive = |id: u32| {
            let b = &self.bodies[&id];
            b.fixed || b.sleeping
        };
        let crosses_sleep = |a: u32, b: u32| {
            let a = &self.bodies[&a];
            let b = &self.bodies[&b];
            !a.fixed && !b.fixed && a.sleeping != b.sleeping
        };
        let island = impact_bodies.as_ref().filter(|_| scope.is_none()
            && self.contacts.values().all(|c| c.friction.is_some()));
        let outside_island = |key: ContactKey| island.is_some_and(|ids| !ids.contains(&key.a) && !ids.contains(&key.b));
        let separate = island.is_some() || scope.is_none() && self.pending_friction_disconnects.is_empty()
            && !contacts.iter().any(|c| crosses_sleep(c.key.a, c.key.b))
            && !self.friction_pairs.iter().any(|&(a,b)| crosses_sleep(a,b))
            && !self.joints.values().map(|j| &j.anchors).chain(self.springs.values().map(|s| &s.anchors))
                .any(|j| crosses_sleep(j.a,j.b))
            && scheduled.is_none_or(|k| ![k.a,k.b].iter().any(|id| self.bodies[id].sleeping && !self.bodies[id].fixed));
        let sleeping_row = |key: ContactKey| match island {
            Some(_) => outside_island(key),
            None => inactive(key.a) && inactive(key.b),
        };
        let dormant_count = if separate {
            self.contacts.values().filter(|c| sleeping_row(c.key)).count()
        } else {
            contacts.extend(self.contacts.values().filter(|c| sleeping_row(c.key)).cloned());
            contacts.sort_by_key(|c| c.key);
            0
        };
        let unaffected = scope.map(|_| {
            contacts.retain(|contact| in_scope(contact.key));
            self.contacts.values().filter(|contact| !in_scope(contact.key)).cloned().collect::<Vec<_>>()
        });
        if !impact {
            // A positive-gap polyhedron starts contact through a queued event.
            // A separated sphere/mesh pair also needs an admitted query.
            contacts.retain(|contact| {
                if contact.penetration >= 0. || self.contacts.contains_key(&contact.key) {
                    return true;
                }
                let key = contact.key;
                let a = &self.bodies[&key.a];
                let b = &self.bodies[&key.b];
                if matches!((&a.shape, &b.shape), (Shape::Sphere(_), Shape::Sphere(_))) {
                    // A separated pair only gains a friction row when its
                    // timed mindist reaches the impact path (0x100181fe).
                    return false;
                }
                if (a.sleeping || b.sleeping) && matches!(
                    (&a.shape, &b.shape),
                    (Shape::Sphere(_), Shape::Convex(_)) | (Shape::Convex(_), Shape::Sphere(_))
                ) {
                    // A separated sphere/ledge candidate cannot wake a
                    // core at a bulk PSI. The impact revives both cores and
                    // grows their friction system before solving (0x1001d59b).
                    return false;
                }
                let query = match (&a.shape, &b.shape) {
                    (Shape::Sphere(_), Shape::TriangleMesh(_)) => Some((a.id, b.id)),
                    (Shape::TriangleMesh(_), Shape::Sphere(_)) => Some((b.id, a.id)),
                    _ => None,
                };
                if let Some((sphere, mesh)) = query {
                    // Being in the exact mindist list does not create a
                    // friction row. The static mesh's separated contacts
                    // enter through simulate_time_event (0x100181fe).
                    return !self.bodies[&mesh].fixed
                        && self.sphere_query_is_exact(sphere, mesh, key.feature as u32);
                }
                !matches!(key.region, ContactRegion::Polyhedron { .. })
            });
        }
        let scheduled=scheduled.map(|key|contacts.iter().find(|c|c.key.a==key.a&&c.key.b==key.b&&c.key.feature==key.feature).map_or(key,|c|c.key));
        if let Some(key) = scheduled
            && !contacts.iter().any(|c| {
                c.key == key
                    && -c.penetration < f64::from(0.01_f32 + 0.01_f32 * 0.1_f32)
            })
        {
            // Infinite-plane predictions can leave the finite face before
            // they fire. Recheck the triggering query before assembling an
            // impact system; a nearby triangle must not receive its impulse
            // at this rejected prediction's time.
            self.recheck_sphere_triangle(key, false);
            contacts.clear();
            self.contact_rows = contacts;
            return Ok(false);
        }
        // The tangential spring can still act on an old contact before
        // the pressure controller removes it. Search only the sorted
        // geometric results so retained rows never shadow a fresh result.
        let detected = contacts.len();
        for contact in self.contacts.values() {
            if contact.friction.is_some()
                && !(separate && sleeping_row(contact.key))
                && contacts[..detected].binary_search_by_key(&contact.key, |c| c.key).is_err()
                && in_scope(contact.key)
            {
                contacts.push(contact.clone());
            }
        }
        // With one persistent awake row, the native tangent and static
        // controllers act on the same pair, with no ordering or fusion work.
        // Sleeping constraints cannot intervene in this closed component.
        if !impact && separate && scope.is_none() && contacts.len() <= 1
            && contacts.len() + dormant_count == self.contacts.len()
            && self.joints.values().all(|j| inactive(j.anchors.a) && inactive(j.anchors.b))
            && contacts.iter().all(|c| self.contacts.contains_key(&c.key) && friction::persistent(c))
        {
            if let Some(mut row) = contacts.pop() {
                let key = row.key;
                let (a, b) = body_pair_mut(&mut self.bodies, key.a, key.b);
                let cached = friction::ContactGeometry::find(geometry, key);
                friction::solve_tangent(a, b, &mut row, self.psi, self.inverse_psi, None, cached);
                friction::solve_normal(a, b, &mut row, self.inverse_psi, cached);
                *self.contacts.get_mut(&key).unwrap() = row;
            }
            self.contact_rows = contacts;
            return Ok(true);
        }
        if impact {
            // The queued mindist starts the impact system. Other approaching
            // contacts are processed after that trigger, including triangles
            // sharing its edge; their geometric feature numbers are not an
            // impact priority.
            contacts.sort_by_key(|c| (scheduled != Some(c.key), c.key));
        } else if contacts.len() != detected {
            contacts.sort_by_key(|c| c.key);
        }
        let empty_island = BTreeSet::new();
        let impact_bodies = impact_bodies.as_ref().unwrap_or(&empty_island);
        let synchronized = if impact {
            impact_bodies.iter().map(|id| (*id, self.bodies[id].pre_impact_pose())).collect::<FastMap<_, _>>()
        } else {
            FastMap::default()
        };
        let mut known = scheduled.map(|key| [key.a, key.b].into_iter().filter(|id| !self.bodies[id].fixed).collect::<BTreeSet<_>>()).unwrap_or_default();
        let remaining = self.clock.last_psi_seconds + self.psi - self.clock.time_seconds;
        let mut grown_contact = None;
        if let Some(trigger) = scheduled {
            let a = &self.bodies[&trigger.a];
            let b = &self.bodies[&trigger.b];
            let (reviving, other) = if a.sleeping { (a, b) } else { (b, a) };
            if !reviving.fixed && reviving.sleeping && !other.fixed && !other.sleeping
                && !self.contacts.values().any(|row| {
                    [row.key.a, row.key.b].contains(&other.id) && row.friction.is_some()
                })
            {
                // grow_friction_system (ivp_friction.cxx, 0x1001d4d0)
                // visits exact synapses in list order and creates a contact
                // at 0x1001d59b before impact synchronization (0x100240f8).
                // The first contact creates the other core's friction system
                // and blocks further admissions for the same core.
                let candidate = contacts.iter_mut().filter(|row| {
                    row.key.a == trigger.a && row.key.b == trigger.b
                        && (row.key == trigger || row.exact_convex_order.is_some())
                        && (-row.penetration as f32) < 0.045_f32
                }).max_by_key(|row| row.exact_convex_order);
                if let Some(contact) = candidate {
                    friction::initialize(a, b, contact);
                    grown_contact = Some((contact.key, reviving.id));
                }
            }
            for id in &known {
                let body = self.bodies.get_mut(id).unwrap();
                if body.sleeping {
                    // do_impact revives the trigger cores at 0x100240c1
                    // before synchronizing them at 0x100240f8. The zero-speed
                    // PSI setup writes the reciprocal of the remaining time
                    // at 0x1000cc8c, which synchronization reads at 0x1000d03b.
                    body.revive_at_impact(self.clock.time_seconds, remaining);
                    body.cache_revived_object_pose(self.clock.time_seconds);
                }
                body.synchronize_impact(self.clock.time_seconds)?;
            }
            for contact in contacts.iter_mut().filter(|row| row.key == trigger) {
                let a = &self.bodies[&trigger.a];
                let b = &self.bodies[&trigger.b];
                friction::refresh_contact(a, b, contact, self.clock.time_seconds);
                let _ = friction::prepare(a, b, contact, self.clock.time_seconds);
            }
        }
        let mut scratch = std::mem::take(&mut self.contact_response_scratch);
        let outcome: Result<()> = (|| {
        let impacts = &mut scratch.impacts;
        impacts.clear();
        for c in &contacts {
            let triggering = scheduled == Some(c.key);
            let existing = self.contacts.contains_key(&c.key);
            let eligible = if impact {
                (triggering || existing)
                    && (impact_bodies.contains(&c.key.a) || impact_bodies.contains(&c.key.b))
            } else {
                !existing
            };
            if !eligible {
                continue;
            }
            let a = &self.bodies[&c.key.a];
            let b = &self.bodies[&c.key.b];
            let relative = sub(a.speed_at(c.point), b.speed_at(c.point));
            // A queued face event can recalculate to a separating
            // edge. The native impact system still admits that
            // trigger and performs its low-speed rescue response.
            if triggering || dot(relative, c.normal) < -1e-10 {
                impacts.push((
                    c.key,
                    CollisionEvent {
                        a: c.key.a,
                        b: c.key.b,
                        point: c.point,
                        normal: c.normal,
                        relative_velocity: relative,
                        time_seconds: self.clock.time_seconds,
                    },
                ));
            }
        }
        let impact_keys = &mut scratch.impact_keys;
        impact_keys.clear();
        for (key, _) in impacts.iter() {
            impact_keys.insert(*key);
        }
        let impacted = &mut scratch.impacted;
        impacted.clear();
        if !impact && !impact_keys.is_empty() {
            for k in impact_keys.iter() {
                impacted.insert(k.a);
                impacted.insert(k.b);
            }
        }
        let track_rechecks = impact && !self.failed_convex_events.is_empty();
        let impact_recheck_order = &mut scratch.impact_recheck_order;
        impact_recheck_order.clear();
        let resolved = &mut scratch.resolved;
        resolved.clear();
        if let Some((key, _)) = grown_contact {
            resolved.insert(key);
        }
        if !impact_keys.is_empty() {
            for contact in &mut contacts {
                if !impact_keys.contains(&contact.key)||(impact&&scheduled.is_some_and(|key|key!=contact.key)) {
                    continue;
                }
                let (a, b) = body_pair_mut(&mut self.bodies, contact.key.a, contact.key.b);
                let response=impact::resolve(a, b, contact, self.psi,impact,0,None);
                if response.changed {
                    resolved.insert(contact.key);
                    impacted.extend(response.pushed.into_iter().flatten());
                    // The trigger's two cores start on the native impact
                    // system's affected list, even when one impulse is delayed.
                    if impact {
                        impacted.extend(known.iter().copied());
                    }
                    if track_rechecks {
                        // The impact system starts with the contact's synapses
                        // in their stored order (ivp_impact.cxx).
                        let first = contact.friction.as_ref().map_or(contact.key.a, |row| row.body_id());
                        let second = if first == contact.key.a { contact.key.b } else { contact.key.a };
                        impact_recheck_order.extend([first, second].into_iter().filter(|id| known.contains(id)));
                    }
                }
            }
        }
        if impact {
            struct ImpactRow {
                persistent: bool,
                resolved: bool,
                unchanged: bool,
                pushes: u32,
                geometry: Option<friction::ImpactGeometry>,
                prediction: Option<(f32, f32)>,
            }
            // The persistent contact map is unchanged until all propagated
            // impulses have been processed.
            let mut rows: Vec<_> = contacts
                .iter()
                .map(|contact| ImpactRow {
                    persistent: self.contacts.contains_key(&contact.key),
                    resolved: resolved.contains(&contact.key),
                    unchanged: false,
                    pushes: 0,
                    geometry: None,
                    prediction: None,
                })
                .collect();
            // Pair contacts are appended by creation and visited backwards.
            // Their geometric feature keys do not define impact priority.
            let mut impact_order=(0..contacts.len()).collect::<Vec<_>>();
            impact_order.sort_by(|&i,&j| {
                let pair=|i:usize|(contacts[i].key.a,contacts[i].key.b);
                let start=scheduled.map(|k|(k.a,k.b));
                (Some(pair(j))==start).cmp(&(Some(pair(i))==start))
                    .then_with(||pair(i).cmp(&pair(j)))
                    .then_with(||contacts[j].first_seen.total_cmp(&contacts[i].first_seen))
                    .then(i.cmp(&j))
            });
            for _ in 0..5000 {
                let mut worst = None;
                let mut distance = 0.01_f32;
                for &index in &impact_order {
                    let contact = &mut contacts[index];
                    let row = &mut rows[index];
                    if row.unchanged
                        || (!row.persistent && !row.resolved)
                        || (!impacted.contains(&contact.key.a) && !impacted.contains(&contact.key.b))
                    {
                        continue;
                    }
                    let a = &self.bodies[&contact.key.a];
                    let b = &self.bodies[&contact.key.b];
                    // The original row keeps its anchors and normal moment arms
                    // even if an adjacent core is synchronized during the impact.
                    if row.geometry.is_none() {
                        if scheduled != Some(contact.key) {
                            let _ = friction::prepare(a, b, contact, self.clock.time_seconds);
                        }
                        row.geometry = friction::impact_geometry(a, b, contact);
                    }
                    let Some(geometry) = row.geometry else { continue; };
                    if row.prediction.is_none() {
                        row.prediction = friction::impact_prediction(a, b, contact, geometry, self.psi);
                    }
                    if let Some((predicted, addon)) = row.prediction {
                        if predicted < distance {
                            distance = predicted;
                            worst = Some((index, geometry.anchors, addon));
                        }
                    }
                }
                let Some((index, anchors, addon)) = worst else { break };
                let contact=&mut contacts[index];
                for id in [contact.key.a,contact.key.b] {
                    if !self.bodies[&id].fixed&&known.insert(id) {
                        self.bodies.get_mut(&id).unwrap().synchronize_impact(self.clock.time_seconds)?;
                    }
                }
                let (a, b) = body_pair_mut(&mut self.bodies, contact.key.a, contact.key.b);
                rows[index].pushes += 1;
                let count = rows[index].pushes;
                let response=impact::resolve(a,b,contact,self.psi,true,count,Some((anchors, addon)));
                if response.changed {
                    rows[index].resolved = true;
                    resolved.insert(contact.key);
                    for row in &mut rows {
                        row.unchanged = false;
                    }
                    if track_rechecks {
                        // Subsequent pushes append previously untouched
                        // cores in reverse solver-side order.
                        impact_recheck_order.extend(response.pushed.into_iter().rev()
                            .flatten().filter(|id| !impacted.contains(id)));
                    }
                    // The first push on an adjacent core extends the system
                    // with its other pairs. A later push on that core also
                    // invalidates the predictions already in the system.
                    let invalidated = response.pushed.map(|id| id.filter(|&id| !impacted.insert(id)));
                    if invalidated != [None; 2] {
                        for (contact, row) in contacts.iter().zip(&mut rows) {
                            if invalidated.contains(&Some(contact.key.a)) || invalidated.contains(&Some(contact.key.b)) {
                                row.prediction = None;
                            }
                        }
                    }
                } else {
                    rows[index].unchanged = true;
                }
            }
        }
        for id in &known {
            if !impacted.contains(id) {
                self.bodies.get_mut(id).unwrap().undo_impact_sync(&synchronized[id]);
            }
        }
        contacts.retain(|c| {
            self.contacts.contains_key(&c.key)
                || resolved.contains(&c.key)
                || (!impact && !impact_keys.contains(&c.key))
        });
        if impact {
            for contact in &mut contacts {
                if ![contact.key.a, contact.key.b]
                    .iter()
                    .any(|id| impacted.contains(id) && !self.bodies[id].fixed)
                {
                    continue;
                }
                let _ = friction::prepare(
                    &self.bodies[&contact.key.a],
                    &self.bodies[&contact.key.b],
                    contact,
                    self.clock.time_seconds,
                );
            }
            let impacted_sorted = &mut scratch.impacted_sorted;
            impacted_sorted.clear();
            impacted_sorted.extend(impacted.iter().copied());
            impacted_sorted.sort_unstable();
            for id in impacted_sorted.iter() {
                let body = self.bodies.get_mut(id).unwrap();
                if synchronized[id].sleeping {
                    // Revival belongs to the contact, even when its impulse
                    // is queued for the next PSI instead of applied here.
                    body.sleeping = false;
                    body.movement.revive(self.clock.time_seconds);
                }
                if !body.fixed && remaining > 0. {
                    body.update_interpolation(
                        self.clock.time_seconds, remaining, &self.angular_speed_limit, true,
                    )?;
                }
            }
            // A collision also revives untouched cores in the trigger's
            // previously sleeping unit. These keep their stationary pose
            // and participate in the next PSI even without a direct push.
            if let Some(key) = scheduled.filter(|key| resolved.contains(key)) {
                let targets = [key.a, key.b].map(|id| {
                    synchronized.get(&id).filter(|body| body.sleeping).map(|_| id)
                });
                self.revive_impact_neighbors(targets, remaining);
            }
            if !impact_recheck_order.is_empty() {
                polyhedron::recheck_failed_convex_after_impact(self, &impact_recheck_order)?;
            }
        }
        // An impulse can wake a sleeping dynamic neighbor during an
        // iteration. Retain every contact reachable from an awake body or
        // joint, but do not traverse through fixed floors into sleeping islands.
        let friction_impact = impact && contacts.iter().all(|c| c.friction.is_some());
        let reachable = &mut scratch.reachable;
        reachable.clear();
        if !friction_impact {
            for b in self.awake_bodies() {
                if scope.is_none_or(|ids| ids.contains(&b.id)) {
                    reachable.insert(b.id);
                }
            }
        }
        while !friction_impact && reachable.len() < self.movable_ids.len() {
            let size = reachable.len();
            for c in &contacts {
                if reachable.contains(&c.key.a) || reachable.contains(&c.key.b) {
                    for id in [c.key.a, c.key.b] {
                        if !self.bodies[&id].fixed {
                            reachable.insert(id);
                        }
                    }
                }
            }
            for joint in self.joints.values().map(|j| &j.anchors)
                .chain(self.springs.values().map(|s| &s.anchors))
            {
                if reachable.contains(&joint.a) || reachable.contains(&joint.b) {
                    for id in [joint.a, joint.b] {
                        if !self.bodies[&id].fixed { reachable.insert(id); }
                    }
                }
            }
            if reachable.len() == size {
                break;
            }
        }
        for c in contacts.iter().filter(|c| c.friction.is_some() && !friction::broken(c)) {
            if self.contacts.get(&c.key).is_none_or(|old| old.friction.is_none()) {
                let first = c.friction.as_ref().unwrap().body_id();
                let second = if first == c.key.a { c.key.b } else { c.key.a };
                self.core_vectors.connect(first, second, &self.bodies);
            }
        }
        let in_friction = &mut scratch.in_friction;
        in_friction.clear();
        in_friction.resize(contacts.len(), false);
        let mut friction_count = 0usize;
        if !impact {
            let pair_indices = &mut scratch.pair_indices;
            let pair_groups = &mut scratch.pair_groups;
            pair_indices.clear();
            pair_groups.clear();
            let has_impacts = !impact_keys.is_empty();
            for (i, c) in contacts.iter().enumerate() {
                if (!has_impacts || !impact_keys.contains(&c.key))
                    && c.friction.is_some()
                    && (reachable.contains(&c.key.a) || reachable.contains(&c.key.b))
                {
                    let pair = (c.key.a, c.key.b);
                    let pos = pair_indices.len();
                    pair_indices.push(i);
                    if let Some((last_pair, range)) = pair_groups.last_mut()
                        && *last_pair == pair
                    {
                        range.end = pos + 1;
                    } else {
                        pair_groups.push((pair, pos..pos + 1));
                    }
                }
            }
            // The retained pair vector is visited backwards (0x1000b190).
            // New pairs use key order before the retained pairs.
            let pair_group_used = &mut scratch.pair_group_used;
            let ordered_groups = &mut scratch.ordered_groups;
            pair_group_used.clear();
            pair_group_used.resize(pair_groups.len(), false);
            ordered_groups.clear();
            if pair_groups.len() > 1 {
                for &pair in self.friction_pairs.iter().rev() {
                    if let Ok(gi) = pair_groups.binary_search_by_key(&pair, |&(p, _)| p)
                        && !pair_group_used[gi]
                    {
                        pair_group_used[gi] = true;
                        ordered_groups.push(gi);
                        if ordered_groups.len() == pair_groups.len() {
                            break;
                        }
                    }
                }
            }
            // A PSI with exactly its retained rows has the same pressure
            // systems as the pre-controller pass. A disconnected sleeping
            // component cannot contribute rows to an active controller.
            let retained = scope.is_none() && separate && impact_keys.is_empty()
                && self.pending_friction_disconnects.is_empty()
                && contacts.len() == geometry.len() && contacts.len() + dormant_count == self.contacts.len()
                && contacts.iter().zip(geometry).all(|(row, &(key, _))| row.key == key && row.friction.is_some());
            let computed;
            let before_pressure = if let Some(cached) = self.friction_systems.get().filter(|_| retained) {
                cached
            } else {
                computed = friction::systems(
                    &self.bodies,
                    contacts.iter().filter(|c| c.friction.is_some() && (!has_impacts || !impact_keys.contains(&c.key))),
                    &self.pending_friction_disconnects,
                );
                &computed
            };
            let new_group_iter = (0..pair_groups.len()).filter(|&gi| !pair_group_used[gi]);
            for gi in new_group_iter.chain(ordered_groups.iter().copied()) {
                let ((aid, bid), range) = (pair_groups[gi].0, pair_groups[gi].1.clone());
                let indices = &mut pair_indices[range];
                // The pair's contact vector appends new contacts and visits
                // them backwards. Its order is independent of the pressure
                // system's importance-sorted list.
                let transferred = self.transferred_friction_rows.get(&(aid, bid));
                if indices.len() > 1 {
                    indices.sort_by(|&a, &b| self.compare_friction_rows(&contacts[a], &contacts[b]));
                }
                let (a, b) = body_pair_mut(&mut self.bodies, aid, bid);
                let multi_contact = [aid, bid].into_iter().any(|id| before_pressure.row_count(id) > 1);
                let shared = multi_contact.then(|| {
                    friction::shared_spring(
                        indices.iter().map(|&i| &contacts[i]),
                        a,
                        b,
                        self.psi,
                    )
                });
                for &i in indices.iter() {
                    let cached = friction::ContactGeometry::find(geometry, contacts[i].key);
                    friction::solve_tangent(a, b, &mut contacts[i], self.psi, self.inverse_psi, shared, cached);
                }
                // Multi-contact systems accumulate tangent energy and advance
                // each pair's easing clock. The singleton controller updates
                // the contact's spring energy but discards the returned change.
                if multi_contact {
                    let energy = indices.iter().fold(0., |sum, &i| {
                        add_single(sum, friction::energy_change(&contacts[i]))
                    });
                    if energy > 0. {
                        let state = self.friction_energy.entry((aid, bid)).or_insert_with(|| {
                            friction::PairEnergy::new(contacts[indices[0]].friction.as_ref().unwrap().body_id())
                        });
                        state.integrated = add_single(state.integrated, energy);
                    }
                    let counter=self.friction_easing.entry((aid,bid)).or_insert(1);
                    if trace::settings().easing.is_some_and(|start|self.clock.time_seconds>=start&&self.clock.time_seconds<start+0.1) {eprintln!("EASE_CLOCK time={} pair={aid},{bid} counter={counter} contacts={}",self.clock.time_seconds,indices.len());}
                    *counter-=1;
                    if *counter==0 {
                        friction::ease_pair(&mut contacts, indices, a, b, transferred.is_some());
                        *counter=5;
                    }
                }
                for &i in indices.iter() {
                    if !in_friction[i] {
                        in_friction[i] = true;
                        friction_count += 1;
                    }
                }
            }
            // Constraint controllers run after tangential friction and before
            // static pressure, in the simulation unit's controller order.
            if self.joint_order.is_none() {
                self.joint_order = Some(self.constraint_order());
            }
            for joint in self.joint_order.as_ref().unwrap().iter().map(|id| &self.joints[id]).filter(|joint| {
                joint.is_coupled()
                    && (reachable.contains(&joint.anchors.a) || reachable.contains(&joint.anchors.b))
            }) {
                let (a, b) = body_pair_mut(&mut self.bodies, joint.anchors.a, joint.anchors.b);
                joint.solve_coupled(a, b, self.psi);
            }
            // Separated contacts still contribute their saved pressure to
            // the tangent controller, then expire before pressure solving.
            for (i, contact) in contacts.iter_mut().enumerate() {
                if in_friction[i] {
                    friction::expire_after_tangent(contact);
                }
            }
            // The original static controller solves every remaining row
            // before disconnecting components (0x1001d6dc, 0x1001d71e).
            // The tangent and static controllers share the friction system.
            // Reachability closes over contact edges before either runs.
            // Pending splits can bridge that closure to inactive rows.
            let restricted;
            let owners = if self.pending_friction_disconnects.is_empty()
                || friction_count == before_pressure.total_rows
            {
                &before_pressure.owners
            } else {
                restricted = friction::system_roots(
                    &self.bodies,
                    contacts
                        .iter()
                        .enumerate()
                        .filter(|&(i, _)| in_friction[i])
                        .map(|(_, c)| (c.key.a, c.key.b))
                        .chain(self.pending_friction_disconnects.iter().copied()),
                );
                &restricted
            };
            let system_entries = &mut scratch.system_entries;
            system_entries.clear();
            for (index, contact) in contacts.iter().enumerate().filter(|&(i, _)| in_friction[i]) {
                if let Some(&owner) = owners.get(&contact.key.a).or_else(|| owners.get(&contact.key.b)) {
                    system_entries.push((owner, index));
                }
            }
            system_entries.sort_unstable();
            if system_entries.len() > 1 {
                if self.friction_order_dirty {
            self.friction_order_index.clear();
            for (slot, &key) in self.friction_order.iter().enumerate() {
                self.friction_order_index.insert(key, slot);
            }
            self.friction_order_dirty = false;
        }
            }
            let system_indices = &mut scratch.system_indices;
            for group in system_entries.chunk_by(|a, b| a.0 == b.0) {
                if group.len() > 1 {
                    // do_friction_system sorts only its own linked list
                    // (0x10036c60). A sleeping system keeps its last order
                    // for a later fusion, even if its last pressure solve
                    // changed the contact importance counters.
                    let order = &mut self.pressure_scratch.row_order;
                    let slots = &mut self.pressure_scratch.row_slots;
                    order.clear();
                    slots.clear();
                    for &(_, index) in group {
                        let contact = &contacts[index];
                        let rank = self.friction_order_index.get(&contact.key).copied();
                        slots.extend(rank);
                        order.push((friction::importance(contact), rank.unwrap_or(usize::MAX), index));
                    }
                    order.sort_unstable();
                    slots.sort_unstable();
                    let existing = order.iter().filter(|(_, rank, _)| *rank != usize::MAX);
                    for (&slot, &(_, _, index)) in slots.iter().zip(existing) {
                        let key = contacts[index].key;
                        self.friction_order[slot] = key;
                        self.friction_order_index.insert(key, slot);
                    }
                    system_indices.clear();
                    system_indices.extend(order.iter().map(|&(_, _, sorted)| sorted));
                    friction::solve_normal_system(
                        &mut self.bodies,
                        &mut contacts,
                        system_indices,
                        self.inverse_psi,
                        self.gravity_length,
                        geometry,
                        &self.core_vectors,
                        &mut self.pressure_scratch,
                    );
                } else {
                    let contact=&mut contacts[group[0].1];
                    let (a, b) = body_pair_mut(&mut self.bodies, contact.key.a, contact.key.b);
                    let cached = friction::ContactGeometry::find(geometry, contact.key);
                    friction::solve_normal(a, b, contact, self.inverse_psi, cached);
                }
            }
        } else {
            for (i, c) in contacts.iter().enumerate() {
                if c.friction.is_some() {
                    in_friction[i] = true;
                }
            }
        }
        let active = &mut scratch.active;
        active.clear();
        let has_impacts = !impact_keys.is_empty();
        for (i, c) in contacts.iter().enumerate() {
            if !in_friction[i]
                && (!has_impacts || !impact_keys.contains(&c.key))
                && (reachable.contains(&c.key.a) || reachable.contains(&c.key.b))
            {
                active.push(i);
            }
        }
        // Positions/orientations and normal responses are invariant over all
        // velocity iterations. Keep the original arithmetic and ordering.
        let prepared = if active.is_empty() {
            Vec::new()
        } else {
            active
                .iter()
                .map(|&i| {
                    let c = &contacts[i];
                    let a = &self.bodies[&c.key.a];
                    let b = &self.bodies[&c.key.b];
                    let ra = a.orientation_basis();
                    let rb = b.orientation_basis();
                    (
                        ra,
                        rb,
                        a.response_at(ra, c.point, c.normal) + b.response_at(rb, c.point, c.normal),
                        f64::from(a.material.friction) * f64::from(b.material.friction),
                        if impact {
                            0.
                        } else {
                            ((c.penetration - 0.01).max(0.) * 0.15 / self.psi).min(5.)
                        },
                    )
                })
                .collect::<Vec<_>>()
        };
        let uncoupled = if impact || self.joints.is_empty() {
            Vec::new()
        } else {
            self.joints
                .values()
                .filter(|joint| {
                    !joint.is_coupled()
                        && (reachable.contains(&joint.anchors.a) || reachable.contains(&joint.anchors.b))
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        // Iteration order and cache lifetime are explicit. This functional solver
        // has not yet been shown equivalent to IVP's friction-system solver.
        let iterations = if active.is_empty() && uncoupled.is_empty() {
            0
        } else {
            16
        };
        for _ in 0..iterations {
            for (&i, &(ra, rb, denominator, friction, bias)) in active.iter().zip(&prepared) {
                let c = &mut contacts[i];
                let a = &self.bodies[&c.key.a];
                let b = &self.bodies[&c.key.b];
                if (a.fixed || a.sleeping) && (b.fixed || b.sleeping) {
                    continue;
                }
                if denominator < 1e-15 {
                    continue;
                }
                let speed = dot(sub(a.speed_at(c.point), b.speed_at(c.point)), c.normal);
                let next =
                    (c.normal_impulse + (c.target_velocity + bias - speed) / denominator).max(0.0);
                let delta = next - c.normal_impulse;
                c.normal_impulse = next;
                self.pair_push_at(c.key.a, c.key.b, c.point, scale(c.normal, delta), ra, rb);
                let a = &self.bodies[&c.key.a];
                let b = &self.bodies[&c.key.b];
                let relative = sub(a.speed_at(c.point), b.speed_at(c.point));
                let tangent = sub(relative, scale(c.normal, dot(relative, c.normal)));
                let speed = length(tangent);
                if speed > 1e-10 {
                    let axis = scale(tangent, 1.0 / speed);
                    let inverse =
                        a.response_at(ra, c.point, axis) + b.response_at(rb, c.point, axis);
                    let mut impulse = sub(c.friction_impulse, scale(axis, speed / inverse));
                    let maximum = friction * c.normal_impulse;
                    let magnitude = length(impulse);
                    if magnitude > maximum {
                        impulse = scale(impulse, maximum / magnitude);
                    }
                    self.pair_push_at(
                        c.key.a,
                        c.key.b,
                        c.point,
                        sub(impulse, c.friction_impulse),
                        ra,
                        rb,
                    );
                    c.friction_impulse = impulse;
                }
            }
            // Joint controllers execute on PSI ticks. A collision event can
            // refresh contacts between ticks, but must not run the controllers
            // again (including joints in completely unrelated islands).
            for constraint in &uncoupled {
                let joint = &constraint.anchors;
                let a = self.body(joint.a)?;
                let b = self.body(joint.b)?;
                let pa = add(
                    a.position,
                    transform(a.orientation_basis(), joint.anchor_a),
                );
                let pb = add(
                    b.position,
                    transform(b.orientation_basis(), joint.anchor_b),
                );
                let error = sub(pa, pb);
                let axes = if let JointKind::Slider { axis_a } = constraint.kind {
                    tangents(transform(rotation(a.orientation), unit(axis_a))).to_vec()
                } else {
                    vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
                };
                for axis in axes {
                    let a = self.body(joint.a)?;
                    let b = self.body(joint.b)?;
                    let denominator = a.response(pa, axis) + b.response(pb, axis);
                    if denominator > 1e-15 {
                        let speed = dot(sub(a.speed_at(pa), b.speed_at(pb)), axis);
                        self.anchor_push(
                            joint.a,
                            joint.b,
                            pa,
                            pb,
                            scale(
                                axis,
                                -(speed + dot(error, axis) * 0.2 / self.psi) / denominator,
                            ),
                        );
                    }
                }
                let a = self.body(joint.a)?;
                let b = self.body(joint.b)?;
                let ra = a.orientation_basis();
                let rb = b.orientation_basis();
                let (angular_axes, error) = match constraint.kind {
                    JointKind::Ball => (vec![], [0.0; 3]),
                    JointKind::Hinge { axis_a, axis_b } => {
                        let axis = unit(transform(ra, axis_a));
                        (
                            tangents(axis).to_vec(),
                            cross(axis, unit(transform(rb, axis_b))),
                        )
                    }
                    JointKind::Fixed | JointKind::Slider { .. } => {
                        let expected: M = std::array::from_fn(|i| {
                            std::array::from_fn(|j| {
                                (0..3).map(|k| ra[i][k] * constraint.relative[k][j]).sum()
                            })
                        });
                        let error = (0..3).fold([0.0; 3], |e, i| {
                            add(
                                e,
                                scale(
                                    cross(
                                        std::array::from_fn(|j| expected[j][i]),
                                        std::array::from_fn(|j| rb[j][i]),
                                    ),
                                    0.5,
                                ),
                            )
                        });
                        (
                            vec![[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
                            error,
                        )
                    }
                };
                for axis in angular_axes {
                    let a = self.body(joint.a)?;
                    let b = self.body(joint.b)?;
                    let denominator = dot(axis, add(a.inertia(axis), b.inertia(axis)));
                    if denominator > 1e-15 {
                        let speed = dot(
                            sub(
                                b.angular_velocity.map(f64::from),
                                a.angular_velocity.map(f64::from),
                            ),
                            axis,
                        );
                        let impulse = scale(
                            axis,
                            -(speed + dot(error, axis) * 0.2 / self.psi) / denominator,
                        );
                        for (id, j) in [(joint.b, impulse), (joint.a, scale(impulse, -1.0))] {
                            let body = self.bodies.get_mut(&id).unwrap();
                            if !body.fixed && length(j) > 1e-15 {
                                let delta = body.inertia(j);
                                body.angular_velocity = std::array::from_fn(|i| {
                                    (f64::from(body.angular_velocity[i]) + delta[i]) as f32
                                });
                                body.sleeping = false;
                            }
                        }
                    }
                }
                if let Some((lower, upper)) = constraint.limits {
                    let a = self.body(joint.a)?;
                    let b = self.body(joint.b)?;
                    match constraint.kind {
                        JointKind::Slider { axis_a } => {
                            let axis = unit(transform(ra, axis_a));
                            let displacement = dot(sub(pb, pa), axis);
                            let error = displacement - displacement.clamp(lower, upper);
                            let speed = dot(sub(b.speed_at(pb), a.speed_at(pa)), axis);
                            let denominator = a.response(pa, axis) + b.response(pb, axis);
                            if denominator > 1e-15 && error != 0.0 {
                                self.anchor_push(
                                    joint.a,
                                    joint.b,
                                    pa,
                                    pb,
                                    scale(axis, (speed + error * 0.2 / self.psi) / denominator),
                                );
                            }
                        }
                        JointKind::Hinge { axis_a, .. } => {
                            let axis = unit(transform(ra, axis_a));
                            let perpendicular = tangents(unit(axis_a))[0];
                            let expected = transform(ra, perpendicular);
                            let actual = transform(rb, inverse(constraint.relative, perpendicular));
                            let angle =
                                dot(axis, cross(expected, actual)).atan2(dot(expected, actual));
                            let error = angle - angle.clamp(lower, upper);
                            let speed = dot(
                                sub(
                                    b.angular_velocity.map(f64::from),
                                    a.angular_velocity.map(f64::from),
                                ),
                                axis,
                            );
                            let denominator = dot(axis, add(a.inertia(axis), b.inertia(axis)));
                            if denominator > 1e-15 && error != 0.0 {
                                let impulse =
                                    scale(axis, -(speed + error * 0.2 / self.psi) / denominator);
                                for (id, impulse) in
                                    [(joint.b, impulse), (joint.a, scale(impulse, -1.0))]
                                {
                                    let body = self.bodies.get_mut(&id).unwrap();
                                    if !body.fixed {
                                        let delta = body.inertia(impulse);
                                        body.angular_velocity = std::array::from_fn(|i| {
                                            (f64::from(body.angular_velocity[i]) + delta[i]) as f32
                                        });
                                        body.sleeping = false;
                                    }
                                }
                            }
                        }
                        _ => unreachable!("limits validated at insertion"),
                    }
                }
            }
        }
        self.collisions.extend(
            impacts
                .drain(..)
                .filter(|(key, _)| {
                    contacts
                        .iter()
                        .any(|c| c.key == *key && c.normal_impulse > 0.0)
                })
                .map(|(_, event)| event),
        );
        Ok(())
        })();
        self.contact_response_scratch = scratch;
        outcome?;
        if let Some(unaffected) = unaffected {
            contacts.extend(unaffected);
        }
        if self.pending_friction_disconnects.is_empty() && contacts.len() + dormant_count == self.contacts.len()
            && contacts.iter().all(|new| !friction::broken(new) && self.contacts.get(&new.key)
                .is_some_and(|old| new.friction.is_some() == old.friction.is_some()))
            && contacts.windows(2).all(|p| p[0].key < p[1].key)
        {
            for updated in contacts.drain(..) {
                let key = updated.key;
                *self.contacts.get_mut(&key).unwrap() = updated;
            }
            self.contact_rows = contacts;
            return Ok(true);
        }
        if dormant_count != 0 {
            contacts.extend(self.contacts.values().filter(|c| {
                outside_island(c.key) || (island.is_none() && [c.key.a,c.key.b].iter().all(|id| self.bodies[id].fixed || self.bodies[id].sleeping))
            }).cloned());
        }
        let new_rows = self.transfer_friction_rows(&contacts);
        self.split_friction_rows(&contacts, impact, scope);
        let new_links = new_rows
            .into_iter()
            .filter(|c| !self.bodies[&c.key.a].fixed && !self.bodies[&c.key.b].fixed)
            .map(|c| {
                let (a, b) = (c.key.a, c.key.b);
                if let Some((grown, reviving)) = grown_contact
                    && (grown.a, grown.b) == (a, b)
                {
                    // grow_friction_system protects the waking core's unit
                    // at 0x1001d59b, before the impact can merge the pair.
                    return (if reviving == a { b } else { a }, reviving);
                }
                if impact {
                    // The impact revives both participants before protecting
                    // the second unit in the distance query's original order.
                    let first = match (&self.bodies[&a].shape, &self.bodies[&b].shape) {
                        (Shape::Sphere(_), Shape::Sphere(_)) => c.friction.as_ref().unwrap().body_id(),
                        (Shape::Sphere(_), _) => a,
                        (_, Shape::Sphere(_)) => b,
                        _ => self.broadphase.pair_owner(a, b).unwrap_or(b),
                    };
                    if first == a {
                        (a, b)
                    } else {
                        (b, a)
                    }
                } else {
                    // Ordinary contact generation keeps the first unit in
                    // the contact's feature order.
                    let first = c.friction.as_ref().unwrap().body_id();
                    (if first == a { b } else { a }, first)
                }
            });
        self.merge_contact_units(new_links.collect());
        // PSI cleanup follows tangent processing. Impact cleanup expires
        // invalid finite faces immediately, like the retail contact list.
        contacts.retain(|c| !friction::broken(c));
        contacts.sort_by_key(|c| c.key);
        // Deleting a friction point restarts both freeze timers for its
        // partners, even when other contacts in the same system survive.
        let mut surviving = contacts.iter().peekable();

        self.contact_partners.take();
        self.contacts.retain(|&key, previous| {
            while surviving.peek().is_some_and(|contact| contact.key < key) {
                surviving.next();
            }
            let keep = surviving.peek().is_some_and(|contact| contact.key == key);
            if !keep && previous.friction.is_some() {

                for id in [key.a, key.b] {
                    self.bodies
                        .get_mut(&id)
                        .unwrap()
                        .movement
                        .reset_reference_times(self.clock.time_seconds);
                }
            }
            keep
        });
        self.unit_components.take();
        self.friction_systems.take();
        self.contacts.extend(contacts.drain(..).map(|c| (c.key, c)));
        self.contact_rows = contacts;
        self.core_vectors.prune(self.contacts.values().filter(|c| c.friction.is_some()), &self.bodies);
        let pairs = &mut self.contact_pairs;
        pairs.clear();
        for contact in self.contacts.values().filter(|c| c.friction.is_some()) {
            let pair = (contact.key.a, contact.key.b);
            if pairs.last() != Some(&pair) {
                // ContactKey sorts the body IDs before the feature fields.
                pairs.push(pair);
            }
        }
        let has_pair = |pair: &(u32, u32)| pairs.binary_search(pair).is_ok();
        // Contact systems visit their pair vectors backwards. Removing an
        // empty pair preserves the order of the remaining controllers
        // (0x1000b249–0x1000b255, IVP_U_Vector::remove).
        self.friction_pairs.retain(has_pair);
        let mut added=pairs.iter().filter(|pair|!self.friction_pairs.contains(pair)).copied().collect::<Vec<_>>();
        added.sort_by(|a,b| {
            let created = |pair| {
                self.contacts.range(ContactKey::pair_range(pair))
                    .map(|(_, contact)| contact.first_seen)
                    .min_by(f64::total_cmp)
                    .unwrap()
            };
            created(*a).total_cmp(&created(*b)).then(a.cmp(b))
        });
        for &pair in &added {
            let first = self.contacts.range(ContactKey::pair_range(pair))
                .map(|(_, row)| row)
                .filter(|c| c.friction.is_some())
                .min_by(|a, b| a.first_seen.total_cmp(&b.first_seen))
                .unwrap().friction.as_ref().unwrap().body_id();
            self.friction_energy.entry(pair).or_insert_with(|| friction::PairEnergy::new(first));
        }
        self.friction_pairs.extend(added);
        self.friction_easing.retain(|pair,_| has_pair(pair));
        self.friction_energy.retain(|pair,_| has_pair(pair));
        let prev_order_len = self.friction_order.len();
        self.friction_order.retain(|key| self.contacts.contains_key(key));
        if self.friction_order.len() != prev_order_len {
            self.friction_order_dirty = true;
        }
        self.transferred_friction_rows.retain(|_, rows| {
            rows.retain(|key| self.contacts.get(key).is_some_and(|c| c.friction.is_some()));
            !rows.is_empty()
        });
        if self.friction_order_dirty {
            self.friction_order_index.clear();
            for (slot, &key) in self.friction_order.iter().enumerate() {
                self.friction_order_index.insert(key, slot);
            }
            self.friction_order_dirty = false;
        }
        let mut inserted_order = false;
        for contact in self.contacts.values().filter(|c| c.friction.is_some()) {
            if !self.friction_order_index.contains_key(&contact.key) {
                self.friction_order.insert(0, contact.key);
                self.friction_order_index.insert(contact.key, 0);
                inserted_order = true;
            }
        }
        if inserted_order {
            self.friction_order_dirty = true;
        }
        let members = &mut self.contact_members;
        members.clear();
        members.extend(pairs.iter().flat_map(|&(a, b)| [a, b])
            .filter(|id| !self.bodies[id].fixed));
        members.sort_unstable();
        members.dedup();
        let has_member = |id: &u32| members.binary_search(id).is_ok();
        // Losing the final friction row marks the unit for a controller list
        // rebuild after the current PSI, even when the unit cannot split.
        for id in self.friction_cores.iter().filter(|&&id| !has_member(&id)) {
            self.bodies.get_mut(id).unwrap().rebuild_force_order = true;
        }
        self.friction_cores.retain(has_member);
        for &(a, b) in &self.friction_pairs {
            if self.friction_cores.len() == members.len() {
                break;
            }
            if [a, b].into_iter().all(|id| !has_member(&id) || self.friction_cores.contains(&id)) {
                continue;
            }
            let first = self.contacts.range(ContactKey::pair_range((a, b)))
                .find_map(|(_, row)| row.friction.as_ref())
                .unwrap().body_id();
            for id in [first, if first == a { b } else { a }] {
                if has_member(&id) && !self.friction_cores.contains(&id) {
                    self.friction_cores.push(id);
                }
            }
        }
        for &pair in pairs.iter() {self.friction_easing.entry(pair).or_insert(1);}
        Ok(true)
    }
    fn compare_friction_rows(&self, a: &Contact, b: &Contact) -> std::cmp::Ordering {
        let transferred = self.transferred_friction_rows.get(&(a.key.a, a.key.b));
        let rank = |key| transferred.and_then(|keys| keys.iter().position(|&row| row == key));
        rank(a.key).cmp(&rank(b.key))
            .then_with(|| b.first_seen.total_cmp(&a.first_seen))
            .then(a.key.cmp(&b.key))
    }
    fn split_friction_rows(&mut self, contacts: &[Contact], impact: bool, scope: Option<&BTreeSet<u32>>) {
        let dynamic = |a, b| !self.bodies[&a].fixed && !self.bodies[&b].fixed;
        let includes = |a, b| scope.is_none_or(|ids| ids.contains(&a) || ids.contains(&b));
        let mut old = self.contacts.values().filter(|c| c.friction.is_some())
            .map(|c| (c.key.a, c.key.b))
            .filter(|&(a, b)| dynamic(a, b) && includes(a, b)).collect::<BTreeSet<_>>();
        if old.is_empty() && (impact || self.pending_friction_disconnects.is_empty()) {
            return;
        }
        let rows = contacts.iter().filter(|c| c.friction.is_some() && !friction::broken(c))
            .collect::<Vec<_>>();
        let live = rows.iter().map(|c| (c.key.a, c.key.b)).collect::<BTreeSet<_>>();
        // Removing a contact marks its friction system for a union-find.
        // IVP_Friction_Sys_Static performs the split only after its PSI
        // pressure solve (0x1001d6dc, 0x1001d71e, 0x1001d72d).
        if impact {
            self.pending_friction_disconnects.extend(old.difference(&live).copied());
            return;
        }
        if scope.is_some() {
            old.extend(self.pending_friction_disconnects.extract_if(.., |&(a, b)| includes(a, b)));
        } else {
            old.append(&mut self.pending_friction_disconnects);
        }
        if old.is_subset(&live) {
            return;
        }
        let linked = live.iter().copied().filter(|&(a, b)| dynamic(a, b))
            .collect::<BTreeSet<_>>();
        let before = old.union(&linked).copied().collect::<BTreeSet<_>>();
        let members: BTreeSet<_> = live.iter().flat_map(|&(a, b)| [a, b])
            .filter(|id| !self.bodies[id].fixed).collect();
        let mut visited = BTreeSet::new();
        for &(a, _) in old.difference(&linked) {
            if visited.contains(&a) {
                continue;
            }
            let system = friction_component(a, &before);
            visited.extend(system.iter().copied());
            let order = system.iter().find_map(|&id| self.core_vectors.containing(id))
                .unwrap_or(&self.friction_cores);
            let cores = order.iter().copied()
                .filter(|id| system.contains(id) && members.contains(id)).collect::<Vec<_>>();
            let mut retained = BTreeSet::new();
            for (index, id) in cores.into_iter().enumerate() {
                if retained.contains(&id) {
                    continue;
                }
                let component = friction_component(id, &linked);
                retained.extend(component.iter().copied());
                if index == 0 {
                    continue;
                }
                self.move_split_friction_rows(&component, &rows, &live);
            }
        }
    }
    fn move_split_friction_rows(
        &mut self,
        cores: &BTreeSet<u32>,
        rows: &[&Contact],
        live: &BTreeSet<(u32, u32)>,
    ) {
        self.core_vectors.split(cores, live);
        let mut moved = Vec::new();
        // Splitting transfers whole pair vectors from back to front. Within
        // each pair the transferred rows are prepended to the new system.
        for pair in self.friction_pairs.iter().rev().copied()
            .filter(|&(a, b)| live.contains(&(a, b)) && (cores.contains(&a) || cores.contains(&b)))
        {
            moved.push(pair);
            let mut pair_rows: Vec<_> = rows.iter().filter(|c| (c.key.a, c.key.b) == pair).collect();
            pair_rows.sort_by(|a, b| self.compare_friction_rows(a, b));
            for row in pair_rows {
                self.friction_order.retain(|&key| key != row.key);
                self.friction_order.insert(0, row.key);
                self.friction_order_dirty = true;
            }
        }
        self.friction_pairs.retain(|pair| !moved.contains(pair));
        self.friction_pairs.extend(moved);
        let moved_cores: Vec<_> = self.friction_cores.iter().rev().copied()
            .filter(|id| cores.contains(id)).collect();
        self.friction_cores.retain(|id| !cores.contains(id));
        self.friction_cores.extend(moved_cores);
    }
    fn transfer_friction_rows<'a>(&mut self, contacts: &'a [Contact]) -> Vec<&'a Contact> {
        let previous = &self.contacts;
        let new: Vec<_> = contacts.iter().filter(|contact| {
            contact.friction.is_some()
                && !friction::broken(contact)
                && !previous.contains_key(&contact.key)
        }).collect();
        if !new.iter().any(|c| !self.bodies[&c.key.a].fixed && !self.bodies[&c.key.b].fixed) {
            return new;
        }

        let mut pairs = self.friction_order.clone();
        let mut merged = false;
        for contact in &new {
            let first = contact.friction.as_ref().unwrap().body_id();
            let second = if first == contact.key.a { contact.key.b } else { contact.key.a };
            if !self.bodies[&first].fixed && !self.bodies[&second].fixed
                && pairs.iter().any(|k| k.a == first || k.b == first)
                && pairs.iter().any(|k| k.a == second || k.b == second)
            {
                let mut retired = BTreeSet::from([second]);
                loop {
                    let before = retired.len();
                    let links = pairs.iter().map(|key| (key.a, key.b))
                        .chain(self.pending_friction_disconnects.iter().copied());
                    for (a, b) in links {
                        if !self.bodies[&a].fixed && !self.bodies[&b].fixed
                            && (retired.contains(&a) || retired.contains(&b))
                        {
                            retired.extend([a, b]);
                        }
                    }
                    if retired.len() == before { break; }
                }
                if !retired.contains(&first) {
                    let moved_cores: Vec<_> = self.friction_cores.iter().rev().copied()
                        .filter(|id| retired.contains(id)).collect();
                    self.friction_cores.retain(|id| !retired.contains(id));
                    self.friction_cores.extend(moved_cores);
                    // Fusion appends the retired system's linked list to the
                    // destination pairs. Tangents visit each vector in reverse.
                    let mut transferred = BTreeMap::<_, Vec<_>>::new();
                    let in_retired = |key: &ContactKey| retired.contains(&key.a) || retired.contains(&key.b);
                    let rows = pairs.iter().copied().filter(in_retired).collect::<Vec<_>>();
                    for &key in rows.iter().rev() {
                        transferred.entry((key.a, key.b)).or_default().push(key);
                    }
                    for pair in transferred.keys() {
                        // The retiring system deletes its pair records. The
                        // destination reconstructs them from the moved rows.
                        self.friction_easing.insert(*pair, 1);
                    }
                    let mut added = BTreeSet::new();
                    for row in &rows {
                        let pair = (row.a, row.b);
                        if added.insert(pair) {
                            let first = previous[row].friction.as_ref().unwrap().body_id();
                            self.friction_energy.insert(pair, friction::PairEnergy::new(first));
                            self.friction_pairs.retain(|existing| *existing != pair);
                            self.friction_pairs.push(pair);
                        }
                    }
                    self.transferred_friction_rows.extend(transferred);
                    if !rows.is_empty() {
                        // Each insertion also prepends to the surviving
                        // system's pressure list, reversing the moved run.
                        pairs.retain(|key| !in_retired(key));
                        pairs.splice(..0, rows.into_iter().rev());
                        merged = true;
                    }
                }
            }
            pairs.insert(0, contact.key);
        }
        if merged {
            self.friction_order = pairs;
            self.friction_order_dirty = true;
        }
        new
    }
    fn pair_push_at(&mut self, a: u32, b: u32, point: V, impulse: V, ra: M, rb: M) {
        if length(impulse) < 1e-15 {
            return;
        }
        self.bodies.get_mut(&a).unwrap().push_at(ra, point, impulse);
        self.bodies
            .get_mut(&b)
            .unwrap()
            .push_at(rb, point, scale(impulse, -1.));
    }
    fn anchor_push(&mut self, a: u32, b: u32, pa: V, pb: V, impulse: V) {
        if length(impulse) < 1e-15 {
            return;
        }
        // Constraint anchors can separate while the position error is being
        // corrected. Each Jacobian and torque uses its body's own anchor;
        // their midpoint creates a fictitious lever arm on both bodies.
        self.bodies.get_mut(&a).unwrap().push(pa, impulse);
        self.bodies
            .get_mut(&b)
            .unwrap()
            .push(pb, scale(impulse, -1.0));
    }
}

fn friction_component(start: u32, pairs: &BTreeSet<(u32, u32)>) -> BTreeSet<u32> {
    let mut cores = BTreeSet::from([start]);
    loop {
        let count = cores.len();
        for &(a, b) in pairs {
            if cores.contains(&a) || cores.contains(&b) {
                cores.extend([a, b]);
            }
        }
        if cores.len() == count {
            return cores;
        }
    }
}

fn tangents(axis: V) -> [V; 2] {
    let helper = if axis[0].abs() < 0.7 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    let a = unit(cross(axis, helper));
    [a, cross(axis, a)]
}

fn exact_sphere_mesh_sweep(
    clock: ccd::SweepClock,
    sphere: &Body,
    body: &Body,
    queries: &mut proximity::Queries,
    time: f64,
    best: &mut Option<ScheduledEvent>,
) {
    if queries.exact.is_empty() {
        return;
    }
    let stamp = (
        sphere.query_revision,
        sphere.clock_revision,
        body.query_revision,
        clock.last_psi_seconds.to_bits(),
        clock.next_psi_nominal.to_bits(),
    );
    let rebuild_cache = !queries.sweep_cache.valid || queries.sweep_cache.stamp != stamp;
    if !rebuild_cache && queries.sweep_cache.active_indices.is_empty() {
        return;
    }
    let origin = body.origin();
    let velocity = if sphere.sleeping {
        [0.0; 3]
    } else {
        sphere.velocity.map(f64::from)
    };
    let local_motion = std::cell::OnceCell::new();
    let local_motion = || {
        *local_motion.get_or_init(|| {
            let matrix = body.orientation_basis();
            (inverse(matrix, sub(sphere.origin(), origin)), inverse(matrix, velocity))
        })
    };
    let surface = ccd::StaticSurface::new(body, sphere, origin);
    let trace_collision = trace::settings()
        .collision
        .is_some_and(|start| clock.time_seconds >= start && clock.time_seconds < start + 0.02);
    let exact = &queries.exact;
    let tracked_map = &mut queries.tracked;
    let sweep_cache = &mut queries.sweep_cache;
    if rebuild_cache {
        sweep_cache.active_indices.clear();
    }
    let iter_len = if rebuild_cache {
        exact.len()
    } else {
        sweep_cache.active_indices.len()
    };
    for pos in 0..iter_len {
        let idx = if rebuild_cache {
            pos
        } else {
            sweep_cache.active_indices[pos]
        };
        let &(_, _, ref triangle) = &exact[idx];
        let mut tracked = tracked_map
            .get_mut(&triangle.feature)
            .map(ccd::TrackedAccess::Mut);
        if let Some(tracked_access) = tracked.as_mut()
            && let Some(t) = ccd::vertex_transition(clock, &surface, triangle, tracked_access, time, true)
                .or_else(|| ccd::face_transition(clock, &surface, triangle, tracked_access, time, true))
        {
            let tracked_ref: &proximity::Tracked = match &*tracked_access {
                ccd::TrackedAccess::Read(t) => t,
                ccd::TrackedAccess::Mut(t) => t,
            };
            ScheduledEvent::consider(
                best,
                ScheduledEvent {
                    poly_query: None,
                    elapsed: t,
                    queued: ((clock.time_seconds + t) - clock.last_psi_seconds) as f32,
                    updated: tracked_ref.event_base,
                    priority: tracked_ref.serial,
                    key: ContactKey {
                        a: sphere.id.min(body.id),
                        b: sphere.id.max(body.id),
                        feature: u64::from(triangle.feature),
                        region: ContactRegion::Face,
                    },
                    collision: false,
                },
            );
        }
        let face = ccd::face_event(clock, &surface, triangle, tracked.as_mut(), time, true);
        let edge = ccd::feature_event(clock, &surface, triangle, tracked.as_mut(), time, true);
        let tracked_ref = tracked.as_ref().map(|t| match t {
            ccd::TrackedAccess::Read(r) => *r,
            ccd::TrackedAccess::Mut(r) => &**r,
        });
        if rebuild_cache {
            let keep = match tracked_ref {
                None => true,
                Some(tr) => {
                    let has_static = match tr.static_root {
                        None => true,
                        Some(None) => false,
                        Some(Some(t)) => {
                            t >= clock.time_seconds || clock.queued_time(t) >= clock.time_seconds
                        }
                    };
                    let has_face_sector = matches!(tr.feature, proximity::Feature::Edge(_))
                        && !matches!(tr.face_sector, Some(None));
                    let has_roots = match tr.collision_roots {
                        None => true,
                        Some(roots) => !roots.as_slice().is_empty(),
                    };
                    has_static || has_face_sector || has_roots
                }
            };
            if keep {
                sweep_cache.active_indices.push(idx);
            }
        }
        let candidate = face
            .into_iter()
            .chain(edge)
            .min_by(f64::total_cmp)
            .and_then(|t| ccd::queued_collision(clock, &surface, triangle, tracked_ref, t, time));
        if let Some(t) = candidate {
            if trace_collision {
                eprintln!(
                    "CANDIDATE now={} sphere={} mesh={} tri={} t={t:.17} queued={} tracked={:?} vertices={:?}",
                    clock.time_seconds,
                    sphere.id,
                    body.id,
                    triangle.feature,
                    ((clock.time_seconds + t) - clock.last_psi_seconds) as f32,
                    tracked_ref,
                    triangle.vertices
                );
            }
            let (p, v) = local_motion();
            let region = triangle.closest_feature(add(p, scale(v, t))).1.into();
            ScheduledEvent::consider(
                best,
                ScheduledEvent {
                    poly_query: None,
                    collision: true,
                    elapsed: t,
                    queued: ((clock.time_seconds + t) - clock.last_psi_seconds) as f32,
                    updated: tracked_ref.map_or(clock.last_psi_seconds, |p| p.event_base),
                    priority: tracked_ref.map_or(0, |p| p.serial),
                    key: ContactKey {
                        a: sphere.id.min(body.id),
                        b: sphere.id.max(body.id),
                        feature: u64::from(triangle.feature),
                        region,
                    },
                },
            );
        }
    }
    if rebuild_cache {
        sweep_cache.stamp = stamp;
        sweep_cache.valid = true;
    }
}

#[allow(clippy::too_many_arguments)]
fn mesh_sweep(
    sphere: &Body,
    sphere_shape: &Shape,
    velocity: V,
    radius: f64,
    body: &Body,
    body_shape: &Shape,
    mesh: &CollisionMesh,
    time: f64,
    best: &mut Option<ScheduledEvent>,
    world: &PhysicsWorld,
    caches: &mut QueryCaches,
) {
    let origin = body.origin();
    let local_motion = std::cell::OnceCell::new();
    let local_motion = || *local_motion.get_or_init(|| {
        let matrix = body.orientation_basis();
        (inverse(matrix, sub(sphere.origin(), origin)), inverse(matrix, velocity))
    });
    let fixed_surface = body.fixed && sphere.center_offset == [0.; 3]
        && matches!(body_shape, Shape::TriangleMesh(_));
    let exact_only = fixed_surface
        && matches!(world.bodies[&sphere.id].shape, Shape::Sphere(_))
        && matches!(world.bodies[&body.id].shape, Shape::TriangleMesh(_));
    with_triangle_scratch(|triangles| {
    if !exact_only {
        let (p, v) = local_motion();
        let bounds = Aabb::point(p)
            .union(Aabb::point(add(p, scale(v, time))))
            .expanded(radius + 0.02);
        mesh.query(bounds, triangles);
        if fixed_surface {
            for triangle in world.exact_sphere_triangles(sphere.id, body.id) {
                if !triangles.iter().any(|candidate| candidate.feature == triangle.feature) {
                    triangles.push(triangle);
                }
            }
        }
    }
    let is_compound = matches!(world.bodies[&body.id].shape, Shape::Compound(_));
    let compound_feature = if is_compound && !exact_only {
        if let Some(query) = caches.sphere_compounds.get(&(sphere.id, body.id)) {
            if let Some(event) = query.point_event(world, sphere, body, mesh, time) {
                ScheduledEvent::consider(best, event);
            }
            (!body.fixed && !body.sleeping)
                .then(|| query.exact_feature(mesh))
                .flatten()
                .filter(|(handle, _)| handle.kind != 0)
        } else {
            None
        }
    } else {
        None
    };
    let exact_hull = !exact_only && world.sphere_hull_is_exact(sphere.id, body.id);
    let hull_feature = if matches!(world.bodies[&body.id].shape, Shape::Convex(_))
        && (!triangles.is_empty() || exact_hull)
    {
        world.tracked_sphere_hull(sphere.id, body.id)
    } else {
        None
    };
    // next_event_B_POLY dispatches from the retained synapse. A vertex on
    // one terminal hull can move into an incident edge on another face of
    // that same hull before it collides (0x1002d4d0 → 0x1002c260).
    if exact_hull && !body.fixed && !body.sleeping
        && let Some(vertex) = hull_feature.filter(|(handle, _)| handle.kind == 0)
    {
        if let Some(event) = polyhedron::sphere_point_event(world, sphere, body, mesh, vertex, time) {
            ScheduledEvent::consider(best, event);
        }
        return;
    }
    let terminal_edge = hull_feature.filter(|(handle, _)| {
        exact_hull && !body.fixed && !body.sleeping && handle.kind == 1
    });
    // The native edge event retains a single ledge mindist. At delivery
    // simulate_time_event (0x100181c4) can walk to the other incident face
    // before creating the contact from that mindist.
    let ledge_query = compound_feature.or(terminal_edge).map(|(handle, _)| {
        (polyhedron::LedgePair::from_leaves([sphere.id, body.id], [sphere_shape, body_shape]), (handle.edge / 3) as u32)
    });
    let feature = hull_feature.or(compound_feature);
    let hull_face = feature.filter(|(handle, _)| handle.kind == 2);
    let hull_edge = feature.filter(|(handle, _)| handle.kind == 1);
    let moving_hull = (exact_hull || compound_feature.is_some()) && !body.fixed && !body.sleeping;
    // The exact ledge query follows the moving feature until it is rechecked.
    // A bound in the mesh's current pose can miss it rotating into range.
    if moving_hull
        && let Some(face) = hull_face.map(|(handle, _)| handle.edge / 3)
            .or_else(|| hull_edge.map(|(handle, _)| handle.edge / 3))
        && !triangles.iter().any(|triangle| triangle.feature as usize == face)
        && let Some(triangle) = mesh.triangles().iter().find(|triangle| triangle.feature as usize == face)
    {
        triangles.push(*triangle);
    }
    if !body.fixed && !body.sleeping
        && let Some((handle, base)) = hull_edge
        && let Some(elapsed) = ccd::moving_hull_face_transition(
            world, sphere, body, mesh.topology().edge_faces(handle.edge), base, time,
        )
    {
        ScheduledEvent::consider(best, ScheduledEvent {
            poly_query: ledge_query,
            collision: false,
            elapsed,
            queued: ((world.clock.time_seconds + elapsed) - world.clock.last_psi_seconds) as f32,
            updated: base,
            priority: 0,
            key: ContactKey {
                a: sphere.id.min(body.id),
                b: sphere.id.max(body.id),
                feature: (handle.edge / 3) as u64,
                region: ContactRegion::Face,
            },
        });
    }
    if !triangles.is_empty()
        && matches!(body_shape, Shape::Convex(_))
        && world
            .bodies
            .get(&body.id)
            .is_some_and(|body| matches!(body.shape, Shape::Compound(_)))
    {
        // Keep the face's directed entry across changes in separation.
        // Each convex child is a distinct compact ledge.
        polyhedron::sphere_convex(world.query_context(), caches, sphere, body, mesh, true);
    }
    let clock = ccd::SweepClock::from_world(world);
    let surface = ccd::StaticSurface::new(body, sphere, origin);
    // PSI refresh dispatches exact synapses (0x1001777f), including BK
    // sector events outside the swept bounds. For a terminal static mesh
    // the other triangles are filtered out anyway. Each exact synapse
    // has its own priority, independent of how it was reached here.
    let query_tracked = world
        .sphere_queries
        .get(&(sphere.id, body.id))
        .map(|q| &q.tracked);
    let exact = exact_only.then(|| world.scheduled_sphere_triangles(sphere.id, body.id));
    let triangles_iter = triangles.iter().copied().chain(exact.into_iter().flatten());
    for triangle in triangles_iter {
        if ledge_query.is_some_and(|(_, feature)| feature != triangle.feature) {
            continue;
        }
        let tracked_face = hull_face.filter(|(handle, _)| handle.edge / 3 == triangle.feature as usize);
        let face_base = tracked_face.map(|(_, time)| time);
        let tracked_edge = hull_edge.filter(|(handle, _)| {
            moving_hull && handle.edge / 3 == triangle.feature as usize
        });
        let exact_triangle =
            exact_only || world.sphere_query_is_exact(sphere.id, body.id, triangle.feature);
        if !exact_triangle && !(moving_hull && face_base.is_some()) && tracked_edge.is_none() {
            continue;
        }
        let tracked = query_tracked.and_then(|map| map.get(&triangle.feature));
        let mut tracked_access = tracked.map(ccd::TrackedAccess::Read);
        if body.fixed && sphere.center_offset==[0.;3]
            && let Some(tracked_acc) = tracked_access.as_mut()
            && let Some(t) = ccd::vertex_transition(clock, &surface, &triangle, tracked_acc, time, false)
                .or_else(|| ccd::face_transition(clock, &surface, &triangle, tracked_acc, time, false)) {
            let tracked = tracked.unwrap();
            ScheduledEvent::consider(best,ScheduledEvent {
                poly_query:None,
                elapsed:t,queued:((world.clock.time_seconds+t)-world.clock.last_psi_seconds) as f32,
                updated:tracked.event_base,
                priority:tracked.serial,
                key:ContactKey {a:sphere.id.min(body.id),b:sphere.id.max(body.id),feature:u64::from(triangle.feature),region:ContactRegion::Face},
                collision:false,
            });
        }
        let precise = (body.fixed || body.sleeping) && sphere.center_offset == [0.; 3];
        let inside_margin = !precise && {
            let (p, _) = local_motion();
            length(sub(p, triangle.closest(p))) <= radius
        };
        if inside_margin && face_base.is_none() && tracked_edge.is_none() {
            continue;
        }
        let face = if ledge_query.is_some() && tracked_edge.is_some() {
            None
        } else if precise {
            ccd::face_event(clock, &surface, &triangle, tracked_access.as_mut(), time, false)
        } else {
            // calc_next_event_BF uses the retained edge's start point as
            // the face origin (0x1002b408), including on a single hull.
            let triangle = tracked_face.map_or(triangle, |(handle, _)| collision::Triangle {
                vertices: std::array::from_fn(|i| triangle.vertices[(handle.edge + i) % 3]),
                feature: triangle.feature,
            });
            ccd::moving_face_event(
                world,
                sphere,
                body,
                &triangle,
                face_base,
                exact_hull,
                time,
            )
        };
        let edge = if let Some((handle, base)) = tracked_edge {
            ccd::moving_hull_edge_event(
                world, sphere, body, mesh.topology().edge_vertices(handle.edge), base, time,
            )
        } else if ledge_query.is_some() || !exact_triangle {
            None
        } else if precise {
            ccd::feature_event(clock, &surface, &triangle, tracked_access.as_mut(), time, false)
        } else if inside_margin {
            None
        } else {
            ccd::moving_feature_event(world, sphere, body, &triangle, time)
        };
        let candidate = face.into_iter().chain(edge).min_by(f64::total_cmp);
        // Queue rasterization and the short-interval conservative retry are
        // manager semantics for movable partners as well as fixed surfaces.
        let candidate = candidate
            .and_then(|t| ccd::queued_collision(clock, &surface, &triangle, tracked, t, time));
        if let Some(t) = candidate {
            if trace::settings().collision.is_some_and(|start|world.clock.time_seconds>=start&&world.clock.time_seconds<start+0.02) {
                eprintln!("CANDIDATE now={} sphere={} mesh={} tri={} t={t:.17} queued={} tracked={:?} vertices={:?}",world.clock.time_seconds,sphere.id,body.id,triangle.feature,((world.clock.time_seconds+t)-world.clock.last_psi_seconds) as f32,tracked,triangle.vertices);
            }
            let (p, v) = local_motion();
            let region = triangle.closest_feature(add(p, scale(v, t))).1.into();
            ScheduledEvent::consider(
                best,
                ScheduledEvent {
                    poly_query:ledge_query,
                    collision:true,
                    elapsed: t,
                    queued: ((world.clock.time_seconds + t) - world.clock.last_psi_seconds) as f32,
                    // A sector event refreshes just this query. Equal-time
                    // events insert before entries still queued by the PSI.
                    updated: compound_feature.map(|(_, time)| time).unwrap_or_else(|| {
                        tracked.map_or(world.clock.last_psi_seconds,|p|p.event_base)
                    }),
                    // Exact mindists are prepended, visited newest first, and
                    // equal queue times insert before existing entries. After
                    // that refresh the oldest surviving mindist runs first.
                    priority: tracked.map_or(0, |p| p.serial),
                    key: ContactKey {
                        a: sphere.id.min(body.id),
                        b: sphere.id.max(body.id),
                        feature: u64::from(triangle.feature),
                        region,
                    },
                },
            );
        }
    }
    });
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    #[test]
    fn pressure_uses_the_native_gravity_length_store_after_setting_globals() {
        let gravity = [
            f32::from_bits(0x3f80_0000),
            f64::from_bits(0x3f30_00b5_2000_0000) as f32,
            f64::from_bits(0x3f2f_fe95_c000_0000) as f32,
        ];
        let mut world = PhysicsWorld::new(WorldConfig { gravity, ..Default::default() }).unwrap();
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
        world.append_leaf_contacts(&mut caches, &world.bodies[&2], &world.bodies[&2].shape, &world.bodies[&7], &world.bodies[&7].shape, None, 0, &[], &mut rows);
        world.caches = caches;
        assert_eq!((rows[0].key.a, rows[0].key.b), (2, 7));
        assert_eq!(rows[0].friction.as_ref().unwrap().body_id(), 2);
        assert_eq!(friction::Friction::spheres(&world.bodies[&7], &world.bodies[&2], 0.).body_id(), 2);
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
        systems.split(&BTreeSet::from([3, 2]), &BTreeSet::from([(5, 9), (2, 5), (2, 8), (2, 3)]));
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
        )).unwrap();
        let [a, b] = fixture.geometry.each_ref().map(|ledge| ledge.origin);
        let shifted = |scale| std::array::from_fn(|axis| a[axis] + (b[axis] - a[axis]) * scale);
        let exact_order = |world: &PhysicsWorld| {
            polyhedron::exact_convex_order(&world.caches, polyhedron::LedgePair::new(&world.bodies[&1], &world.bodies[&2]))
        };
        let failed_event_setup = || {
            let mut world = PhysicsWorld::new(WorldConfig {
                gravity: [0., -20., 0.],
                ..WorldConfig::default()
            }).unwrap();
            for ((id, ledge), origin) in [1, 2].into_iter().zip(&fixture.geometry).zip([a, shifted(0.999)]) {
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
                body.motion.cache_publication_basis(body.orientation, ledge.basis);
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
                key: ContactKey { a: 1, b: 2, feature: 0, region: ContactRegion::Face },
                collision: true,
                poly_query: Some((pair, 0)),
            };
            (world, pair, event, initial_order)
        };
        let (mut world, pair, event, initial_order) = failed_event_setup();
        assert!(polyhedron::rescue_failed_convex_event(&mut world, event).unwrap());
        let pushes = |world: &PhysicsWorld| {
            [1, 2].map(|id| world.bodies[&id].motion.impact_velocity_change)
        };
        assert_eq!(pushes(&world), fixture.linear_pushes);
        assert_eq!(world.bodies[&1].motion.impact_angular_change[0], world.psi as f32);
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
        assert_eq!(pushes(&world), fixture.linear_pushes.map(|push| push.map(|axis| 2. * axis)));
        assert_eq!(exact_order(&world), initial_order);
        assert!(world.caches.invalid_convex.is_empty());

        world.clock.time_seconds = world.psi;
        polyhedron::refresh_failed_convex_events(&mut world).unwrap();
        assert!(world.failed_convex_events.is_empty());
        assert!(world.caches.invalid_convex.contains_key(&pair));
        assert!(exact_order(&world).is_none());
        assert_eq!(pushes(&world), fixture.linear_pushes.map(|push| push.map(|axis| 3. * axis)));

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
        }).unwrap();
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

        world.advance(DeltaTime::from_millis(100.).unwrap()).unwrap();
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
            world.caches.poly_features.get(&(pair, 0)).map(|entry| entry.serial)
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

        world.broadphase.prepare(&world.bodies, 0., world.psi, world.psi);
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
        world.contacts = remaining.iter().cloned().chain([bridge.clone()])
            .map(|row| (row.key, row)).collect();
        world.split_friction_rows(&remaining, true, None);
        world.contacts.remove(&bridge.key);
        world.friction_order = remaining.iter().map(|row| row.key).collect();
        world.friction_order_dirty = true;
        world.friction_easing.insert((1, 2), 4);

        let systems = friction::systems(&world.bodies, remaining.iter(), &world.pending_friction_disconnects);
        assert_eq!([1, 2, 3, 4].map(|id| systems.row_count(id)), [2; 4]);
        world.transfer_friction_rows(std::slice::from_ref(&bridge));
        assert_eq!(world.friction_easing.get(&(1, 2)), Some(&4));
        assert!(world.transferred_friction_rows.is_empty());

        world.split_friction_rows(&remaining, false, None);
        let systems = friction::systems(&world.bodies, remaining.iter(), &world.pending_friction_disconnects);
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

        let key = ContactKey { a: 1, b: 2, feature: 0, region: ContactRegion::Face };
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

        let key = ContactKey { a: 1, b: 2, feature: 0, region: ContactRegion::Face };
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
        world.append_leaf_contacts(&mut caches, &world.bodies[&2], &world.bodies[&2].shape, &world.bodies[&3], &world.bodies[&3].shape, None, 0, &[], &mut contacts);
        world.caches = caches;
        assert_eq!(contacts.len(), 1);
        world.contacts.extend(contacts.into_iter().map(|c| (c.key, c)));
        world.wake(1).unwrap();
        world.bodies.get_mut(&1).unwrap().velocity = [5., 0., 0.];
        world.clock.time_seconds = world.psi * 0.25;

        let key = ContactKey { a: 1, b: 2, feature: 0, region: ContactRegion::Face };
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
        body.update_interpolation(0., world.psi, &world.angular_speed_limit, false).unwrap();
        world.refresh_proximities(world.psi);

        assert!(world.body(2).unwrap().sleeping);
        let event = world.first_event(world.psi).unwrap();
        assert!(event.collision);
        assert_eq!((event.key.a, event.key.b), (1, 2));
        assert!((event.elapsed - 0.004).abs() < 1e-7);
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
            CollisionMesh::new(&[[-8., 0., -8.], [0., 0., 8.], [8., 0., -8.]], &[[0, 1, 2]])
                .unwrap(),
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
        body.position = [0xc083_0461_460d_7f94, 0xc04e_cd62_30a1_cfc0, 0xc082_ab42_e4a3_ada3]
            .map(f64::from_bits);
        body.center_offset = [0xc0d0_2282, 0x415c_b6ff, 0x3e45_1c6a]
            .map(|bits| f64::from(f32::from_bits(bits)));
        let matrix = [
            [0x3fd8_aba2_1264_29ac, 0xbfdc_e475_a811_98e4, 0x3fe9_c06e_806a_d1c6],
            [0xbfe9_c056_90c3_8e04, 0x3fd0_c883_ff8f_15f0, 0x3fe1_0ae7_63cc_48c8],
            [0xbfdc_e4ca_fd9f_6a78, 0xbfeb_4ae9_a528_f10a, 0xbfd0_c7f1_1509_bbcc],
        ].map(|row| row.map(f64::from_bits));
        assert_eq!(
            body.origin_with_matrix(|| matrix).map(f64::to_bits),
            [0xc082_bfbd_c578_7d37, 0xc051_a3c1_b718_7aa7, 0xc082_6439_c3e7_8bd1],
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
}
