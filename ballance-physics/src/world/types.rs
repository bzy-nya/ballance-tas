//! Core public types, body/contact containers, and scratch buffers for `PhysicsWorld`.
use super::collision::{self, CollisionMesh};
use super::math::*;
use super::{DriverBody, friction, motion, polyhedron, proximity, sleep};
use crate::numerics::{Extended, load, mul, square_root, store_single};
use crate::{BodyParameters, DeltaTime, Error, ForceController, Result};
use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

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
static NEXT_COW_MAP_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_cow_map_id() -> u64 {
    NEXT_COW_MAP_ID.fetch_add(1, Ordering::Relaxed)
}

const COW_FAST_DIRTY_CAP: usize = 64;

struct CowFastInner<K, V> {
    id: u64,
    map: FastMap<K, Arc<V>>,
}

impl<K, V> Default for CowFastInner<K, V> {
    fn default() -> Self {
        Self {
            id: next_cow_map_id(),
            map: FastMap::default(),
        }
    }
}

impl<K: Clone, V> Clone for CowFastInner<K, V> {
    fn clone(&self) -> Self {
        Self {
            id: next_cow_map_id(),
            map: self.map.clone(),
        }
    }
}

/// Two-level Copy-on-Write hash map (`Arc<FastMap<K, Arc<V>>>`) with
/// deduplicated per-key dirty logging for O(dirty_keys) zero-contention in-place restore.
pub(super) struct CowFastMap<K, V> {
    inner: Arc<CowFastInner<K, V>>,
    dirty_origin: u64,
    dirty_keys: Vec<K>,
    dirty_set: FastSet<K>,
    dirty_overflow: bool,
}

impl<K, V> Default for CowFastMap<K, V> {
    fn default() -> Self {
        Self {
            inner: Arc::new(CowFastInner::default()),
            dirty_origin: 0,
            dirty_keys: Vec::new(),
            dirty_set: FastSet::default(),
            dirty_overflow: false,
        }
    }
}

impl<K, V> Clone for CowFastMap<K, V> {
    #[inline]
    fn clone(&self) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            dirty_origin: 0,
            dirty_keys: Vec::new(),
            dirty_set: FastSet::default(),
            dirty_overflow: false,
        }
    }
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> CowFastMap<K, V> {
    #[inline]
    fn note_key_and_make_mut(&mut self, key: &K) -> &mut FastMap<K, Arc<V>> {
        // CowFastInner::clone assigns a fresh id. Detect a fork from that
        // change without acquiring exclusive access to the Arc twice.
        let origin_id = self.inner.id;
        let inner = Arc::make_mut(&mut self.inner);
        if inner.id != origin_id {
            self.dirty_origin = origin_id;
            self.dirty_keys.clear();
            self.dirty_set.clear();
            self.dirty_keys.push(key.clone());
            self.dirty_overflow = false;
        } else if !self.dirty_overflow && self.dirty_origin != 0 {
            if self.dirty_set.is_empty() {
                if !self.dirty_keys.contains(key) {
                    if self.dirty_keys.len() < 16 {
                        self.dirty_keys.push(key.clone());
                    } else {
                        self.dirty_set.extend(self.dirty_keys.iter().cloned());
                        self.dirty_set.insert(key.clone());
                        self.dirty_keys.push(key.clone());
                    }
                }
            } else if self.dirty_set.insert(key.clone()) {
                if self.dirty_keys.len() < COW_FAST_DIRTY_CAP {
                    self.dirty_keys.push(key.clone());
                } else {
                    self.dirty_overflow = true;
                    self.dirty_keys.clear();
                    self.dirty_set.clear();
                }
            }
        }
        &mut inner.map
    }

    #[inline]
    fn invalidate_and_make_mut(&mut self) -> &mut FastMap<K, Arc<V>> {
        self.dirty_origin = 0;
        self.dirty_keys.clear();
        self.dirty_set.clear();
        self.dirty_overflow = true;
        &mut Arc::make_mut(&mut self.inner).map
    }

    #[inline]
    pub(super) fn contains_key(&self, key: &K) -> bool {
        self.inner.map.contains_key(key)
    }

    #[inline]
    pub(super) fn get(&self, key: &K) -> Option<&V> {
        self.inner.map.get(key).map(Arc::as_ref)
    }

    #[inline]
    pub(super) fn get_mut(&mut self, key: &K) -> Option<&mut V> {
        if !self.inner.map.contains_key(key) {
            return None;
        }
        self.note_key_and_make_mut(key)
            .get_mut(key)
            .map(Arc::make_mut)
    }

    #[inline]
    pub(super) fn get_or_insert_with(&mut self, key: K, make: impl FnOnce() -> V) -> &mut V {
        let map = self.note_key_and_make_mut(&key);
        let entry = map.entry(key).or_insert_with(|| Arc::new(make()));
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
        if !self.inner.map.contains_key(key) {
            return None;
        }
        self.note_key_and_make_mut(key)
            .remove(key)
            .map(|arc| Arc::unwrap_or_clone(arc))
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&K, &V) -> bool) {
        if self.inner.map.iter().all(|(k, v)| keep(k, v)) {
            return;
        }
        self.invalidate_and_make_mut().retain(|k, v| keep(k, v));
    }

    #[inline]
    pub(super) fn insert(&mut self, key: K, value: V) -> Option<V> {
        self.note_key_and_make_mut(&key)
            .insert(key, Arc::new(value))
            .map(|arc| Arc::unwrap_or_clone(arc))
    }

    #[inline]
    pub(super) fn iter(&self) -> impl Iterator<Item = (&K, &V)> {
        self.inner.map.iter().map(|(k, v)| (k, v.as_ref()))
    }

    #[inline]
    pub(super) fn values_mut(&mut self) -> impl Iterator<Item = &mut V> {
        self.invalidate_and_make_mut()
            .values_mut()
            .map(Arc::make_mut)
    }

    #[inline]
    pub(super) fn restore_from(&mut self, src: &Self) {
        self.restore_from_with(src, Clone::clone_from);
    }

    /// Replace live entries in place from `src`: O(dirty_keys) when `self` was
    /// derived from `src`, skipping all untouched entries with zero atomic ops.
    pub(super) fn restore_from_with(&mut self, src: &Self, mut restore_val: impl FnMut(&mut V, &V)) {
        if Arc::ptr_eq(&self.inner, &src.inner) {
            return;
        }
        if let Some(dst_inner) = Arc::get_mut(&mut self.inner) {
            if !self.dirty_overflow
                && self.dirty_origin == src.inner.id
                && self.dirty_origin != 0
            {
                let dst_map = &mut dst_inner.map;
                let src_map = &src.inner.map;
                self.dirty_set.clear();
                for k in self.dirty_keys.drain(..) {
                    match src_map.get(&k) {
                        Some(src_arc) => {
                            if let Some(dst_arc) = dst_map.get_mut(&k) {
                                if Arc::ptr_eq(dst_arc, src_arc) {
                                    continue;
                                }
                                if let Some(dst_val) = Arc::get_mut(dst_arc) {
                                    restore_val(dst_val, src_arc);
                                } else {
                                    *dst_arc = Arc::clone(src_arc);
                                }
                            } else {
                                dst_map.insert(k, Arc::clone(src_arc));
                            }
                        }
                        None => {
                            dst_map.remove(&k);
                        }
                    }
                }
                return;
            }
            if src.inner.map.len() <= 64 {
                let dst_map = &mut dst_inner.map;
                let src_map = &src.inner.map;
                if src_map.is_empty() {
                    dst_map.clear();
                } else {
                    dst_map.retain(|k, _| src_map.contains_key(k));
                    for (k, src_arc) in src_map.iter() {
                        if let Some(dst_arc) = dst_map.get_mut(k) {
                            if Arc::ptr_eq(dst_arc, src_arc) {
                                continue;
                            }
                            if let Some(dst_val) = Arc::get_mut(dst_arc) {
                                restore_val(dst_val, src_arc);
                            } else {
                                *dst_arc = Arc::clone(src_arc);
                            }
                        } else {
                            dst_map.insert(k.clone(), Arc::clone(src_arc));
                        }
                    }
                }
                self.dirty_origin = src.inner.id;
                self.dirty_keys.clear();
                self.dirty_set.clear();
                self.dirty_overflow = false;
                return;
            }
        }
        self.inner = Arc::clone(&src.inner);
        self.dirty_origin = 0;
        self.dirty_keys.clear();
        self.dirty_set.clear();
        self.dirty_overflow = false;
    }
}

impl<K: Eq + std::hash::Hash + Clone, V: Clone> std::ops::Index<&K> for CowFastMap<K, V> {
    type Output = V;

    #[inline]
    fn index(&self, key: &K) -> &Self::Output {
        self.get(key).expect("missing CowFastMap entry")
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

/// Contiguous, ID-sorted body storage with O(1) dense lookup for runtime IDs
/// and a precomputed list of movable entry slots to avoid random index lookups.
#[derive(Debug, Clone, Default)]
pub(super) struct BodyMap {
    entries: Vec<Body>,
    index: Arc<Vec<u32>>,
    overflow: FastMap<u32, usize>,
    movable_slots: Arc<Vec<u32>>,
}

impl BodyMap {
    #[inline]
    pub(super) fn movable_slots(&self) -> &[u32] {
        &self.movable_slots
    }

    pub(super) fn restore_movable_slots(&mut self, snapshot: &Self) {
        if !Arc::ptr_eq(&self.movable_slots, &snapshot.movable_slots) {
            self.movable_slots = Arc::clone(&snapshot.movable_slots);
        }
    }

    #[inline]
    pub(super) fn by_slot(&self, slot: u32) -> &Body {
        &self.entries[slot as usize]
    }

    #[inline]
    pub(super) fn for_each_movable_mut(&mut self, mut f: impl FnMut(&mut Body)) {
        let entries = &mut self.entries;
        for &slot in self.movable_slots.iter() {
            f(&mut entries[slot as usize]);
        }
    }

    #[inline]
    pub(super) fn for_each_movable_mut_rev(&mut self, mut f: impl FnMut(&mut Body)) {
        let entries = &mut self.entries;
        for &slot in self.movable_slots.iter().rev() {
            f(&mut entries[slot as usize]);
        }
    }

    #[inline]
    pub(super) fn try_for_each_movable_mut(
        &mut self,
        mut f: impl FnMut(&mut Body) -> Result<()>,
    ) -> Result<()> {
        let entries = &mut self.entries;
        for &slot in self.movable_slots.iter() {
            f(&mut entries[slot as usize])?;
        }
        Ok(())
    }

    fn rebuild_movable_slots(&mut self) {
        let slots = Arc::make_mut(&mut self.movable_slots);
        slots.clear();
        for (slot, body) in self.entries.iter().enumerate() {
            if !body.fixed {
                slots.push(slot as u32);
            }
        }
    }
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
    pub(super) fn as_slice(&self) -> &[Body] {
        &self.entries
    }

    #[inline]
    pub(super) fn as_mut_slice(&mut self) -> &mut [Body] {
        &mut self.entries
    }

    pub(super) fn insert(&mut self, id: u32, body: Body) -> Option<Body> {
        if let Some(slot) = self.slot(id) {
            let old_fixed = self.entries[slot].fixed;
            let new_fixed = body.fixed;
            let prev = std::mem::replace(&mut self.entries[slot], body);
            if old_fixed != new_fixed {
                self.rebuild_movable_slots();
            }
            return Some(prev);
        }
        let pos = self.entries.partition_point(|b| b.id < id);
        self.entries.insert(pos, body);
        for slot in pos..self.entries.len() {
            let entry_id = self.entries[slot].id;
            self.set_slot(entry_id, slot);
        }
        self.rebuild_movable_slots();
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
        self.rebuild_movable_slots();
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
            self.rebuild_movable_slots();
        }
    }

    #[inline]
    pub(super) fn clone_index_only(&self) -> Self {
        Self {
            entries: Vec::new(),
            index: Arc::clone(&self.index),
            overflow: self.overflow.clone(),
            movable_slots: Arc::clone(&self.movable_slots),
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
    pub(super) linear_damping_f64: [f64; 2],
    pub(super) forces: Vec<ForceController>,
    pub(super) rebuilt_force_count: usize,
    pub(super) rebuild_force_order: bool,
    pub(super) movement: sleep::Movement,
    pub(super) driver_pose: Option<Box<DriverBody>>,
    pub(super) motion: motion::Motion,
}
impl Body {
    pub(super) fn clone_with_pose_clock(
        &self,
        pose_time_code: &Arc<std::sync::atomic::AtomicU64>,
        cached: motion::MotionCacheSnapshot,
    ) -> Self {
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
            motion: motion.clone_with_pose_clock(pose_time_code, cached),
        }
    }

    pub fn origin(&self) -> V {
        self.origin_with_matrix(|| self.orientation_basis())
    }
    pub(super) fn orientation_basis(&self) -> M {
        if let Some(time) = self.motion.pending_orientation_time() {
            return self.motion.deferred_direct_basis(time);
        }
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
        self.shape.local_bounds().transformed((origin, basis))
    }
    pub(super) fn mesh_bounds(&self, mesh: &CollisionMesh) -> Aabb {
        let basis = self.orientation_basis();
        let origin = self.origin_with_matrix(|| basis);
        mesh.bounds.transformed((origin, basis))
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

/// Compact key-sorted contact storage (`contacts_max` is typically <= 98),
/// using Structure-of-Arrays plus a reusable sorted body-pair span index so
/// lookups never allocate or hash and never binary-search over 40-byte keys.
/// Wrapped in `Arc` for O(1) CoW checkpoints with in-place `Arc::get_mut`
/// restore to avoid cross-thread refcount bouncing and heap reallocation.
#[derive(Debug, Default)]
struct ContactMapInner {
    keys: Vec<ContactKey>,
    values: Vec<Contact>,
    pair_spans: Vec<(u64, u32, u32)>,
    non_friction_count: usize,
}

impl Clone for ContactMapInner {
    fn clone(&self) -> Self {
        Self {
            keys: self.keys.clone(),
            values: self.values.clone(),
            pair_spans: self.pair_spans.clone(),
            non_friction_count: self.non_friction_count,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.keys.clone_from(&source.keys);
        self.values.clone_from(&source.values);
        self.pair_spans.clone_from(&source.pair_spans);
        self.non_friction_count = source.non_friction_count;
    }
}

#[derive(Debug, Default)]
pub(super) struct ContactMap(Arc<ContactMapInner>);

impl Clone for ContactMap {
    #[inline]
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    #[inline]
    fn clone_from(&mut self, source: &Self) {
        self.restore_from(source);
    }
}

impl ContactMap {
    #[inline]
    pub(super) fn restore_from(&mut self, source: &Self) {
        if Arc::ptr_eq(&self.0, &source.0) {
            return;
        }
        if let Some(dst) = Arc::get_mut(&mut self.0) {
            dst.clone_from(&source.0);
        } else {
            self.0 = Arc::clone(&source.0);
        }
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.0.keys.len()
    }

    #[inline]
    pub(super) fn pair_count(&self) -> usize {
        self.0.pair_spans.len()
    }

    #[inline]
    pub(super) fn pair_spans(&self) -> &[(u64, u32, u32)] {
        &self.0.pair_spans
    }

    #[inline]
    pub(super) fn all_have_friction(&self) -> bool {
        debug_assert_eq!(
            self.0.non_friction_count,
            self.0
                .values
                .iter()
                .filter(|c| c.friction.is_none())
                .count()
        );
        self.0.non_friction_count == 0
    }

    #[inline]
    pub(super) fn values_slice(&self) -> &[Contact] {
        &self.0.values
    }

    #[inline]
    pub(super) fn keys_and_values_mut(&mut self) -> (&[ContactKey], &mut [Contact]) {
        let inner = Arc::make_mut(&mut self.0);
        (&inner.keys, &mut inner.values)
    }

    #[inline]
    pub(super) fn pack_pair(a: u32, b: u32) -> u64 {
        (u64::from(a) << 32) | u64::from(b)
    }

    #[inline]
    pub(super) fn unpack_pair(packed: u64) -> (u32, u32) {
        ((packed >> 32) as u32, packed as u32)
    }

    fn rebuild_pair_spans(inner: &mut ContactMapInner) {
        inner.pair_spans.clear();
        let mut i = 0usize;
        let len = inner.keys.len();
        while i < len {
            let pa = inner.keys[i].a;
            let pb = inner.keys[i].b;
            let start = i as u32;
            i += 1;
            while i < len && inner.keys[i].a == pa && inner.keys[i].b == pb {
                i += 1;
            }
            inner
                .pair_spans
                .push((Self::pack_pair(pa, pb), start, i as u32));
        }
    }

    #[inline]
    fn pair_bounds(&self, (a, b): (u32, u32)) -> (usize, usize) {
        if self.0.pair_spans.is_empty() {
            return (0, 0);
        }
        let packed = Self::pack_pair(a, b);
        match self
            .0
            .pair_spans
            .binary_search_by_key(&packed, |&(p, _, _)| p)
        {
            Ok(i) => {
                let (_, s, e) = self.0.pair_spans[i];
                (s as usize, e as usize)
            }
            Err(_) => (0, 0),
        }
    }

    #[inline]
    fn index_of(&self, key: &ContactKey) -> Option<usize> {
        let (start, end) = self.pair_bounds((key.a, key.b));
        for i in start..end {
            let k = &self.0.keys[i];
            if k.feature == key.feature && k.region == key.region {
                return Some(i);
            }
        }
        None
    }

    #[inline]
    pub(super) fn pair_slice(&self, pair: (u32, u32)) -> (&[ContactKey], &[Contact]) {
        let (start, end) = self.pair_bounds(pair);
        (&self.0.keys[start..end], &self.0.values[start..end])
    }

    #[inline]
    pub(super) fn find_in_pair<'a>(
        keys: &[ContactKey],
        values: &'a [Contact],
        key: &ContactKey,
    ) -> Option<&'a Contact> {
        for (i, k) in keys.iter().enumerate() {
            if k.feature == key.feature && k.region == key.region {
                return Some(&values[i]);
            }
        }
        None
    }

    /// Reuse the solver's sorted buffer, leaving the old storage for the
    /// next step. A checkpoint may still own the previous rows.
    pub(super) fn replace_from_sorted(&mut self, incoming: &mut Vec<Contact>) {
        if Arc::get_mut(&mut self.0).is_none() {
            self.0 = Arc::default();
        }
        let inner = Arc::get_mut(&mut self.0).unwrap();
        // Keep the last contact for equal keys, including runs longer than two.
        incoming.dedup_by(|later, earlier| {
            if later.key != earlier.key {
                return false;
            }
            std::mem::swap(later, earlier);
            true
        });
        std::mem::swap(&mut inner.values, incoming);
        incoming.clear();
        inner.keys.clear();
        inner.non_friction_count = 0;
        for contact in &inner.values {
            debug_assert!(inner.keys.last().is_none_or(|&prev| prev < contact.key));
            inner.non_friction_count += usize::from(contact.friction.is_none());
            inner.keys.push(contact.key);
        }
        Self::rebuild_pair_spans(inner);
    }

    /// Replace all entries belonging to a single contiguous pair `(pa, pb)` with
    /// a `ContactKey`-sorted, deduplicated slice of contacts all belonging to
    /// `(pa, pb)`, leaving all other entries completely untouched in place.
    /// Calls `on_change(key, Some(previous))` for every removed old key and
    /// `on_change(key, None)` (in sorted key order) for every key that newly
    /// has `friction.is_some()`.
    pub(super) fn replace_single_pair_sorted(
        &mut self,
        pair: (u32, u32),
        incoming: &mut Vec<Contact>,
        mut on_change: impl FnMut(ContactKey, Option<&Contact>),
    ) {
        let inner = Arc::make_mut(&mut self.0);
        let packed = Self::pack_pair(pair.0, pair.1);
        let span_idx = inner
            .pair_spans
            .binary_search_by_key(&packed, |&(p, _, _)| p)
            .expect("single active pair must exist in pair_spans");
        let (_, start_u32, end_u32) = inner.pair_spans[span_idx];
        let start = start_u32 as usize;
        let end = end_u32 as usize;
        let old_len = end - start;
        let new_len = incoming.len();

        // Two-pointer diff over the small pair slice to fire callbacks.
        let mut oi = start;
        let mut ni = 0usize;
        while oi < end && ni < new_len {
            let ok = inner.keys[oi];
            let nk = incoming[ni].key;
            match ok.cmp(&nk) {
                std::cmp::Ordering::Less => {
                    on_change(ok, Some(&inner.values[oi]));
                    oi += 1;
                }
                std::cmp::Ordering::Greater => {
                    if incoming[ni].friction.is_some() {
                        on_change(nk, None);
                    }
                    ni += 1;
                }
                std::cmp::Ordering::Equal => {
                    if inner.values[oi].friction.is_none() && incoming[ni].friction.is_some() {
                        on_change(nk, None);
                    }
                    oi += 1;
                    ni += 1;
                }
            }
        }
        while oi < end {
            on_change(inner.keys[oi], Some(&inner.values[oi]));
            oi += 1;
        }
        while ni < new_len {
            if incoming[ni].friction.is_some() {
                on_change(incoming[ni].key, None);
            }
            ni += 1;
        }

        let old_non_friction: usize = inner.values[start..end]
            .iter()
            .filter(|c| c.friction.is_none())
            .count();
        let new_non_friction: usize = incoming
            .iter()
            .filter(|c| c.friction.is_none())
            .count();
        inner.non_friction_count = inner.non_friction_count - old_non_friction + new_non_friction;

        if new_len == old_len {
            for (offset, contact) in incoming.drain(..).enumerate() {
                inner.keys[start + offset] = contact.key;
                inner.values[start + offset] = contact;
            }
        } else {
            inner
                .keys
                .splice(start..end, incoming.iter().map(|c| c.key));
            inner.values.splice(start..end, incoming.drain(..));
            if new_len == 0 {
                inner.pair_spans.remove(span_idx);
                let delta = old_len as u32;
                for span in &mut inner.pair_spans[span_idx..] {
                    span.1 -= delta;
                    span.2 -= delta;
                }
            } else {
                let diff = new_len as isize - old_len as isize;
                inner.pair_spans[span_idx].2 = (end as isize + diff) as u32;
                for span in &mut inner.pair_spans[span_idx + 1..] {
                    span.1 = (span.1 as isize + diff) as u32;
                    span.2 = (span.2 as isize + diff) as u32;
                }
            }
        }
    }

    #[inline]
    pub(super) fn keys_slice(&self) -> &[ContactKey] {
        &self.0.keys
    }

    #[inline]
    pub(super) fn get(&self, key: &ContactKey) -> Option<&Contact> {
        let idx = self.index_of(key)?;
        Some(&self.0.values[idx])
    }

    #[inline]
    pub(super) fn get_mut(&mut self, key: &ContactKey) -> Option<&mut Contact> {
        let idx = self.index_of(key)?;
        Some(&mut Arc::make_mut(&mut self.0).values[idx])
    }

    #[inline]
    pub(super) fn values_mut(&mut self) -> std::slice::IterMut<'_, Contact> {
        Arc::make_mut(&mut self.0).values.iter_mut()
    }

    #[inline]
    pub(super) fn contains_key(&self, key: &ContactKey) -> bool {
        self.index_of(key).is_some()
    }

    #[inline]
    pub(super) fn insert(&mut self, key: ContactKey, value: Contact) {
        let inner = Arc::make_mut(&mut self.0);
        let is_none = usize::from(value.friction.is_none());
        if inner.keys.last().is_none_or(|&last_key| key > last_key) {
            let idx = inner.keys.len() as u32;
            let packed = Self::pack_pair(key.a, key.b);
            if let Some(last_span) = inner.pair_spans.last_mut()
                && last_span.0 == packed
            {
                last_span.2 = idx + 1;
            } else {
                inner.pair_spans.push((packed, idx, idx + 1));
            }
            inner.keys.push(key);
            inner.values.push(value);
            inner.non_friction_count += is_none;
            return;
        }
        match inner.keys.binary_search(&key) {
            Ok(idx) => {
                inner.non_friction_count -= usize::from(inner.values[idx].friction.is_none());
                inner.non_friction_count += is_none;
                inner.values[idx] = value;
            }
            Err(idx) => {
                inner.keys.insert(idx, key);
                inner.values.insert(idx, value);
                inner.non_friction_count += is_none;
                Self::rebuild_pair_spans(inner);
            }
        }
    }

    #[cfg(test)]
    pub(super) fn remove(&mut self, key: &ContactKey) -> Option<Contact> {
        let idx = self.index_of(key)?;
        let inner = Arc::make_mut(&mut self.0);
        inner.keys.remove(idx);
        let removed = inner.values.remove(idx);
        inner.non_friction_count -= usize::from(removed.friction.is_none());
        Self::rebuild_pair_spans(inner);
        Some(removed)
    }

    #[inline]
    pub(super) fn retain(&mut self, mut keep: impl FnMut(&ContactKey, &mut Contact) -> bool) {
        if self.0.keys.is_empty() {
            return;
        }
        let inner = Arc::make_mut(&mut self.0);
        let orig_len = inner.keys.len();
        let mut write = 0;
        let mut non_friction = 0usize;
        for read in 0..orig_len {
            let k = inner.keys[read];
            if keep(&k, &mut inner.values[read]) {
                if inner.values[read].friction.is_none() {
                    non_friction += 1;
                }
                if write != read {
                    inner.keys[write] = k;
                    inner.values.swap(write, read);
                }
                write += 1;
            }
        }
        inner.non_friction_count = non_friction;
        if write < orig_len {
            inner.keys.truncate(write);
            inner.values.truncate(write);
            Self::rebuild_pair_spans(inner);
        }
    }

    #[inline]
    pub(super) fn keys(&self) -> std::slice::Iter<'_, ContactKey> {
        self.0.keys.iter()
    }

    #[inline]
    pub(super) fn values(&self) -> std::slice::Iter<'_, Contact> {
        self.0.values.iter()
    }

    #[inline]
    pub(super) fn range_pair(&self, pair: (u32, u32)) -> (&[ContactKey], &[Contact]) {
        self.pair_slice(pair)
    }

    #[inline]
    pub(super) fn range_pair_mut(&mut self, pair: (u32, u32)) -> (&[ContactKey], &mut [Contact]) {
        let (start, end) = self.pair_bounds(pair);
        let inner = Arc::make_mut(&mut self.0);
        (&inner.keys[start..end], &mut inner.values[start..end])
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
pub(super) struct PsiScratch {
    pub(super) fast: FastSet<u32>,
    pub(super) slowed: FastSet<u32>,
    pub(super) pending: FastMap<u32, friction::EnergyPush>,
    pub(super) rebuild: FastSet<u64>,
    pub(super) sort_indices: Vec<usize>,
    pub(super) moving_units: Vec<Vec<u32>>,
    pub(super) unit_order: Vec<(u64, usize)>,
    pub(super) split_entries: Vec<(u64, usize, usize)>,
    pub(super) awake_in_batch: Vec<u32>,
}

pub(super) struct ImpactRow {
    pub(super) persistent: bool,
    pub(super) resolved: bool,
    pub(super) unchanged: bool,
    pub(super) pushes: u32,
    pub(super) geometry: Option<friction::ImpactGeometry>,
    pub(super) prediction: Option<(f32, f32)>,
}

#[derive(Default)]
pub(super) struct ContactResponseScratch {
    pub(super) merged_contacts: Vec<Contact>,
    pub(super) detect_pairs: Vec<(u32, u32)>,
    pub(super) detect_movable: Vec<(u32, Aabb, bool)>,
    pub(super) impact_island: FastSet<u32>,
    pub(super) impact_island_pending: Vec<u32>,
    pub(super) island_spans: Vec<(u64, u32, u32)>,
    pub(super) geom_idx: Vec<u32>,
    pub(super) known: Vec<u32>,
    pub(super) synchronized: FastMap<u32, motion::PreImpactPose>,
    pub(super) impact_rows: Vec<ImpactRow>,
    pub(super) existing: Vec<bool>,
    pub(super) impact_order: Vec<usize>,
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

#[cfg(test)]
mod tests {
    use super::*;

    fn dummy_contact(a: u32, b: u32, feature: u64) -> Contact {
        Contact {
            key: ContactKey {
                a,
                b,
                feature,
                region: ContactRegion::Face,
            },
            point: [0.0; 3],
            normal: [0.0, 1.0, 0.0],
            penetration: 0.0,
            normal_impulse: 0.0,
            friction_impulse: [0.0; 3],
            first_seen: 0.0,
            last_seen: 0.0,
            target_velocity: 0.0,
            friction: None,
            exact_convex_order: None,
        }
    }

    #[test]
    fn replacing_sorted_contacts_keeps_last_duplicate_and_preserves_checkpoint() {
        let mut map = ContactMap::default();
        let original = dummy_contact(1, 2, 7);
        map.insert(original.key, original);
        let saved = map.clone();
        let mut rows = vec![dummy_contact(3, 4, 1); 3];
        rows[2].penetration = 0.25;
        rows.push(dummy_contact(3, 4, 2));
        rows.push(dummy_contact(5, 6, 1));
        map.replace_from_sorted(&mut rows);
        assert!(rows.is_empty());
        assert_eq!(saved.pair_slice((1, 2)).1.len(), 1);
        assert!(map.pair_slice((1, 2)).1.is_empty());
        assert_eq!(map.len(), 3);
        assert_eq!(map.pair_count(), 2);
        assert_eq!(map.pair_slice((3, 4)).1[0].penetration, 0.25);
        assert!(!map.all_have_friction());
        map.replace_from_sorted(&mut rows);
        assert_eq!(map.len(), 0);
        assert_eq!(map.pair_count(), 0);
        assert!(map.all_have_friction());
    }

    #[test]
    fn contact_map_pair_spans_and_single_pair_replace_stay_consistent() {
        let mut map = ContactMap::default();
        for &(a, b, f) in &[(1, 2, 10), (1, 2, 20), (3, 4, 1), (5, 6, 7), (5, 6, 8)] {
            let c = dummy_contact(a, b, f);
            map.insert(c.key, c);
        }
        assert_eq!(map.len(), 5);
        assert_eq!(map.pair_count(), 3);
        assert_eq!(map.pair_slice((3, 4)).0.len(), 1);
        assert_eq!(map.pair_slice((5, 6)).0.len(), 2);

        // Grow middle pair (3, 4) from 1 -> 2 entries.
        let mut removed = Vec::new();
        let mut incoming = vec![dummy_contact(3, 4, 2), dummy_contact(3, 4, 3)];
        map.replace_single_pair_sorted((3, 4), &mut incoming, |k, prev| {
            if prev.is_some() {
                removed.push(k.feature);
            }
        });
        assert_eq!(removed, vec![1]);
        assert_eq!(map.len(), 6);
        assert_eq!(map.pair_count(), 3);
        assert_eq!(
            map.pair_slice((3, 4))
                .0
                .iter()
                .map(|k| k.feature)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(
            map.pair_slice((5, 6))
                .0
                .iter()
                .map(|k| k.feature)
                .collect::<Vec<_>>(),
            vec![7, 8]
        );

        // Same-length in-place swap on (3, 4).
        removed.clear();
        let mut incoming = vec![dummy_contact(3, 4, 3), dummy_contact(3, 4, 9)];
        map.replace_single_pair_sorted((3, 4), &mut incoming, |k, prev| {
            if prev.is_some() {
                removed.push(k.feature);
            }
        });
        assert_eq!(removed, vec![2]);
        assert_eq!(map.len(), 6);
        assert_eq!(
            map.pair_slice((3, 4))
                .0
                .iter()
                .map(|k| k.feature)
                .collect::<Vec<_>>(),
            vec![3, 9]
        );

        // Shrink (3, 4) to empty and verify neighbor spans shift properly.
        removed.clear();
        let mut incoming = Vec::new();
        map.replace_single_pair_sorted((3, 4), &mut incoming, |k, prev| {
            if prev.is_some() {
                removed.push(k.feature);
            }
        });
        assert_eq!(removed, vec![3, 9]);
        assert_eq!(map.len(), 4);
        assert_eq!(map.pair_count(), 2);
        assert_eq!(map.pair_slice((3, 4)).0.len(), 0);
        assert_eq!(
            map.pair_slice((1, 2))
                .0
                .iter()
                .map(|k| k.feature)
                .collect::<Vec<_>>(),
            vec![10, 20]
        );
        assert_eq!(
            map.pair_slice((5, 6))
                .0
                .iter()
                .map(|k| k.feature)
                .collect::<Vec<_>>(),
            vec![7, 8]
        );
    }
}
