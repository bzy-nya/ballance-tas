//! Admission of terminal ledges from the conservative hull-distance queues.
use super::{
    Body, FastMap, FastSet, QueryContext, Shape,
    broadphase::Broadphase,
    collision::{CollisionMesh, Triangle},
    math::*,
    polyhedron::{self, Closest},
};
use crate::numerics::{
    Extended, add as wide_add, load, mul, store_double, store_single, sub as wide_sub,
};
use std::{
    cell::{Cell, OnceCell},
    collections::BinaryHeap,
    sync::Arc,
};

thread_local! {
    static FEATURE_SCRATCH: Cell<FastSet<u32>> = Cell::new(FastSet::default());
}

fn with_feature_scratch<R>(f: impl FnOnce(&mut FastSet<u32>) -> R) -> R {
    FEATURE_SCRATCH.with(|cell| {
        let mut set = cell.take();
        set.clear();
        let out = f(&mut set);
        set.clear();
        cell.set(set);
        out
    })
}

/// Compact map for `Lifecycle` entries: zero heap allocation for empty and
/// single-entry lifecycles (every `Lifecycle<()>` terminal pair stays `Single`),
/// and O(1) `FastMap` for multi-triangle surface lifecycles.
#[derive(Clone, Default)]
enum EntryMap<T> {
    #[default]
    Empty,
    Single(u32, Entry<T>),
    Many(Arc<FastMap<u32, Entry<T>>>),
}

impl<T> EntryMap<T> {
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Empty => 0,
            Self::Single(_, _) => 1,
            Self::Many(map) => map.len(),
        }
    }

    #[inline]
    fn contains_key(&self, key: &u32) -> bool {
        match self {
            Self::Empty => false,
            Self::Single(k, _) => k == key,
            Self::Many(map) => map.contains_key(key),
        }
    }

    #[inline]
    fn get(&self, key: &u32) -> Option<&Entry<T>> {
        match self {
            Self::Empty => None,
            Self::Single(k, v) => (k == key).then_some(v),
            Self::Many(map) => map.get(key),
        }
    }

    #[inline]
    fn get_mut(&mut self, key: &u32) -> Option<&mut Entry<T>>
    where
        T: Clone,
    {
        match self {
            Self::Empty => None,
            Self::Single(k, v) => (k == key).then_some(v),
            Self::Many(map) => {
                if !map.contains_key(key) {
                    return None;
                }
                Arc::make_mut(map).get_mut(key)
            }
        }
    }

    fn insert(&mut self, key: u32, value: Entry<T>)
    where
        T: Clone,
    {
        match self {
            Self::Empty => *self = Self::Single(key, value),
            Self::Single(k, v) if *k == key => *v = value,
            Self::Single(_, _) => {
                let Self::Single(old_k, old_v) = std::mem::replace(self, Self::Empty) else {
                    unreachable!()
                };
                let mut map = FastMap::default();
                map.reserve(4);
                map.insert(old_k, old_v);
                map.insert(key, value);
                *self = Self::Many(Arc::new(map));
            }
            Self::Many(map) => {
                Arc::make_mut(map).insert(key, value);
            }
        }
    }

    fn ensure_entry(&mut self, key: u32, make: impl FnOnce() -> Entry<T>)
    where
        T: Clone,
    {
        if !self.contains_key(&key) {
            self.insert(key, make());
        }
    }

    fn remove(&mut self, key: &u32)
    where
        T: Clone,
    {
        match self {
            Self::Empty => {}
            Self::Single(k, _) if k == key => *self = Self::Empty,
            Self::Single(_, _) => {}
            Self::Many(map) => {
                if map.contains_key(key) {
                    Arc::make_mut(map).remove(key);
                }
            }
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&u32, &mut Entry<T>) -> bool)
    where
        T: Clone,
    {
        match self {
            Self::Empty => {}
            Self::Single(k, v) => {
                if !keep(k, v) {
                    *self = Self::Empty;
                }
            }
            Self::Many(map) => Arc::make_mut(map).retain(keep),
        }
    }

    fn for_each_mut(&mut self, mut f: impl FnMut(&mut Entry<T>))
    where
        T: Clone,
    {
        match self {
            Self::Empty => {}
            Self::Single(_, v) => f(v),
            Self::Many(map) => {
                for v in Arc::make_mut(map).values_mut() {
                    f(v);
                }
            }
        }
    }

    fn for_each(&self, mut f: impl FnMut(u32, &Entry<T>)) {
        match self {
            Self::Empty => {}
            Self::Single(k, v) => f(*k, v),
            Self::Many(map) => {
                for (&k, v) in map.iter() {
                    f(k, v);
                }
            }
        }
    }

    fn values(&self) -> EntryValues<'_, T> {
        match self {
            Self::Empty => EntryValues::Empty,
            Self::Single(_, v) => EntryValues::Single(Some(v)),
            Self::Many(map) => EntryValues::Many(map.values()),
        }
    }
}

enum EntryValues<'a, T> {
    Empty,
    Single(Option<&'a Entry<T>>),
    Many(std::collections::hash_map::Values<'a, u32, Entry<T>>),
}

impl<'a, T> Iterator for EntryValues<'a, T> {
    type Item = &'a Entry<T>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            Self::Empty => None,
            Self::Single(slot) => slot.take(),
            Self::Many(iter) => iter.next(),
        }
    }
}

impl<T> std::ops::Index<&u32> for EntryMap<T> {
    type Output = Entry<T>;

    #[inline]
    fn index(&self, key: &u32) -> &Self::Output {
        self.get(key).expect("missing mindist lifecycle entry")
    }
}

#[derive(Default, Clone)]
pub(super) struct HullClock {
    time: Option<f64>,
    gradient: f32,
    center_gradient: f32,
    progress: f32,
    center_progress: f32,
    next: f32,
    reset: i32,
    resets: Option<Arc<Vec<(f32, f32)>>>,
}
impl HullClock {
    pub(super) fn rebase_clock(&mut self, old_time: f64) {
        if let Some(time) = &mut self.time {
            *time = (*time - old_time).min(0.);
        }
    }

    fn same_bits(&self, other: &Self) -> bool {
        self.time.map(f64::to_bits) == other.time.map(f64::to_bits)
            && self.gradient.to_bits() == other.gradient.to_bits()
            && self.center_gradient.to_bits() == other.center_gradient.to_bits()
            && self.progress.to_bits() == other.progress.to_bits()
            && self.center_progress.to_bits() == other.center_progress.to_bits()
            && self.next.to_bits() == other.next.to_bits()
            && self.reset == other.reset
            && match (&self.resets, &other.resets) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    Arc::ptr_eq(a, b)
                        || (a.len() == b.len()
                            && a.iter().zip(b.iter()).all(|(&(da, ca), &(db, cb))| {
                                da.to_bits() == db.to_bits() && ca.to_bits() == cb.to_bits()
                            }))
                }
                _ => false,
            }
    }

    fn resets(&self) -> &[(f32, f32)] {
        self.resets.as_deref().map_or(&[], Vec::as_slice)
    }

    // Retail 0x1001e750 keeps dt, the new gradient and the prediction product
    // on the x87 stack across the writes to the manager's f32 fields.
    pub fn advance(&mut self, now: f64, horizon: f64, speed: f64, center_speed: f32) {
        let horizon = horizon as f32;
        // The +0 states produced for fixed proxies keep every accumulated
        // distance at +0 under the three FMUL/FADD/FSTP sequences. Still
        // publish the time, since a later revival starts from that anchor.
        if speed.to_bits() == 0
            && (self.gradient.to_bits()
                | self.center_gradient.to_bits()
                | self.progress.to_bits()
                | self.center_progress.to_bits()
                | center_speed.to_bits())
                == 0
            && now.is_finite()
            && self.time.is_none_or(f64::is_finite)
            && horizon.is_finite()
        {
            self.time = Some(now);
            self.next = 0.;
            return;
        }
        if let Some(previous) = self.time {
            let dt = wide_sub(load(now), load(previous));
            self.progress = store_single(
                load(f64::from(self.progress)) + mul(load(f64::from(self.gradient)), dt),
            );
            self.center_progress = store_single(
                load(f64::from(self.center_progress))
                    + mul(load(f64::from(self.center_gradient)), dt),
            );
        }
        self.time = Some(now);
        let gradient = mul(load(f64::from(speed as f32)), load(f64::from(1.00001_f32)));
        self.gradient = store_single(gradient);
        self.center_gradient = center_speed;
        self.next =
            store_single(load(f64::from(self.progress)) + mul(load(f64::from(horizon)), gradient));
    }
    fn elapsed(&self, now: f64) -> Extended {
        wide_sub(load(now), load(self.time.unwrap_or(now)))
    }
    fn progress_at(&self, elapsed: Extended) -> Extended {
        wide_add(
            mul(elapsed, load(f64::from(self.gradient))),
            load(f64::from(self.progress)),
        )
    }
    fn watcher_key(&self, now: f64, distance: f64) -> f32 {
        // IVP_OO_Watcher writes the new minlist key after adding the
        // elapsed travel since the last hull update (0x10037ee3–0x10037ef9).
        store_single(wide_add(
            self.progress_at(self.elapsed(now)),
            load(distance),
        ))
    }
    fn angular_at(&self, elapsed: Extended) -> Extended {
        let gradient = wide_sub(
            load(f64::from(self.gradient)),
            load(f64::from(self.center_gradient)),
        );
        let progress = wide_sub(
            load(f64::from(self.progress)),
            load(f64::from(self.center_progress)),
        );
        wide_add(mul(elapsed, gradient), progress)
    }
    pub fn progress(&self) -> f32 {
        self.progress
    }
    pub fn next(&self) -> f32 {
        self.next
    }
    pub fn reset(&mut self, now: f64) -> Option<f32> {
        let now = self.time.unwrap_or(now);
        if now <= f64::from(self.reset) {
            return None;
        }
        self.reset = (now + 10.) as i32;
        Some(self.clear_progress())
    }
    pub fn clear_progress(&mut self) -> f32 {
        let delta = -self.progress;
        let center_delta = -self.center_progress;
        Arc::make_mut(self.resets.get_or_insert_with(Arc::default)).push((delta, center_delta));
        self.next += delta;
        self.progress = 0.;
        self.center_progress = 0.;
        delta
    }
}
#[derive(Copy, Clone)]
struct HullListener {
    key: f32,
    order: u64,
    feature: u32,
}

impl Ord for HullListener {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .key
            .total_cmp(&self.key)
            .then(self.order.cmp(&other.order))
            .then(other.feature.cmp(&self.feature))
    }
}
impl PartialOrd for HullListener {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for HullListener {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}
impl Eq for HullListener {}

#[derive(Clone)]
pub(super) struct Lifecycle<T = Triangle> {
    clocks: [HullClock; 2],
    parent: Option<[f32; 2]>,
    serial: u64,
    entries: EntryMap<T>,
    exact_refresh: Vec<ExactRefresh>,
    exact_active: Vec<(u32, f64)>,
    external: bool,
    earliest_hull: Option<[f32; 2]>,
    listeners: Option<Arc<[BinaryHeap<HullListener>; 2]>>,
    started: bool,
    reviving: bool,
}
impl<T> Default for Lifecycle<T> {
    fn default() -> Self {
        Self {
            clocks: Default::default(),
            parent: None,
            serial: 0,
            entries: EntryMap::Empty,
            exact_refresh: Vec::new(),
            exact_active: Vec::new(),
            external: false,
            earliest_hull: None,
            listeners: None,
            started: false,
            reviving: false,
        }
    }
}
#[derive(Clone)]
struct Entry<T> {
    geometry: T,
    hull: Option<[f32; 2]>,
    order: u64,
    halfspace: Option<Halfspace>,
    held_for_revival: bool,
    invalid_at: Option<f64>,
}

#[derive(Clone)]
struct ExactRefresh {
    triangle: Triangle,
    order: u64,
    invalid_at: Option<f64>,
}

impl ExactRefresh {
    fn from_entry(entry: &Entry<Triangle>) -> Option<Self> {
        entry.hull.is_none().then_some(Self {
            triangle: entry.geometry,
            order: entry.order,
            invalid_at: entry.invalid_at,
        })
    }
}

pub(super) enum QueryUpdate<T> {
    Closest(f64, Option<V>, T),
    Intrusion,
    Unavailable,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum QueryOrigin {
    Retained,
    Invalid,
    New,
    Revival,
}
impl QueryOrigin {
    pub fn is_new(self) -> bool {
        matches!(self, Self::New | Self::Revival)
    }
}
#[derive(Clone)]
struct Halfspace {
    normal: V,
    projection: f32,
    angular: f64,
    length: f32,
}
struct HalfspaceOrigin<'a> {
    centers: [&'a V; 2],
    delta: OnceCell<[Extended; 3]>,
    now: f64,
    first_synapse: usize,
    insertion: OnceCell<([Extended; 2], f64)>,
    callback: OnceCell<([Extended; 2], Extended)>,
}

impl<'a> HalfspaceOrigin<'a> {
    fn new(centers: [&'a V; 2], now: f64, first_synapse: usize) -> Self {
        Self {
            centers,
            delta: OnceCell::new(),
            now,
            first_synapse,
            insertion: OnceCell::new(),
            callback: OnceCell::new(),
        }
    }

    fn projection(&self, normal: V, hull_callback: bool) -> Extended {
        // calc_contact_center_projection keeps the delta on the x87 stack.
        // The hull callback spills it to f64 before projecting (0x10017e57–0x10017e87).
        let mut delta = *self.delta.get_or_init(|| {
            let [a, b] = self.centers;
            std::array::from_fn(|i| wide_sub(load(a[i]), load(b[i])))
        });
        if hull_callback {
            delta = delta.map(|component| load(store_double(component)));
        }
        let [x, y, z] = delta;
        let [nx, ny, nz] = normal.map(load);
        wide_add(mul(y, ny), mul(z, nz)) + mul(x, nx)
    }

    fn insertion(&self, clocks: &[HullClock; 2]) -> ([Extended; 2], f64) {
        *self.insertion.get_or_init(|| {
            let elapsed = clocks.each_ref().map(|clock| clock.elapsed(self.now));
            let progress = std::array::from_fn(|i| clocks[i].progress_at(elapsed[i]));
            // insert_hull_mindist spills elapsed to f32 for the angular
            // return, and stores the first synapse's result to f64.
            let first = self.first_synapse;
            let second = 1 - first;
            let angular =
                |i: usize| clocks[i].angular_at(load(f64::from(store_single(elapsed[i]))));
            let first_angular = load(store_double(angular(first)));
            (
                progress,
                store_double(wide_add(first_angular, angular(second))),
            )
        })
    }

    fn callback(&self, clocks: &[HullClock; 2]) -> ([Extended; 2], Extended) {
        *self.callback.get_or_init(|| {
            let elapsed = clocks.each_ref().map(|clock| clock.elapsed(self.now));
            let progress = std::array::from_fn(|i| clocks[i].progress_at(elapsed[i]));
            // The hull listener comparison keeps both angular terms on
            // the x87 stack (0x10017ee3–0x10017f1f).
            let angular = wide_add(
                clocks[0].angular_at(elapsed[0]),
                clocks[1].angular_at(elapsed[1]),
            );
            (progress, angular)
        })
    }
}

fn first_hull_synapse(a: &Body, b: &Body, broadphase: Option<&Broadphase>) -> usize {
    // init_mindist (0x100164bb–0x100164d5) puts the sole ball first,
    // regardless of which overlap watcher created the pair. A pair of
    // polygons retains the watcher's order.
    match (&a.shape, &b.shape) {
        (Shape::Sphere(_), Shape::Sphere(_)) => usize::from(b.entity_address > a.entity_address),
        (Shape::Sphere(_), _) => 0,
        (_, Shape::Sphere(_)) => 1,
        _ => usize::from(broadphase.and_then(|phase| phase.pair_owner(a.id, b.id)) == Some(b.id)),
    }
}

fn hull_callback_sides(a: &Body, b: &Body, bulk_psi: bool) -> [usize; 2] {
    // commit_all_hull_managers (0x1001eb10) dispatches due listeners
    // in the order published by the PSI integrator.
    if bulk_psi && b.movement.hull_psi_order < a.movement.hull_psi_order {
        [1, 0]
    } else {
        [0, 1]
    }
}

// Retail 0x10018480 partitions a hull distance between the two moving
// managers. A fixed/sleeping partner receives zero; it has no advancing hull.
fn shares(distance: f32, a: &Body, b: &Body) -> [f64; 2] {
    if a.fixed || a.sleeping {
        return [0., f64::from(distance)];
    }
    if b.fixed || b.sleeping {
        return [f64::from(distance), 0.];
    }
    let speeds = [a, b].map(|body| {
        let s = body.collision_speeds();
        wide_add(
            wide_add(load(f64::from(s.2)), load(f64::from(s.0))),
            load(f64::from(1e-10_f32)),
        )
    });
    let first = store_single(wide_add(
        speeds[0],
        mul(speeds[1], load(f64::from(0.1_f32))),
    ));
    let second = wide_add(speeds[1], mul(speeds[0], load(f64::from(0.1_f32))));
    let factor = load(f64::from(distance)) / wide_add(load(f64::from(first)), second);
    let second_distance = store_single(mul(factor, second));
    let first_distance = store_single(mul(
        load(f64::from(store_single(factor))),
        load(f64::from(first)),
    ));
    [first_distance, second_distance].map(f64::from)
}
impl<T: Clone> Lifecycle<T> {
    pub fn rebase_clock(&mut self, old_time: f64) {
        for clock in &mut self.clocks {
            clock.rebase_clock(old_time);
        }
        self.entries.for_each_mut(|entry| {
            entry.invalid_at = entry.invalid_at.map(|t| (t - old_time).min(0.));
        });
    }

    pub fn reviving() -> Self {
        Self {
            reviving: true,
            ..Self::default()
        }
    }

    pub fn synchronize(&mut self, clocks: [HullClock; 2]) {
        for side in 0..2 {
            let prev_len = self.clocks[side].resets().len();
            let cur_resets = clocks[side].resets();
            if prev_len > cur_resets.len() {
                // Defensive guard: if a hull clock was replaced or its sides
                // swapped relative to this lifecycle, invalidate cached hull
                // keys instead of panicking on an out-of-bounds slice.
                self.earliest_hull = None;
                self.listeners = None;
                self.parent = None;
                self.entries.for_each_mut(|e| {
                    e.hull = None;
                    e.halfspace = None;
                });
                continue;
            }
            for &(delta, center_delta) in &cur_resets[prev_len..] {
                self.earliest_hull = None;
                self.listeners = None;
                self.entries.for_each_mut(|e| {
                    if let Some(keys) = &mut e.hull {
                        keys[side] += delta;
                        if let Some(h) = &mut e.halfspace {
                            h.angular = store_double(
                                load(h.angular)
                                    + wide_sub(
                                        load(f64::from(delta)),
                                        load(f64::from(center_delta)),
                                    ),
                            );
                        }
                    }
                });
                if let Some(keys) = &mut self.parent {
                    keys[side] += delta;
                }
            }
        }
        self.clocks = clocks;
        self.external = true;
    }
    pub fn is_exact(&self, feature: u32) -> bool {
        self.entries
            .get(&feature)
            .is_some_and(|e| e.hull.is_none() && e.invalid_at.is_none())
    }
    fn watcher_keys(&self, now: f64, distances: [f64; 2]) -> [f32; 2] {
        std::array::from_fn(|i| self.clocks[i].watcher_key(now, distances[i]))
    }
    fn remember(&mut self, feature: u32, distance: f64, normal: Option<V>) {
        self.entries.get_mut(&feature).unwrap().halfspace = normal.map(|normal| Halfspace {
            normal,
            projection: 0.,
            angular: 0.,
            length: distance as f32,
        });
    }
    fn admit(
        &mut self,
        feature: u32,
        distance: f64,
        limit: f64,
        a: &Body,
        b: &Body,
        origin: &HalfspaceOrigin<'_>,
    ) {
        let distance = f64::from(distance as f32);
        let hull = (distance > limit).then(|| {
            let distance = (distance - f64::from(0.01_f32)) as f32;
            let distances = if origin.first_synapse == 0 {
                shares(distance, a, b)
            } else {
                let [on_b, on_a] = shares(distance, b, a);
                [on_a, on_b]
            };
            let (progress, angular) = origin.insertion(&self.clocks);
            let keys =
                std::array::from_fn(|i| store_single(wide_add(progress[i], load(distances[i]))));
            (keys, angular)
        });
        self.serial += 1;
        let entry = self.entries.get_mut(&feature).unwrap();
        entry.order = self.serial;
        // update_exact_mindist_events only requests hull admission after the
        // gap test (0x1001794b). Exact rows need no hull projection.
        entry.hull = hull.map(|(keys, angular)| {
            if let Some(halfspace) = &mut entry.halfspace {
                halfspace.projection = store_single(origin.projection(halfspace.normal, false));
                halfspace.angular = angular;
            }
            keys
        });
        entry.invalid_at = None;
        if let Some(keys) = entry.hull {
            self.queue_listener(feature, keys);
        }
    }
    fn queue_listener(&mut self, feature: u32, keys: [f32; 2]) {
        if let Some(listeners) = &mut self.listeners {
            if keys.iter().any(|k| !k.is_nan()) {
                let listeners = Arc::make_mut(listeners);
                for (side, key) in keys.into_iter().enumerate() {
                    if !key.is_nan() {
                        listeners[side].push(HullListener {
                            feature,
                            key,
                            order: self.serial,
                        });
                    }
                }
            }
        }
    }
    fn defer(
        &mut self,
        feature: u32,
        side: usize,
        speeds: [CollisionSpeeds; 2],
        psi: f64,
        origin: &HalfspaceOrigin<'_>,
    ) -> bool {
        let entry = &self.entries[&feature];
        let Some(h) = &entry.halfspace else {
            return false;
        };
        let (progress, angular) = origin.callback(&self.clocks);
        let current = origin.projection(h.normal, true);
        let intrusion = entry.hull.unwrap()[side] - self.clocks[side].next;
        let estimated = ((load(f64::from(h.length)) - wide_sub(angular, load(h.angular)))
            - wide_sub(load(f64::from(h.projection)), current))
            + load(f64::from(intrusion));
        // 0x10017e8b–0x10017eb7 retains the individual speeds for
        // summation, while storing f64 copies for the later distribution.
        let speeds = speeds.map(|s| {
            wide_add(
                wide_add(load(f64::from(s.2)), load(f64::from(s.0))),
                load(1e-19),
            )
        });
        let speed = wide_add(speeds[0], speeds[1]);
        if !(estimated > mul(mul(load(psi), speed), load(6.))) {
            return false;
        }
        // The halfspace path distributes by uncorrected speeds (0x10017f60),
        // unlike the ordinary exact-to-hull conversion's corrected shares.
        let estimated = load(store_double(estimated));
        let factor = load(store_double(estimated / speed));
        let keys = std::array::from_fn(|i| {
            store_single(wide_add(
                progress[i],
                mul(factor, load(store_double(speeds[i]))),
            ))
        });
        let entry = self.entries.get_mut(&feature).unwrap();
        let h = entry.halfspace.as_mut().unwrap();
        h.length = store_single(wide_sub(estimated, load(f64::from(intrusion))));
        h.projection = store_single(current);
        h.angular = store_double(angular);
        self.serial += 1;
        entry.order = self.serial;
        entry.hull = Some(keys);
        self.queue_listener(feature, keys);
        true
    }
    fn reset_if_needed(&mut self, side: usize, now: f64) {
        let clock = &mut self.clocks[side];
        if now <= f64::from(clock.reset) {
            return;
        }
        self.listeners = None;
        let delta = -clock.progress;
        let center_delta = -clock.center_progress;
        self.entries.for_each_mut(|entry| {
            if let Some(keys) = &mut entry.hull {
                keys[side] += delta;
                if let Some(h) = &mut entry.halfspace {
                    h.angular = store_double(
                        load(h.angular)
                            + wide_sub(load(f64::from(delta)), load(f64::from(center_delta))),
                    );
                }
            }
        });
        if let Some(keys) = &mut self.parent {
            keys[side] += delta;
        }
        clock.next += delta;
        clock.progress = 0.;
        clock.center_progress = 0.;
        clock.reset = (now + 10.) as i32;
    }
}

// The overlap delegator attaches the single ledge pair directly when both
// surfaces are terminal. It still moves that query between the exact list
// and the hull managers as distance and relative motion change.
impl Lifecycle<()> {
    pub fn promote_invalid_terminal(&mut self, closest: Closest) {
        self.entries.insert(
            0,
            Entry {
                geometry: (),
                hull: None,
                order: 0,
                halfspace: None,
                held_for_revival: false,
                invalid_at: None,
            },
        );
        self.remember(0, closest.distance, closest.plane);
    }
    pub fn compound_is_current(&self, ctx: QueryContext<'_>, a: &Body, b: &Body) -> bool {
        let Some(keys) = self.parent else {
            return false;
        };
        let Some(clocks) = ctx.broadphase.clocks(a.id, b.id) else {
            return true;
        };
        (0..2).all(|i| self.clocks[i].same_bits(&clocks[i]) && !(keys[i] < clocks[i].next))
    }

    pub fn compound_scan_range(
        &mut self,
        ctx: QueryContext<'_>,
        a: &Body,
        b: &Body,
    ) -> Option<f64> {
        self.synchronize(ctx.broadphase.clocks(a.id, b.id)?);
        if let Some(keys) = self.parent {
            let mut due = false;
            for (i, body) in [a, b].into_iter().enumerate() {
                if keys[i] < self.clocks[i].next {
                    ctx.broadphase.note_hull_event(body.id);
                    due = true;
                }
            }
            if !due {
                return None;
            }
        }
        let range = range(a, b, ctx.psi, a.collision_speeds(), b.collision_speeds());
        self.parent = Some(self.watcher_keys(ctx.time_seconds, range));
        Some(range[0] + range[1])
    }

    pub fn update_terminal(
        &mut self,
        ctx: QueryContext<'_>,
        a: &Body,
        b: &Body,
        allow_hull_conversion: bool,
        query: impl FnMut() -> Option<Closest>,
    ) -> Option<Closest> {
        self.update_terminal_for_pair(
            ctx.broadphase,
            ctx.time_seconds,
            ctx.psi,
            a,
            b,
            allow_hull_conversion,
            query,
        )
    }

    pub fn update_terminal_for_pair(
        &mut self,
        broadphase: &Broadphase,
        now: f64,
        psi: f64,
        a: &Body,
        b: &Body,
        allow_hull_conversion: bool,
        mut query: impl FnMut() -> Option<Closest>,
    ) -> Option<Closest> {
        if let Some(clocks) = broadphase.clocks(a.id, b.id) {
            self.synchronize(clocks);
        }
        if let Some(keys) = self.entries.get(&0).and_then(|entry| entry.hull)
            && (0..2).all(|side| keys[side] >= self.clocks[side].next)
        {
            return None;
        }
        let (sa, sb) = (a.collision_speeds(), b.collision_speeds());
        let threshold = exact_threshold(psi, sa, sb);
        let first = first_hull_synapse(a, b, Some(broadphase));
        let origin = HalfspaceOrigin::new([&a.position, &b.position], now, first);
        if self
            .entries
            .get(&0)
            .is_some_and(|entry| entry.hull.is_some())
        {
            let bodies = [a, b];
            let sides = hull_callback_sides(a, b, allow_hull_conversion);
            let due = sides.into_iter().any(|side| {
                let body = bodies[side];
                if self.entries[&0].hull.unwrap()[side] >= self.clocks[side].next {
                    return false;
                }
                broadphase.note_hull_event(body.id);
                !self.defer(0, side, [sa, sb], psi, &origin)
            });
            if !due {
                return None;
            }
        }
        let retain_exact = !allow_hull_conversion && self.is_exact(0);
        let closest = query()?;
        self.entries.ensure_entry(0, || Entry {
            geometry: (),
            hull: None,
            order: 0,
            halfspace: None,
            held_for_revival: false,
            invalid_at: None,
        });
        self.remember(0, closest.distance, closest.plane);
        // update_exact_mindist_events returns without changing list
        // membership when the gap exceeds the hull threshold and the
        // caller disallows conversion (0x1001794d).
        if retain_exact && f64::from(closest.distance as f32) > threshold {
            return None;
        }
        self.admit(0, closest.distance, threshold, a, b, &origin);
        self.is_exact(0).then_some(closest)
    }
}

type CollisionSpeeds = (f32, f32, f32, [f32; 3]);

pub(super) fn exact_threshold(psi: f64, sa: CollisionSpeeds, sb: CollisionSpeeds) -> f64 {
    let speed = store_double(
        wide_add(load(f64::from(sb.0)), load(f64::from(sa.0)))
            + wide_add(load(f64::from(sa.2)), load(f64::from(sb.2))),
    );
    store_double(
        load(f64::from(0.01_f32)) + mul(mul(load(psi), load(speed)), load(f64::from(2.1_f32))),
    )
}

impl Lifecycle<Triangle> {
    pub fn exact_triangles(&self) -> impl Iterator<Item = Triangle> + '_ {
        self.entries.values().filter_map(|entry| {
            (entry.hull.is_none() && entry.invalid_at.is_none()).then_some(entry.geometry)
        })
    }

    pub fn update(
        &mut self,
        ctx: QueryContext<'_>,
        poly_features: &mut polyhedron::PolyFeatureMap,
        poly_serial: &mut u64,
        a: &Body,
        hull: &CollisionMesh,
        b: &Body,
        surface: &CollisionMesh,
        only: Option<u64>,
        rescues: &mut Vec<(u32, [f32; 3])>,
    ) -> Vec<(Triangle, Closest, u64)> {
        if let Some(clocks) = ctx.broadphase.clocks(a.id, b.id) {
            self.synchronize(clocks);
        }
        let reciprocal_hull = matches!(a.shape, super::Shape::Compound(_)).then_some(hull);
        self.update_with(
            ctx.time_seconds,
            ctx.psi,
            (ctx.next_psi_nominal - ctx.time_seconds).max(0.),
            ctx.time_seconds == ctx.last_psi_seconds,
            a,
            b,
            surface,
            only,
            reciprocal_hull,
            Some(ctx.broadphase),
            |triangle, origin| {
                if origin.is_new() {
                    polyhedron::forget(poly_features, a, hull, b, surface, triangle.feature);
                }
                match polyhedron::query_surface(
                    ctx,
                    poly_features,
                    poly_serial,
                    a,
                    hull,
                    b,
                    surface,
                    triangle,
                    true,
                    origin == QueryOrigin::Invalid,
                ) {
                    Err(super::poly_query::QueryFailure::Intrusion(_))
                        if !a.fixed && !a.sleeping && b.fixed =>
                    {
                        // get_all_near_mindists temporarily sets the waking
                        // core to GET_MINDIST. inter_penetration applies
                        // velocity only to simulated cores (0x1002fc26).
                        if origin != QueryOrigin::Revival {
                            let delta = super::mindist_rescue::against_terminal_triangle(
                                a.motion.core_position,
                                b.object_pose(ctx.time_seconds),
                                triangle.vertices,
                                ctx.gravity,
                                ctx.psi,
                            );
                            rescues.push((a.id, delta));
                        }
                        QueryUpdate::Intrusion
                    }
                    Err(_) => QueryUpdate::Unavailable,
                    Ok(query) => {
                        // mindist_hull_limit_exceeded_event projects onto the
                        // contact plane already stored in mindist+0x68
                        // (0x10017ebf–0x10017ee1).
                        let normal = query.plane.or_else(|| {
                            let delta = sub(query.points[0], query.points[1]);
                            (length(delta) > 0.)
                                .then(|| unit(delta).map(|axis| f64::from(axis as f32)))
                        });
                        QueryUpdate::Closest(query.distance, normal, query)
                    }
                }
            },
        )
    }
    fn next_listener(&mut self, side: usize) -> Option<(f32, u64, u32, Triangle)> {
        let limit = self.clocks[side].next;
        if self.listeners.is_none() && self.entries.len() < 8 {
            let mut best: Option<(f32, u64, u32, Triangle)> = None;
            self.entries.for_each(|f, e| {
                if let Some(keys) = e.hull
                    && keys[side] < limit
                {
                    let candidate = (keys[side], e.order, f, e.geometry);
                    let better = best.is_none_or(|cur| {
                        candidate
                            .0
                            .total_cmp(&cur.0)
                            .then(cur.1.cmp(&candidate.1))
                            .then(candidate.2.cmp(&cur.2))
                            .is_lt()
                    });
                    if better {
                        best = Some(candidate);
                    }
                }
            });
            return best;
        }
        let queues = self.listeners.get_or_insert_with(|| {
            Arc::new(std::array::from_fn(|side| {
                let mut heap = BinaryHeap::with_capacity(self.entries.len());
                self.entries.for_each(|feature, e| {
                    if let Some(keys) = e.hull {
                        let key = keys[side];
                        if !key.is_nan() {
                            heap.push(HullListener {
                                feature,
                                key,
                                order: e.order,
                            });
                        }
                    }
                });
                heap
            }))
        });
        // Changing a child increments its serial. Old listeners can be
        // discarded when they reach the head, even after a parent rescan.
        while let Some(&listener) = queues[side].peek() {
            if !(listener.key < limit) {
                break;
            }
            if let Some(e) = self.entries.get(&listener.feature)
                && e.order == listener.order
                && e.hull.is_some()
            {
                return Some((listener.key, e.order, listener.feature, e.geometry));
            }
            Arc::make_mut(queues)[side].pop();
        }
        None
    }
    #[inline]
    pub fn update_unit_into(
        &mut self,
        now: f64,
        psi: f64,
        horizon: f64,
        bulk_psi: bool,
        a: &Body,
        b: &Body,
        surface: &CollisionMesh,
        only: Option<u64>,
        reciprocal_hull: Option<&CollisionMesh>,
        broadphase: Option<&Broadphase>,
        out: &mut Vec<(Triangle, u64)>,
        mut query: impl FnMut(&Triangle, QueryOrigin) -> QueryUpdate<()>,
    ) {
        out.clear();
        // No exact children and neither hull manager can dispatch a listener.
        if only.is_none()
            && self
                .earliest_hull
                .is_some_and(|keys| (0..2).all(|side| self.clocks[side].next <= keys[side]))
        {
            return;
        }
        let mut active = std::mem::take(&mut self.exact_active);
        active.clear();
        if self
            .listeners
            .as_ref()
            .is_some_and(|queues| queues.iter().any(|q| q.len() > 2 * self.entries.len() + 32))
        {
            self.listeners = None;
        }
        self.earliest_hull = None;
        let sa = a.collision_speeds();
        let sb = b.collision_speeds();
        let threshold = exact_threshold(psi, sa, sb);
        let initial = !self.started;
        self.started = true;
        if only.is_none() && !self.external {
            for (clock, s) in self.clocks.iter_mut().zip([sa, sb]) {
                clock.advance(now, horizon, f64::from(s.0) + f64::from(s.2), s.0);
            }
        }
        let first = first_hull_synapse(a, b, broadphase);
        let mut halfspace_origin = HalfspaceOrigin::new([&a.position, &b.position], now, first);
        let mut pending = std::mem::take(&mut self.exact_refresh);
        if let Some(feature) = only {
            if let Ok(feature) = u32::try_from(feature) {
                pending.extend(
                    self.entries
                        .get(&feature)
                        .and_then(ExactRefresh::from_entry),
                );
            }
        } else {
            pending.extend(self.entries.values().filter_map(ExactRefresh::from_entry));
            pending.sort_unstable_by_key(|row| {
                (
                    std::cmp::Reverse((row.invalid_at.is_some(), row.order)),
                    row.triangle.feature,
                )
            });
        }
        active.reserve(pending.len());
        for ExactRefresh {
            triangle,
            invalid_at,
            ..
        } in pending.drain(..)
        {
            let feature = triangle.feature;
            if invalid_at.is_some() && (!bulk_psi || invalid_at == Some(now)) {
                continue;
            }
            let origin = if invalid_at.is_some() {
                QueryOrigin::Invalid
            } else {
                QueryOrigin::Retained
            };
            match query(&triangle, origin) {
                QueryUpdate::Closest(distance, normal, ()) => {
                    self.remember(feature, distance, normal);
                    let entry = self.entries.get_mut(&feature).unwrap();
                    if bulk_psi && only.is_none() {
                        entry.held_for_revival = false;
                    }
                    let outside_hull = f64::from(distance as f32) > threshold;
                    if invalid_at.is_some() || (bulk_psi && only.is_none() && outside_hull) {
                        self.admit(feature, distance, threshold, a, b, &halfspace_origin);
                    } else if outside_hull && !entry.held_for_revival {
                        continue;
                    }
                    if self.is_exact(feature) {
                        active.push((feature, distance));
                    }
                }
                QueryUpdate::Intrusion => {
                    self.mark_invalid(triangle, now);
                }
                QueryUpdate::Unavailable => {}
            }
        }
        self.exact_refresh = pending;
        if only.is_none() {
            let sides = hull_callback_sides(a, b, bulk_psi);
            for side in sides {
                let mut checked_hull = false;
                for _ in 0..102 {
                    let candidate = self.next_listener(side);
                    let parent = self
                        .parent
                        .is_none_or(|key| key[side] < self.clocks[side].next);
                    if parent
                        && candidate.is_none_or(|c| self.parent.is_none_or(|key| key[side] <= c.0))
                    {
                        checked_hull |= self.parent.is_some();
                        let quiet = std::mem::take(&mut self.reviving);
                        let hold_for_revival = quiet && !bulk_psi;
                        let range = if quiet || (initial && self.parent.is_none() && !self.external)
                        {
                            range(
                                a,
                                b,
                                psi,
                                (0., 0., 0., [1., 0., 0.]),
                                (0., 0., 0., [1., 0., 0.]),
                            )
                        } else {
                            range(a, b, psi, sa, sb)
                        };
                        let (position, matrix) = b.pose_at(now);
                        let center = inverse(matrix, sub(a.position, position));
                        let scan = range[0] + range[1];
                        let hull_admitted = reciprocal_hull.is_none_or(|hull| {
                            let (origin, matrix) = a.pose_at(now);
                            let center = inverse(matrix, sub(b.position, origin));
                            hull.compact_bounds_intersect(center, b.radius() + scan)
                        });
                        super::with_triangle_scratch(|triangles| {
                            if hull_admitted {
                                surface.query_terminal_sphere_into(
                                    center,
                                    a.radius() + scan,
                                    triangles,
                                );
                            }
                            if triangles.len() >= 12 && self.entries.len() >= 12 {
                                with_feature_scratch(|present| {
                                    for t in triangles.iter() {
                                        present.insert(t.feature);
                                    }
                                    self.entries.retain(|f, _| present.contains(f));
                                });
                            } else {
                                self.entries
                                    .retain(|f, _| triangles.iter().any(|t| t.feature == *f));
                            }
                            active.retain(|(feature, _)| self.entries.contains_key(feature));
                            for &triangle in triangles.iter().rev() {
                                if self.entries.contains_key(&triangle.feature) {
                                    continue;
                                }
                                let origin = if quiet {
                                    QueryOrigin::Revival
                                } else {
                                    QueryOrigin::New
                                };
                                let (distance, normal) = match query(&triangle, origin) {
                                    QueryUpdate::Closest(distance, normal, ()) => {
                                        (distance, normal)
                                    }
                                    QueryUpdate::Intrusion => {
                                        self.mark_invalid(triangle, now);
                                        continue;
                                    }
                                    QueryUpdate::Unavailable => continue,
                                };
                                self.entries.insert(
                                    triangle.feature,
                                    Entry {
                                        geometry: triangle,
                                        hull: None,
                                        order: 0,
                                        halfspace: None,
                                        held_for_revival: hold_for_revival,
                                        invalid_at: None,
                                    },
                                );
                                self.remember(triangle.feature, distance, normal);
                                if initial || hold_for_revival {
                                    self.serial += 1;
                                    self.entries.get_mut(&triangle.feature).unwrap().order =
                                        self.serial;
                                } else {
                                    self.admit(
                                        triangle.feature,
                                        distance,
                                        threshold,
                                        a,
                                        b,
                                        &halfspace_origin,
                                    );
                                }
                                if self.is_exact(triangle.feature) {
                                    active.push((triangle.feature, distance));
                                }
                            }
                        });
                        if initial && !hold_for_revival {
                            active.sort_unstable_by_key(|(feature, _)| {
                                (std::cmp::Reverse(self.entries[feature].order), *feature)
                            });
                            active.retain(|&(feature, distance)| {
                                if distance > threshold {
                                    self.admit(
                                        feature,
                                        distance,
                                        threshold,
                                        a,
                                        b,
                                        &halfspace_origin,
                                    );
                                    false
                                } else {
                                    true
                                }
                            });
                        }
                        self.parent = Some(self.watcher_keys(now, range));
                        continue;
                    }
                    let Some((_, _, feature, triangle)) = candidate else {
                        break;
                    };
                    checked_hull = true;
                    if self.defer(feature, side, [sa, sb], psi, &halfspace_origin) {
                        continue;
                    }
                    match query(&triangle, QueryOrigin::Retained) {
                        QueryUpdate::Closest(distance, normal, ()) => {
                            self.remember(feature, distance, normal);
                            self.admit(feature, distance, threshold, a, b, &halfspace_origin);
                            if self.is_exact(feature) {
                                active.push((feature, distance));
                            }
                        }
                        QueryUpdate::Intrusion => {
                            self.mark_invalid(triangle, now);
                        }
                        QueryUpdate::Unavailable => {
                            self.entries.remove(&feature);
                        }
                    }
                }
                if checked_hull {
                    if let Some(broadphase) = broadphase {
                        broadphase.note_hull_event([a, b][side].id);
                    } else if !self.external {
                        self.reset_if_needed(side, now);
                        halfspace_origin.insertion.take();
                        halfspace_origin.callback.take();
                    }
                }
            }
        }
        if self.external && only.is_none() && active.is_empty() {
            self.earliest_hull = self.parent.and_then(|parent| {
                self.entries.values().try_fold(parent, |keys, entry| {
                    entry
                        .hull
                        .map(|hull| [keys[0].min(hull[0]), keys[1].min(hull[1])])
                })
            });
        }
        if active.len() > 1 {
            active.sort_unstable_by_key(|(feature, _)| *feature);
        }
        out.extend(active.drain(..).map(|(f, _)| {
            let e = &self.entries[&f];
            (e.geometry, e.order)
        }));
        self.exact_active = active;
    }

    pub fn update_with<T>(
        &mut self,
        now: f64,
        psi: f64,
        horizon: f64,
        bulk_psi: bool,
        a: &Body,
        b: &Body,
        surface: &CollisionMesh,
        only: Option<u64>,
        reciprocal_hull: Option<&CollisionMesh>,
        broadphase: Option<&Broadphase>,
        mut query: impl FnMut(&Triangle, QueryOrigin) -> QueryUpdate<T>,
    ) -> Vec<(Triangle, T, u64)> {
        // No exact children and neither hull manager can dispatch a listener.
        if only.is_none()
            && self
                .earliest_hull
                .is_some_and(|keys| (0..2).all(|side| self.clocks[side].next <= keys[side]))
        {
            return Vec::new();
        }
        if self
            .listeners
            .as_ref()
            .is_some_and(|queues| queues.iter().any(|q| q.len() > 2 * self.entries.len() + 32))
        {
            self.listeners = None;
        }
        self.earliest_hull = None;
        let sa = a.collision_speeds();
        let sb = b.collision_speeds();
        let threshold = exact_threshold(psi, sa, sb);
        let initial = !self.started;
        self.started = true;
        if only.is_none() && !self.external {
            for (clock, s) in self.clocks.iter_mut().zip([sa, sb]) {
                clock.advance(now, horizon, f64::from(s.0) + f64::from(s.2), s.0);
            }
        }
        let first = first_hull_synapse(a, b, broadphase);
        let mut halfspace_origin = HalfspaceOrigin::new([&a.position, &b.position], now, first);
        let mut pending = std::mem::take(&mut self.exact_refresh);
        if let Some(feature) = only {
            // simulate_time_event rechecks its own mindist at 0x100181c4.
            if let Ok(feature) = u32::try_from(feature) {
                pending.extend(
                    self.entries
                        .get(&feature)
                        .and_then(ExactRefresh::from_entry),
                );
            }
        } else {
            pending.extend(self.entries.values().filter_map(ExactRefresh::from_entry));
            // The native exact and invalid lists prepend new members.
            pending.sort_unstable_by_key(|row| {
                (
                    std::cmp::Reverse((row.invalid_at.is_some(), row.order)),
                    row.triangle.feature,
                )
            });
        }
        let mut active = Vec::with_capacity(pending.len());
        for ExactRefresh {
            triangle,
            invalid_at,
            ..
        } in pending.drain(..)
        {
            let feature = triangle.feature;
            // Invalid synapses recheck during the unit's next PSI
            // (0x1001242d, 0x100099a0). Each mindist stamps its recalc
            // time before entering the minimizer (0x1001998f).
            if invalid_at.is_some() && (!bulk_psi || invalid_at == Some(now)) {
                continue;
            }
            let origin = if invalid_at.is_some() {
                QueryOrigin::Invalid
            } else {
                QueryOrigin::Retained
            };
            match query(&triangle, origin) {
                QueryUpdate::Closest(distance, normal, value) => {
                    self.remember(feature, distance, normal);
                    let entry = self.entries.get_mut(&feature).unwrap();
                    if bulk_psi && only.is_none() {
                        entry.held_for_revival = false;
                    }
                    let outside_hull = f64::from(distance as f32) > threshold;
                    if invalid_at.is_some() || (bulk_psi && only.is_none() && outside_hull) {
                        self.admit(feature, distance, threshold, a, b, &halfspace_origin);
                    } else if outside_hull && !entry.held_for_revival {
                        // Sector and post-impact updates drop the scheduled
                        // event but keep the exact synapse (0x1001794d).
                        continue;
                    }
                    if self.is_exact(feature) {
                        active.push((feature, distance, value));
                    }
                }
                QueryUpdate::Intrusion => {
                    self.mark_invalid(triangle, now);
                }
                QueryUpdate::Unavailable => {}
            }
        }
        self.exact_refresh = pending;
        if only.is_none() {
            // Each object owns a queue and a prediction limit. Combining both
            // gradients with just one side's distance can repeatedly fire a
            // recursive parent without advancing environment time.
            let sides = hull_callback_sides(a, b, bulk_psi);
            for side in sides {
                let mut checked_hull = false;
                for _ in 0..102 {
                    let candidate = self.next_listener(side);
                    let parent = self
                        .parent
                        .is_none_or(|key| key[side] < self.clocks[side].next);
                    if parent
                        && candidate.is_none_or(|c| self.parent.is_none_or(|key| key[side] <= c.0))
                    {
                        checked_hull |= self.parent.is_some();
                        // The overlap watcher created during revival scans
                        // before the waking core publishes its first speeds.
                        let quiet = std::mem::take(&mut self.reviving);
                        // Queued revivals at a PSI run before the bulk event
                        // update of that same PSI (0x10013cec, 0x10013def).
                        let hold_for_revival = quiet && !bulk_psi;
                        let range = if quiet || (initial && self.parent.is_none() && !self.external)
                        {
                            range(
                                a,
                                b,
                                psi,
                                (0., 0., 0., [1., 0., 0.]),
                                (0., 0., 0., [1., 0., 0.]),
                            )
                        } else {
                            range(a, b, psi, sa, sb)
                        };
                        let (position, matrix) = b.pose_at(now);
                        let center = inverse(matrix, sub(a.position, position));
                        let scan = range[0] + range[1];
                        // The overlap delegator scans both surfaces. A parent
                        // sphere overlap cannot admit every convex child.
                        let hull_admitted = reciprocal_hull.is_none_or(|hull| {
                            let (origin, matrix) = a.pose_at(now);
                            let center = inverse(matrix, sub(b.position, origin));
                            hull.compact_bounds_intersect(center, b.radius() + scan)
                        });
                        super::with_triangle_scratch(|triangles| {
                            if hull_admitted {
                                surface.query_terminal_sphere_into(
                                    center,
                                    a.radius() + scan,
                                    triangles,
                                );
                            }
                            // create_exact_mindists (0x10016c44) deletes old children
                            // absent from the new query before attaching new ones.
                            if triangles.len() >= 12 && self.entries.len() >= 12 {
                                with_feature_scratch(|present| {
                                    for t in triangles.iter() {
                                        present.insert(t.feature);
                                    }
                                    self.entries.retain(|f, _| present.contains(f));
                                });
                            } else {
                                self.entries
                                    .retain(|f, _| triangles.iter().any(|t| t.feature == *f));
                            }
                            active.retain(|(feature, _, _)| self.entries.contains_key(feature));
                            // The compact tree visits its leaves in rank order.
                            for &triangle in triangles.iter().rev() {
                                if self.entries.contains_key(&triangle.feature) {
                                    continue;
                                }
                                let origin = if quiet {
                                    QueryOrigin::Revival
                                } else {
                                    QueryOrigin::New
                                };
                                let (distance, normal, value) = match query(&triangle, origin) {
                                    QueryUpdate::Closest(distance, normal, value) => {
                                        (distance, normal, value)
                                    }
                                    QueryUpdate::Intrusion => {
                                        self.mark_invalid(triangle, now);
                                        continue;
                                    }
                                    QueryUpdate::Unavailable => continue,
                                };
                                self.entries.insert(
                                    triangle.feature,
                                    Entry {
                                        geometry: triangle,
                                        hull: None,
                                        order: 0,
                                        halfspace: None,
                                        held_for_revival: hold_for_revival,
                                        invalid_at: None,
                                    },
                                );
                                self.remember(triangle.feature, distance, normal);
                                if initial || hold_for_revival {
                                    self.serial += 1;
                                    self.entries.get_mut(&triangle.feature).unwrap().order =
                                        self.serial;
                                } else {
                                    self.admit(
                                        triangle.feature,
                                        distance,
                                        threshold,
                                        a,
                                        b,
                                        &halfspace_origin,
                                    );
                                }
                                if self.is_exact(triangle.feature) {
                                    active.push((triangle.feature, distance, value));
                                }
                            }
                        });
                        // insert_and_recalc_exact_mindist with a core in
                        // IVP_MT_GET_MINDIST passes false for hull conversion
                        // (0x1001706a–0x10017082). Keep the freshly revived
                        // children exact until the bulk PSI refresh (0x1001777f).
                        // Impact and sector callbacks preserve that admission
                        // (0x1000965a and 0x1001821a).
                        if initial && !hold_for_revival {
                            active.sort_unstable_by_key(|(feature, _, _)| {
                                (std::cmp::Reverse(self.entries[feature].order), *feature)
                            });
                            active.retain(|&(feature, distance, _)| {
                                if distance > threshold {
                                    self.admit(
                                        feature,
                                        distance,
                                        threshold,
                                        a,
                                        b,
                                        &halfspace_origin,
                                    );
                                    false
                                } else {
                                    true
                                }
                            });
                        }
                        self.parent = Some(self.watcher_keys(now, range));
                        continue;
                    }
                    let Some((_, _, feature, triangle)) = candidate else {
                        break;
                    };
                    checked_hull = true;
                    if self.defer(feature, side, [sa, sb], psi, &halfspace_origin) {
                        continue;
                    }
                    match query(&triangle, QueryOrigin::Retained) {
                        QueryUpdate::Closest(distance, normal, value) => {
                            self.remember(feature, distance, normal);
                            self.admit(feature, distance, threshold, a, b, &halfspace_origin);
                            if self.is_exact(feature) {
                                active.push((feature, distance, value));
                            }
                        }
                        QueryUpdate::Intrusion => {
                            self.mark_invalid(triangle, now);
                        }
                        QueryUpdate::Unavailable => {
                            self.entries.remove(&feature);
                        }
                    }
                }
                if checked_hull {
                    if let Some(broadphase) = broadphase {
                        broadphase.note_hull_event([a, b][side].id);
                    } else if !self.external {
                        self.reset_if_needed(side, now);
                        halfspace_origin.insertion.take();
                        halfspace_origin.callback.take();
                    }
                }
            }
        }
        if self.external && only.is_none() && active.is_empty() {
            self.earliest_hull = self.parent.and_then(|parent| {
                self.entries.values().try_fold(parent, |keys, entry| {
                    entry
                        .hull
                        .map(|hull| [keys[0].min(hull[0]), keys[1].min(hull[1])])
                })
            });
        }
        active.sort_unstable_by_key(|(feature, _, _)| *feature);
        active
            .into_iter()
            .map(|(f, _, value)| {
                let e = &self.entries[&f];
                (e.geometry, value, e.order)
            })
            .collect()
    }

    fn mark_invalid(&mut self, triangle: Triangle, time: f64) {
        if let Some(entry) = self.entries.get_mut(&triangle.feature)
            && entry.invalid_at.is_some()
        {
            entry.invalid_at = Some(time);
            return;
        }
        // insert_invalid_mindist prepends the new invalid synapse
        // (ivp_mindist.cxx, 0x10016ef0).
        self.serial += 1;
        self.entries.insert(
            triangle.feature,
            Entry {
                geometry: triangle,
                hull: None,
                order: self.serial,
                halfspace: None,
                held_for_revival: false,
                invalid_at: Some(time),
            },
        );
    }
}
pub(super) fn range(
    a: &Body,
    b: &Body,
    psi: f64,
    sa: (f32, f32, f32, [f32; 3]),
    sb: (f32, f32, f32, [f32; 3]),
) -> [f64; 2] {
    let speeds = [sa, sb].map(|s| {
        wide_add(
            wide_add(load(f64::from(s.2)), load(f64::from(s.0))),
            load(1e-19),
        )
    });
    let sum = wide_add(speeds[0], speeds[1]);
    let mut distance = mul(sum, load(f64::from(0.5_f32)));
    let cap = mul(load(a.radius().min(b.radius())), load(f64::from(0.9_f32)));
    if cap < distance {
        distance = load(store_double(cap));
    }
    if distance < load(f64::from(0.8_f32)) {
        distance = load(f64::from(0.8_f32));
    }
    if distance > load(10.) {
        distance = load(10.);
    }
    distance = wide_sub(distance, mul(sum, load(psi)));
    let minimum = store_double(mul(load(store_double(sum)), load(f64::from(0.1_f32))));
    if distance < load(minimum) {
        distance = load(minimum);
    }
    let s0 = mul(load(store_double(speeds[1])), load(f64::from(0.2_f32)))
        + load(store_double(speeds[0]));
    let s1 = wide_add(
        mul(s0, load(f64::from(0.18_f32))),
        load(store_double(speeds[1])),
    );
    let factor = mul(distance, load(1.) / wide_add(s0, s1));
    [s0, s1].map(|s| store_double(mul(factor, load(store_double(s)))))
}

#[cfg(test)]
mod tests {
    use super::super::PhysicsWorld;
    use super::*;
    use crate::{
        BodyParameters,
        world::{BodyDefinition, Material, Shape, WorldConfig},
    };
    use std::sync::Arc;

    #[test]
    fn hull_callback_spills_center_delta_before_projection() {
        let offset = 2_f64.powi(-54);
        let second = [offset, 0., 0.];
        let origin = HalfspaceOrigin::new([&[1., 1., 0.], &second], 0., 0);
        let normal = [1., -1., 0.];
        assert_eq!(store_double(origin.projection(normal, false)), -offset);
        assert_eq!(store_double(origin.projection(normal, true)).to_bits(), 0);
    }

    #[test]
    fn hull_insertion_and_callback_use_their_own_elapsed_precision() {
        // At 1 + 2^-25, both elapsed values lose the low bit when 0x100183c0
        // spills them for the angular return. The distance keys and the
        // callback use the original elapsed values.
        let fraction = 2_f64.powi(-25);
        let clocks = [
            HullClock {
                time: Some(0.),
                gradient: 4.,
                center_gradient: 3.,
                progress: 1.,
                center_progress: 0.75,
                ..Default::default()
            },
            HullClock {
                time: Some(0.5),
                gradient: 2.,
                center_gradient: 1.,
                progress: 0.75,
                center_progress: 0.5,
                ..Default::default()
            },
        ];
        let origin = HalfspaceOrigin::new([&[0.; 3], &[0.; 3]], 1. + fraction, 0);
        let (keys, insertion) = origin.insertion(&clocks);
        let (callback_keys, callback) = origin.callback(&clocks);

        assert_eq!(
            keys.map(store_double),
            [5. + 4. * fraction, 1.75 + 2. * fraction]
        );
        assert_eq!(callback_keys.map(store_double), keys.map(store_double));
        assert_eq!(insertion, 2.);
        assert_eq!(store_double(callback), 2. + 2. * fraction);
    }

    #[test]
    fn compound_watcher_keys_include_elapsed_hull_travel() {
        // HS12 Wall07003 clock at label 34818 with a test range of 0.8125.
        // Offline Physics_RT 0x10037ee3–0x10037ef9 writes 0x4117d133.
        let clock = HullClock {
            time: Some(284.6462382506579),
            gradient: 10.814083_f32,
            progress: 8.618917_f32,
            ..Default::default()
        };
        assert_eq!(
            clock.watcher_key(284.6515236347914, 0.8125).to_bits(),
            0x4117_d133
        );
    }

    #[test]
    fn simultaneous_hull_callbacks_use_the_first_committed_manager() {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for id in [1, 2] {
            world
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters::default(),
                    shape: Shape::Sphere(0.5),
                    material: Material {
                        friction: 0.5,
                        elasticity: 0.,
                    },
                    fixed: false,
                    frozen: true,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
            world.wake(id).unwrap();
            world.bodies.get_mut(&id).unwrap().movement.hull_psi_order =
                (2 - id as usize, std::cmp::Reverse(0));
        }
        fn pending<T: Clone>(geometry: T) -> Lifecycle<T> {
            let mut lifecycle = Lifecycle::default();
            lifecycle.clocks[0].next = 0.1;
            lifecycle.clocks[1].next = 0.2;
            lifecycle.entries.insert(
                0,
                Entry {
                    geometry,
                    hull: Some([0.09, 0.17]),
                    order: 0,
                    halfspace: Some(Halfspace {
                        normal: [0.; 3],
                        projection: 0.,
                        angular: 0.,
                        length: 1.,
                    }),
                    held_for_revival: false,
                    invalid_at: None,
                },
            );
            lifecycle
        }

        let mut terminal = pending(());
        terminal.update_terminal(
            world.query_context(),
            world.body(1).unwrap(),
            world.body(2).unwrap(),
            true,
            || panic!("the halfspace estimate keeps this query in the hull"),
        );
        // 0x10017f75 stores the quotient as f64 before the product with
        // the f64 1e-19. That product falls just below the f32 midpoint.
        let key = f32::from_bits(0x3ef8_51eb);
        assert_eq!(terminal.entries[&0].hull, Some([key, key]));

        let surface = Arc::new(
            CollisionMesh::new(&[[0., 0., 0.], [1., 0., 0.], [0., 0., 1.]], &[[0, 1, 2]]).unwrap(),
        );
        world.bodies.get_mut(&2).unwrap().shape = Shape::TriangleMesh(surface.clone());
        let mut mesh = pending(surface.triangles()[0]);
        mesh.started = true;
        mesh.external = true;
        mesh.parent = Some([1., 1.]);
        let refreshed = mesh.update_with(
            0.,
            world.psi,
            world.psi,
            true,
            world.body(1).unwrap(),
            world.body(2).unwrap(),
            &surface,
            None,
            None,
            None,
            |_, _| -> QueryUpdate<()> { panic!("the mesh query also stays in the hull") },
        );
        assert!(refreshed.is_empty());
        assert_eq!(mesh.entries[&0].hull, Some([key, key]));
    }

    #[test]
    fn archived_hull_callback_preserves_angular_travel() {
        // HS01 stone pair at 123.75757944583893 seconds.
        let now = 123.75757944583893;
        let clocks = [
            HullClock {
                time: Some(now),
                gradient: 0.066501185297966,
                center_gradient: 0.06650052219629288,
                progress: 0.2253251075744629,
                center_progress: 0.225322887301445,
                ..Default::default()
            },
            HullClock {
                time: Some(112.15151849389076),
                ..Default::default()
            },
        ];
        let origin = HalfspaceOrigin::new([&[0.; 3], &[0.; 3]], now, 0);
        assert_eq!(
            store_double(origin.callback(&clocks).1).to_bits(),
            0x3ec2_a000_0000_0000
        );
    }

    #[test]
    fn terminal_keeps_its_exact_membership_until_conversion_is_allowed() {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for id in [1, 2] {
            world
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters::default(),
                    shape: Shape::Sphere(0.5),
                    material: Material {
                        friction: 0.5,
                        elasticity: 0.,
                    },
                    fixed: id == 2,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
        }
        let mut lifecycle = Lifecycle::default();
        let near = Closest {
            a: polyhedron::Feature::Point([0.; 3]),
            b: polyhedron::Feature::Point([0.; 3]),
            points: [[0.; 3]; 2],
            distance: 0.005,
            first: 0,
            plane: None,
        };
        let mut update = |allow, distance| {
            let result = lifecycle.update_terminal(
                world.query_context(),
                world.body(1).unwrap(),
                world.body(2).unwrap(),
                allow,
                || Some(Closest { distance, ..near }),
            );
            (result.is_some(), lifecycle.is_exact(0))
        };
        assert_eq!(update(false, near.distance), (true, true));
        assert_eq!(update(false, 0.2), (false, true));
        assert_eq!(update(true, 0.2), (false, false));
    }

    #[test]
    fn retained_and_revived_mindists_stay_exact_until_bulk_psi() {
        let mesh = Arc::new(
            CollisionMesh::new(
                &[[-1., 0.7, -1.], [1., 0.7, -1.], [0., 0.7, 1.]],
                &[[0, 1, 2]],
            )
            .unwrap(),
        );
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for (id, shape, fixed) in [
            (1, Shape::Sphere(0.5), false),
            (2, Shape::TriangleMesh(mesh.clone()), true),
        ] {
            world
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters::default(),
                    shape,
                    material: Material {
                        friction: 0.5,
                        elasticity: 0.,
                    },
                    fixed,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
        }
        let (a, b) = (world.body(1).unwrap(), world.body(2).unwrap());
        let feature = mesh.triangles()[0].feature;
        let mut lifecycle = Lifecycle::reviving();
        let mut query = |now, bulk_psi, only| {
            lifecycle.update_with(
                now,
                0.02,
                0.01,
                bulk_psi,
                a,
                b,
                &mesh,
                only,
                None,
                None,
                |_, _| QueryUpdate::Closest(0.2, Some([0., -1., 0.]), ()),
            )
        };
        assert_eq!(query(0.005, false, None).len(), 1);
        assert_eq!(query(0.010, false, None).len(), 1);
        assert_eq!(query(0.015, false, Some(u64::from(feature))).len(), 1);
        assert!(query(0.020, true, None).is_empty());
        assert!(!lifecycle.is_exact(feature));

        let mut queued = Lifecycle::reviving();
        let rows = queued.update_with(
            0.020,
            0.02,
            0.02,
            true,
            a,
            b,
            &mesh,
            None,
            None,
            None,
            |_, _| QueryUpdate::Closest(0.2, Some([0., -1., 0.]), ()),
        );
        assert!(rows.is_empty());
        assert!(!queued.is_exact(feature));

        let mut retained = Lifecycle::default();
        let mut query = |now, distance, bulk_psi, only| {
            let rows = retained.update_with(
                now,
                0.02,
                0.01,
                bulk_psi,
                a,
                b,
                &mesh,
                only,
                None,
                None,
                |_, _| QueryUpdate::Closest(distance, Some([0., -1., 0.]), ()),
            );
            (rows.len(), retained.is_exact(feature))
        };
        assert_eq!(query(0., 0.005, true, None), (1, true));
        assert_eq!(query(0.005, 0.2, false, None), (0, true));
        assert_eq!(query(0.01, 0.2, false, Some(u64::from(feature))), (0, true));
        assert_eq!(query(0.02, 0.2, true, None), (0, false));
    }

    #[test]
    fn hull_clock_preserves_original_extended_intermediates() {
        // Direct execution of retail 0x1001e750, including a mid-PSI impact.
        let mut clock = HullClock {
            time: Some(38.43939508497715),
            progress: 37.029048919677734,
            gradient: 17.,
            ..Default::default()
        };
        let now = 38.444444017484784;
        clock.advance(
            now,
            38.43939508497715 + 1. / 66. - now,
            17.03151512145996,
            17.03151512145996,
        );
        assert_eq!(clock.gradient.to_bits(), 17.03168487548828_f32.to_bits());
        assert_eq!(clock.progress.to_bits(), 37.1148796081543_f32.to_bits());
        assert_eq!(clock.next.to_bits(), 37.28694534301758_f32.to_bits());
    }

    #[test]
    fn synchronize_handles_swapped_clocks_without_panicking() {
        let mut clock_a = HullClock::default();
        for _ in 0..5 {
            Arc::make_mut(clock_a.resets.get_or_insert_with(Arc::default)).push((-1.0, -1.0));
        }
        let mut clock_b = HullClock::default();
        for _ in 0..2 {
            Arc::make_mut(clock_b.resets.get_or_insert_with(Arc::default)).push((-0.5, -0.5));
        }
        let mut lifecycle = Lifecycle::<()>::default();
        lifecycle.synchronize([clock_a.clone(), clock_b.clone()]);
        lifecycle.parent = Some([10.0, 10.0]);
        // Swapping sides (5 resets -> 2 resets on side 0) must reset cached
        // hull keys rather than panicking with an out-of-bounds slice.
        lifecycle.synchronize([clock_b, clock_a]);
        assert!(lifecycle.parent.is_none());
        assert_eq!(lifecycle.clocks[0].resets().len(), 2);
        assert_eq!(lifecycle.clocks[1].resets().len(), 5);
    }
}
