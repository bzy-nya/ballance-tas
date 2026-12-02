//! Core public types, body/contact containers, and scratch buffers for `PhysicsWorld`.
use super::collision::{self, CollisionMesh};
use super::math::*;
use super::{DriverBody, friction, motion, polyhedron, proximity, sleep};
use crate::numerics::{Extended, load, mul, square_root, store_single};
use crate::{BodyParameters, DeltaTime, Error, ForceController, Result};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;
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

/// Two-level Copy-on-Write hash map (`Arc<FastMap<K, Arc<V>>>`) for heavy cache
/// entries: O(1) snapshot clone & restore, cloning only entries mutated after a checkpoint.
pub(super) struct CowFastMap<K, V>(Arc<FastMap<K, Arc<V>>>);

impl<K, V> Default for CowFastMap<K, V> {
    fn default() -> Self {
        Self(Arc::new(FastMap::default()))
    }
}

impl<K, V> Clone for CowFastMap<K, V> {
    #[inline]
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> CowFastMap<K, V> {
    #[inline]
    pub(super) fn contains_key(&self, key: &K) -> bool {
        self.0.contains_key(key)
    }

    #[inline]
    pub(super) fn get(&self, key: &K) -> Option<&V> {
        self.0.get(key).map(Arc::as_ref)
    }

    #[inline]
    pub(super) fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        if !self.0.contains_key(key) {
            return None;
        }
        Arc::make_mut(&mut self.0).get_mut(key).map(Arc::make_mut)
    }

    #[inline]
    pub(super) fn get_or_insert_with(&mut self, key: K, make: impl FnOnce() -> V) -> &mut V {
        let entry = Arc::make_mut(&mut self.0)
            .entry(key)
            .or_insert_with(|| Arc::new(make()));
        Arc::make_mut(entry)
    }

    #[inline]
    pub(super) fn entry_or_default(&mut self, key: K) -> &mut V
    where
        V: Default,
    {
        self.get_or_insert_with(key, V::default)
    }

    #[inline]
    pub(super) fn remove(&mut self, key: &K) -> Option<V> {
        if !self.0.contains_key(key) {
            return None;
        }
        Arc::make_mut(&mut self.0)
            .remove(key)
            .map(|arc| Arc::unwrap_or_clone(arc))
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        if self.0.iter().all(|(k, v)| keep(k, v)) {
            return;
        }
        Arc::make_mut(&mut self.0).retain(|k, v| keep(k, v));
    }

    #[inline]
    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        Arc::make_mut(&mut self.0).values_mut().map(Arc::make_mut)
    }

    #[inline]
    pub(super) fn restore_from(&mut self, src: &Self) {
        if !Arc::ptr_eq(&self.0, &src.0) {
            self.0 = Arc::clone(&src.0);
        }
    }
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> std::ops::Index<&K> for CowFastMap<K, V> {
    type Output = V;

    #[inline]
    fn index(&self, key: &K) -> &Self::Output {
        self.get(key).expect("missing CowFastMap entry")
    }
}

/// Single-level Copy-on-Write hash map (`Arc<FastMap<K, V>>`) for small/Copy values.
pub(super) struct CowFlatMap<K, V>(Arc<FastMap<K, V>>);

impl<K, V> Default for CowFlatMap<K, V> {
    fn default() -> Self {
        Self(Arc::new(FastMap::default()))
    }
}

impl<K, V> Clone for CowFlatMap<K, V> {
    #[inline]
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> CowFlatMap<K, V> {
    #[inline]
    pub(super) fn contains_key(&self, key: &K) -> bool {
        self.0.contains_key(key)
    }

    #[inline]
    pub(super) fn get(&self, key: &K) -> Option<&V> {
        self.0.get(key)
    }

    #[inline]
    pub(super) fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        if !self.0.contains_key(key) {
            return None;
        }
        Arc::make_mut(&mut self.0).get_mut(key)
    }

    #[inline]
    pub(super) fn get_or_insert_with(&mut self, key: K, make: impl FnOnce() -> V) -> &mut V {
        Arc::make_mut(&mut self.0).entry(key).or_insert_with(make)
    }

    #[inline]
    pub(super) fn insert(&mut self, key: K, value: V) -> Option<V> {
        Arc::make_mut(&mut self.0).insert(key, value)
    }

    #[inline]
    pub(super) fn remove(&mut self, key: &K) -> Option<V> {
        if !self.0.contains_key(key) {
            return None;
        }
        Arc::make_mut(&mut self.0).remove(key)
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        if self.0.iter().all(|(k, v)| keep(k, v)) {
            return;
        }
        Arc::make_mut(&mut self.0).retain(|k, v| keep(k, v));
    }

    #[inline]
    pub(super) fn values_mut(&mut self) -> std::collections::hash_map::ValuesMut<'_, K, V> {
        Arc::make_mut(&mut self.0).values_mut()
    }

    #[inline]
    pub(super) fn restore_from(&mut self, src: &Self) {
        if !Arc::ptr_eq(&self.0, &src.0) {
            self.0 = Arc::clone(&src.0);
        }
    }
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> std::ops::Index<&K> for CowFlatMap<K, V> {
    type Output = V;

    #[inline]
    fn index(&self, key: &K) -> &Self::Output {
        self.get(key).expect("missing CowFlatMap entry")
    }
}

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
    index: Arc<Vec<u32>>,
    overflow: FastMap<u32, usize>,
}

impl BodyMap {
    #[inline]
    pub(super) fn slot(&self, id: u32) -> Option<usize> {
        if id < DENSE_BODY_LIMIT {
            let slot = *self.index.get(id as usize)?;
            (slot != u32::MAX).then_some(slot as usize)
        } else {
            self.overflow.get(&id).copied()
        }
    }

    pub(super) fn set_slot(&mut self, id: u32, slot: usize) {
        if id < DENSE_BODY_LIMIT {
            let idx = id as usize;
            let index = Arc::make_mut(&mut self.index);
            if idx >= index.len() {
                index.resize(idx + 1, u32::MAX);
            }
            index[idx] = slot as u32;
        } else {
            self.overflow.insert(id, slot);
        }
    }

    pub(super) fn clear_slot(&mut self, id: u32) {
        if id < DENSE_BODY_LIMIT {
            if self.index.get(id as usize).is_some_and(|&s| s != u32::MAX) {
                Arc::make_mut(&mut self.index)[id as usize] = u32::MAX;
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
    pub(super) fn clone_index_only(&self) -> Self {
        Self {
            entries: Vec::new(),
            index: Arc::clone(&self.index),
            overflow: self.overflow.clone(),
        }
    }

    #[inline]
    pub(super) fn set_entries(&mut self, entries: Vec<Body>) {
        self.entries = entries;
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

// Physics_RT starts collision events before the geometric surfaces intersect.
// Keep this separate from the wider distance used to retain existing contacts.
pub(super) const COLLISION_DISTANCE: f64 = 0.01_f32 as f64;

pub(super) fn stored_gravity_length(gravity: V) -> f32 {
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
    pub(super) fn validate(self) -> Result<()> {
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
    pub(super) fn leaves<'a>(&'a self, out: &mut Vec<&'a Shape>) {
        match self {
            Self::Compound(parts) => {
                for part in parts {
                    part.leaves(out)
                }
            }
            leaf => out.push(leaf),
        }
    }
    pub(super) fn local_bounds(&self) -> Aabb {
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

pub(super) fn next_body_epoch() -> u64 {
    NEXT_BODY_EPOCH.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone)]
pub struct Body {
    pub id: u32,
    pub(super) creation_epoch: u64,
    pub(super) entity_address: u32,
    pub(super) query_stamp: Option<polyhedron::CoreStamp>,
    pub(super) query_quiet: bool,
    pub(super) query_revision: u64,
    pub(super) clock_revision: u64,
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
    pub(super) center_offset: V,
    pub(super) fixed_contact_bounds: Option<Aabb>,
    pub(super) mass: f32,
    pub(super) inverse_mass: f64,
    pub(super) inverse_inertia: V,
    pub(super) surface_deviation: f32,
    pub(super) collision_radius: f32,
    pub(super) convex_ledge_order: Arc<[usize]>,
    pub(super) damping: [(Extended, [f32; 3]); 2],
    pub(super) forces: Vec<ForceController>,
    pub(super) rebuilt_force_count: usize,
    pub(super) rebuild_force_order: bool,
    pub(super) movement: sleep::Movement,
    pub(super) driver_pose: Option<Box<DriverBody>>,
    pub(super) motion: motion::Motion,
}
impl Body {
    pub fn origin(&self) -> V {
        self.origin_with_matrix(|| self.orientation_basis())
    }
    pub(super) fn orientation_basis(&self) -> M {
        self.motion.publication_basis(self.orientation)
    }
    pub(super) fn origin_with_matrix(&self, matrix: impl FnOnce() -> M) -> V {
        match &self.driver_pose {
            Some(pose) => pose.position,
            None => self.origin_from_core(self.position, matrix),
        }
    }
    pub(super) fn origin_from_core(&self, position: V, matrix: impl FnOnce() -> M) -> V {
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
    pub(super) fn inertia(&self, v: V) -> V {
        self.inertia_at(self.orientation_basis(), v)
    }
    pub(super) fn inertia_at(&self, r: M, v: V) -> V {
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
    pub(super) fn speed_at(&self, p: V) -> V {
        add(
            self.velocity.map(f64::from),
            cross(self.angular_velocity.map(f64::from), sub(p, self.position)),
        )
    }
    pub(super) fn response(&self, p: V, axis: V) -> f64 {
        self.response_at(self.orientation_basis(), p, axis)
    }
    pub(super) fn response_at(&self, r: M, p: V, axis: V) -> f64 {
        if self.fixed {
            return 0.0;
        }
        let offset = sub(p, self.position);
        self.inverse_mass + dot(axis, cross(self.inertia_at(r, cross(offset, axis)), offset))
    }
    pub(super) fn push(&mut self, p: V, impulse: V) {
        self.push_at(self.orientation_basis(), p, impulse)
    }
    pub(super) fn push_at(&mut self, r: M, p: V, impulse: V) {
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
    pub(super) fn radius(&self) -> f64 {
        f64::from(self.collision_radius)
    }
    pub(super) fn bounds(&self) -> Aabb {
        let basis = self.orientation_basis();
        let origin = self.origin_with_matrix(|| basis);
        let bounds = self.shape.local_bounds().projected(basis);
        Aabb {
            min: add(origin, bounds.min),
            max: add(origin, bounds.max),
        }
    }
    pub(super) fn mesh_bounds(&self, mesh: &CollisionMesh) -> Aabb {
        let basis = self.orientation_basis();
        let origin = self.origin_with_matrix(|| basis);
        let bounds = mesh.bounds.projected(basis);
        Aabb {
            min: add(origin, bounds.min),
            max: add(origin, bounds.max),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ContactRegion {
    Face,
    Edge(u8),
    Vertex(u8),
    Polyhedron { a: u64, b: u64 },
}
impl From<proximity::Feature> for ContactRegion {
    fn from(feature: proximity::Feature) -> Self {
        match feature {
            proximity::Feature::Face(_) => Self::Face,
            proximity::Feature::Edge(i) => Self::Edge(i as u8),
            proximity::Feature::Vertex(i) => Self::Vertex((i % 3) as u8),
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
    pub(super) fn pair_range((a, b): (u32, u32)) -> std::ops::RangeInclusive<Self> {
        Self {
            a,
            b,
            feature: 0,
            region: ContactRegion::Face,
        }..=Self {
            a,
            b,
            feature: u64::MAX,
            region: ContactRegion::Polyhedron {
                a: u64::MAX,
                b: u64::MAX,
            },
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
    pub(super) target_velocity: f64,
    pub(super) friction: Option<friction::Friction>,
    pub(super) exact_convex_order: Option<u64>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConstraintId(pub(super) u64);

pub(super) type BoundsPose = (u64, [u64; 3], [u64; 4], [u64; 3]);

pub(super) fn bounds_pose(body: &Body) -> BoundsPose {
    (
        body.creation_epoch,
        body.position.map(f64::to_bits),
        body.orientation.map(f64::to_bits),
        body.center_offset.map(f64::to_bits),
    )
}

#[inline]
pub(super) fn body_pair_mut(bodies: &mut BodyMap, a: u32, b: u32) -> (&mut Body, &mut Body) {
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
    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut Contact> {
        self.entries.iter_mut().map(|(_, v)| v)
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
pub(super) struct ContactResponseScratch {
    pub(super) impacts: Vec<(ContactKey, CollisionEvent)>,
    pub(super) impact_keys: FastSet<ContactKey>,
    pub(super) impacted: FastSet<u32>,
    pub(super) resolved: FastSet<ContactKey>,
    pub(super) impact_recheck_order: Vec<u32>,
    pub(super) impacted_sorted: Vec<u32>,
    pub(super) reachable: FastSet<u32>,
    pub(super) in_friction: Vec<bool>,
    pub(super) active: Vec<usize>,
    pub(super) pair_indices: Vec<usize>,
    pub(super) pair_groups: Vec<((u32, u32), std::ops::Range<usize>)>,
    pub(super) pair_group_used: Vec<bool>,
    pub(super) ordered_groups: Vec<usize>,
    pub(super) system_entries: Vec<(u32, usize)>,
    pub(super) system_indices: Vec<usize>,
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
