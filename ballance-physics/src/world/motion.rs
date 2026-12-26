//! Per-core PSI anchors. Sampling never integrates a fraction of a render tick.
use super::{Body, BodyParameters, math::*};
use crate::numerics::mul;
use crate::{
    Result,
    numerics::{
        Extended, add_scaled_double, add_scaled_double_f64, load, reciprocal_single,
        sub_double_spilled,
    },
    rotation::{AngularSpeedLimit, Rotation},
};
use std::cell::Cell;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Copy, Debug)]
struct CachedObjectPose {
    time_code: u64,
    time: f64,
    pose: (V, M),
}

/// Lock-free snapshot of a body's interior-mutable pose caches, stored alongside
/// an immutable `PhysicsCheckpoint` so concurrent restores never contend on
/// `Mutex::lock()` across threads.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct MotionCacheSnapshot {
    object_cache: Option<CachedObjectPose>,
    sampled_pose: Option<(u64, (V, M))>,
}

impl MotionCacheSnapshot {
    pub(super) fn same_bits(&self, other: &Self) -> bool {
        let same_pose = |(pa, ma): (V, M), (pb, mb): (V, M)| {
            pa.map(f64::to_bits) == pb.map(f64::to_bits)
                && ma.map(|r| r.map(f64::to_bits)) == mb.map(|r| r.map(f64::to_bits))
        };
        let obj_eq = match (self.object_cache, other.object_cache) {
            (None, None) => true,
            (Some(a), Some(b)) => {
                a.time_code == b.time_code
                    && a.time.to_bits() == b.time.to_bits()
                    && same_pose(a.pose, b.pose)
            }
            _ => false,
        };
        let sample_eq = match (self.sampled_pose, other.sampled_pose) {
            (None, None) => true,
            (Some((ta, pa)), Some((tb, pb))) => ta == tb && same_pose(pa, pb),
            _ => false,
        };
        obj_eq && sample_eq
    }
}

#[derive(Debug)]
struct ObjectPoseCache {
    clock: Arc<AtomicU64>,
    value: Cell<Option<CachedObjectPose>>,
}

impl Clone for ObjectPoseCache {
    fn clone(&self) -> Self {
        Self {
            clock: Arc::clone(&self.clock),
            value: Cell::new(self.value.get()),
        }
    }
}

pub(super) type CollisionSpeeds = (f32, f32, f32, [f32; 3]);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CollisionSpeedInput {
    velocity: [u32; 3],
    delta: [u64; 3],
    basis_revision: u64,
    inverse_duration: u32,
    surface_deviation: u32,
}

#[derive(Debug, Default)]
struct CollisionSpeedCache(Cell<Option<(CollisionSpeedInput, CollisionSpeeds)>>);

impl Clone for CollisionSpeedCache {
    fn clone(&self) -> Self {
        Self(Cell::new(self.0.get()))
    }
}

// A geometry probe may reuse a pure interpolation without publishing it as
// an IVP object pose (which has a separate event-time lifetime).
#[derive(Debug, Default)]
struct SampledPose(Cell<Option<(u64, (V, M))>>);

impl Clone for SampledPose {
    fn clone(&self) -> Self {
        Self(Cell::new(self.0.get()))
    }
}

pub(super) struct PreImpactPose {
    next_orientation: [f64; 4],
    core_angular: [f32; 3],
    orientation: [f64; 4],
    angular_velocity: [f32; 3],
    published_angular: [f32; 3],
    pub sleeping: bool,
}

#[derive(Debug, Clone)]
pub(super) struct Motion {
    position: V,
    velocity: [f32; 3],
    time: f64,
    started: bool,
    // core+0x70 stores the f32 reciprocal, read by the interpolation
    // entry points at 0x10009d8d and 0x10018b15.
    inverse_duration: f32,
    rotation: Rotation,
    published_angular: [f32; 3],
    angular_publish_pending: bool,
    publication_basis: Option<([u64; 4], M)>,
    pub(super) core_position: V,
    pub(super) impact_velocity_change: [f32; 3],
    pub(super) impact_angular_change: [f32; 3],
    object_cache: ObjectPoseCache,
    collision_speeds: CollisionSpeedCache,
    sampled_pose: SampledPose,
    published_sample_time: Option<u64>,
    orientation_sample_pending: Option<f64>,
}
impl Motion {
    pub(super) fn rebase_clock(&mut self, old_time: f64) {
        self.time = (self.time - old_time).min(0.);
        self.object_cache.value.set(None);
        self.sampled_pose.0.set(None);
        self.published_sample_time = None;
        self.orientation_sample_pending = None;
    }

    pub(super) fn rebind_pose_clock(&mut self, clock: &Arc<AtomicU64>) {
        self.object_cache.clock = Arc::clone(clock);
    }

    pub(super) fn same_bits(&self, other: &Self) -> bool {
        self.position.map(f64::to_bits) == other.position.map(f64::to_bits)
            && self.velocity.map(f32::to_bits) == other.velocity.map(f32::to_bits)
            && self.time.to_bits() == other.time.to_bits()
            && self.started == other.started
            && self.inverse_duration.to_bits() == other.inverse_duration.to_bits()
            && self.rotation.same_bits(&other.rotation)
            && self.published_angular.map(f32::to_bits) == other.published_angular.map(f32::to_bits)
            && self.angular_publish_pending == other.angular_publish_pending
            && self.core_position.map(f64::to_bits) == other.core_position.map(f64::to_bits)
            && self.impact_velocity_change.map(f32::to_bits)
                == other.impact_velocity_change.map(f32::to_bits)
            && self.impact_angular_change.map(f32::to_bits)
                == other.impact_angular_change.map(f32::to_bits)
            && self.published_sample_time == other.published_sample_time
            && self.orientation_sample_pending.map(f64::to_bits)
                == other.orientation_sample_pending.map(f64::to_bits)
            && self.publication_basis.map(|(q, _)| q) == other.publication_basis.map(|(q, _)| q)
            && match (self.collision_speeds.0.get(), other.collision_speeds.0.get()) {
                (None, None) => true,
                (Some((ia, _)), Some((ib, _))) => ia == ib,
                _ => false,
            }
    }

    pub(super) fn same_fixed_anchors(&self, other: &Self) -> bool {
        self.position.map(f64::to_bits) == other.position.map(f64::to_bits)
            && self.velocity.map(f32::to_bits) == other.velocity.map(f32::to_bits)
            && self.time.to_bits() == other.time.to_bits()
            && self.started == other.started
            && self.inverse_duration.to_bits() == other.inverse_duration.to_bits()
            && self.core_position.map(f64::to_bits) == other.core_position.map(f64::to_bits)
            && self.published_angular.map(f32::to_bits) == other.published_angular.map(f32::to_bits)
            && self.published_sample_time == other.published_sample_time
            && self.orientation_sample_pending.map(f64::to_bits)
                == other.orientation_sample_pending.map(f64::to_bits)
            && self.publication_basis.map(|(q, _)| q) == other.publication_basis.map(|(q, _)| q)
    }

    pub(super) fn snapshot_caches(&self) -> MotionCacheSnapshot {
        debug_assert!(self.orientation_sample_pending.is_none());
        MotionCacheSnapshot {
            object_cache: self.object_cache.value.get(),
            sampled_pose: self.sampled_pose.0.get(),
        }
    }

    #[inline]
    pub(super) fn restore_caches_from(
        &mut self,
        clock: &Arc<AtomicU64>,
        cached: MotionCacheSnapshot,
    ) {
        if !Arc::ptr_eq(&self.object_cache.clock, clock) {
            self.object_cache.clock = Arc::clone(clock);
        }
        self.object_cache.value.set(cached.object_cache);
        self.sampled_pose.0.set(cached.sampled_pose);
    }

    pub(super) fn clone_with_pose_clock(
        &self,
        clock: &Arc<AtomicU64>,
        cached: MotionCacheSnapshot,
    ) -> Self {
        let Self {
            position,
            velocity,
            time,
            started,
            inverse_duration,
            rotation,
            published_angular,
            angular_publish_pending,
            publication_basis,
            core_position,
            impact_velocity_change,
            impact_angular_change,
            object_cache: _,
            collision_speeds,
            sampled_pose: _,
            published_sample_time,
            orientation_sample_pending,
        } = self;
        Self {
            position: *position,
            velocity: *velocity,
            time: *time,
            started: *started,
            inverse_duration: *inverse_duration,
            rotation: *rotation,
            published_angular: *published_angular,
            angular_publish_pending: *angular_publish_pending,
            publication_basis: *publication_basis,
            core_position: *core_position,
            impact_velocity_change: *impact_velocity_change,
            impact_angular_change: *impact_angular_change,
            object_cache: ObjectPoseCache {
                clock: Arc::clone(clock),
                value: Cell::new(cached.object_cache),
            },
            collision_speeds: CollisionSpeedCache(Cell::new(collision_speeds.0.get())),
            sampled_pose: SampledPose(Cell::new(cached.sampled_pose)),
            published_sample_time: *published_sample_time,
            orientation_sample_pending: *orientation_sample_pending,
        }
    }

    pub(super) fn restore_from(
        &mut self,
        source: &Self,
        clock: &Arc<AtomicU64>,
        cached: Option<MotionCacheSnapshot>,
    ) {
        self.position = source.position;
        self.velocity = source.velocity;
        self.time = source.time;
        self.started = source.started;
        self.inverse_duration = source.inverse_duration;
        self.rotation = source.rotation;
        self.published_angular = source.published_angular;
        self.angular_publish_pending = source.angular_publish_pending;
        self.publication_basis = source.publication_basis;
        self.core_position = source.core_position;
        self.impact_velocity_change = source.impact_velocity_change;
        self.impact_angular_change = source.impact_angular_change;
        if !Arc::ptr_eq(&self.object_cache.clock, clock) {
            self.object_cache.clock = Arc::clone(clock);
        }
        let caches = cached.unwrap_or_else(|| source.snapshot_caches());
        self.object_cache.value.set(caches.object_cache);
        self.collision_speeds.0.set(source.collision_speeds.0.get());
        self.sampled_pose.0.set(caches.sampled_pose);
        self.published_sample_time = source.published_sample_time;
        self.orientation_sample_pending = source.orientation_sample_pending;
    }

    pub fn new(
        body: &BodyParameters,
        inertia: [f32; 3],
        radius: f32,
        duration: f64,
        pose_clock: Arc<AtomicU64>,
    ) -> Self {
        let mut rotation =
            Rotation::from_parameters(body.mass, body.orientation, [0.; 3], Some(inertia), radius);
        // IVP initializes the core velocity words to positive zero after
        // building its frame (0x1000a195–0x1000a1a5). A zero initial
        // velocity does not go through a world-to-core projection.
        if body.angular_velocity != [0.; 3] {
            rotation.replace_velocity(super::impact::project(
                rotation.cached_matrix(),
                body.angular_velocity,
                true,
            ));
        }
        Self {
            position: body.position,
            velocity: body.velocity,
            time: 0.,
            started: false,
            inverse_duration: reciprocal_single(duration),
            rotation,
            published_angular: body.angular_velocity,
            angular_publish_pending: false,
            publication_basis: None,
            core_position: body.position,
            impact_velocity_change: [0.; 3],
            impact_angular_change: [0.; 3],
            object_cache: ObjectPoseCache {
                clock: pose_clock,
                value: Cell::new(None),
            },
            collision_speeds: Default::default(),
            sampled_pose: Default::default(),
            published_sample_time: None,
            orientation_sample_pending: None,
        }
    }
    pub fn core_angular(&self) -> [f32; 3] {
        self.rotation.progress().angular_velocity
    }
    pub(super) fn inertia(&self) -> [f32; 3] {
        self.rotation.progress().inertia
    }
    pub fn core_matrix(&self) -> M {
        self.rotation.cached_matrix()
    }
    pub(super) fn cache_fixed_basis(&mut self, orientation: [f64; 4]) -> Result<()> {
        // update_cache_object takes the interpolation path when environment
        // time has advanced past the core's creation anchor (0x10018b0e).
        // Equal anchors eliminate the time term, but not the normalisation
        // in set_interpolate_smoothly. Keep the unmodified core orientation.
        let sample = self.rotation.sample_with_f64_elapsed(0., self.inverse_duration)?;
        self.cache_publication_basis(orientation, crate::rotation::matrix(sample));
        Ok(())
    }
    pub(super) fn cache_publication_basis(&mut self, orientation: [f64; 4], basis: M) {
        self.publication_basis = Some((orientation.map(f64::to_bits), basis));
    }
    pub(super) fn publication_basis(&self, orientation: [f64; 4]) -> M {
        if let Some((bits, basis)) = &self.publication_basis
            && *bits == orientation.map(f64::to_bits)
        {
            return *basis;
        }
        crate::rotation::matrix(orientation)
    }
    #[inline]
    pub(super) fn pending_orientation_time(&self) -> Option<f64> {
        self.orientation_sample_pending
    }
    #[cold]
    pub(super) fn deferred_direct_basis(&self, time: f64) -> M {
        let anchor = LinearAnchor {
            time: self.time,
            velocity: self.velocity,
            position: self.position,
        };
        let orientation = if let Some(dt) = anchor.exact_f64_elapsed(time) {
            self.rotation
                .sample_with_f64_elapsed(dt, self.inverse_duration)
                .expect("finite deferred orientation time")
        } else {
            let elapsed = load(time) - load(anchor.time);
            self.rotation
                .sample(elapsed, self.inverse_duration, false)
                .expect("finite deferred orientation time")
        };
        self.publication_basis(orientation)
    }
    pub(super) fn next_orientation(&self) -> [f64; 4] {
        self.rotation.next_orientation()
    }
}

pub(super) struct LinearAnchor {
    pub time: f64,
    pub velocity: [f32; 3],
    pub position: V,
}

impl LinearAnchor {
    #[inline]
    fn exact_f64_elapsed(&self, time: f64) -> Option<f64> {
        if !time.is_finite() || time < 0. || self.time < 0. {
            return None;
        }
        if self.time == 0. {
            return (time.to_bits() != (-0.0_f64).to_bits()).then_some(time);
        }
        let (lo, hi) = if time <= self.time {
            (time, self.time)
        } else {
            (self.time, time)
        };
        (lo >= hi * 0.5).then_some(time - self.time)
    }

    #[inline]
    fn elapsed_at(&self, time: f64) -> Extended {
        // calc_at_matrix (0x10009daa) and update_cache_object (0x10018b46)
        // keep the time difference on the x87 stack for all three FMULs.
        // Nearby nonnegative clock values subtract exactly in binary64 (Sterbenz).
        if let Some(dt) = self.exact_f64_elapsed(time) {
            load(dt)
        } else {
            load(time) - load(self.time)
        }
    }

    #[inline]
    fn position_after(&self, elapsed: Extended) -> V {
        std::array::from_fn(|i| add_scaled_double(self.position[i], self.velocity[i], elapsed))
    }

    #[inline]
    pub fn position_at(&self, time: f64) -> V {
        if let Some(dt) = self.exact_f64_elapsed(time) {
            return std::array::from_fn(|i| {
                add_scaled_double_f64(self.position[i], self.velocity[i], dt)
            });
        }
        self.position_after(self.elapsed_at(time))
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct IntegrationState {
    pub mass: f32,
    pub inverse_mass: f32,
    pub inertia: [f32; 3],
    pub inverse_inertia: [f32; 3],
    pub angular_velocity_core: [f32; 3],
    pub velocity: [f32; 3],
    pub angular_velocity_change_core: [f32; 3],
    pub velocity_change: [f32; 3],
    pub last_psi_orientation: [f64; 4],
    pub next_psi_orientation: [f64; 4],
    pub last_psi_position: V,
    pub interpolation_velocity: [f32; 3],
    pub inverse_interpolation_duration: f32,
    pub last_psi_time: f64,
    pub last_psi_matrix: M,
}
impl Body {
    #[inline]
    pub(super) fn linear_anchor(&self) -> LinearAnchor {
        // The collision samplers read the translation anchor, trajectory
        // speed and timestamp directly (ivp_real_object, 0x10009daa).
        LinearAnchor {
            time: self.motion.time,
            velocity: self.motion.velocity,
            position: self.motion.position,
        }
    }

    pub(super) fn object_pose(&self, time: f64) -> (V, M) {
        self.query_pose(time, true)
    }
    pub(super) fn query_pose(&self, time: f64, cache_result: bool) -> (V, M) {
        // Physics_RT's object cache derives fixed poses from the same core
        // anchors on every query (ivp_cache_object.cxx, 0x10018bba).
        // The direct basis is already cached for Rust-owned fixed bodies.
        if self.fixed && self.driver_pose.is_none() {
            return self.pose_at(time);
        }
        let samples = &self.motion.object_cache;
        let time_code = samples.clock.load(Ordering::Relaxed);
        // get_cache_object reads the environment time code (0x1001a1cd).
        // An anchor commit keeps its sampled pose within the current event.
        // The numeric time also distinguishes Rust's off-time probes.
        if let Some(cached) = samples.value.get()
            && cached.time_code == time_code
            && cached.time == time
        {
            return cached.pose;
        }
        let pose =
            if self.motion.started && !self.fixed && !self.sleeping && time == self.motion.time {
                self.object_anchor_pose()
            } else {
                self.pose_at(time)
            };
        if cache_result {
            samples.value.set(Some(CachedObjectPose {
                time_code,
                time,
                pose,
            }));
        }
        pose
    }
    #[inline]
    fn collision_speed_input(&self) -> CollisionSpeedInput {
        let rotation = &self.motion.rotation;
        let [x, y, z, _] = rotation.collision_delta();
        // calc_next_PSI_matrix stores these speeds on the core, and
        // calc_psi_rotation_axis writes the axis and f32 omega at
        // 0x1001e979–0x1001ea01. Queries can share those results for the
        // same inputs, including after a mid-PSI transform or impulse.
        CollisionSpeedInput {
            velocity: self.velocity.map(f32::to_bits),
            delta: [x, y, z].map(f64::to_bits),
            // The DLL reads the rotation axis already stored on the core.
            // The revision changes at the writer of the cached PSI basis,
            // including when composed initialization becomes a direct matrix.
            basis_revision: rotation.cached_basis_revision(),
            inverse_duration: self.motion.inverse_duration.to_bits(),
            surface_deviation: self.surface_deviation.to_bits(),
        }
    }
    #[inline]
    fn compute_collision_speeds(&self) -> CollisionSpeeds {
        use crate::numerics::{load_single, square_root, store_single};
        let [vx, vy, vz] = self.velocity.map(f64::from);
        let sq_f64 = (vx * vx + vy * vy) + vz * vz;
        let current = if sq_f64 == 0.0 {
            0.0_f32
        } else if sq_f64.is_normal() && sq_f64 >= 2.0_f64.powi(-960) {
            let r = sq_f64.sqrt();
            let err = r * (16.0 * f64::EPSILON) + f64::MIN_POSITIVE;
            if ((r - err) as f32).to_bits() == ((r + err) as f32).to_bits() {
                r as f32
            } else {
                let v = self.velocity.map(load_single);
                let squared = (mul(v[0], v[0]) + mul(v[1], v[1])) + mul(v[2], v[2]);
                store_single(square_root(squared))
            }
        } else {
            let v = self.velocity.map(load_single);
            let squared = (mul(v[0], v[0]) + mul(v[1], v[1])) + mul(v[2], v[2]);
            store_single(square_root(squared))
        };
        let (omega, axis) = self
            .motion
            .rotation
            .collision_axis(self.motion.inverse_duration);
        // Both `omega` and `surface_deviation` are binary32, so their exact
        // product fits in binary64 without intermediate rounding (48 <= 53 bits).
        let surface = (f64::from(omega) * f64::from(self.surface_deviation)) as f32;
        (current, omega, surface, axis)
    }
    pub(super) fn refresh_collision_speeds(&mut self) {
        if self.fixed || self.sleeping {
            return;
        }
        let input = self.collision_speed_input();
        if self
            .motion
            .collision_speeds
            .0
            .get()
            .is_some_and(|(saved, _)| saved == input)
        {
            return;
        }
        let speeds = self.compute_collision_speeds();
        self.motion.collision_speeds.0.set(Some((input, speeds)));
    }
    #[inline]
    pub(super) fn collision_speeds(&self) -> CollisionSpeeds {
        if self.fixed || self.sleeping {
            return (0., 0., 0., [1., 0., 0.]);
        }
        let input = self.collision_speed_input();
        let speeds = if let Some((saved, speeds)) = self.motion.collision_speeds.0.get()
            && saved == input
        {
            speeds
        } else {
            let speeds = self.compute_collision_speeds();
            self.motion.collision_speeds.0.set(Some((input, speeds)));
            speeds
        };
        if super::trace::settings().ccd_samples == Some(self.id)
            && super::trace::settings()
                .collision
                .is_some_and(|t| self.motion.time >= t && self.motion.time < t + 0.002)
        {
            let (_, omega, surface, axis) = speeds;
            eprintln!(
                "AXIS_SAMPLE {{\"time\":{},\"matrix\":{:?},\"delta\":{:?},\"inverse_duration\":{},\"deviation\":{},\"omega\":{},\"axis\":{:?},\"surface\":{}}}",
                self.motion.time,
                self.motion.core_matrix(),
                self.motion.rotation.collision_delta(),
                f64::from(self.motion.inverse_duration),
                f64::from(self.surface_deviation),
                f64::from(omega),
                axis.map(f64::from),
                f64::from(surface)
            );
        }
        speeds
    }
    fn trajectory_matrix(&self, time: f64, elapsed: Extended) -> Result<M> {
        if self.motion.published_sample_time == Some(time.to_bits()) {
            // Beginning a PSI updates the cached basis without changing
            // the trajectory's quaternions. Respect the new cached matrix.
            return Ok(if elapsed.is_zero() {
                self.motion.core_matrix()
            } else {
                self.motion
                    .rotation
                    .basis_for_sample(self.orientation, || self.orientation_basis())
            });
        }
        self.motion
            .rotation
            .sample_matrix(elapsed, self.motion.inverse_duration, false)
    }
    #[inline]
    fn trajectory_matrix_f64(&self, time: f64, dt: f64) -> Result<M> {
        if self.motion.published_sample_time == Some(time.to_bits()) {
            return Ok(if dt == 0.0 {
                self.motion.core_matrix()
            } else {
                self.motion
                    .rotation
                    .basis_for_sample(self.orientation, || self.orientation_basis())
            });
        }
        self.motion
            .rotation
            .sample_matrix_with_f64_elapsed(dt, self.motion.inverse_duration)
    }
    pub(super) fn pose_at(&self, time: f64) -> (V, M) {
        if self.fixed || self.sleeping || !self.motion.started {
            let basis = self.orientation_basis();
            return (self.origin_with_matrix(|| basis), basis);
        }
        let time_bits = time.to_bits();
        if let Some((stamp, pose)) = self.motion.sampled_pose.0.get()
            && stamp == time_bits
        {
            return pose;
        }
        let anchor = self.linear_anchor();
        let (position, matrix) = if let Some(dt) = anchor.exact_f64_elapsed(time) {
            let position = std::array::from_fn(|i| {
                add_scaled_double_f64(anchor.position[i], anchor.velocity[i], dt)
            });
            let matrix = self
                .trajectory_matrix_f64(time, dt)
                .expect("finite collision query time");
            (position, matrix)
        } else {
            let elapsed = load(time) - load(anchor.time);
            let position = anchor.position_after(elapsed);
            let matrix = self
                .trajectory_matrix(time, elapsed)
                .expect("finite collision query time");
            (position, matrix)
        };
        let pose = (self.origin_from_core(position, || matrix), matrix);
        self.motion.sampled_pose.0.set(Some((time_bits, pose)));
        pose
    }
    pub(super) fn core_pose_for_constraint(&self, time: f64) -> (V, M) {
        // IVP_Real_Object::calc_at_matrix uses set_interpolate_smoothly
        // (0x10009da5) even when both stored quaternions are identical.
        let anchor = self.linear_anchor();
        let (elapsed, position) = if let Some(dt) = anchor.exact_f64_elapsed(time) {
            (
                load(dt),
                std::array::from_fn(|i| {
                    add_scaled_double_f64(anchor.position[i], anchor.velocity[i], dt)
                }),
            )
        } else {
            let elapsed = load(time) - load(anchor.time);
            (elapsed, anchor.position_after(elapsed))
        };
        let orientation = self
            .motion
            .rotation
            .sample(elapsed, self.motion.inverse_duration, false)
            .expect("finite constraint time");
        (position, crate::rotation::matrix(orientation))
    }
    pub fn integration_state(&self) -> IntegrationState {
        let rotation = self.motion.rotation.progress();
        IntegrationState {
            mass: self.mass,
            inverse_mass: self.inverse_mass as f32,
            inertia: rotation.inertia,
            inverse_inertia: self.inverse_inertia.map(|v| v as f32),
            angular_velocity_core: rotation.angular_velocity,
            velocity: self.velocity,
            angular_velocity_change_core: self.motion.impact_angular_change,
            velocity_change: self.motion.impact_velocity_change,
            last_psi_orientation: rotation.last_psi_orientation,
            next_psi_orientation: rotation.next_psi_orientation,
            last_psi_position: self.motion.position,
            interpolation_velocity: self.motion.velocity,
            inverse_interpolation_duration: self.motion.inverse_duration,
            last_psi_time: self.motion.time,
            last_psi_matrix: self.motion.core_matrix(),
        }
    }

    pub fn observed_velocity(&self) -> [f32; 3] {
        std::array::from_fn(|i| {
            crate::numerics::add_single(self.velocity[i], self.motion.impact_velocity_change[i])
        })
    }

    fn angular_to_core(&mut self) {
        if self.angular_velocity.map(f32::to_bits)
            != self.motion.published_angular.map(f32::to_bits)
        {
            self.motion
                .rotation
                .replace_velocity(super::impact::project(
                    self.motion.core_matrix(),
                    self.angular_velocity,
                    true,
                ));
        }
    }
    fn publish_angular(&mut self, matrix: M) {
        self.angular_velocity = super::impact::project(matrix, self.motion.core_angular(), false);
        self.motion.published_angular = self.angular_velocity;
        self.motion.angular_publish_pending = false;
    }
    #[inline]
    pub(super) fn ensure_publication_basis(&mut self) {
        debug_assert!(self.motion.orientation_sample_pending.is_none());
        if self.fixed || self.sleeping || !self.motion.started {
            return;
        }
        let bits = self.orientation.map(f64::to_bits);
        if self
            .motion
            .publication_basis
            .as_ref()
            .is_some_and(|(saved, _)| *saved == bits)
        {
            return;
        }
        let elapsed_zero = self.motion.published_sample_time == Some(self.motion.time.to_bits());
        let (matrix, direct) = self
            .motion
            .rotation
            .basis_for_orientation(self.orientation, elapsed_zero);
        if direct {
            self.motion.cache_publication_basis(self.orientation, matrix);
        }
    }
    #[inline]
    pub(super) fn ensure_angular_published(&mut self) {
        debug_assert!(self.motion.orientation_sample_pending.is_none());
        if !self.motion.angular_publish_pending {
            return;
        }
        self.motion.angular_publish_pending = false;
        let elapsed_zero = self.motion.published_sample_time == Some(self.motion.time.to_bits());
        let matrix = if elapsed_zero {
            self.motion.core_matrix()
        } else {
            let bits = self.orientation.map(f64::to_bits);
            if let Some((saved, basis)) = self.motion.publication_basis
                && saved == bits
            {
                basis
            } else {
                let (m, direct) = self
                    .motion
                    .rotation
                    .basis_for_orientation(self.orientation, false);
                if direct {
                    self.motion.cache_publication_basis(self.orientation, m);
                }
                m
            }
        };
        self.publish_angular(matrix);
    }
    /// Sample translation immediately at `time` and defer quaternion sampling
    /// (and angular velocity publication) until a reader needs `self.orientation`.
    #[inline]
    pub(super) fn sample_position_deferred(&mut self, time: f64) {
        if self.fixed || self.sleeping || !self.motion.started {
            return;
        }
        let time_bits = time.to_bits();
        if (self.motion.published_sample_time == Some(time_bits)
            && self.motion.orientation_sample_pending.is_none())
            || self
                .motion
                .orientation_sample_pending
                .is_some_and(|t| t.to_bits() == time_bits)
        {
            return;
        }
        let anchor = self.linear_anchor();
        self.position = if let Some(dt) = anchor.exact_f64_elapsed(time) {
            std::array::from_fn(|i| {
                add_scaled_double_f64(anchor.position[i], anchor.velocity[i], dt)
            })
        } else {
            let elapsed = load(time) - load(anchor.time);
            anchor.position_after(elapsed)
        };
        self.motion.published_sample_time = None;
        self.motion.orientation_sample_pending = Some(time);
        self.motion.angular_publish_pending = true;
    }
    /// Complete any deferred quaternion sample so `self.orientation` and
    /// `published_sample_time` match eager `sample_motion` bit-for-bit.
    #[inline]
    pub(super) fn ensure_orientation_sampled(&mut self) -> Result<()> {
        let Some(time) = self.motion.orientation_sample_pending.take() else {
            return Ok(());
        };
        if self.fixed || self.sleeping || !self.motion.started {
            return Ok(());
        }
        let anchor = self.linear_anchor();
        let orientation = if let Some(dt) = anchor.exact_f64_elapsed(time) {
            self.motion
                .rotation
                .sample_with_f64_elapsed(dt, self.motion.inverse_duration)?
        } else {
            let elapsed = load(time) - load(anchor.time);
            self.motion
                .rotation
                .sample(elapsed, self.motion.inverse_duration, false)?
        };
        self.orientation = orientation;
        self.motion.published_sample_time = Some(time.to_bits());
        Ok(())
    }
    pub(super) fn sample_motion(&mut self, time: f64, publish_now: bool) -> Result<()> {
        if self.fixed || self.sleeping || !self.motion.started {
            return Ok(());
        }
        let time_bits = time.to_bits();
        if self.motion.published_sample_time == Some(time_bits)
            && self.motion.orientation_sample_pending.is_none()
        {
            if publish_now {
                self.ensure_angular_published();
            }
            return Ok(());
        }
        self.motion.orientation_sample_pending = None;
        let anchor = self.linear_anchor();
        let (orientation, elapsed_zero, position) = if let Some(dt) = anchor.exact_f64_elapsed(time)
        {
            let pos = std::array::from_fn(|i| {
                add_scaled_double_f64(anchor.position[i], anchor.velocity[i], dt)
            });
            let orient = self
                .motion
                .rotation
                .sample_with_f64_elapsed(dt, self.motion.inverse_duration)?;
            (orient, dt == 0.0, pos)
        } else {
            let elapsed = load(time) - load(anchor.time);
            let pos = anchor.position_after(elapsed);
            let orient =
                self.motion
                    .rotation
                    .sample(elapsed, self.motion.inverse_duration, false)?;
            (orient, elapsed.is_zero(), pos)
        };
        self.position = position;
        self.orientation = orientation;
        self.motion.published_sample_time = Some(time_bits);
        if publish_now {
            let (matrix, direct) = self
                .motion
                .rotation
                .basis_for_orientation(orientation, elapsed_zero);
            // World matrix publication uses the direct quaternion conversion
            // (0x10009e0d). The PSI basis can instead be a composed or older pose.
            if direct {
                self.motion.cache_publication_basis(orientation, matrix);
            }
            self.publish_angular(matrix);
        } else {
            self.motion.angular_publish_pending = true;
        }
        Ok(())
    }
    pub(super) fn begin_psi(&mut self, time: f64) {
        debug_assert!(self.motion.orientation_sample_pending.is_none());
        self.motion.sampled_pose.0.set(None);
        if !self.motion.started {
            self.motion.time = time;
            self.motion.started = true;
        }
        self.angular_to_core();
        self.motion.rotation.cache_psi();
        self.motion.core_position = self.position;
        // Impact events enqueue their velocity changes between PSIs. Retail
        // commits them before classifying the unit's speed and before damping
        // controllers run (0x1000cbd0 in 0x100121b0).
        self.velocity = self.observed_velocity();
        let angular = self.motion.core_angular();
        let angular = std::array::from_fn(|i| {
            crate::numerics::add_single(angular[i], self.motion.impact_angular_change[i])
        });
        self.motion.rotation.replace_velocity(angular);
        self.motion.impact_velocity_change = [0.; 3];
        self.motion.impact_angular_change = [0.; 3];
        self.publish_angular(self.motion.core_matrix());
    }

    pub(super) fn force_frame(&self, time: f64) -> Result<M> {
        // The actuator reads the previous interpolation anchors even at
        // the PSI boundary (IVP_Real_Object::calc_at_matrix, 0x10009da5).
        self.trajectory_matrix(time, self.linear_anchor().elapsed_at(time))
    }

    pub(super) fn async_push_pose(&self, time: f64) -> Result<(V, M)> {
        // IVP_Core::calc_at_matrix (0x1000c510) uses the stored PSI
        // matrix at zero elapsed time. Otherwise its elapsed time is
        // spilled to f64 before interpolating translation and rotation.
        let elapsed = sub_double_spilled(time, self.motion.time);
        if elapsed.is_zero() {
            return Ok((self.motion.core_position, self.motion.core_matrix()));
        }
        let position = self.linear_anchor().position_after(elapsed);
        let basis =
            self.motion
                .rotation
                .sample_matrix(elapsed, self.motion.inverse_duration, false)?;
        Ok((position, basis))
    }

    pub(super) fn motion_time(&self) -> f64 {
        self.motion.time
    }
    pub(super) fn classify_movement(&mut self, time: f64) -> u8 {
        let r = self.motion.rotation.progress();
        self.movement.classify(
            time,
            self.motion.position,
            r.last_psi_orientation,
            r.next_psi_orientation,
            self.collision_radius,
        )
    }
    pub(super) fn freeze_motion(&mut self, time: f64, duration: f64) {
        self.query_quiet = false;
        self.motion.sampled_pose.0.set(None);
        self.motion.published_sample_time = None;
        self.motion.orientation_sample_pending = None;
        self.velocity = [0.; 3];
        self.angular_velocity = [0.; 3];
        self.motion.velocity = [0.; 3];
        self.motion.impact_velocity_change = [0.; 3];
        self.motion.impact_angular_change = [0.; 3];
        self.motion.rotation.freeze();
        self.motion.published_angular = [0.; 3];
        self.motion.angular_publish_pending = false;
        self.motion.time = time;
        self.motion.inverse_duration = reciprocal_single(duration);
        self.sleeping = true;
        self.movement.state = 8;
        // Collision caches interpolate the frozen anchors. The PSI matrix
        // and position cache intentionally retain the preceding commit, but
        // they are not the sleeping object's query pose (retail cache+0x30).
        self.position = self.motion.position;
        self.orientation = self
            .motion
            .rotation
            .sample(load(0.), self.motion.inverse_duration, false)
            .expect("finite frozen pose");
        self.motion.object_cache.value.set(None);
    }
    pub(super) fn revive_at_impact(&mut self, time: f64, duration: f64) {
        self.motion.sampled_pose.0.set(None);
        self.motion.published_sample_time = None;
        self.motion.orientation_sample_pending = None;
        use crate::numerics::{load, store_double};

        self.sleeping = false;
        self.movement.revive(time);
        self.motion.time = time;
        // revive_simulation_core (0x1000aee6–0x1000af20) bounds the
        // divisor and stores the reciprocal as a double in IVP_Event_Sim.
        let duration = duration.max(f64::from(1.0e-10_f32));
        self.motion.inverse_duration = store_double(load(1.) / load(duration)) as f32;
        self.motion.started = true;
    }
    pub(super) fn damp_motion(&mut self, scale: [f32; 3]) -> Result<()> {
        self.motion.rotation.damp(scale)?;
        self.publish_angular(self.motion.core_matrix());
        Ok(())
    }
    pub(super) fn add_core_angular(&mut self, angular: [f32; 3]) -> Result<()> {
        let previous = self.motion.core_angular().map(f32::to_bits);
        self.motion.rotation.commit_force_delta(angular)?;
        if self.motion.core_angular().map(f32::to_bits) != previous {
            self.publish_angular(self.motion.core_matrix());
        }
        Ok(())
    }
    pub(super) fn update_interpolation(
        &mut self,
        time: f64,
        duration: f64,
        limit: &AngularSpeedLimit,
        impact: bool,
    ) -> Result<()> {
        self.update_interpolation_mode(time, duration, limit, impact, false)
    }
    pub(super) fn update_interpolation_deferred(
        &mut self,
        time: f64,
        duration: f64,
        limit: &AngularSpeedLimit,
        impact: bool,
    ) -> Result<()> {
        self.update_interpolation_mode(time, duration, limit, impact, true)
    }
    fn update_interpolation_mode(
        &mut self,
        time: f64,
        duration: f64,
        limit: &AngularSpeedLimit,
        impact: bool,
        defer_sample: bool,
    ) -> Result<()> {
        self.motion.sampled_pose.0.set(None);
        self.motion.published_sample_time = None;
        self.motion.orientation_sample_pending = None;
        self.angular_to_core();
        self.motion.position = self.position;
        self.motion.core_position = self.position;
        crate::rotation::limit_linear_speed(&mut self.velocity);
        self.motion.velocity = self.velocity;
        self.motion.time = time;
        self.motion.inverse_duration = reciprocal_single(duration);
        // An impact can give a newly revived body its first trajectory
        // before begin_psi runs. Later CCD samples use that trajectory.
        self.motion.started = true;
        if impact {
            self.motion.rotation.integrate_impact(duration, limit)?;
        } else {
            self.motion.rotation.integrate(duration, limit)?;
        }
        if defer_sample {
            // `self.motion.time == time` (dt == 0), so translation only changes
            // if a position coordinate is `-0.0`.
            for i in 0..3 {
                if self.position[i] == 0.0 {
                    self.position[i] =
                        add_scaled_double_f64(self.position[i], self.velocity[i], 0.0);
                }
            }
            self.motion.orientation_sample_pending = Some(time);
            self.motion.angular_publish_pending = true;
            Ok(())
        } else {
            self.sample_motion(time, true)
        }
    }
    pub(super) fn cache_revived_object_pose(&mut self, time: f64) {
        // revive_simulation_core anchors the core at the event time
        // (ivp_physic_private.cxx, 0x1000aea0).
        let pose = self.object_anchor_pose();
        let cache = &mut self.motion.object_cache;
        cache.value.set(Some(CachedObjectPose {
            time_code: cache.clock.load(Ordering::Relaxed),
            time,
            pose,
        }));
    }

    fn object_anchor_pose(&self) -> (V, M) {
        // update_cache_object copies both anchors when elapsed is zero
        // (0x10018a8f–0x10018b09) and converts the copied quaternion
        // directly to a matrix (0x10018bc0).
        let matrix = self.motion.rotation.last_anchor_matrix();
        let position = self.motion.position;
        (self.origin_from_core(position, || matrix), matrix)
    }
    pub(super) fn synchronize_impact(&mut self, time: f64) -> Result<()> {
        if self.fixed {
            return Ok(());
        }
        debug_assert!(self.motion.orientation_sample_pending.is_none());
        // The distance query reads the pose before synchronization replaces
        // the next quaternion. Contact refreshes at this time reuse that
        // pose, including queries made against a leaf of a compound body.
        self.object_pose(time);
        self.angular_to_core();
        let elapsed = self.linear_anchor().elapsed_at(time);
        self.motion.sampled_pose.0.set(None);
        self.motion.published_sample_time = None;
        self.motion.orientation_sample_pending = None;
        self.orientation = self
            .motion
            .rotation
            .synchronize(elapsed, self.motion.inverse_duration)?;
        self.motion.core_position = self.position;
        self.publish_angular(self.motion.core_matrix());
        Ok(())
    }
    pub(super) fn pre_impact_pose(&self) -> PreImpactPose {
        debug_assert!(self.motion.orientation_sample_pending.is_none());
        PreImpactPose {
            next_orientation: self.motion.rotation.next_orientation(),
            core_angular: self.motion.core_angular(),
            orientation: self.orientation,
            angular_velocity: self.angular_velocity,
            published_angular: self.motion.published_angular,
            sleeping: self.sleeping,
        }
    }
    pub(super) fn undo_impact_sync(&mut self, original: &PreImpactPose) {
        self.motion.sampled_pose.0.set(None);
        self.motion.published_sample_time = None;
        self.motion.orientation_sample_pending = None;
        // A delayed push restores the trajectory but keeps the core-space
        // matrix and translation established by impact synchronization.
        self.motion
            .rotation
            .undo_impact_sync(original.next_orientation, original.core_angular);
        self.orientation = original.orientation;
        self.angular_velocity = original.angular_velocity;
        self.motion.published_angular = original.published_angular;
        self.motion.angular_publish_pending = false;
    }
    pub(super) fn set_core_angular(&mut self, angular: [f32; 3]) {
        self.motion.rotation.replace_velocity(angular);
        self.publish_angular(self.motion.core_matrix());
    }
    pub(super) fn reset_mass_center_motion(&mut self) {
        self.motion.sampled_pose.0.set(None);
        self.motion.published_sample_time = None;
        self.motion.orientation_sample_pending = None;
        self.motion.position = self.position;
        self.motion.core_position = self.position;
        self.motion.object_cache.value.set(None);
    }
    pub(super) fn adjust_impulse_angular(&mut self) {
        self.angular_to_core();
        self.motion.published_angular = self.angular_velocity;
    }
}

#[cfg(test)]
mod tests {
    use super::{AngularSpeedLimit, LinearAnchor, load};
    use crate::{
        BodyParameters,
        world::{BodyDefinition, Material, PhysicsWorld, Shape, WorldConfig},
    };

    #[test]
    fn object_cache_at_psi_reads_the_last_anchor() {
        let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
        world
            .insert(BodyDefinition {
                id: 1,
                body: BodyParameters {
                    orientation: [0., 1., 0., 0.],
                    ..Default::default()
                },
                shape: Shape::Sphere(1.),
                material: Material {
                    friction: 0.,
                    elasticity: 0.,
                },
                fixed: false,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        let body = world.bodies.get_mut(&1).unwrap();
        body.sleeping = false;
        body.motion.time = 2.;
        body.motion.started = true;
        body.motion.position = [-0., -8.75, 0.125];
        body.motion.velocity = [1., 2., 3.];
        body.motion.rotation.replace_velocity([0., 1., 0.]);
        body.motion
            .rotation
            .integrate(0.125, &AngularSpeedLimit::new(load(8.)))
            .unwrap();
        body.motion.rotation.cache_psi();

        let (position, matrix) = body.query_pose(2., true);
        assert_eq!(
            position.map(f64::to_bits),
            [-0., -8.75, 0.125].map(f64::to_bits)
        );
        assert_eq!(matrix, [[-1., 0., 0.], [0., 1., 0.], [0., 0., -1.]]);
        assert_ne!(matrix, body.motion.core_matrix());
    }

    #[test]
    fn translation_keeps_the_extended_clock_subtraction_until_writeback() {
        let anchor = LinearAnchor {
            time: 2.0_f64.powi(-55),
            position: [-1., 2., -0.5],
            velocity: [1., -2., 0.5],
        };
        let expected = [-2.0_f64.powi(-55), 2.0_f64.powi(-54), -2.0_f64.powi(-56)];
        assert_eq!(
            anchor.position_at(1.).map(f64::to_bits),
            expected.map(f64::to_bits)
        );
    }

    #[test]
    fn deferred_orientation_sampling_matches_eager_bit_for_bit() {
        let make_world = || {
            let mut world = PhysicsWorld::new(WorldConfig::default()).unwrap();
            world
                .insert(BodyDefinition {
                    id: 1,
                    body: BodyParameters {
                        position: [1.25, -3.5, 4.75],
                        orientation: [0.1, -0.3, 0.2, 0.9],
                        velocity: [4.0, -1.5, 2.25],
                        angular_velocity: [8.0, -5.0, 6.0],
                        mass: 2.5,
                        ..Default::default()
                    },
                    shape: Shape::Sphere(1.0),
                    material: Material {
                        friction: 0.5,
                        elasticity: 0.2,
                    },
                    fixed: false,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
            let dt = world.psi;
            let limit = world.angular_speed_limit;
            let body = world.bodies.get_mut(&1).unwrap();
            body.sleeping = false;
            body.begin_psi(0.0);
            body.update_interpolation(0.0, dt, &limit, false).unwrap();
            world
        };
        let mut eager = make_world();
        let mut deferred = make_world();
        let t1 = eager.psi * 0.37;
        let t2 = eager.psi * 0.83;

        let eb = eager.bodies.get_mut(&1).unwrap();
        let db = deferred.bodies.get_mut(&1).unwrap();
        eb.sample_motion(t1, false).unwrap();
        db.sample_position_deferred(t1);
        // While deferred, position, orientation_basis, origin, and pose_at match bit-for-bit.
        assert_eq!(
            db.position.map(f64::to_bits),
            eb.position.map(f64::to_bits)
        );
        assert_eq!(
            db.orientation_basis().map(|r| r.map(f64::to_bits)),
            eb.orientation_basis().map(|r| r.map(f64::to_bits))
        );
        assert_eq!(
            db.pose_at(t1).1.map(|r| r.map(f64::to_bits)),
            eb.pose_at(t1).1.map(|r| r.map(f64::to_bits))
        );
        // Advance to a second sub-step without ever flushing t1, then flush and publish.
        eb.sample_motion(t2, true).unwrap();
        db.sample_position_deferred(t2);
        db.ensure_orientation_sampled().unwrap();
        db.ensure_angular_published();
        assert_eq!(
            db.position.map(f64::to_bits),
            eb.position.map(f64::to_bits)
        );
        assert_eq!(
            db.orientation.map(f64::to_bits),
            eb.orientation.map(f64::to_bits)
        );
        assert_eq!(
            db.angular_velocity.map(f32::to_bits),
            eb.angular_velocity.map(f32::to_bits)
        );
    }
}
