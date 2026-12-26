//! Frame advancement and fixed-interval PSI integration loop.
use super::*;
use crate::numerics::{add_scaled_single, add_single};
use crate::{DeltaTime, Result};
use std::collections::BTreeSet;
use std::sync::atomic::Ordering;

impl PhysicsWorld {
    pub(super) fn flush_all_deferred_orientations(&mut self) -> Result<()> {
        if !self.any_deferred_orientation {
            return Ok(());
        }
        self.bodies.try_for_each_movable_mut(|body| {
            if !body.sleeping {
                body.ensure_orientation_sampled()?;
            }
            Ok(())
        })?;
        self.any_deferred_orientation = false;
        Ok(())
    }

    pub(super) fn begin_pose_time_code(&self) {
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
                self.flush_all_deferred_orientations()?;
                self.exhausted_impacts.clear();
                self.psi()?;
                self.clock.last_psi_seconds = self.next_psi;
                self.clock.psi_steps += 1;
                self.next_psi_nominal = self.next_psi + self.psi;
                self.next_psi += f64::from(self.psi as f32);
            }
            if self.any_deferred_orientation {
                if trace::settings().query.is_some() || trace::settings().query_walk {
                    self.flush_all_deferred_orientations()?;
                } else {
                    for sphere_id in self.broadphase.spheres() {
                        if let Some(sphere) = self.bodies.get_mut(&sphere_id)
                            && !sphere.fixed
                            && !sphere.sleeping
                            && sphere.center_offset != [0.; 3]
                        {
                            sphere.ensure_orientation_sampled()?;
                        }
                        for neighbor_id in self.broadphase.neighbors(sphere_id) {
                            if let Some(body) = self.bodies.get_mut(&neighbor_id)
                                && !body.fixed
                                && !body.sleeping
                            {
                                body.ensure_orientation_sampled()?;
                            }
                        }
                    }
                }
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
                self.try_refresh_proximities()?;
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
            let next_time = self.clock.time_seconds + elapsed;
            let publish_now = next_time >= target && impact.is_none();
            if impact.is_some() {
                self.bodies.for_each_movable_mut(|body| {
                    if !body.sleeping {
                        body.sample_position_deferred(next_time);
                    }
                });
                self.any_deferred_orientation = true;
            } else {
                self.bodies.try_for_each_movable_mut(|body| {
                    if !body.sleeping {
                        body.sample_motion(next_time, publish_now)?;
                    }
                    Ok(())
                })?;
                self.any_deferred_orientation = false;
            }
            self.clock.time_seconds = next_time;
            self.begin_pose_time_code();
            if let Some(event) = impact
                && polyhedron::rescue_failed_convex_event(self, event)?
            {
                continue;
            }
            if let Some(event) = impact.filter(|event| event.collision) {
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
                            query.sector_serial = 0;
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
                let exhausted_before = self.exhausted_impacts.len();
                let accepted = self.solve_contacts(Some(key))?;
                polyhedron::consume(self, event, !accepted);
                if self.exhausted_impacts.len() > exhausted_before {
                    if event.poly_query.is_some() {
                        polyhedron::discard_saturated_surface(self, event);
                    } else {
                        self.discard_saturated_triangle(event.key);
                    }
                }
            } else if let Some(event) = impact {
                polyhedron::consume(self, event, false);
                self.recheck_sphere_triangle(event.key, true);
            }
        }
        let deferred = self.any_deferred_orientation;
        self.any_deferred_orientation = false;
        self.bodies.try_for_each_movable_mut(|body| {
            if !body.sleeping {
                if deferred {
                    body.ensure_orientation_sampled()?;
                }
                body.ensure_angular_published();
            }
            Ok(())
        })?;
        let invalid = |body: &Body| {
            body.position
                .iter()
                .chain(&body.orientation)
                .any(|v| !v.is_finite())
                || body
                    .velocity
                    .iter()
                    .chain(&body.angular_velocity)
                    .any(|v| !v.is_finite())
        };
        // Fixed poses are immutable between registration and a mass-center
        // change. Check them on the first advance after either operation.
        let invalid_state = if self.fixed_states_valid {
            self.bodies
                .movable_slots()
                .iter()
                .any(|&slot| invalid(self.bodies.by_slot(slot)))
        } else {
            self.bodies.values().any(invalid)
        };
        if invalid_state {
            return Err(Error("non-finite collision world state".into()));
        }
        self.fixed_states_valid = true;
        Ok(())
    }
    pub(super) fn psi(&mut self) -> Result<()> {
        #[cfg(feature = "physics-profile")]
        let _span = profiling::span(profiling::Component::Psi);
        self.flush_all_deferred_orientations()?;
        self.begin_pose_time_code();
        // 0x1000b590 drains env+0x104 from its last element. Each revived
        // unit is prepended to the manager's moving list by 0x10011f80.
        let pending = std::mem::take(&mut self.pending_revivals);
        let revived = !pending.is_empty();
        let mut waking = Vec::new();
        for id in pending.into_iter().rev() {
            if let Some(body) = self.bodies.get(&id) {
                if !body.fixed && body.sleeping && body.collision_enabled {
                    waking.push(id);
                }
                self.wake(id)?;
            }
        }
        if revived {
            self.refresh_with_revivals(&waking)?;
            self.initialize_revived_convex_watchers();
            self.establish_waking_contacts(&waking);
        }
        let mut units = std::mem::take(&mut self.psi_scratch.moving_units);
        let mut unit_order = std::mem::take(&mut self.psi_scratch.unit_order);
        let mut split_entries = std::mem::take(&mut self.psi_scratch.split_entries);
        self.moving_units_into(&mut units, &mut unit_order);
        let result = (|| -> Result<()> {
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
            let dispatch = if self.caches.invalid_convex.is_empty() {
                std::collections::BTreeMap::new()
            } else {
                polyhedron::invalid_convex_dispatch(self, &units, &waking)
            };
            if dispatch.is_empty() {
                self.psi_batch(&units, None, &[])?;
                let maybe_single_awake = units.len() <= 1
                    && units.first().is_none_or(|u| u.len() <= 1)
                    && self.unit_components.get().is_some();
                if !maybe_single_awake {
                    self.split_units_with_scratch(None, &mut split_entries);
                }
            } else {
                let mut first = 0;
                for (last, pairs) in dispatch {
                    let batch = &units[first..=last];
                    let scope = (first != 0 || last + 1 != units.len())
                        .then(|| batch.iter().flatten().copied().collect());
                    self.psi_batch(batch, scope.as_ref(), &pairs)?;
                    self.split_units_with_scratch(scope.as_ref(), &mut split_entries);
                    first = last + 1;
                }
                if first < units.len() {
                    let batch = &units[first..];
                    let scope = batch.iter().flatten().copied().collect();
                    self.psi_batch(batch, Some(&scope), &[])?;
                    self.split_units_with_scratch(Some(&scope), &mut split_entries);
                }
            }
            Ok(())
        })();
        self.psi_scratch.moving_units = units;
        self.psi_scratch.unit_order = unit_order;
        self.psi_scratch.split_entries = split_entries;
        result
    }
    pub(super) fn psi_batch(
        &mut self,
        units: &[Vec<u32>],
        scope: Option<&BTreeSet<u32>>,
        invalid_pairs: &[polyhedron::LedgePair],
    ) -> Result<()> {
        let includes = |id| scope.is_none_or(|ids| ids.contains(&id));
        let mut psi_scratch = std::mem::take(&mut self.psi_scratch);
        let result = (|| -> Result<()> {
            let fast = &mut psi_scratch.fast;
            if !fast.is_empty() {
                fast.clear();
            }
            let awake_in_batch = &mut psi_scratch.awake_in_batch;
            awake_in_batch.clear();
            let now = self.clock.time_seconds;
            if scope.is_none() && units.len() == 1 && units[0].len() == 1 {
                let id = units[0][0];
                let body = self.bodies.get_mut(&id).unwrap();
                if !body.sleeping {
                    body.begin_psi(now);
                    body.ensure_publication_basis();
                    if sleep::core_is_fast(body.velocity) {
                        fast.insert(id);
                    }
                    awake_in_batch.push(id);
                }
            } else {
                self.bodies.for_each_movable_mut_rev(|body| {
                    let id = body.id;
                    if body.sleeping || !includes(id) {
                        return;
                    }
                    body.begin_psi(now);
                    body.ensure_publication_basis();
                    // The simulation unit's speed classification covers all movable
                    // contact partners, including a slow support under a fast object.
                    if sleep::core_is_fast(body.velocity) {
                        fast.insert(id);
                    }
                    awake_in_batch.push(id);
                });
                // Each core belongs to one disjoint unit in this dispatch.
                if !fast.is_empty() {
                    for ids in units {
                        if ids.iter().any(|id| fast.contains(id)) {
                            fast.extend(ids.iter().copied());
                        }
                    }
                }
            }
            let only_awake = (scope.is_none() && awake_in_batch.len() == 1)
                .then(|| awake_in_batch[0]);
            let mut gap_energy = std::mem::take(&mut self.friction_gap_energy);
            let sort_indices = &mut psi_scratch.sort_indices;
            self.friction_geometry.clear();
            let has_transferred = !self.transferred_friction_rows.is_empty();
            // fs_recalc_all_contact_points walks the pair vector and then each
            // pair's rows, storing energy to f32 after every addition (0x1000b190).
            for &(a, b) in self.friction_pairs.iter().rev() {
                if let Some(only) = only_awake {
                    if a != only && b != only {
                        continue;
                    }
                } else if !includes(a) && !includes(b) {
                    continue;
                }
                let body_a = &self.bodies[&a];
                let body_b = &self.bodies[&b];
                if (body_a.fixed || body_a.sleeping) && (body_b.fixed || body_b.sleeping) {
                    continue;
                }
                let transferred = if has_transferred {
                    self.transferred_friction_rows.get(&(a, b))
                } else {
                    None
                };
                let (slice_keys, slice_rows) = self.contacts.range_pair_mut((a, b));
                sort_indices.clear();
                for (i, row) in slice_rows.iter().enumerate() {
                    if row.friction.is_some() {
                        sort_indices.push(i);
                    }
                }
                if sort_indices.is_empty() {
                    continue;
                }
                if sort_indices.len() > 1 {
                    let rank =
                        |key| transferred.and_then(|keys| keys.iter().position(|&row| row == key));
                    sort_indices.sort_unstable_by(|&li, &ri| {
                        let left = &slice_rows[li];
                        let right = &slice_rows[ri];
                        rank(left.key)
                            .cmp(&rank(right.key))
                            .then_with(|| right.first_seen.total_cmp(&left.first_seen))
                            .then(left.key.cmp(&right.key))
                    });
                }
                let now = self.clock.time_seconds;
                body_a.object_pose(now);
                body_b.object_pose(now);
                let mut sum = 0.;
                for &idx in sort_indices.iter() {
                    let key = slice_keys[idx];
                    let row = &mut slice_rows[idx];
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
            let pending = &mut psi_scratch.pending;
            if !pending.is_empty() {
                pending.clear();
            }
            let trace_energy = trace::settings().normal.is_some_and(|time| {
                self.clock.time_seconds >= time && self.clock.time_seconds < time + 0.001
            });
            let slowed = &mut psi_scratch.slowed;
            if !slowed.is_empty() {
                slowed.clear();
            }
            if !gap_energy.is_empty() {
                let single_fixed_pair_multi = if scope.is_none()
                    && gap_energy.len() == 1
                    && self.pending_friction_disconnects.is_empty()
                    && self.contacts.all_have_friction()
                    && self.friction_pairs.len() == self.contacts.pair_count()
                {
                    let (a, b) = gap_energy[0].0;
                    if self.bodies[&a].fixed || self.bodies[&b].fixed {
                        Some(self.contacts.pair_slice((a, b)).1.len() > 1)
                    } else {
                        None
                    }
                } else {
                    None
                };
                if single_fixed_pair_multi == Some(false) {
                    gap_energy.clear();
                } else {
                    let systems = if single_fixed_pair_multi.is_none() {
                        Some(self.friction_systems.get_or_init(|| {
                            friction::systems(
                                &self.bodies,
                                self.contacts
                                    .values()
                                    .filter(|contact| contact.friction.is_some()),
                                &self.pending_friction_disconnects,
                            )
                        }))
                    } else {
                        None
                    };
                    for ids in units {
                        let fast_now = ids.iter().any(|id| fast.contains(id));
                        // The fast branch of simulate_single_sim_unit_psi (0x1001234e)
                        // leaves just_slowed_down set. The energy controller still
                        // clears its cache on that branch (0x1001d638).
                        let is_slowed = ids.iter().any(|id| {
                            let movement = &self.bodies[id].movement;
                            if fast_now {
                                movement.just_slowed
                            } else {
                                movement.fast
                            }
                        });
                        if is_slowed {
                            slowed.extend(ids.iter().copied());
                        }
                    }
                    // The energy controller only skips a one-contact system. A pair with
                    // one contact still participates when its system has other contacts.
                    for ((a, b), energy) in gap_energy.drain(..) {
                        if let Some(systems) = systems
                            && ![a, b].into_iter().any(|id| systems.row_count(id) > 1)
                        {
                            continue;
                        }
                        let state = self.friction_energy.get_mut(&(a, b)).unwrap();
                        if energy > 0. {
                            state.integrated = add_single(state.integrated, energy);
                        }
                        // The speed transition belongs to the unit and occurs even
                        // while a contact pair is temporarily handled as a singleton.
                        if slowed.contains(&a) || slowed.contains(&b) {
                            state.integrated = 0.;
                        }
                        if trace_energy {
                            eprintln!(
                                "ENERGY_INPUT time={} pair={a},{b} state={state:?} fast={} bodies={:?}",
                                self.clock.time_seconds,
                                fast.contains(&a) || fast.contains(&b),
                                [
                                    self.bodies[&a].integration_state(),
                                    self.bodies[&b].integration_state()
                                ]
                            );
                        }
                        let second = if state.first == a { b } else { a };
                        friction::reduce_energy(
                            &self.bodies[&state.first],
                            &self.bodies[&second],
                            state,
                            self.friction_energy_damping,
                            fast.contains(&a) || fast.contains(&b),
                            pending,
                        );
                        if trace_energy {
                            let pushes = [a, b]
                                .map(|id| pending.get(&id).copied().unwrap_or_default());
                            eprintln!(
                                "ENERGY_RESULT pair={a},{b} pending={pushes:?} state={state:?}"
                            );
                        }
                    }
                }
            }
            self.friction_gap_energy = gap_energy;
            // Actuators read the speeds at the start of the PSI and queue
            // impulses for gravity's controller to commit after damping.
            for spring in self.springs.values().rev() {
                let j = &spring.anchors;
                if includes(j.a) || includes(j.b) {
                    spring.accumulate(
                        [&self.bodies[&j.a], &self.bodies[&j.b]],
                        pending,
                        self.psi,
                    );
                }
            }
            let has_pending = !pending.is_empty();
            for &id in awake_in_batch.iter() {
                let body = self.bodies.get_mut(&id).unwrap();
                // Both slow and calm cores are damped while the unit is active.
                let slow = matches!(body.movement.state, 2 | 3);
                // Physics_RT adds the slow-state term before storing the linear
                // damping argument as a double. The angular factors use floats.
                let slow_idx = usize::from(slow);
                let (linear, angular) = body.damping[slow_idx];
                let linear_f64 = body.linear_damping_f64[slow_idx];
                for value in &mut body.velocity {
                    let v = *value;
                    if v == 0.0 {
                        *value = (f64::from(v) * linear_f64) as f32;
                    } else {
                        let p = f64::from(v) * linear_f64;
                        let err = p.abs() * (8.0 * f64::EPSILON) + f64::MIN_POSITIVE;
                        if p.is_finite()
                            && ((p - err) as f32).to_bits() == ((p + err) as f32).to_bits()
                        {
                            *value = p as f32;
                        } else {
                            *value = crate::numerics::store_single(
                                crate::numerics::load_single(v) * linear,
                            );
                        }
                    }
                }
                body.damp_motion(angular)?;
                let energy = if has_pending {
                    pending.get(&body.id).copied().unwrap_or_default()
                } else {
                    Default::default()
                };
                let mut v = std::array::from_fn::<_, 3, _>(|i| {
                    add_single(body.motion.impact_velocity_change[i], energy.linear[i])
                });
                let mut w = std::array::from_fn::<_, 3, _>(|i| {
                    add_single(body.motion.impact_angular_change[i], energy.angular[i])
                });
                body.motion.impact_velocity_change = [0.; 3];
                body.motion.impact_angular_change = [0.; 3];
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
            if geometry.len() > 1 {
                geometry.sort_unstable_by_key(|row| row.0);
            }
            let result = self.solve_contacts_in(None, scope, Some(&geometry));
            self.friction_geometry = geometry;
            result?;
            if self.any_rebuild_force_order
                && self
                    .movable_ids
                    .iter()
                    .any(|id| includes(*id) && self.bodies[id].rebuild_force_order)
            {
                let rebuild = &mut psi_scratch.rebuild;
                rebuild.clear();
                for id in self.movable_ids.iter() {
                    let b = &self.bodies[id];
                    if includes(b.id) && b.rebuild_force_order {
                        rebuild.insert(b.movement.serial);
                    }
                }
                let mut remaining_rebuild = false;
                for id in self.movable_ids.iter() {
                    let body = self.bodies.get_mut(id).unwrap();
                    if rebuild.contains(&body.movement.serial) {
                        body.rebuilt_force_count = body.forces.len();
                        body.rebuild_force_order = false;
                    } else if body.rebuild_force_order {
                        remaining_rebuild = true;
                    }
                }
                self.any_rebuild_force_order = remaining_rebuild;
            }
            self.classify_units(units, fast);
            // An invalid synapse is rechecked at 0x1001242d, before the
            // integrator replaces the interpolation anchors (0x1001ea50).
            // Preserve that pose through the later surface query.
            self.caches.poly_queue.cache_invalid_surface_poses(self);
            // A movable pair also uses those old interpolation anchors when
            // converting its world-space impulse into core-space spin. The
            // interpolated basis at the boundary can differ from the next
            // PSI basis even when both centers are exactly the same.
            for &pair in invalid_pairs {
                polyhedron::recheck_invalid_convex(self, pair)?;
            }
            let defer_sample = scope.is_none();
            let same_awake_set = self.joints.is_empty()
                && self.unit_components.get().is_some()
                && self.contacts.all_have_friction();
            if same_awake_set {
                for &id in awake_in_batch.iter().rev() {
                    let body = self.bodies.get_mut(&id).unwrap();
                    if !body.sleeping {
                        if defer_sample {
                            body.update_interpolation_deferred(
                                self.clock.time_seconds,
                                self.psi,
                                &self.angular_speed_limit,
                                false,
                            )?;
                        } else {
                            body.update_interpolation(
                                self.clock.time_seconds,
                                self.psi,
                                &self.angular_speed_limit,
                                false,
                            )?;
                        }
                    }
                }
            } else {
                let time = self.clock.time_seconds;
                let psi = self.psi;
                let limit = &self.angular_speed_limit;
                self.bodies.try_for_each_movable_mut(|body| {
                    if !body.sleeping && includes(body.id) {
                        if defer_sample {
                            body.update_interpolation_deferred(time, psi, limit, false)?;
                        } else {
                            body.update_interpolation(time, psi, limit, false)?;
                        }
                    }
                    Ok(())
                })?;
            }
            if defer_sample {
                self.any_deferred_orientation = true;
            }
            Ok(())
        })();
        self.psi_scratch = psi_scratch;
        result
    }
}
