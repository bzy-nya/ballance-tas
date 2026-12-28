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

#[derive(Clone, Copy)]
pub(super) struct SurfacePair<'a> {
    pub a: &'a Body,
    pub hull: &'a CollisionMesh,
    pub b: &'a Body,
    pub surface: &'a CollisionMesh,
}

pub(super) struct SurfaceSweepState<'a> {
    pub poly_features: &'a mut polyhedron::PolyFeatureMap,
    pub poly_serial: &'a mut u64,
    pub surface_serial: &'a mut u64,
    pub rescues: &'a mut Vec<(u32, [f32; 3])>,
    pub keep_events: &'a mut Vec<u64>,
    pub dispatch: Option<&'a mut HullDispatch>,
}

#[derive(Clone, Copy)]
pub(super) struct UpdateQuery<'a> {
    pub now: f64,
    pub psi: f64,
    pub horizon: f64,
    pub bulk_psi: bool,
    pub a: &'a Body,
    pub b: &'a Body,
    pub surface: &'a CollisionMesh,
    pub only: Option<u64>,
    pub reciprocal_hull: Option<&'a CollisionMesh>,
    pub broadphase: Option<&'a Broadphase>,
}

#[derive(Clone, Copy)]
struct AdmitRequest {
    feature: u32,
    distance: f64,
    normal: Option<V>,
    limit: f64,
    clear_held: bool,
    replace_top_side: Option<usize>,
}

thread_local! {
    static FEATURE_SCRATCH: Cell<FastSet<u32>> = Cell::new(FastSet::default());
    static EXACT_REFRESH_SCRATCH: Cell<Vec<ExactRefresh>> = const { Cell::new(Vec::new()) };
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

fn with_exact_refresh_scratch<R>(f: impl FnOnce(&mut Vec<ExactRefresh>) -> R) -> R {
    EXACT_REFRESH_SCRATCH.with(|cell| {
        let mut buf = cell.take();
        buf.clear();
        let out = f(&mut buf);
        buf.clear();
        cell.set(buf);
        out
    })
}

/// Compact map for `Lifecycle` entries: zero heap allocation for empty and
/// single-entry lifecycles (every `Lifecycle<()>` terminal pair stays `Single`),
/// and O(1) `FastMap` for multi-triangle surface lifecycles.
#[inline(always)]
fn certified_f32(value: f64, error: f64) -> Option<f32> {
    if !value.is_finite() || !error.is_finite() || value.abs() > 1e35 {
        return None;
    }
    let lo = (value - error) as f32;
    let hi = (value + error) as f32;
    (lo.to_bits() == hi.to_bits()).then_some(lo)
}

#[inline(always)]
fn certify_exact_f64(hi: f64, tail: f64, unc: f64) -> Option<f64> {
    if hi.to_bits() == 0 && tail.to_bits() == 0 && unc == 0.0 {
        return Some(0.0);
    }
    crate::numerics::certify_double_sum(hi, tail, unc)
}

#[derive(Clone, Default)]
enum EntryMap<T> {
    #[default]
    Empty,
    Single(u32, Entry<T>),
    Many(Arc<FastMap<u32, Entry<T>>>),
}

impl<T> EntryMap<T> {
    #[inline]
    fn is_unique(&self) -> bool {
        match self {
            Self::Empty | Self::Single(_, _) => true,
            Self::Many(map) => Arc::strong_count(map) == 1,
        }
    }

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
                if Arc::strong_count(map) > 1 && !map.contains_key(key) {
                    return None;
                }
                Arc::make_mut(map).get_mut(key)
            }
        }
    }

    #[inline]
    fn reserve(&mut self, additional: usize)
    where
        T: Clone,
    {
        if additional <= 1 {
            return;
        }
        match self {
            Self::Empty => {
                let mut map = FastMap::default();
                map.reserve(additional);
                *self = Self::Many(Arc::new(map));
            }
            Self::Single(_, _) => {
                let Self::Single(old_k, old_v) = std::mem::replace(self, Self::Empty) else {
                    unreachable!()
                };
                let mut map = FastMap::default();
                map.reserve(additional + 1);
                map.insert(old_k, old_v);
                *self = Self::Many(Arc::new(map));
            }
            Self::Many(map) => {
                Arc::make_mut(map).reserve(additional);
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
                if Arc::strong_count(map) > 1 && !map.contains_key(key) {
                    return;
                }
                Arc::make_mut(map).remove(key);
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

    fn restore_from(&mut self, src: &Self)
    where
        T: Clone,
    {
        match (self, src) {
            (Self::Many(dst), Self::Many(s)) => {
                if Arc::ptr_eq(dst, s) {
                    return;
                }
                if s.len() <= 8
                    && let Some(dst_map) = Arc::get_mut(dst)
                {
                    dst_map.clone_from(s);
                } else {
                    *dst = Arc::clone(s);
                }
            }
            (dst, s) => dst.clone_from(s),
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
    clock_id: u32,
    rev: u64,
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
    pub(super) fn with_id(clock_id: u32) -> Self {
        Self {
            clock_id,
            ..Self::default()
        }
    }

    pub(super) fn rebase_clock(&mut self, old_time: f64) {
        if let Some(time) = &mut self.time {
            *time = (*time - old_time).min(0.);
            self.rev = self.rev.wrapping_add(1);
        }
    }

    #[inline]
    fn same_bits_in_current_world(&self, other: &Self) -> bool {
        if self.clock_id != 0 && self.clock_id == other.clock_id && self.rev == other.rev {
            return true;
        }
        self.same_bits_slow(other)
    }

    fn same_bits_slow(&self, other: &Self) -> bool {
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

    #[inline]
    pub(super) fn copy_from(&mut self, src: &Self) {
        self.clock_id = src.clock_id;
        self.rev = src.rev;
        self.time = src.time;
        self.gradient = src.gradient;
        self.center_gradient = src.center_gradient;
        self.progress = src.progress;
        self.center_progress = src.center_progress;
        self.next = src.next;
        self.reset = src.reset;
        match (&mut self.resets, &src.resets) {
            (None, None) => {}
            (Some(dst), Some(src_arc)) if Arc::ptr_eq(dst, src_arc) => {}
            (Some(dst), Some(src_arc)) => {
                if let Some(dst_vec) = Arc::get_mut(dst) {
                    dst_vec.clone_from(src_arc);
                } else {
                    *dst = Arc::clone(src_arc);
                }
            }
            _ => self.resets = src.resets.clone(),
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
            if self.time.map(f64::to_bits) != Some(now.to_bits()) || self.next.to_bits() != 0 {
                self.time = Some(now);
                self.next = 0.;
                self.rev = self.rev.wrapping_add(1);
            }
            return;
        }
        let speed_f32 = speed as f32;
        // Both speed_f32 and 1.00001_f32 are 24-bit significand f32s, so their
        // product has at most 48 bits and is exact in hardware f64 when normal.
        let grad_exact = f64::from(speed_f32) * f64::from(1.00001_f32);
        if (grad_exact.is_normal() || (speed_f32.to_bits() == 0 && grad_exact.to_bits() == 0))
            && now.is_finite()
            && horizon.is_finite()
        {
            let new_progress = if let Some(previous) = self.time {
                if previous.is_finite() {
                    let (dt, e_dt) = crate::numerics::two_sum(now, -previous);
                    if dt.is_finite() {
                        let g = f64::from(self.gradient);
                        let p = f64::from(self.progress);
                        let err_p = (e_dt.abs() * g.abs()
                            + ((dt * g).abs() + p.abs()) * 1e-13)
                            + 1e-300;
                        let cg = f64::from(self.center_gradient);
                        let cp = f64::from(self.center_progress);
                        let err_cp = (e_dt.abs() * cg.abs()
                            + ((dt * cg).abs() + cp.abs()) * 1e-13)
                            + 1e-300;
                        let p_ok = if g == 0.0 && p.to_bits() == 0 {
                            Some(0.0_f32)
                        } else {
                            certified_f32(p + g * dt, err_p)
                        };
                        let cp_ok = if cg == 0.0 && cp.to_bits() == 0 {
                            Some(0.0_f32)
                        } else {
                            certified_f32(cp + cg * dt, err_cp)
                        };
                        p_ok.zip(cp_ok)
                    } else {
                        None
                    }
                } else {
                    None
                }
            } else {
                Some((self.progress, self.center_progress))
            };
            if let Some((np, ncp)) = new_progress {
                let next_val = f64::from(np) + f64::from(horizon) * grad_exact;
                let next_err =
                    (f64::from(np).abs() + (f64::from(horizon) * grad_exact).abs()) * 1e-12
                        + 1e-300;
                let next_ok = if grad_exact.to_bits() == 0 && np.to_bits() == 0 && !horizon.is_sign_negative() {
                    Some(0.0_f32)
                } else {
                    certified_f32(next_val, next_err)
                };
                if let Some(nn) = next_ok {
                    self.progress = np;
                    self.center_progress = ncp;
                    self.time = Some(now);
                    self.gradient = grad_exact as f32;
                    self.center_gradient = center_speed;
                    self.next = nn;
                    self.rev = self.rev.wrapping_add(1);
                    return;
                }
            }
        }
        self.advance_slow(now, horizon, speed, center_speed);
    }

    #[cold]
    #[inline(never)]
    fn advance_slow(&mut self, now: f64, horizon: f32, speed: f64, center_speed: f32) {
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
        self.rev = self.rev.wrapping_add(1);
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
        let prev = self.time.unwrap_or(now);
        let (dt, e_dt) = crate::numerics::two_sum(now, -prev);
        let g = f64::from(self.gradient);
        let p = f64::from(self.progress);
        let val = (dt * g + p) + distance;
        let err = e_dt.abs() * g.abs()
            + ((dt * g).abs() + p.abs() + distance.abs()) * 1e-13
            + 1e-300;
        if let Some(k) = certified_f32(val, err) {
            return k;
        }
        self.watcher_key_slow(now, distance)
    }
    #[cold]
    #[inline(never)]
    fn watcher_key_slow(&self, now: f64, distance: f64) -> f32 {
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
    /// Certified hardware `f64` decomposition of `(progress_at, angular_at)`.
    /// Returns `(progress_f64, progress_err, angular_hi, angular_tail, angular_unc)`.
    #[inline]
    fn terms_f64(&self, now: f64, spill_elapsed_f32: bool) -> Option<(f64, f64, f64, f64, f64)> {
        use crate::numerics::{exact_mul_ok, two_sum};
        let prev = self.time.unwrap_or(now);
        if !now.is_finite() || !prev.is_finite() {
            return None;
        }
        let g = f64::from(self.gradient);
        let cg = f64::from(self.center_gradient);
        let p = f64::from(self.progress);
        let cp = f64::from(self.center_progress);
        if !g.is_finite() || !cg.is_finite() || !p.is_finite() || !cp.is_finite() {
            return None;
        }
        if ((self.gradient.to_bits() == 0 && self.center_gradient.to_bits() == 0) || now == prev)
            && !self.progress.is_sign_negative()
        {
            if self.progress.to_bits() == 0 && self.center_progress.to_bits() == 0 {
                return Some((0.0, 0.0, 0.0, 0.0, 0.0));
            }
            let (pd, e_pd) = two_sum(p, -cp);
            if !pd.is_finite() {
                return None;
            }
            return Some((p, 0.0, pd, e_pd, 0.0));
        }
        let (dt, e_dt) = two_sum(now, -prev);
        if !dt.is_finite() {
            return None;
        }
        let progress_f64 = dt * g + p;
        let progress_err = e_dt.abs() * g.abs() + ((dt * g).abs() + p.abs()) * 1e-13 + 1e-300;
        let (gd, e_gd) = two_sum(g, -cg);
        let (pd, e_pd) = two_sum(p, -cp);
        if !gd.is_finite() || !pd.is_finite() {
            return None;
        }
        let (dt_a, e_dt_a) = if spill_elapsed_f32 {
            let dt_f32 = certified_f32(dt, e_dt.abs() + dt.abs() * 1e-14 + 1e-300)?;
            (f64::from(dt_f32), 0.0)
        } else {
            (dt, e_dt)
        };
        if gd == 0.0 && e_gd == 0.0 && !self.progress.is_sign_negative() {
            return Some((progress_f64, progress_err, pd, e_pd, 0.0));
        }
        let prod = dt_a * gd;
        if !exact_mul_ok(dt_a, gd, prod) {
            return None;
        }
        let e_prod = crate::numerics::two_prod_err(dt_a, gd, prod) + dt_a * e_gd + e_dt_a * gd;
        let (ang, e_s) = two_sum(prod, pd);
        if !ang.is_finite() {
            return None;
        }
        let e_ang = e_s + e_prod + e_pd;
        let u_ang = if e_s == 0.0 && e_prod == 0.0 && e_pd == 0.0 && e_gd == 0.0 && e_dt_a == 0.0 {
            0.0
        } else {
            (prod.abs() + pd.abs() + ang.abs()) * 2.0_f64.powi(-61)
        };
        Some((progress_f64, progress_err, ang, e_ang, u_ang))
    }
    pub fn progress(&self) -> f32 {
        self.progress
    }

    pub(super) fn commits_at(&self, now: f64, bulk_psi: bool) -> bool {
        bulk_psi || self.time == Some(now)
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
        self.rev = self.rev.wrapping_add(1);
        delta
    }
}
#[inline(always)]
fn f32_total_order_key(x: f32) -> u32 {
    let bits = x.to_bits();
    let mask = ((bits as i32) >> 31) as u32 | 0x8000_0000;
    bits ^ mask
}

#[derive(Copy, Clone)]
struct HullListener {
    queued_at: u64,
    key_ord: u32,
    order: u64,
    feature: u32,
}

impl HullListener {
    #[inline(always)]
    fn new(feature: u32, key: f32, order: u64, queued_at: u64) -> Self {
        Self {
            queued_at,
            key_ord: f32_total_order_key(key),
            order,
            feature,
        }
    }

    // Only the head needs its original
    // distance, including the sign of a zero key.
    #[inline]
    fn key(self) -> f32 {
        f32::from_bits(if self.key_ord & 0x8000_0000 != 0 {
            self.key_ord ^ 0x8000_0000
        } else {
            !self.key_ord
        })
    }
}

impl Ord for HullListener {
    #[inline(always)]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .key_ord
            .cmp(&self.key_ord)
            .then_with(|| self.queued_at.cmp(&other.queued_at))
            .then_with(|| self.order.cmp(&other.order))
            .then_with(|| other.feature.cmp(&self.feature))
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
    parent_tie: WatchTie,
    // The parent is reinserted at the end of a surface scan. A child
    // queued later precedes it on an equal f32 key, even if a new scan
    // would otherwise drop the child from the surface.
    parent_order: u64,
    serial: u64,
    entries: EntryMap<T>,
    exact_features: Vec<u32>,
    external: bool,
    earliest_hull: Option<[f32; 2]>,
    listeners: [Option<Arc<BinaryHeap<HullListener>>>; 2],
    min_hull_key: [f32; 2],
    started: bool,
    reviving: bool,
}
impl<T> Default for Lifecycle<T> {
    fn default() -> Self {
        Self {
            clocks: Default::default(),
            parent: None,
            parent_tie: WatchTie::default(),
            parent_order: 0,
            serial: 0,
            entries: EntryMap::Empty,
            exact_features: Vec::new(),
            external: false,
            earliest_hull: None,
            listeners: [None, None],
            min_hull_key: [f32::NEG_INFINITY; 2],
            started: false,
            reviving: false,
        }
    }
}

impl<T: Clone> Lifecycle<T> {
    pub(super) fn restore_from(&mut self, src: &Self) {
        // Reused workers can come from a different branch with the same revisions.
        self.clocks[0].copy_from(&src.clocks[0]);
        self.clocks[1].copy_from(&src.clocks[1]);
        self.parent = src.parent;
        self.parent_tie = src.parent_tie;
        self.parent_order = src.parent_order;
        self.serial = src.serial;
        self.entries.restore_from(&src.entries);
        if !self.exact_features.is_empty() || !src.exact_features.is_empty() {
            self.exact_features.clone_from(&src.exact_features);
        }
        self.external = src.external;
        self.earliest_hull = src.earliest_hull;
        for (dst_l, src_l) in self.listeners.iter_mut().zip(src.listeners.iter()) {
            match (dst_l, src_l) {
                (None, None) => {}
                (Some(da), Some(sa)) if Arc::ptr_eq(da, sa) => {}
                (Some(da), Some(sa)) => {
                    if sa.len() <= 16
                        && let Some(d_heap) = Arc::get_mut(da)
                    {
                        d_heap.clone_from(sa);
                    } else {
                        *da = Arc::clone(sa);
                    }
                }
                (dst, src) => *dst = src.clone(),
            }
        }
        self.min_hull_key = src.min_hull_key;
        self.started = src.started;
        self.reviving = src.reviving;
    }
}
#[derive(Clone)]
struct Entry<T> {
    geometry: T,
    queued_at: u64,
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
    held_for_revival: bool,
}

impl ExactRefresh {
    #[inline]
    fn from_entry(entry: &Entry<Triangle>) -> Option<Self> {
        entry.hull.is_none().then_some(Self {
            triangle: entry.geometry,
            order: entry.order,
            invalid_at: entry.invalid_at,
            held_for_revival: entry.held_for_revival,
        })
    }
}

pub(super) enum QueryUpdate<T> {
    Closest(f64, Option<V>, T),
    /// Certified `distance as f32 <= exact_threshold`, so an existing entry
    /// stays/becomes exact and its halfspace normal/length are unread.
    StayExact,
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
#[derive(Clone, Copy)]
struct DeferParams {
    speeds_f64: [f64; 2],
    speed_f64: f64,
    limit_f64: f64,
}

struct HalfspaceOrigin<'a> {
    centers: [&'a V; 2],
    delta_f64: [f64; 3],
    delta: OnceCell<[Extended; 3]>,
    now: f64,
    first_synapse: usize,
    insertion_f64: OnceCell<Option<([f64; 2], [f64; 2], f64)>>,
    insertion_ext: OnceCell<([Extended; 2], f64)>,
    callback_f64: OnceCell<Option<([f64; 2], [f64; 2], f64)>>,
    callback_ext: OnceCell<([Extended; 2], Extended, f64)>,
    defer_params: OnceCell<DeferParams>,
}

impl<'a> HalfspaceOrigin<'a> {
    fn new(centers: [&'a V; 2], now: f64, first_synapse: usize) -> Self {
        let [a, b] = centers;
        Self {
            centers,
            delta_f64: [a[0] - b[0], a[1] - b[1], a[2] - b[2]],
            delta: OnceCell::new(),
            now,
            first_synapse,
            insertion_f64: OnceCell::new(),
            insertion_ext: OnceCell::new(),
            callback_f64: OnceCell::new(),
            callback_ext: OnceCell::new(),
            defer_params: OnceCell::new(),
        }
    }

    fn clear_clock_caches(&mut self) {
        self.insertion_f64.take();
        self.insertion_ext.take();
        self.callback_f64.take();
        self.callback_ext.take();
    }

    #[inline]
    fn defer_params(&self, speeds: [CollisionSpeeds; 2], psi: f64) -> DeferParams {
        *self.defer_params.get_or_init(|| {
            let s0 = (f64::from(speeds[0].2) + f64::from(speeds[0].0)) + 1e-19;
            let s1 = (f64::from(speeds[1].2) + f64::from(speeds[1].0)) + 1e-19;
            let speed_f64 = s0 + s1;
            DeferParams {
                speeds_f64: [s0, s1],
                speed_f64,
                limit_f64: (psi * speed_f64) * 6.0,
            }
        })
    }

    #[inline(always)]
    fn projection_f32(&self, normal: V, hull_callback: bool) -> f32 {
        let [x, y, z] = self.delta_f64;
        let [nx, ny, nz] = normal;
        let t1 = y * ny;
        let t2 = z * nz;
        let t0 = x * nx;
        let val = (t1 + t2) + t0;
        let mut err = (t0.abs() + t1.abs() + t2.abs()) * 1e-12 + 1e-300;
        if !hull_callback {
            let [a, b] = self.centers;
            err += ((a[0].abs() + b[0].abs()) * nx.abs()
                + (a[1].abs() + b[1].abs()) * ny.abs()
                + (a[2].abs() + b[2].abs()) * nz.abs())
                * 1e-12;
        }
        if let Some(p) = certified_f32(val, err) {
            return p;
        }
        self.projection_f32_slow(normal, hull_callback)
    }

    #[cold]
    #[inline(never)]
    fn projection_f32_slow(&self, normal: V, hull_callback: bool) -> f32 {
        store_single(self.projection(normal, hull_callback))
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

    #[inline]
    fn insertion_f64(&self, clocks: &[HullClock; 2]) -> Option<([f64; 2], [f64; 2], f64)> {
        *self.insertion_f64.get_or_init(|| {
            use crate::numerics::{certify_double_sum, two_sum};
            let t0 = clocks[0].terms_f64(self.now, true)?;
            let t1 = clocks[1].terms_f64(self.now, true)?;
            let (first, second) = if self.first_synapse == 0 {
                (t0, t1)
            } else {
                (t1, t0)
            };
            let first_ang = certify_exact_f64(first.2, first.3, first.4)?;
            let angular = if second.2.to_bits() == 0 && second.3.to_bits() == 0 && second.4 == 0.0 {
                first_ang
            } else if first_ang.to_bits() == 0 {
                certify_exact_f64(second.2, second.3, second.4)?
            } else {
                let (sum, e_s) = two_sum(first_ang, second.2);
                if !sum.is_finite() {
                    return None;
                }
                let tail = e_s + second.3;
                let unc =
                    second.4 + (first_ang.abs() + second.2.abs() + sum.abs()) * 2.0_f64.powi(-61);
                certify_double_sum(sum, tail, unc)?
            };
            Some(([t0.0, t1.0], [t0.1, t1.1], angular))
        })
    }

    #[cold]
    #[inline(never)]
    fn insertion_ext(&self, clocks: &[HullClock; 2]) -> ([Extended; 2], f64) {
        *self.insertion_ext.get_or_init(|| {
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

    #[cfg(test)]
    fn insertion(&self, clocks: &[HullClock; 2]) -> ([Extended; 2], f64) {
        self.insertion_ext(clocks)
    }

    #[inline]
    fn callback_f64(&self, clocks: &[HullClock; 2]) -> Option<([f64; 2], [f64; 2], f64)> {
        *self.callback_f64.get_or_init(|| {
            use crate::numerics::{certify_double_sum, two_sum};
            let t0 = clocks[0].terms_f64(self.now, false)?;
            let t1 = clocks[1].terms_f64(self.now, false)?;
            let angular = if t1.2.to_bits() == 0 && t1.3.to_bits() == 0 && t1.4 == 0.0 {
                certify_exact_f64(t0.2, t0.3, t0.4)?
            } else if t0.2.to_bits() == 0 && t0.3.to_bits() == 0 && t0.4 == 0.0 {
                certify_exact_f64(t1.2, t1.3, t1.4)?
            } else {
                let (sum, e_s) = two_sum(t0.2, t1.2);
                if !sum.is_finite() {
                    return None;
                }
                let tail = e_s + t0.3 + t1.3;
                let unc = t0.4 + t1.4 + (t0.2.abs() + t1.2.abs() + sum.abs()) * 2.0_f64.powi(-61);
                certify_double_sum(sum, tail, unc)?
            };
            Some(([t0.0, t1.0], [t0.1, t1.1], angular))
        })
    }

    #[cold]
    #[inline(never)]
    fn callback_ext(&self, clocks: &[HullClock; 2]) -> ([Extended; 2], Extended, f64) {
        *self.callback_ext.get_or_init(|| {
            let elapsed = clocks.each_ref().map(|clock| clock.elapsed(self.now));
            let progress = std::array::from_fn(|i| clocks[i].progress_at(elapsed[i]));
            // The hull listener comparison keeps both angular terms on
            // the x87 stack (0x10017ee3–0x10017f1f).
            let angular = wide_add(
                clocks[0].angular_at(elapsed[0]),
                clocks[1].angular_at(elapsed[1]),
            );
            let angular_f64 = store_double(angular);
            (progress, angular, angular_f64)
        })
    }

    #[cfg(test)]
    fn callback(&self, clocks: &[HullClock; 2]) -> ([Extended; 2], Extended) {
        let (progress, angular, _) = self.callback_ext(clocks);
        (progress, angular)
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

// commit_all_hull_managers starts each object at 100 and stops after
// dispatching the entry with the old counter at -1 (0x1001eb2b–1001eb6a).
// All static meshes seen by one moving body share this same queue.
pub(super) const HULL_DISPATCH_LIMIT: usize = 102;

// Equal-distance listeners are prepended to the hull manager list.
// On renewal, fewer remaining slots means a later callback, hence an
// earlier place in the next batch. Initial registrations use the order
// of the fixed proxies in the overlap tree. A renewal before the
// overlap scan ends up behind every initial registration in that scan.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
struct WatchTie {
    inserted: std::cmp::Reverse<u64>,
    before_overlap: bool,
    rank: u64,
}

pub(super) struct HullDispatch {
    pending: Vec<(f32, WatchTie, Option<u32>)>,
    overlap: Option<f32>,
    remaining: usize,
    pub resuming: bool,
}

impl HullDispatch {
    pub fn new(overlap: Option<f32>) -> Self {
        Self {
            pending: Vec::new(),
            overlap,
            remaining: HULL_DISPATCH_LIMIT,
            resuming: false,
        }
    }

    // Charge callbacks handled by the proximity pass, including those
    // belonging to pairs that an overlap scan has already retired.
    pub fn reserve_terminal(&mut self, key: f32) {
        self.enqueue((key, WatchTie::default(), None));
    }

    fn enqueue(&mut self, item: (f32, WatchTie, Option<u32>)) {
        let pos = self.pending.partition_point(|&entry| entry > item);
        self.pending.insert(pos, item);
    }

    pub fn next_mesh(&mut self) -> Option<u32> {
        self.resuming = true;
        while self.remaining > 0 {
            let (key, _, mesh) = self.pending.pop()?;
            if mesh.is_some() {
                return mesh;
            }
            self.spend(key);
        }
        None
    }

    pub fn overlap_pending(&self) -> bool {
        self.remaining == 0 && self.overlap.is_some()
    }

    fn parent_tie(&self, now: f64, initial: Option<u32>) -> WatchTie {
        WatchTie {
            inserted: std::cmp::Reverse(now.to_bits() << 1),
            before_overlap: initial.is_none() && self.overlap.is_some(),
            rank: initial.map_or(self.remaining as u64, |order| {
                HULL_DISPATCH_LIMIT as u64 + u64::from(order)
            }),
        }
    }

    // A terminal assigned to the sphere shares its surface queue.
    // Queue its id so the caller can resume the terminal query in order.
    pub fn claim_terminal(&mut self, id: u32, key: f32) -> bool {
        self.claim_ordered(id, key, WatchTie::default())
    }

    fn claim_next(
        &mut self,
        id: u32,
        parent: Option<f32>,
        tie: WatchTie,
        child: Option<(f32, WatchTie)>,
    ) -> bool {
        match (parent, child) {
            (Some(p), Some((c, rank))) if (c, rank) < (p, tie) => self.claim_ordered(id, c, rank),
            (Some(p), _) => self.claim_ordered(id, p, tie),
            (None, Some((c, rank))) => self.claim_ordered(id, c, rank),
            (None, None) => false,
        }
    }

    #[cfg(test)]
    fn claim(&mut self, id: u32, key: f32) -> bool {
        self.claim_ordered(id, key, WatchTie::default())
    }

    fn claim_ordered(&mut self, id: u32, key: f32, tie: WatchTie) -> bool {
        if self.remaining == 0 {
            return false;
        }
        let item = (key, tie, Some(id));
        if !self.resuming || self.pending.last().is_some_and(|&next| next < item) {
            self.enqueue(item);
            return false;
        }
        self.spend(key)
    }

    fn spend(&mut self, key: f32) -> bool {
        // The broadphase already ran the overlap watcher. Charge its
        // slot only when the ordered callbacks actually reach its key.
        if self.overlap.is_some_and(|k| k <= key) {
            self.overlap = None;
            self.remaining -= 1;
            if self.remaining == 0 {
                return false;
            }
        }
        self.remaining -= 1;
        true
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
    let sa = a.collision_speeds();
    let sb = b.collision_speeds();
    let s0 = (f64::from(sa.2) + f64::from(sa.0)) + f64::from(1e-10_f32);
    let s1 = (f64::from(sb.2) + f64::from(sb.0)) + f64::from(1e-10_f32);
    let first_val = s0 + s1 * f64::from(0.1_f32);
    let second_val = s1 + s0 * f64::from(0.1_f32);
    if let Some(first_f32) = certified_f32(first_val, first_val.abs() * 1e-11 + 1e-300) {
        let denom = f64::from(first_f32) + second_val;
        if denom > 0.0 && denom.is_finite() {
            let factor_val = f64::from(distance) / denom;
            if let Some(factor_f32) = certified_f32(factor_val, factor_val.abs() * 1e-11 + 1e-300) {
                let d1_val = factor_val * second_val;
                let d0_val = f64::from(factor_f32) * f64::from(first_f32);
                if let (Some(d0), Some(d1)) = (
                    certified_f32(d0_val, d0_val.abs() * 1e-11 + 1e-300),
                    certified_f32(d1_val, d1_val.abs() * 1e-11 + 1e-300),
                ) {
                    return [f64::from(d0), f64::from(d1)];
                }
            }
        }
    }
    shares_slow(distance, sa, sb)
}

#[cold]
#[inline(never)]
fn shares_slow(distance: f32, sa: CollisionSpeeds, sb: CollisionSpeeds) -> [f64; 2] {
    let speeds = [sa, sb].map(|s| {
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
    pub(super) fn has_invalid(&self) -> bool {
        self.exact_features.iter().any(|id| {
            self.entries.get(id).is_some_and(|entry| entry.invalid_at.is_some())
        })
    }

    pub fn rebase_clock(&mut self, old_time: f64) {
        self.earliest_hull = None;
        for clock in &mut self.clocks {
            clock.rebase_clock(old_time);
        }
        self.entries.for_each_mut(|entry| {
            entry.invalid_at = entry.invalid_at.map(|t| (t - old_time).min(0.));
        });
    }

    #[inline]
    pub fn is_hull_quiet(&self, clocks: [&HullClock; 2]) -> bool {
        if !self.external {
            return false;
        }
        let Some(keys) = self.earliest_hull else {
            return false;
        };
        (0..2).all(|side| {
            self.clocks[side].clock_id != 0
                && self.clocks[side].clock_id == clocks[side].clock_id
                && self.clocks[side].resets().len() == clocks[side].resets().len()
                && clocks[side].next <= keys[side]
        })
    }

    // Only count callbacks guaranteed to precede the watcher. A parent's
    // rescan may drop its later children. Compare old keys in the current
    // clock without mutating a shared snapshot just to inspect the queue.
    pub fn listeners_before(&self, clock: &HullClock, key: f32, limit: usize) -> usize {
        self.visit_listeners_before(clock, key, limit, |_| {})
    }

    pub fn visit_listeners_before(
        &self,
        clock: &HullClock,
        key: f32,
        limit: usize,
        mut visit: impl FnMut(f32),
    ) -> usize {
        if !self.external || self.clocks[0].clock_id != clock.clock_id || limit == 0 {
            return 0;
        }
        let Some(resets) = clock.resets().get(self.clocks[0].resets().len()..) else {
            return 0;
        };
        let current = |k: f32| resets.iter().fold(k, |k, &(delta, _)| k + delta);
        let Some(parent) = self.parent.map(|p| current(p[0])) else {
            return 0;
        };
        let mut seen = 0;
        if parent < key {
            visit(parent);
            seen += 1;
        }
        let until = parent.min(key);
        if seen < limit && current(self.min_hull_key[0]) < until {
            for entry in self.entries.values() {
                if let Some(child) = entry.hull.map(|h| current(h[0]))
                    && child < until
                {
                    visit(child);
                    seen += 1;
                    if seen == limit {
                        break;
                    }
                }
            }
        }
        seen
    }

    pub fn reviving() -> Self {
        Self {
            reviving: true,
            ..Self::default()
        }
    }

    #[inline]
    fn add_exact_feature(&mut self, feature: u32) {
        if !self.exact_features.contains(&feature) {
            self.exact_features.push(feature);
        }
    }

    #[inline]
    fn remove_exact_feature(&mut self, feature: u32) {
        if let Some(pos) = self.exact_features.iter().position(|&f| f == feature) {
            self.exact_features.swap_remove(pos);
        }
    }

    #[inline]
    fn invalidate_listeners(&mut self) {
        self.listeners = [None, None];
        self.min_hull_key = [f32::NEG_INFINITY; 2];
    }

    #[inline]
    fn invalidate_listener_side(&mut self, side: usize) {
        self.listeners[side] = None;
        self.min_hull_key[side] = f32::NEG_INFINITY;
    }

    #[inline]
    fn note_min_hull_keys(&mut self, keys: [f32; 2]) {
        for side in 0..2 {
            let k = keys[side];
            if !k.is_nan() && k < self.min_hull_key[side] {
                self.min_hull_key[side] = k;
            }
        }
    }

    #[inline]
    pub fn synchronize(&mut self, clocks: [&HullClock; 2]) {
        self.external = true;
        for side in 0..2 {
            let prev = &self.clocks[side];
            let next = clocks[side];
            // A new revision needs to be copied even when the numeric values
            // happen to agree, so subsequent sweeps can reuse the revision.
            if prev.clock_id != 0 && prev.clock_id == next.clock_id {
                if prev.rev == next.rev {
                    continue;
                }
            } else if prev.same_bits_slow(next) {
                continue;
            }
            let prev_len = prev.resets().len();
            let cur_resets = next.resets();
            if prev_len != cur_resets.len() {
                self.apply_clock_resets(side, prev_len, cur_resets);
            }
            self.clocks[side].copy_from(next);
        }
    }

    #[cold]
    #[inline(never)]
    fn apply_clock_resets(&mut self, side: usize, prev_len: usize, cur_resets: &[(f32, f32)]) {
        if prev_len > cur_resets.len() {
            // Defensive guard: if a hull clock was replaced or its sides
            // swapped relative to this lifecycle, invalidate cached hull
            // keys instead of panicking on an out-of-bounds slice.
            self.earliest_hull = None;
            self.invalidate_listeners();
            self.parent = None;
            self.entries.for_each_mut(|e| {
                e.hull = None;
                e.halfspace = None;
            });
            self.exact_features.clear();
            let exact_features = &mut self.exact_features;
            self.entries.for_each(|f, _| exact_features.push(f));
        } else {
            for &(delta, center_delta) in &cur_resets[prev_len..] {
                self.earliest_hull = None;
                self.invalidate_listener_side(side);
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
    }
    pub fn is_exact(&self, feature: u32) -> bool {
        self.entries
            .get(&feature)
            .is_some_and(|e| e.hull.is_none() && e.invalid_at.is_none())
    }
    pub fn contains(&self, feature: u32) -> bool {
        self.entries.contains_key(&feature)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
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
    #[inline]
    fn compute_hull(
        &self,
        distance: f64,
        limit: f64,
        a: &Body,
        b: &Body,
        origin: &HalfspaceOrigin<'_>,
    ) -> Option<([f32; 2], f64)> {
        let distance = f64::from(distance as f32);
        if !(distance > limit) {
            return None;
        }
        let distance = (distance - f64::from(0.01_f32)) as f32;
        let distances = if origin.first_synapse == 0 {
            shares(distance, a, b)
        } else {
            let [on_b, on_a] = shares(distance, b, a);
            [on_a, on_b]
        };
        if let Some((progress_f64, progress_err, angular)) = origin.insertion_f64(&self.clocks) {
            let mut keys = [0.0_f32; 2];
            let mut ok = true;
            for i in 0..2 {
                if progress_f64[i].to_bits() == 0
                    && progress_err[i] == 0.0
                    && distances[i].to_bits() == 0
                {
                    keys[i] = 0.0_f32;
                } else {
                    let val = progress_f64[i] + distances[i];
                    let err = progress_err[i]
                        + (progress_f64[i].abs() + distances[i].abs()) * 1e-12
                        + 1e-300;
                    if let Some(k) = certified_f32(val, err) {
                        keys[i] = k;
                    } else {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                return Some((keys, angular));
            }
        }
        let (progress, angular) = origin.insertion_ext(&self.clocks);
        let keys =
            std::array::from_fn(|i| store_single(wide_add(progress[i], load(distances[i]))));
        Some((keys, angular))
    }

    fn admit(
        &mut self,
        feature: u32,
        distance: f64,
        limit: f64,
        a: &Body,
        b: &Body,
        origin: &HalfspaceOrigin<'_>,
    ) -> bool {
        let hull = self.compute_hull(distance, limit, a, b, origin);
        self.serial += 1;
        let entry = self.entries.get_mut(&feature).unwrap();
        let was_exact_or_invalid = entry.hull.is_none();
        entry.order = self.serial;
        // update_exact_mindist_events only requests hull admission after the
        // gap test (0x1001794b). Exact rows need no hull projection.
        entry.hull = hull.map(|(keys, angular)| {
            if let Some(halfspace) = &mut entry.halfspace {
                halfspace.projection = origin.projection_f32(halfspace.normal, false);
                halfspace.angular = angular;
            }
            keys
        });
        entry.invalid_at = None;
        if let Some(keys) = entry.hull {
            if was_exact_or_invalid {
                self.remove_exact_feature(feature);
            }
            self.queue_listener(feature, keys, None);
            false
        } else {
            if !was_exact_or_invalid {
                self.add_exact_feature(feature);
            }
            true
        }
    }
    fn remember_and_admit(
        &mut self,
        req: AdmitRequest,
        [a, b]: [&Body; 2],
        origin: &HalfspaceOrigin<'_>,
    ) -> Option<u64> {
        let AdmitRequest {
            feature,
            distance,
            normal,
            limit,
            clear_held,
            replace_top_side,
        } = req;
        let hull = self.compute_hull(distance, limit, a, b, origin);
        self.serial += 1;
        let order = self.serial;
        let entry = self.entries.get_mut(&feature).unwrap();
        let was_exact_or_invalid = entry.hull.is_none();
        entry.order = order;
        if clear_held {
            entry.held_for_revival = false;
        }
        entry.invalid_at = None;
        if let Some((keys, angular)) = hull {
            entry.halfspace = normal.map(|normal| Halfspace {
                normal,
                projection: origin.projection_f32(normal, false),
                angular,
                length: distance as f32,
            });
            entry.hull = Some(keys);
            if was_exact_or_invalid {
                self.remove_exact_feature(feature);
            }
            self.queue_listener_at(
                feature,
                keys,
                replace_top_side,
                was_exact_or_invalid && clear_held,
            );
            None
        } else {
            entry.hull = None;
            if !was_exact_or_invalid {
                self.add_exact_feature(feature);
            }
            Some(order)
        }
    }

    fn admit_initial_hull(
        &mut self,
        feature: u32,
        distance: f64,
        limit: f64,
        a: &Body,
        b: &Body,
        origin: &HalfspaceOrigin<'_>,
    ) -> bool {
        let hull = self.compute_hull(distance, limit, a, b, origin);
        self.serial += 1;
        let entry = self.entries.get_mut(&feature).unwrap();
        entry.order = self.serial;
        entry.invalid_at = None;
        entry.hull = hull.map(|(keys, angular)| {
            if let Some(halfspace) = &mut entry.halfspace {
                halfspace.projection = origin.projection_f32(halfspace.normal, false);
                halfspace.angular = angular;
            }
            keys
        });
        if let Some(keys) = entry.hull {
            self.queue_listener(feature, keys, None);
            false
        } else {
            true
        }
    }

    fn queue_listener(&mut self, feature: u32, keys: [f32; 2], replace_top_side: Option<usize>) {
        self.queue_listener_at(feature, keys, replace_top_side, false);
    }

    fn queue_listener_at(
        &mut self,
        feature: u32,
        keys: [f32; 2],
        replace_top_side: Option<usize>,
        exact: bool,
    ) {
        // The engine walks the old exact list after delivering hull callbacks.
        // Keep that order on ties even though we calculate exact refreshes first.
        // Physical time is nonnegative. Store the phase in the spare sign bit
        // by shifting the monotone representation one bit to the left.
        let instant = (self.clocks[0].time.unwrap_or_default().to_bits() << 1) | u64::from(exact);
        self.entries.get_mut(&feature).unwrap().queued_at = instant;
        self.note_min_hull_keys(keys);
        for (side, key) in keys.into_iter().enumerate() {
            let Some(heap) = &mut self.listeners[side] else {
                continue;
            };
            if replace_top_side == Some(side) {
                let heap = Arc::make_mut(heap);
                if let Some(mut top) = heap.peek_mut()
                    && top.feature == feature
                {
                    if key.is_nan() {
                        std::collections::binary_heap::PeekMut::pop(top);
                    } else {
                        top.key_ord = f32_total_order_key(key);
                        top.order = self.serial;
                        top.queued_at = instant;
                    }
                    continue;
                }
            }
            if !key.is_nan() {
                Arc::make_mut(heap).push(HullListener::new(feature, key, self.serial, instant));
            }
        }
    }
    fn pop_top_listener(&mut self, side: usize, feature: u32) {
        if let Some(heap) = &mut self.listeners[side]
            && heap.peek().is_some_and(|l| l.feature == feature)
        {
            Arc::make_mut(heap).pop();
        }
    }
    #[inline(always)]
    fn eval_defer_f64(
        delta_f64: [f64; 3],
        h: &Halfspace,
        hull_key: f32,
        clock_next: f32,
        progress_f64: [f64; 2],
        progress_err: [f64; 2],
        angular_f64: f64,
        params: DeferParams,
    ) -> Option<Option<([f32; 2], f32, f32)>> {
        let [x, y, z] = delta_f64;
        let [nx, ny, nz] = h.normal;
        let t1 = y * ny;
        let t2 = z * nz;
        let t0 = x * nx;
        let current = (t1 + t2) + t0;
        let err_curr = (t0.abs() + t1.abs() + t2.abs()) * 1e-12 + 1e-300;
        let intrusion = hull_key - clock_next;
        let intrusion_f64 = f64::from(intrusion);
        let h_len = f64::from(h.length);
        let h_proj = f64::from(h.projection);
        let est = ((h_len - (angular_f64 - h.angular)) - (h_proj - current)) + intrusion_f64;
        let err_est = err_curr
            + (h_len.abs()
                + angular_f64.abs()
                + h.angular.abs()
                + h_proj.abs()
                + current.abs()
                + intrusion_f64.abs())
                * 1e-11
            + 1e-300;
        let limit = params.limit_f64;
        let err_limit = limit.abs() * 1e-11 + 1e-300;
        if est.is_finite() && limit.is_finite() {
            if est + err_est <= limit - err_limit {
                return Some(None);
            }
            if est - err_est > limit + err_limit && params.speed_f64 > 0.0 {
                let factor = est / params.speed_f64;
                let err_factor = (err_est + est.abs() * 1e-11) / params.speed_f64;
                let s0 = params.speeds_f64[0];
                let s1 = params.speeds_f64[1];
                let k0_val = progress_f64[0] + factor * s0;
                let k0_err = progress_err[0]
                    + (progress_f64[0].abs() + (factor * s0).abs()) * 1e-11
                    + err_factor * s0
                    + 1e-300;
                let k1_val = progress_f64[1] + factor * s1;
                let k1_err = progress_err[1]
                    + (progress_f64[1].abs() + (factor * s1).abs()) * 1e-11
                    + err_factor * s1
                    + 1e-300;
                let len_val = est - intrusion_f64;
                let len_err = err_est + intrusion_f64.abs() * 1e-12 + 1e-300;
                if let (Some(k0), Some(k1), Some(new_len), Some(new_proj)) = (
                    certified_f32(k0_val, k0_err),
                    certified_f32(k1_val, k1_err),
                    certified_f32(len_val, len_err),
                    certified_f32(current, err_curr),
                ) {
                    return Some(Some(([k0, k1], new_len, new_proj)));
                }
            }
        }
        None
    }

    fn defer(
        &mut self,
        feature: u32,
        side: usize,
        speeds: [CollisionSpeeds; 2],
        psi: f64,
        origin: &HalfspaceOrigin<'_>,
        replace_top_side: Option<usize>,
    ) -> bool {
        let Some((progress_f64, progress_err, angular_f64)) = origin.callback_f64(&self.clocks)
        else {
            return self.defer_slow(feature, side, speeds, psi, origin, replace_top_side);
        };
        let params = origin.defer_params(speeds, psi);
        let clock_next = self.clocks[side].next;
        if self.entries.is_unique() {
            let entry = self.entries.get_mut(&feature).unwrap();
            let Some(h) = entry.halfspace.as_mut() else {
                return false;
            };
            match Self::eval_defer_f64(
                origin.delta_f64,
                h,
                entry.hull.unwrap()[side],
                clock_next,
                progress_f64,
                progress_err,
                angular_f64,
                params,
            ) {
                Some(None) => return false,
                Some(Some((keys, new_len, new_proj))) => {
                    h.length = new_len;
                    h.projection = new_proj;
                    h.angular = angular_f64;
                    self.serial += 1;
                    entry.order = self.serial;
                    entry.hull = Some(keys);
                    self.queue_listener(feature, keys, replace_top_side);
                    return true;
                }
                None => {}
            }
        } else {
            let entry = &self.entries[&feature];
            let Some(h) = &entry.halfspace else {
                return false;
            };
            match Self::eval_defer_f64(
                origin.delta_f64,
                h,
                entry.hull.unwrap()[side],
                clock_next,
                progress_f64,
                progress_err,
                angular_f64,
                params,
            ) {
                Some(None) => return false,
                Some(Some((keys, new_len, new_proj))) => {
                    let entry = self.entries.get_mut(&feature).unwrap();
                    let h = entry.halfspace.as_mut().unwrap();
                    h.length = new_len;
                    h.projection = new_proj;
                    h.angular = angular_f64;
                    self.serial += 1;
                    entry.order = self.serial;
                    entry.hull = Some(keys);
                    self.queue_listener(feature, keys, replace_top_side);
                    return true;
                }
                None => {}
            }
        }
        self.defer_slow(feature, side, speeds, psi, origin, replace_top_side)
    }

    #[cold]
    #[inline(never)]
    fn defer_slow(
        &mut self,
        feature: u32,
        side: usize,
        speeds: [CollisionSpeeds; 2],
        psi: f64,
        origin: &HalfspaceOrigin<'_>,
        replace_top_side: Option<usize>,
    ) -> bool {
        let entry = &self.entries[&feature];
        let Some(h) = &entry.halfspace else {
            return false;
        };
        let (progress, angular, angular_f64) = origin.callback_ext(&self.clocks);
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
        h.angular = angular_f64;
        self.serial += 1;
        entry.order = self.serial;
        entry.hull = Some(keys);
        self.queue_listener(feature, keys, replace_top_side);
        true
    }
    fn reset_if_needed(&mut self, side: usize, now: f64) {
        let clock = &mut self.clocks[side];
        if now <= f64::from(clock.reset) {
            return;
        }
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
        let clock = &mut self.clocks[side];
        clock.next += delta;
        clock.progress = 0.;
        clock.center_progress = 0.;
        clock.reset = (now + 10.) as i32;
        clock.rev = clock.rev.wrapping_add(1);
        self.invalidate_listener_side(side);
    }
}

// The overlap delegator attaches the single ledge pair directly when both
// surfaces are terminal. It still moves that query between the exact list
// and the hull managers as distance and relative motion change.
impl Lifecycle<()> {
    #[inline]
    pub fn is_terminal_hull_quiet(&self, clocks: [&HullClock; 2]) -> bool {
        if !self.external {
            return false;
        }
        let Some(keys) = self.entries.get(&0).and_then(|entry| entry.hull) else {
            return false;
        };
        (0..2).all(|side| {
            self.clocks[side].clock_id != 0
                && self.clocks[side].clock_id == clocks[side].clock_id
                && self.clocks[side].resets().len() == clocks[side].resets().len()
                && keys[side] >= clocks[side].next
        })
    }

    pub fn terminal_key(&self, side: usize, clock: &HullClock) -> Option<f32> {
        let prev = &self.clocks[side];
        if !self.external || prev.clock_id != clock.clock_id {
            return None;
        }
        let key = self.entries.get(&0)?.hull?[side];
        Some(clock.resets().get(prev.resets().len()..)?.iter()
            .fold(key, |k, &(delta, _)| k + delta))
    }

    pub fn promote_invalid_terminal(&mut self, closest: Closest) {
        self.entries.insert(
            0,
            Entry {
                queued_at: 0,
                geometry: (),
                hull: None,
                order: 0,
                halfspace: closest.plane.map(|normal| Halfspace {
                    normal,
                    projection: 0.,
                    angular: 0.,
                    length: closest.distance as f32,
                }),
                held_for_revival: false,
                invalid_at: None,
            },
        );
        self.add_exact_feature(0);
    }
    pub fn compound_is_current(&self, ctx: QueryContext<'_>, a: &Body, b: &Body) -> bool {
        let Some(keys) = self.parent else {
            return false;
        };
        let Some(clocks) = ctx.broadphase.clock_refs(a.id, b.id) else {
            return true;
        };
        (0..2).all(|i| {
            self.clocks[i].same_bits_in_current_world(clocks[i]) && !(keys[i] < clocks[i].next)
        })
    }

    pub fn compound_scan_range(
        &mut self,
        ctx: QueryContext<'_>,
        a: &Body,
        b: &Body,
    ) -> Option<f64> {
        self.synchronize(ctx.broadphase.clock_refs(a.id, b.id)?);
        // The compound registers its sleeping neighbor before the impact
        // changes its speed. The post-impact clock may already cross that
        // first range within this PSI, before the next pose is sampled.
        let mut initial_scan = None;
        if self.parent.is_none()
            && b.sleeping
            && !b.fixed
            && ctx.broadphase.pair_revived_at(a.id, b.id) == Some(ctx.time_seconds)
            && matches!(a.shape, super::Shape::Compound(_))
            && matches!(b.shape, super::Shape::Sphere(_))
        {
            let stationary = range(a, b, ctx.psi, (0., 0., 0., [0.; 3]), b.collision_speeds());
            self.parent = Some(self.watcher_keys(ctx.time_seconds, stationary));
            initial_scan = Some(stationary[0] + stationary[1]);
        }
        if let Some(keys) = self.parent {
            let mut due = false;
            for (i, body) in [a, b].into_iter().enumerate() {
                if keys[i] < self.clocks[i].next {
                    ctx.broadphase.note_hull_event(body.id);
                    due = true;
                }
            }
            if !due {
                return initial_scan;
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
            None,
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
        delivery: Option<usize>,
        mut query: impl FnMut() -> Option<Closest>,
    ) -> Option<Closest> {
        if let Some(clocks) = broadphase.clock_refs(a.id, b.id) {
            self.synchronize(clocks);
        }
        let make_origin = || {
            let first = first_hull_synapse(a, b, Some(broadphase));
            HalfspaceOrigin::new([&a.position, &b.position], now, first)
        };
        let pending = if let Some(keys) = self.entries.get(&0).and_then(|entry| entry.hull) {
            if (0..2).all(|side| keys[side] >= self.clocks[side].next) {
                return None;
            }
            let (sa, sb) = (a.collision_speeds(), b.collision_speeds());
            let origin = make_origin();
            let bodies = [a, b];
            let sides = hull_callback_sides(a, b, allow_hull_conversion);
            let due = sides.into_iter().any(|side| {
                if delivery.is_some_and(|owner| owner != side) {
                    return false;
                }
                let body = bodies[side];
                if self.entries[&0].hull.unwrap()[side] >= self.clocks[side].next {
                    return false;
                }
                broadphase.note_hull_event(body.id);
                !self.defer(0, side, [sa, sb], psi, &origin, None)
            });
            if !due {
                return None;
            }
            Some((sa, sb, origin))
        } else {
            None
        };
        let closest = query()?;
        let gap = f64::from(closest.distance as f32);
        let was_exact = self.is_exact(0);
        // The speed term in exact_threshold is nonnegative. An existing
        // contact inside that minimum gap only renews its plane and order.
        if was_exact && gap <= super::COLLISION_DISTANCE {
            self.remember(0, closest.distance, closest.plane);
            self.serial += 1;
            self.entries.get_mut(&0).unwrap().order = self.serial;
            return Some(closest);
        }
        let (sa, sb, origin) =
            pending.unwrap_or_else(|| (a.collision_speeds(), b.collision_speeds(), make_origin()));
        let threshold = exact_threshold(psi, sa, sb);
        self.entries.ensure_entry(0, || Entry {
            queued_at: 0,
            geometry: (),
            hull: None,
            order: 0,
            halfspace: None,
            held_for_revival: false,
            invalid_at: None,
        });
        if self.entries.get(&0).is_some_and(|e| e.hull.is_none()) {
            self.add_exact_feature(0);
        }
        self.remember(0, closest.distance, closest.plane);
        // update_exact_mindist_events returns without changing list
        // membership when the gap exceeds the hull threshold and the
        // caller disallows conversion (0x1001794d).
        if !allow_hull_conversion && gap > threshold {
            // Both cores may already be awake by the time their first
            // distance is measured. Keep that pair exact for the next PSI
            // so the closest features are refreshed after the impulses.
            let inserted_on_revival = !a.fixed
                && !b.fixed
                && matches!(
                    (&a.shape, &b.shape),
                    (super::Shape::Convex(_), super::Shape::Convex(_))
                )
                && (a.sleeping || b.sleeping || broadphase.pair_revived_at(a.id, b.id) == Some(now));
            if was_exact || inserted_on_revival {
                return None;
            }
        }
        let exact = self.admit(0, closest.distance, threshold, a, b, &origin);
        exact.then_some(closest)
    }
}

type CollisionSpeeds = (f32, f32, f32, [f32; 3]);

#[inline]
pub(super) fn exact_threshold(psi: f64, sa: CollisionSpeeds, sb: CollisionSpeeds) -> f64 {
    use crate::numerics::{certify_double_sum, exact_mul_ok, two_sum};
    let (s0, e0) = two_sum(f64::from(sb.0), f64::from(sa.0));
    let (s1, e1) = two_sum(f64::from(sa.2), f64::from(sb.2));
    let (s, e2) = two_sum(s0, s1);
    let speed_tail = (e0 + e1) + e2;
    let speed_unc = (s0.abs() + s1.abs()) * 2.0_f64.powi(-62);
    if let Some(speed) = certify_double_sum(s, speed_tail, speed_unc) {
        let p1 = psi * speed;
        if exact_mul_ok(psi, speed, p1) {
            let e_p1 = crate::numerics::two_prod_err(psi, speed, p1);
            let c21 = f64::from(2.1_f32);
            let p2 = p1 * c21;
            if exact_mul_ok(p1, c21, p2) {
                let e_p2 = crate::numerics::two_prod_err(p1, c21, p2) + e_p1 * c21;
                let (sum, e_sum) = two_sum(f64::from(0.01_f32), p2);
                let tail = e_sum + e_p2;
                let unc = (sum.abs() + p2.abs()) * 2.0_f64.powi(-60);
                if let Some(out) = certify_double_sum(sum, tail, unc) {
                    return out;
                }
            }
        }
    }
    exact_threshold_slow(psi, sa, sb)
}

#[cold]
#[inline(never)]
fn exact_threshold_slow(psi: f64, sa: CollisionSpeeds, sb: CollisionSpeeds) -> f64 {
    let speed = store_double(
        wide_add(load(f64::from(sb.0)), load(f64::from(sa.0)))
            + wide_add(load(f64::from(sa.2)), load(f64::from(sb.2))),
    );
    store_double(
        load(f64::from(0.01_f32)) + mul(mul(load(psi), load(speed)), load(f64::from(2.1_f32))),
    )
}

impl Lifecycle<Triangle> {
    pub(super) fn remove_surface_query(&mut self, feature: u32) {
        self.entries.remove(&feature);
        self.remove_exact_feature(feature);
    }

    pub fn exact_triangles(&self) -> impl Iterator<Item = Triangle> + '_ {
        self.exact_features.iter().filter_map(|f| {
            let entry = self.entries.get(f)?;
            (entry.hull.is_none() && entry.invalid_at.is_none()).then_some(entry.geometry)
        })
    }

    pub fn update(
        &mut self,
        ctx: QueryContext<'_>,
        pair: SurfacePair<'_>,
        only: Option<u64>,
        state: &mut SurfaceSweepState<'_>,
    ) -> Vec<(Triangle, Closest, u64)> {
        let SurfacePair {
            a,
            hull,
            b,
            surface,
        } = pair;
        let SurfaceSweepState {
            poly_features,
            poly_serial,
            surface_serial,
            rescues,
            keep_events,
            dispatch,
        } = state;
        let surface_serial = &mut **surface_serial;
        let dispatch = dispatch.as_deref_mut();
        if let Some(clocks) = ctx.broadphase.clock_refs(a.id, b.id) {
            self.synchronize(clocks);
        }
        let reciprocal_hull = matches!(a.shape, super::Shape::Compound(_)).then_some(hull);
        // The heap compares equal-time collision events across mesh pairs.
        // Counts local to each mesh cannot identify the older exact synapse.
        self.serial = *surface_serial;
        let events = self.update_with(
            UpdateQuery {
                now: ctx.time_seconds,
                psi: ctx.psi,
                horizon: (ctx.next_psi_nominal - ctx.time_seconds).max(0.),
                bulk_psi: ctx.time_seconds == ctx.last_psi_seconds,
                a,
                b,
                surface,
                only,
                reciprocal_hull,
                broadphase: Some(ctx.broadphase),
            },
            dispatch,
            |triangle, origin| {
                if origin.is_new() {
                    polyhedron::forget(poly_features, a, hull, b, surface, triangle.feature);
                }
                match polyhedron::query_surface(
                    ctx,
                    poly_features,
                    poly_serial,
                    pair,
                    triangle,
                    None,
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
                            // An intrusion in a timed recheck applies the
                            // push but leaves the synapse exact. A failed
                            // post-impact refresh leaves its old event in
                            // the queue until delivery. Only the bulk PSI
                            // pass moves this synapse to the invalid list.
                            if ctx.time_seconds != ctx.last_psi_seconds
                                && origin == QueryOrigin::Retained
                            {
                                if only.is_none() {
                                    keep_events.push(u64::from(triangle.feature));
                                }
                                return QueryUpdate::Unavailable;
                            }
                        }
                        QueryUpdate::Intrusion
                    }
                    Err(_) => QueryUpdate::Unavailable,
                    Ok((query, _)) => {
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
        );
        *surface_serial = self.serial;
        events
    }
    // With no exact children both heap minima are conservative lower
    // bounds. Stale listeners can only wake us early. Fall back to the
    // entries if a bound is already due (including a discarded heap).
    fn quiet_until(&self) -> Option<[f32; 2]> {
        let parent = self.parent?;
        if (0..2).all(|s| self.min_hull_key[s] >= self.clocks[s].next) {
            return Some(std::array::from_fn(|s| parent[s].min(self.min_hull_key[s])));
        }
        self.entries.values().try_fold(parent, |keys, entry| {
            entry
                .hull
                .map(|hull| [keys[0].min(hull[0]), keys[1].min(hull[1])])
        })
    }

    #[inline]
    fn queued_child(&self, key: f32, feature: u32) -> (f32, WatchTie) {
        let when = self.entries.get(&feature).unwrap().queued_at;
        (
            key,
            WatchTie {
                inserted: std::cmp::Reverse(when),
                before_overlap: true,
                rank: u64::MAX,
            },
        )
    }

    #[inline]
    fn parent_precedes(&self, side: usize, key: f32, order: u64) -> bool {
        self.parent
            .is_none_or(|p| p[side] < key || (p[side] == key && order <= self.parent_order))
    }

    fn next_listener(&mut self, side: usize) -> Option<(f32, u64, u32, Triangle)> {
        let limit = self.clocks[side].next;
        if !(self.min_hull_key[side] < limit) {
            return None;
        }
        let entries_len = self.entries.len();
        if entries_len == 0 {
            self.min_hull_key[side] = f32::INFINITY;
            return None;
        }
        if self.listeners[side].is_none() && entries_len < 8 {
            let mut best: Option<(f32, u64, u32, Triangle)> = None;
            let mut min_key = f32::INFINITY;
            self.entries.for_each(|f, e| {
                if let Some(keys) = e.hull {
                    let key = keys[side];
                    if !key.is_nan() && key < min_key {
                        min_key = key;
                    }
                    if key < limit {
                        let candidate = (key, e.order, f, e.geometry);
                        let better = best.is_none_or(|cur| {
                            candidate
                                .0
                                .total_cmp(&cur.0)
                                .then_with(|| self.entries[&cur.2].queued_at.cmp(&e.queued_at))
                                .then(cur.1.cmp(&candidate.1))
                                .then(candidate.2.cmp(&cur.2))
                                .is_lt()
                        });
                        if better {
                            best = Some(candidate);
                        }
                    }
                }
            });
            self.min_hull_key[side] = min_key;
            return best;
        }
        let entries = &self.entries;
        let heap = self.listeners[side].get_or_insert_with(|| {
            let mut heap = BinaryHeap::with_capacity(entries_len);
            entries.for_each(|feature, e| {
                if let Some(keys) = e.hull {
                    let key = keys[side];
                    if !key.is_nan() {
                        heap.push(HullListener::new(feature, key, e.order, e.queued_at));
                    }
                }
            });
            Arc::new(heap)
        });
        // Changing a child increments its serial. Old listeners can be
        // discarded when they reach the head, even after a parent rescan.
        while let Some(&listener) = heap.peek() {
            let key = listener.key();
            if !(key < limit) {
                self.min_hull_key[side] = key;
                return None;
            }
            if let Some(e) = entries.get(&listener.feature)
                && e.order == listener.order
                && e.hull.is_some()
            {
                self.min_hull_key[side] = key;
                return Some((key, e.order, listener.feature, e.geometry));
            }
            Arc::make_mut(heap).pop();
        }
        self.min_hull_key[side] = f32::INFINITY;
        None
    }
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn rescan_parent_unit(
        &mut self,
        now: f64,
        psi: f64,
        bulk_psi: bool,
        initial: bool,
        a: &Body,
        b: &Body,
        sa: CollisionSpeeds,
        sb: CollisionSpeeds,
        threshold: f64,
        surface: &CollisionMesh,
        reciprocal_hull: Option<&CollisionMesh>,
        halfspace_origin: &HalfspaceOrigin<'_>,
        out: &mut Vec<(Triangle, u64)>,
        query: &mut impl FnMut(&Triangle, QueryOrigin, f64) -> QueryUpdate<()>,
    ) {
        let quiet = std::mem::take(&mut self.reviving);
        let hold_for_revival = quiet && !bulk_psi;
        let range = if quiet || (initial && self.parent.is_none() && !self.external) {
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
        let initial_admit = initial && !hold_for_revival;
        let mut initial_rows: Vec<(Triangle, u64, f64)> = Vec::new();
        super::with_triangle_scratch(|triangles| {
            if hull_admitted {
                surface.query_terminal_sphere_into(center, a.radius() + scan, triangles);
            }
            if !initial {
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
                self.exact_features
                    .retain(|f| self.entries.contains_key(f));
                out.retain(|(t, _)| self.entries.contains_key(&t.feature));
            }
            if triangles.len() > self.entries.len() {
                self.entries.reserve(triangles.len() - self.entries.len());
            }
            if initial_admit {
                initial_rows.reserve(triangles.len());
            }
            for &triangle in triangles.iter().rev() {
                if self.entries.contains_key(&triangle.feature) {
                    continue;
                }
                let origin = if quiet {
                    QueryOrigin::Revival
                } else {
                    QueryOrigin::New
                };
                let (distance, normal) = match query(&triangle, origin, threshold) {
                    QueryUpdate::Closest(distance, normal, ()) => (distance, normal),
                    QueryUpdate::StayExact => {
                        debug_assert!(false, "StayExact is only valid for Retained queries");
                        continue;
                    }
                    QueryUpdate::Intrusion => {
                        self.mark_invalid(triangle, now);
                        continue;
                    }
                    QueryUpdate::Unavailable => continue,
                };
                let halfspace = normal.map(|normal| Halfspace {
                    normal,
                    projection: 0.,
                    angular: 0.,
                    length: distance as f32,
                });
                if initial_admit {
                    self.serial += 1;
                    let order = self.serial;
                    self.entries.insert(
                        triangle.feature,
                        Entry {
                            queued_at: 0,
                            geometry: triangle,
                            hull: None,
                            order,
                            halfspace,
                            held_for_revival: false,
                            invalid_at: None,
                        },
                    );
                    initial_rows.push((triangle, order, distance));
                } else if hold_for_revival {
                    self.serial += 1;
                    let order = self.serial;
                    self.entries.insert(
                        triangle.feature,
                        Entry {
                            queued_at: 0,
                            geometry: triangle,
                            hull: None,
                            order,
                            halfspace,
                            held_for_revival: true,
                            invalid_at: None,
                        },
                    );
                    self.exact_features.push(triangle.feature);
                    out.push((triangle, order));
                } else {
                    let hull =
                        self.compute_hull(distance, threshold, a, b, halfspace_origin);
                    let mut halfspace = halfspace;
                    let hull_keys = hull.map(|(keys, angular)| {
                        if let Some(h) = &mut halfspace {
                            h.projection = halfspace_origin.projection_f32(h.normal, false);
                            h.angular = angular;
                        }
                        keys
                    });
                    self.serial += 1;
                    let order = self.serial;
                    self.entries.insert(
                        triangle.feature,
                        Entry {
                            queued_at: 0,
                            geometry: triangle,
                            hull: hull_keys,
                            order,
                            halfspace,
                            held_for_revival: false,
                            invalid_at: None,
                        },
                    );
                    if let Some(keys) = hull_keys {
                        self.queue_listener(triangle.feature, keys, None);
                    } else {
                        self.exact_features.push(triangle.feature);
                        out.push((triangle, order));
                    }
                }
            }
        });
        if initial_admit {
            // `initial_rows` were inserted with strictly increasing `order`, so
            // reverse iteration matches `(Reverse(order), feature)` exactly.
            for &(triangle, order, distance) in initial_rows.iter().rev() {
                if distance > threshold {
                    if self.admit_initial_hull(
                        triangle.feature,
                        distance,
                        threshold,
                        a,
                        b,
                        halfspace_origin,
                    ) {
                        self.exact_features.push(triangle.feature);
                    }
                } else {
                    self.exact_features.push(triangle.feature);
                    out.push((triangle, order));
                }
            }
        }
        self.parent_order = self.serial;
        self.parent = Some(self.watcher_keys(now, range));
    }

    // Same test as the initial empty dispatch below. Call only after
    // synchronizing both hull clocks, including their pending resets.
    #[inline]
    pub(super) fn no_unit_listener_due(&self) -> bool {
        self.earliest_hull
            .is_some_and(|keys| (0..2).all(|side| self.clocks[side].next <= keys[side]))
    }

    #[inline(never)]
    pub fn update_unit_into(
        &mut self,
        q: UpdateQuery<'_>,
        dispatch: &mut HullDispatch,
        out: &mut Vec<(Triangle, u64)>,
        mut query: impl FnMut(&Triangle, QueryOrigin, f64) -> QueryUpdate<()>,
    ) {
        let UpdateQuery {
            now,
            psi,
            horizon,
            bulk_psi,
            a,
            b,
            surface,
            only,
            reciprocal_hull,
            broadphase,
        } = q;
        out.clear();
        // No exact children and neither hull manager can dispatch a listener.
        if only.is_none() && self.no_unit_listener_due() {
            return;
        }
        let max_heap = 2 * self.entries.len() + 32;
        for side in 0..2 {
            if self.listeners[side]
                .as_ref()
                .is_some_and(|q| q.len() > max_heap)
            {
                self.invalidate_listener_side(side);
            }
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
        with_exact_refresh_scratch(|pending| {
            // Exact children were refreshed during the first pass. A
            // resumed mesh only delivers its newly due hull listeners.
            if dispatch.resuming {
                return;
            }
            if let Some(feature) = only {
                if let Ok(feature) = u32::try_from(feature) {
                    pending.extend(
                        self.entries
                            .get(&feature)
                            .and_then(ExactRefresh::from_entry),
                    );
                }
            } else if !self.exact_features.is_empty() {
                pending.reserve(self.exact_features.len());
                for &feature in &self.exact_features {
                    if let Some(row) = self.entries.get(&feature).and_then(ExactRefresh::from_entry)
                    {
                        pending.push(row);
                    }
                }
                if pending.len() > 1 {
                    pending.sort_unstable_by_key(|row| {
                        (
                            std::cmp::Reverse((row.invalid_at.is_some(), row.order)),
                            row.triangle.feature,
                        )
                    });
                }
            }
            out.reserve(pending.len());
            for ExactRefresh {
                triangle,
                order,
                invalid_at,
                held_for_revival,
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
                match query(&triangle, origin, threshold) {
                    QueryUpdate::StayExact => {
                        if bulk_psi && only.is_none() && held_for_revival {
                            self.entries.get_mut(&feature).unwrap().held_for_revival = false;
                        }
                        out.push((triangle, order));
                    }
                    QueryUpdate::Closest(distance, normal, ()) => {
                        let outside_hull = f64::from(distance as f32) > threshold;
                        if invalid_at.is_some() || (bulk_psi && only.is_none() && outside_hull) {
                            if let Some(new_order) = self.remember_and_admit(
                                AdmitRequest {
                                    feature,
                                    distance,
                                    normal,
                                    limit: threshold,
                                    clear_held: bulk_psi && only.is_none(),
                                    replace_top_side: None,
                                },
                                [a, b],
                                &halfspace_origin,
                            ) {
                                out.push((triangle, new_order));
                            }
                        } else {
                            let clear_held = bulk_psi && only.is_none() && held_for_revival;
                            if clear_held {
                                self.entries.get_mut(&feature).unwrap().held_for_revival = false;
                            }
                            let held = held_for_revival && !clear_held;
                            if !outside_hull || held {
                                out.push((triangle, order));
                            }
                        }
                    }
                    QueryUpdate::Intrusion => {
                        self.mark_invalid(triangle, now);
                    }
                    QueryUpdate::Unavailable => {}
                }
            }
        });
        if only.is_none() {
            let sides = hull_callback_sides(a, b, bulk_psi);
            for side in sides {
                let limit = self.clocks[side].next;
                if self.parent.is_some_and(|key| !(key[side] < limit))
                    && !(self.min_hull_key[side] < limit)
                {
                    continue;
                }
                let mut checked_hull = false;
                for _ in 0..HULL_DISPATCH_LIMIT {
                    let candidate = self.next_listener(side);
                    let parent = self
                        .parent
                        .is_none_or(|key| key[side] < self.clocks[side].next);
                    if side == 0
                        && b.fixed
                        && self.parent.is_some()
                        && !dispatch.claim_next(
                            b.id,
                            self.parent.filter(|_| parent).map(|p| p[side]),
                            self.parent_tie,
                            candidate.map(|c| self.queued_child(c.0, c.2)),
                        )
                    {
                        break;
                    }
                    if parent && candidate.is_none_or(|c| self.parent_precedes(side, c.0, c.1)) {
                        checked_hull |= self.parent.is_some();
                        if b.fixed {
                            let initial = self
                                .parent
                                .is_none()
                                .then(|| broadphase.map_or(b.id, |bp| bp.fixed_watch_order(b.id)));
                            self.parent_tie = dispatch.parent_tie(now, initial);
                        }
                        self.rescan_parent_unit(
                            now,
                            psi,
                            bulk_psi,
                            initial,
                            a,
                            b,
                            sa,
                            sb,
                            threshold,
                            surface,
                            reciprocal_hull,
                            &halfspace_origin,
                            out,
                            &mut query,
                        );
                        continue;
                    }
                    let Some((_, _, feature, triangle)) = candidate else {
                        break;
                    };
                    checked_hull = true;
                    #[cfg(feature = "physics-trace")]
                    if super::trace::settings()
                        .query
                        .is_some_and(|t| t <= now && now < t + 0.4)
                    {
                        let e = &self.entries[&feature];
                        eprintln!(
                            "HULL {} {} {} {} {} {} {:?} {:?}",
                            now,
                            b.id,
                            feature,
                            side,
                            e.hull.unwrap()[side] - limit,
                            e.order,
                            e.halfspace
                                .as_ref()
                                .map(|h| (h.length, h.projection, h.normal)),
                            triangle.vertices
                        );
                    }
                    if self.defer(feature, side, [sa, sb], psi, &halfspace_origin, Some(side)) {
                        continue;
                    }
                    match query(&triangle, QueryOrigin::Retained, threshold) {
                        QueryUpdate::StayExact => {
                            self.serial += 1;
                            let new_order = self.serial;
                            let entry = self.entries.get_mut(&feature).unwrap();
                            let was_exact_or_invalid = entry.hull.is_none();
                            entry.order = new_order;
                            entry.hull = None;
                            entry.invalid_at = None;
                            if !was_exact_or_invalid {
                                self.add_exact_feature(feature);
                            }
                            out.push((triangle, new_order));
                        }
                        QueryUpdate::Closest(distance, normal, ()) => {
                            if let Some(new_order) = self.remember_and_admit(
                                AdmitRequest {
                                    feature,
                                    distance,
                                    normal,
                                    limit: threshold,
                                    clear_held: false,
                                    replace_top_side: Some(side),
                                },
                                [a, b],
                                &halfspace_origin,
                            ) {
                                out.push((triangle, new_order));
                            } else {
                                // The renewed listener replaced the old heap
                                // head in one sift, just like a deferred one.
                                continue;
                            }
                        }
                        QueryUpdate::Intrusion => {
                            self.mark_invalid(triangle, now);
                        }
                        QueryUpdate::Unavailable => {
                            self.entries.remove(&feature);
                            self.remove_exact_feature(feature);
                        }
                    }
                    self.pop_top_listener(side, feature);
                }
                if checked_hull {
                    if let Some(broadphase) = broadphase {
                        broadphase.note_hull_event([a, b][side].id);
                    } else if !self.external {
                        self.reset_if_needed(side, now);
                        halfspace_origin.clear_clock_caches();
                    }
                }
            }
        }
        if self.external && only.is_none() && out.is_empty() && self.exact_features.is_empty() {
            self.earliest_hull = self.quiet_until();
        }
        if out.len() > 1 {
            out.sort_unstable_by_key(|(triangle, _)| triangle.feature);
        }
    }

    pub fn update_with<T>(
        &mut self,
        q: UpdateQuery<'_>,
        mut dispatch: Option<&mut HullDispatch>,
        mut query: impl FnMut(&Triangle, QueryOrigin) -> QueryUpdate<T>,
    ) -> Vec<(Triangle, T, u64)> {
        let UpdateQuery {
            now,
            psi,
            horizon,
            bulk_psi,
            a,
            b,
            surface,
            only,
            reciprocal_hull,
            broadphase,
        } = q;
        // No exact children and neither hull manager can dispatch a listener.
        if only.is_none()
            && self
                .earliest_hull
                .is_some_and(|keys| (0..2).all(|side| self.clocks[side].next <= keys[side]))
        {
            return Vec::new();
        }
        let max_heap = 2 * self.entries.len() + 32;
        for side in 0..2 {
            if self.listeners[side]
                .as_ref()
                .is_some_and(|q| q.len() > max_heap)
            {
                self.invalidate_listener_side(side);
            }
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
        let mut active = with_exact_refresh_scratch(|pending| {
            if dispatch.as_ref().is_some_and(|d| d.resuming) {
                return Vec::new();
            }
            if let Some(feature) = only {
                // simulate_time_event rechecks its own mindist at 0x100181c4.
                if let Ok(feature) = u32::try_from(feature) {
                    pending.extend(
                        self.entries
                            .get(&feature)
                            .and_then(ExactRefresh::from_entry),
                    );
                }
            } else if !self.exact_features.is_empty() {
                pending.reserve(self.exact_features.len());
                for &feature in &self.exact_features {
                    if let Some(row) = self.entries.get(&feature).and_then(ExactRefresh::from_entry)
                    {
                        pending.push(row);
                    }
                }
                // The native exact and invalid lists prepend new members.
                if pending.len() > 1 {
                    pending.sort_unstable_by_key(|row| {
                        (
                            std::cmp::Reverse((row.invalid_at.is_some(), row.order)),
                            row.triangle.feature,
                        )
                    });
                }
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
                        let entry = self.entries.get_mut(&feature).unwrap();
                        entry.halfspace = normal.map(|normal| Halfspace {
                            normal,
                            projection: 0.,
                            angular: 0.,
                            length: distance as f32,
                        });
                        if bulk_psi && only.is_none() {
                            entry.held_for_revival = false;
                        }
                        let held = entry.held_for_revival;
                        let outside_hull = f64::from(distance as f32) > threshold;
                        if invalid_at.is_some() || (bulk_psi && only.is_none() && outside_hull) {
                            if self.admit(feature, distance, threshold, a, b, &halfspace_origin) {
                                active.push((feature, distance, value));
                            }
                        } else if outside_hull && !held {
                            // Sector and post-impact updates drop the scheduled
                            // event but keep the exact synapse (0x1001794d).
                            continue;
                        } else {
                            active.push((feature, distance, value));
                        }
                    }
                    QueryUpdate::Intrusion => {
                        self.mark_invalid(triangle, now);
                    }
                    QueryUpdate::StayExact | QueryUpdate::Unavailable => {}
                }
            }
            active
        });
        if only.is_none() {
            // Each object owns a queue and a prediction limit. Combining both
            // gradients with just one side's distance can repeatedly fire a
            // recursive parent without advancing environment time.
            let sides = hull_callback_sides(a, b, bulk_psi);
            for side in sides {
                let mut checked_hull = false;
                for _ in 0..HULL_DISPATCH_LIMIT {
                    let candidate = self.next_listener(side);
                    let parent = self
                        .parent
                        .is_none_or(|key| key[side] < self.clocks[side].next);
                    if side == 0
                        && b.fixed
                        && self.parent.is_some()
                        && let Some(dispatch) = dispatch.as_deref_mut()
                        && !dispatch.claim_next(
                            b.id,
                            self.parent.filter(|_| parent).map(|p| p[side]),
                            self.parent_tie,
                            candidate.map(|c| self.queued_child(c.0, c.2)),
                        )
                    {
                        break;
                    }
                    if parent && candidate.is_none_or(|c| self.parent_precedes(side, c.0, c.1)) {
                        checked_hull |= self.parent.is_some();
                        if b.fixed
                            && let Some(dispatch) = dispatch.as_ref()
                        {
                            let initial = self
                                .parent
                                .is_none()
                                .then(|| broadphase.map_or(b.id, |bp| bp.fixed_watch_order(b.id)));
                            self.parent_tie = dispatch.parent_tie(now, initial);
                        }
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
                            self.exact_features
                                .retain(|f| self.entries.contains_key(f));
                            active.retain(|(feature, _, _)| self.entries.contains_key(feature));
                            if triangles.len() > self.entries.len() {
                                self.entries.reserve(triangles.len() - self.entries.len());
                            }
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
                                    QueryUpdate::StayExact | QueryUpdate::Unavailable => continue,
                                };
                                let halfspace = normal.map(|normal| Halfspace {
                                    normal,
                                    projection: 0.,
                                    angular: 0.,
                                    length: distance as f32,
                                });
                                if initial || hold_for_revival {
                                    self.serial += 1;
                                    self.entries.insert(
                                        triangle.feature,
                                        Entry {
                                            queued_at: 0,
                                            geometry: triangle,
                                            hull: None,
                                            order: self.serial,
                                            halfspace,
                                            held_for_revival: hold_for_revival,
                                            invalid_at: None,
                                        },
                                    );
                                    self.exact_features.push(triangle.feature);
                                    active.push((triangle.feature, distance, value));
                                } else {
                                    let hull = self.compute_hull(
                                        distance,
                                        threshold,
                                        a,
                                        b,
                                        &halfspace_origin,
                                    );
                                    let mut halfspace = halfspace;
                                    let hull_keys = hull.map(|(keys, angular)| {
                                        if let Some(h) = &mut halfspace {
                                            h.projection =
                                                halfspace_origin.projection_f32(h.normal, false);
                                            h.angular = angular;
                                        }
                                        keys
                                    });
                                    self.serial += 1;
                                    self.entries.insert(
                                        triangle.feature,
                                        Entry {
                                            queued_at: 0,
                                            geometry: triangle,
                                            hull: hull_keys,
                                            order: self.serial,
                                            halfspace,
                                            held_for_revival: false,
                                            invalid_at: None,
                                        },
                                    );
                                    if let Some(keys) = hull_keys {
                                        self.queue_listener(triangle.feature, keys, None);
                                    } else {
                                        self.exact_features.push(triangle.feature);
                                        active.push((triangle.feature, distance, value));
                                    }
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
                        self.parent_order = self.serial;
                        self.parent = Some(self.watcher_keys(now, range));
                        continue;
                    }
                    let Some((_, _, feature, triangle)) = candidate else {
                        break;
                    };
                    checked_hull = true;
                    if self.defer(feature, side, [sa, sb], psi, &halfspace_origin, Some(side)) {
                        continue;
                    }
                    self.pop_top_listener(side, feature);
                    match query(&triangle, QueryOrigin::Retained) {
                        QueryUpdate::Closest(distance, normal, value) => {
                            self.remember(feature, distance, normal);
                            if self.admit(feature, distance, threshold, a, b, &halfspace_origin) {
                                active.push((feature, distance, value));
                            }
                        }
                        QueryUpdate::Intrusion => {
                            self.mark_invalid(triangle, now);
                        }
                        QueryUpdate::StayExact | QueryUpdate::Unavailable => {
                            self.entries.remove(&feature);
                            self.remove_exact_feature(feature);
                        }
                    }
                }
                if checked_hull {
                    if let Some(broadphase) = broadphase {
                        broadphase.note_hull_event([a, b][side].id);
                    } else if !self.external {
                        self.reset_if_needed(side, now);
                        halfspace_origin.clear_clock_caches();
                    }
                }
            }
        }
        if self.external && only.is_none() && active.is_empty() && self.exact_features.is_empty() {
            self.earliest_hull = self.quiet_until();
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
                queued_at: 0,
                geometry: triangle,
                hull: None,
                order: self.serial,
                halfspace: None,
                held_for_revival: false,
                invalid_at: Some(time),
            },
        );
        self.add_exact_feature(triangle.feature);
    }
}
pub(super) fn range(
    a: &Body,
    b: &Body,
    psi: f64,
    sa: (f32, f32, f32, [f32; 3]),
    sb: (f32, f32, f32, [f32; 3]),
) -> [f64; 2] {
    let radius = a.radius().min(b.radius());
    let compute = || {
        let speeds = [sa, sb].map(|s| {
            wide_add(
                wide_add(load(f64::from(s.2)), load(f64::from(s.0))),
                load(1e-19),
            )
        });
        let sum = wide_add(speeds[0], speeds[1]);
        let mut distance = mul(sum, load(f64::from(0.5_f32)));
        let cap = mul(load(radius), load(f64::from(0.9_f32)));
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
    };
    #[cfg(not(feature = "search-proximity-cache"))]
    {
        compute()
    }
    #[cfg(feature = "search-proximity-cache")]
    {
        // A sphere rescan normally visits many static meshes in sequence.
        // Only the smaller radius, PSI duration and two speed components per
        // body enter the expression. Reuse a previous result on bit equality.
        type Entry = ([u64; 2], [u32; 4], [f64; 2]);
        thread_local! {
            static LAST: std::cell::Cell<Option<Entry>> = const { std::cell::Cell::new(None) };
        }
        let geometry = [radius.to_bits(), psi.to_bits()];
        let motion = [sa.0, sa.2, sb.0, sb.2].map(f32::to_bits);
        LAST.with(|last| {
            if let Some((g, m, value)) = last.get()
                && geometry == g
                && motion == m
            {
                return value;
            }
            let value = compute();
            last.set(Some((geometry, motion, value)));
            value
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::PhysicsWorld;
    use super::*;

    #[test]
    fn saturated_surface_query_can_be_admitted_again() {
        let mut queries = Lifecycle::<Triangle>::default();
        let face = |feature| Triangle {
            vertices: [[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            feature,
        };
        queries.mark_invalid(face(1), 0.);
        queries.mark_invalid(face(2), 0.);
        queries.entries.get_mut(&1).unwrap().invalid_at = None;
        assert!(queries.is_exact(1));
        queries.remove_surface_query(1);
        assert!(!queries.contains(1));
        assert_eq!(queries.exact_features, [2]);
        queries.mark_invalid(face(1), 1.);
        assert_eq!(queries.len(), 2);
        assert_eq!(queries.exact_features, [2, 1]);
    }

    #[test]
    fn sibling_checkpoint_restores_both_lifecycle_clocks() {
        let mut saved = Lifecycle::<()>::default();
        saved.clocks = [HullClock::with_id(1), HullClock::with_id(2)];
        let mut worker = saved.clone();
        for side in 0..2 {
            saved.clocks[side].advance(1., 0.25, 2., 1.);
            worker.clocks[side].advance(1., 0.25, 8., 4.);
            assert_eq!(worker.clocks[side].rev, saved.clocks[side].rev);
        }

        worker.restore_from(&saved);
        for side in 0..2 {
            assert_eq!(
                worker.clocks[side].next.to_bits(),
                saved.clocks[side].next.to_bits()
            );
        }
    }

    #[test]
    fn equal_watcher_keys_use_previous_callback_order_at_the_limit() {
        let mut queue = HullDispatch::new(None);
        let tie = |rank| WatchTie {
            inserted: std::cmp::Reverse(7),
            before_overlap: false,
            rank,
        };
        queue.remaining = 1;
        assert!(!queue.claim_ordered(2, 4., tie(101)));
        assert!(!queue.claim_ordered(3, 4., tie(100)));
        assert_eq!(queue.next_mesh(), Some(3));
        assert!(queue.claim_ordered(3, 4., tie(100)));
        assert_eq!(queue.next_mesh(), None);
    }

    #[test]
    fn overlap_scan_inserts_new_parents_between_renewals() {
        let mut batch = HullDispatch::new(Some(2.));
        let initial = batch.parent_tie(10., Some(7));
        assert!(!batch.claim(2, 3.));
        assert!(!batch.claim(1, 1.));
        assert_eq!(batch.next_mesh(), Some(1));
        assert!(batch.claim(1, 1.));
        let before = batch.parent_tie(10., None);
        assert_eq!(batch.next_mesh(), Some(2));
        assert!(batch.claim(2, 3.));
        let after = batch.parent_tie(10., None);
        // Equal keys prepend. The last callback is served first next time.
        assert!(after < initial && initial < before);
        assert_eq!(batch.remaining, HULL_DISPATCH_LIMIT - 3);
    }

    #[test]
    fn later_child_survives_a_tie_with_its_surface_until_dispatch() {
        let mut saved = Lifecycle::<Triangle>::default();
        saved.parent = Some([39.534927, 0.]);
        saved.parent_order = 8;
        let mut replay = Lifecycle::<Triangle>::default();
        replay.restore_from(&saved);
        assert!(replay.parent_precedes(0, 39.534927, 8));
        assert!(!replay.parent_precedes(0, 39.534927, 9));
        assert!(replay.parent_precedes(0, 39.534931, 9));
        assert!(!replay.parent_precedes(0, 39.534924, 7));
    }

    #[test]
    fn exact_refresh_follows_a_hull_callback_at_equal_distance() {
        let mut heap = BinaryHeap::new();
        heap.push(HullListener::new(2, 4., 100, 21));
        heap.push(HullListener::new(1, 4., 150, 20));
        heap.push(HullListener::new(3, 4., 160, 22));
        heap.push(HullListener::new(4, 3., 90, 19));
        let order = std::iter::from_fn(|| heap.pop())
            .map(|e| e.feature)
            .collect::<Vec<_>>();
        assert_eq!(order, [4, 3, 2, 1]);
    }

    #[test]
    fn later_child_on_another_mesh_gets_the_last_slot() {
        let mut batch = HullDispatch::new(None);
        batch.remaining = 1;
        let early = batch.parent_tie(63., None);
        let later = batch.parent_tie(64., None);
        assert!(!batch.claim_next(4, Some(9.), early, None));
        assert!(!batch.claim_next(7, None, WatchTie::default(), Some((9., later))));
        assert_eq!(batch.next_mesh(), Some(7));
        assert!(batch.claim_next(7, None, WatchTie::default(), Some((9., later))));
        assert_eq!(batch.next_mesh(), None);
    }

    #[test]
    fn impact_on_one_core_does_not_commit_the_other_queue() {
        let mut sphere = HullClock::with_id(1);
        let mut partner = HullClock::with_id(2);
        sphere.advance(1., 0.25, 8., 8.);
        partner.advance(1.125, 0.125, 1., 1.);
        assert!(sphere.next() > 1.);
        assert!(!sphere.commits_at(1.125, false));
        assert!(partner.commits_at(1.125, false));
        assert!(sphere.commits_at(1.25, true));
    }

    #[test]
    fn retiring_a_surface_preserves_its_earlier_dispatches() {
        let mut surface = Lifecycle::<()>::default();
        surface.external = true;
        surface.clocks[0] = HullClock::with_id(1);
        surface.parent = Some([5., 0.]);
        let mut clock = HullClock::with_id(1);
        clock.resets = Some(Arc::new(vec![(-2., 0.)]));
        let mut batch = HullDispatch::new(Some(4.));
        batch.remaining = 3;
        let count = surface.visit_listeners_before(&clock, 4., 3, |k| batch.reserve_terminal(k));
        assert_eq!(count, 1);
        assert_eq!(surface.listeners_before(&clock, 3., 3), 0);
        assert!(!batch.claim(7, 2.));
        assert!(!batch.claim(8, 5.));
        assert_eq!(batch.next_mesh(), Some(7));
        assert!(batch.claim(7, 2.));
        assert_eq!(batch.next_mesh(), Some(8));
        assert!(!batch.claim(8, 5.));
        assert!(!batch.overlap_pending());
        assert_eq!(batch.remaining, 0);
    }

    #[test]
    fn terminal_retired_during_overlap_still_costs_one_dispatch() {
        let mut batch = HullDispatch::new(Some(7.));
        batch.remaining = 2;
        batch.reserve_terminal(6.);
        assert!(!batch.claim(4, 8.));
        assert_eq!(batch.next_mesh(), Some(4));
        assert!(!batch.claim(4, 8.));
        assert!(!batch.overlap_pending());
        assert_eq!(batch.remaining, 0);
    }

    #[test]
    fn pending_box_shares_the_spheres_budget_with_road_queries() {
        let mut batch = HullDispatch::new(None);
        assert!(!batch.claim_terminal(3, 9.));
        assert!(!batch.claim(2, 8.));
        assert_eq!(batch.next_mesh(), Some(2));
        for _ in 0..HULL_DISPATCH_LIMIT {
            assert!(batch.claim(2, 8.));
        }
        assert_eq!(batch.next_mesh(), None);
        let mut fresh = HullDispatch::new(None);
        assert!(!fresh.claim_terminal(3, 9.));
        assert_eq!(fresh.next_mesh(), Some(3));
        assert!(fresh.claim_terminal(3, 9.));
        assert_eq!(fresh.remaining, HULL_DISPATCH_LIMIT - 1);
    }

    #[test]
    fn terminal_listener_and_mesh_share_the_last_slot() {
        let mut batch = HullDispatch::new(Some(4.));
        batch.remaining = 2;
        batch.reserve_terminal(2.);
        assert!(!batch.claim(7, 1.));
        assert_eq!(batch.next_mesh(), Some(7));
        assert!(batch.claim(7, 1.));
        assert!(!batch.claim(7, 3.));
        assert_eq!(batch.next_mesh(), None);
        assert!(batch.overlap_pending());

        let mut batch = HullDispatch::new(Some(1.));
        batch.remaining = 1;
        batch.reserve_terminal(2.);
        assert_eq!(batch.next_mesh(), None);
        assert!(!batch.overlap_pending());
        assert_eq!(batch.remaining, 0);
    }

    #[test]
    fn preflight_stops_at_parent_and_respects_clock_reset() {
        let mut life = Lifecycle::<()>::default();
        life.external = true;
        life.clocks[0] = HullClock::with_id(3);
        life.parent = Some([8., 0.]);
        for n in 0..6 {
            life.entries.insert(
                n,
                Entry {
                    queued_at: 0,
                    geometry: (),
                    hull: Some([5. + n as f32, 0.]),
                    order: n as u64,
                    halfspace: None,
                    held_for_revival: false,
                    invalid_at: None,
                },
            );
        }
        life.invalidate_listeners();
        let mut clock = HullClock::with_id(3);
        clock.resets = Some(Arc::new(vec![(-5., 0.)]));
        assert_eq!(life.terminal_key(0, &clock), Some(0.));
        assert_eq!(life.listeners_before(&clock, 3., 10), 3);
        assert_eq!(life.listeners_before(&clock, 9., 10), 4);
        let mut keys = Vec::new();
        life.visit_listeners_before(&clock, 9., 10, |k| keys.push(k));
        keys.sort_unstable_by(f32::total_cmp);
        assert_eq!(keys, [0., 1., 2., 3.]);
        assert_eq!(life.listeners_before(&clock, 9., 2), 2);
        assert_eq!(life.listeners_before(&clock, 9., 0), 0);
        assert_eq!(life.parent.unwrap()[0], 8.);
    }

    #[test]
    fn overlap_watcher_survives_an_exhausted_dispatch() {
        let mut queue = HullDispatch::new(Some(5.));
        assert!(!queue.claim(1, 4.));
        assert_eq!(queue.next_mesh(), Some(1));
        for _ in 0..HULL_DISPATCH_LIMIT {
            assert!(queue.claim(1, 4.));
        }
        assert!(queue.overlap_pending());
        let mut next = HullDispatch::new(queue.overlap);
        assert!(!next.claim(1, 6.));
        assert_eq!(next.next_mesh(), Some(1));
        assert!(next.claim(1, 6.));
        assert_eq!(next.remaining, HULL_DISPATCH_LIMIT - 2);
        assert!(!next.overlap_pending());
    }

    #[test]
    fn static_mesh_listeners_share_one_sphere_dispatch_limit() {
        let mut queue = HullDispatch::new(Some(1.5));
        assert!(!queue.claim(1, 2.0));
        assert!(!queue.claim(2, 1.0));
        assert_eq!(queue.next_mesh(), Some(2));
        assert!(queue.claim(2, 1.0));
        assert!(!queue.claim(2, 3.0));
        assert_eq!(queue.next_mesh(), Some(1));
        // The overlap watcher between keys 1 and 2 takes the second slot.
        for _ in 0..100 {
            assert!(queue.claim(1, 2.0));
        }
        assert!(!queue.claim(1, 2.0));
        assert_eq!(queue.next_mesh(), None);
    }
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
    fn terminal_refresh_spills_the_gap_before_deciding_hull_membership() {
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
        let mut terminal = Lifecycle::default();
        let update = |terminal: &mut Lifecycle<()>, distance, allow, plane| {
            terminal.update_terminal(
                world.query_context(),
                world.body(1).unwrap(),
                world.body(2).unwrap(),
                allow,
                || {
                    Some(Closest {
                        a: polyhedron::Feature::Point([0.; 3]),
                        b: polyhedron::Feature::Point([0.; 3]),
                        points: [[0.; 3]; 2],
                        distance,
                        first: 0,
                        plane,
                    })
                },
            )
        };
        assert!(update(&mut terminal, 0., true, None).is_some());
        let normal = [0., 1., 0.];
        let gap = super::super::COLLISION_DISTANCE.next_up();
        assert!(update(&mut terminal, gap, true, Some(normal)).is_some());
        assert_eq!(terminal.entries[&0].order, 2);
        assert_eq!(
            terminal.entries[&0].halfspace.as_ref().unwrap().normal,
            normal
        );
        assert_eq!(terminal.exact_features, [0]);
        let outside = f64::from(0.01_f32.next_up());
        assert!(update(&mut terminal, outside, false, None).is_none());
        assert_eq!(terminal.entries[&0].order, 2);
        assert!(terminal.is_exact(0));
        assert!(update(&mut terminal, outside, true, None).is_none());
        assert!(terminal.entries[&0].hull.is_some());
        assert!(terminal.exact_features.is_empty());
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
                    queued_at: 0,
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
            UpdateQuery {
                now: 0.,
                psi: world.psi,
                horizon: world.psi,
                bulk_psi: true,
                a: world.body(1).unwrap(),
                b: world.body(2).unwrap(),
                surface: &surface,
                only: None,
                reciprocal_hull: None,
                broadphase: None,
            },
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
    fn simultaneous_convex_revival_retains_the_initial_exact_query_until_psi() {
        let (_, hull, _) = two_surfaces();
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for id in [1, 2] {
            world
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters::default(),
                    shape: Shape::Convex(hull.clone()),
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
        }
        let psi = world.psi;
        world
            .broadphase
            .prepare(&world.bodies, &world.movable_ids, 0., psi, psi);
        assert!(!world.broadphase.contains(1, 2));
        let now = 0.5 * psi;
        for id in [1, 2] {
            world.wake(id).unwrap();
        }
        world
            .broadphase
            .prepare(&world.bodies, &world.movable_ids, now, psi, psi - now);
        let (a, b) = (world.body(1).unwrap(), world.body(2).unwrap());
        assert!(!a.sleeping && !b.sleeping);
        let mut life = Lifecycle::default();
        let mut visited = 0;
        for (time, bulk, exact) in [(now, false, true), (psi, true, false)] {
            let result = life.update_terminal_for_pair(
                &world.broadphase,
                time,
                psi,
                a,
                b,
                bulk,
                None,
                || {
                    visited += 1;
                    Some(Closest {
                        a: polyhedron::Feature::Point([0.; 3]),
                        b: polyhedron::Feature::Point([0.; 3]),
                        points: [[0.; 3]; 2],
                        distance: 0.5,
                        first: 0,
                        plane: None,
                    })
                },
            );
            assert!(result.is_none());
            assert_eq!(life.is_exact(0), exact);
        }
        assert_eq!(visited, 2);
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

    fn two_surfaces() -> (PhysicsWorld, Arc<CollisionMesh>, Arc<CollisionMesh>) {
        let hull = Arc::new(
            CollisionMesh::new(
                &[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
                &[[0, 2, 1], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
            )
            .unwrap(),
        );
        let mesh = Arc::new(
            CollisionMesh::new(
                &[[-3., -0.001, -3.], [0., -0.001, 3.], [3., -0.001, -3.]],
                &[[0, 1, 2]],
            )
            .unwrap(),
        );
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for (id, shape, fixed) in [
            (1, Shape::Convex(hull.clone()), false),
            (2, Shape::TriangleMesh(mesh.clone()), true),
            (3, Shape::TriangleMesh(mesh.clone()), true),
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
        (world, hull, mesh)
    }

    #[test]
    fn surface_insertion_order_spans_different_meshes() {
        let (world, hull, mesh) = two_surfaces();
        let mut features = Default::default();
        let mut poly_serial = 1;
        let mut surface_serial = 0;
        let orders = [3, 2].map(|id| {
            let mut query = Lifecycle::default();
            let mut rescues = Vec::new();
            let mut keep_events = Vec::new();
            let mut state = SurfaceSweepState {
                poly_features: &mut features,
                poly_serial: &mut poly_serial,
                surface_serial: &mut surface_serial,
                rescues: &mut rescues,
                keep_events: &mut keep_events,
                dispatch: None,
            };
            query.update(
                world.query_context(),
                SurfacePair {
                    a: world.body(1).unwrap(),
                    hull: &hull,
                    b: world.body(id).unwrap(),
                    surface: &mesh,
                },
                None,
                &mut state,
            );
            query.entries[&mesh.triangles()[0].feature].order
        });
        assert!(orders[0] < orders[1]);
    }

    #[test]
    fn convex_child_and_parent_on_different_meshes_share_the_last_slot() {
        let (world, hull, mesh) = two_surfaces();
        let mut child = Lifecycle::default();
        let mut parent = Lifecycle::default();
        for life in [&mut child, &mut parent] {
            life.started = true;
            life.external = true;
            life.clocks[0].next = 0.01;
        }
        let triangle = mesh.triangles()[0];
        child.parent = Some([1., 1.]);
        child.entries.insert(
            triangle.feature,
            Entry {
                queued_at: 0,
                geometry: triangle,
                hull: Some([0.003, 1.]),
                order: 0,
                halfspace: None,
                held_for_revival: false,
                invalid_at: None,
            },
        );
        let due = [0.008, 1.];
        parent.parent = Some(due);
        let visit = |life: &mut Lifecycle, id, batch: &mut HullDispatch| {
            life.update_with(
                UpdateQuery {
                    now: 0.,
                    psi: world.psi,
                    horizon: world.psi,
                    bulk_psi: true,
                    a: world.body(1).unwrap(),
                    b: world.body(id).unwrap(),
                    surface: &mesh,
                    only: None,
                    reciprocal_hull: Some(&hull),
                    broadphase: None,
                },
                Some(batch),
                |_, _| QueryUpdate::Closest(0.001, Some([0., -1., 0.]), ()),
            )
        };

        // Evaluating the later parent first must not let it spend the slot.
        let mut batch = HullDispatch::new(None);
        batch.remaining = 1;
        assert!(visit(&mut parent, 2, &mut batch).is_empty());
        assert!(visit(&mut child, 3, &mut batch).is_empty());
        assert_eq!(batch.next_mesh(), Some(3));
        assert_eq!(visit(&mut child, 3, &mut batch).len(), 1);
        assert_eq!(batch.next_mesh(), None);
        assert_eq!(parent.parent, Some(due));

        let mut next = HullDispatch::new(None);
        assert!(visit(&mut parent, 2, &mut next).is_empty());
        assert_eq!(next.next_mesh(), Some(2));
        visit(&mut parent, 2, &mut next);
        assert_ne!(parent.parent, Some(due));
        assert_eq!(next.remaining, HULL_DISPATCH_LIMIT - 1);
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
                UpdateQuery {
                    now,
                    psi: 0.02,
                    horizon: 0.01,
                    bulk_psi,
                    a,
                    b,
                    surface: &mesh,
                    only,
                    reciprocal_hull: None,
                    broadphase: None,
                },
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
            UpdateQuery {
                now: 0.020,
                psi: 0.02,
                horizon: 0.02,
                bulk_psi: true,
                a,
                b,
                surface: &mesh,
                only: None,
                reciprocal_hull: None,
                broadphase: None,
            },
            None,
            |_, _| QueryUpdate::Closest(0.2, Some([0., -1., 0.]), ()),
        );
        assert!(rows.is_empty());
        assert!(!queued.is_exact(feature));

        let mut retained = Lifecycle::default();
        let mut query = |now, distance, bulk_psi, only| {
            let rows = retained.update_with(
                UpdateQuery {
                    now,
                    psi: 0.02,
                    horizon: 0.01,
                    bulk_psi,
                    a,
                    b,
                    surface: &mesh,
                    only,
                    reciprocal_hull: None,
                    broadphase: None,
                },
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
        lifecycle.synchronize([&clock_a, &clock_b]);
        lifecycle.parent = Some([10.0, 10.0]);
        // Swapping sides (5 resets -> 2 resets on side 0) must reset cached
        // hull keys rather than panicking with an out-of-bounds slice.
        lifecycle.synchronize([&clock_b, &clock_a]);
        assert!(lifecycle.parent.is_none());
        assert_eq!(lifecycle.clocks[0].resets().len(), 2);
        assert_eq!(lifecycle.clocks[1].resets().len(), 5);
    }

    #[test]
    fn certified_f64_fast_paths_match_extended_bit_for_bit() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed as f64) / (u64::MAX as f64)
        };
        // 1. HullClock::advance vs advance_slow
        for _ in 0..2000 {
            let prev = next() * 500.0;
            let now = prev + next() * 0.05;
            let horizon = next() * 0.02;
            let speed = next() * 30.0;
            let center_speed = (next() * speed) as f32;
            let base = HullClock {
                time: Some(prev),
                gradient: (next() * 20.0) as f32,
                center_gradient: (next() * 20.0) as f32,
                progress: (next() * 100.0) as f32,
                center_progress: (next() * 100.0) as f32,
                next: (next() * 100.0) as f32,
                ..Default::default()
            };
            let mut fast = base.clone();
            let mut slow = base;
            fast.advance(now, horizon, speed, center_speed);
            slow.advance_slow(now, horizon as f32, speed, center_speed);
            assert_eq!(fast.gradient.to_bits(), slow.gradient.to_bits());
            assert_eq!(fast.progress.to_bits(), slow.progress.to_bits());
            assert_eq!(
                fast.center_progress.to_bits(),
                slow.center_progress.to_bits()
            );
            assert_eq!(fast.next.to_bits(), slow.next.to_bits());
            // watcher_key vs watcher_key_slow
            let dist = next() * 5.0;
            assert_eq!(
                fast.watcher_key(now + 0.005, dist).to_bits(),
                fast.watcher_key_slow(now + 0.005, dist).to_bits()
            );
        }
        // 2. HalfspaceOrigin::projection_f32 vs store_single(projection)
        for _ in 0..2000 {
            let a = [next() * 200. - 100., next() * 200. - 100., next() * 200. - 100.];
            let b = [next() * 200. - 100., next() * 200. - 100., next() * 200. - 100.];
            let normal = unit([next() * 2. - 1., next() * 2. - 1., next() * 2. - 1.]);
            let origin = HalfspaceOrigin::new([&a, &b], 1.0, 0);
            for hull_cb in [false, true] {
                assert_eq!(
                    origin.projection_f32(normal, hull_cb).to_bits(),
                    store_single(origin.projection(normal, hull_cb)).to_bits()
                );
            }
            // 3. exact_threshold vs exact_threshold_slow
            let psi = 1. / 66.;
            let sa = ((next() * 25.) as f32, 0., (next() * 25.) as f32, [0.; 3]);
            let sb = ((next() * 25.) as f32, 0., (next() * 25.) as f32, [0.; 3]);
            assert_eq!(
                exact_threshold(psi, sa, sb).to_bits(),
                exact_threshold_slow(psi, sa, sb).to_bits()
            );
            assert_eq!(
                exact_threshold(psi, sa, (0., 0., 0., [0.; 3])).to_bits(),
                exact_threshold_slow(psi, sa, (0., 0., 0., [0.; 3])).to_bits()
            );
        }
        // 4. HalfspaceOrigin::insertion_f64 / callback_f64 vs Extended
        let mut ins_hits = 0usize;
        let mut cb_hits = 0usize;
        let mut bulk_fixed_total = 0usize;
        let mut bulk_fixed_hits = 0usize;
        for i in 0..2000 {
            let t0 = next() * 500.0;
            let now = if i % 2 == 0 { t0 } else { t0 + next() * 0.02 };
            let c0 = HullClock {
                time: Some(t0),
                gradient: (next() * 25.0) as f32,
                center_gradient: (next() * 20.0) as f32,
                progress: (next() * 100.0) as f32,
                center_progress: if i % 7 == 0 {
                    0.0
                } else {
                    (next() * 100.0) as f32
                },
                ..Default::default()
            };
            let c1 = if i % 3 == 0 {
                HullClock {
                    time: Some(now),
                    ..Default::default()
                }
            } else {
                HullClock {
                    time: Some(if i % 5 == 0 { now } else { t0 - next() * 0.01 }),
                    gradient: (next() * 15.0) as f32,
                    center_gradient: (next() * 12.0) as f32,
                    progress: (next() * 50.0) as f32,
                    center_progress: (next() * 50.0) as f32,
                    ..Default::default()
                }
            };
            let clocks = [c0, c1];
            let a = [1.0, 2.0, 3.0];
            let b = [4.0, 5.0, 6.0];
            let is_bulk_fixed = i % 2 == 0 && i % 3 == 0;
            for first_synapse in [0, 1] {
                let origin = HalfspaceOrigin::new([&a, &b], now, first_synapse);
                if is_bulk_fixed {
                    bulk_fixed_total += 1;
                }
                if let Some((pf, pe, ang_fast)) = origin.insertion_f64(&clocks) {
                    ins_hits += 1;
                    if is_bulk_fixed {
                        bulk_fixed_hits += 1;
                    }
                    let (p_ext, ang_ext) = origin.insertion_ext(&clocks);
                    assert_eq!(ang_fast.to_bits(), ang_ext.to_bits());
                    for side in 0..2 {
                        let p_exact = store_double(p_ext[side]);
                        assert!(
                            (pf[side] - p_exact).abs() <= pe[side] + p_exact.abs() * 1e-13 + 1e-300
                        );
                    }
                }
                if let Some((pf, pe, ang_fast)) = origin.callback_f64(&clocks) {
                    cb_hits += 1;
                    let (p_ext, _, ang_ext) = origin.callback_ext(&clocks);
                    assert_eq!(ang_fast.to_bits(), ang_ext.to_bits());
                    for side in 0..2 {
                        let p_exact = store_double(p_ext[side]);
                        assert!(
                            (pf[side] - p_exact).abs() <= pe[side] + p_exact.abs() * 1e-13 + 1e-300
                        );
                    }
                }
            }
        }
        assert_eq!(bulk_fixed_hits, bulk_fixed_total);
        assert!(ins_hits > 3300, "ins_hits={ins_hits}");
        assert!(cb_hits > 3800, "cb_hits={cb_hits}");
        // 5. f32_total_order_key matches f32::total_cmp for all non-NaN floats
        let samples = [
            f32::NEG_INFINITY,
            -1e20,
            -1.0,
            -f32::MIN_POSITIVE,
            -f32::from_bits(1),
            -0.0,
            0.0,
            f32::from_bits(1),
            f32::MIN_POSITIVE,
            1.0,
            1e20,
            f32::INFINITY,
        ];
        for &x in &samples {
            assert_eq!(HullListener::new(0, x, 0, 0).key().to_bits(), x.to_bits());
            for &y in &samples {
                assert_eq!(
                    f32_total_order_key(x).cmp(&f32_total_order_key(y)),
                    x.total_cmp(&y)
                );
            }
        }
    }
}
