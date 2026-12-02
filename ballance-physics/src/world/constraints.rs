//! Functional world constraints. Original level-script assembly and IVP
//! joint parity are not established by these APIs or their unit tests.
//! Constraint descriptions use body-local anchors and axes. They participate
//! in the world's shared PSI solver, rather than advancing private clocks.
use super::{
    Body, ConstraintId, PhysicsWorld, ccd,
    friction::EnergyPush,
    impact::{self, Core},
    lcp,
    math::{M, V, compact_vector, cross_double, sub, unit},
};
use crate::numerics::{add_single, load, store_double, store_single};
use std::collections::{BTreeMap, BTreeSet};

mod frame;

#[derive(Debug, Clone)]
pub struct BallJoint {
    pub a: u32,
    pub b: u32,
    pub anchor_a: V,
    pub anchor_b: V,
}

#[derive(Debug, Clone)]
pub enum JointKind {
    Ball,
    Fixed,
    Hinge {
        axis_a: V,
        axis_b: V,
    },
    /// Translation along A's local axis is free; relative rotation is locked.
    Slider {
        axis_a: V,
    },
}

#[derive(Debug, Clone)]
pub struct JointDefinition {
    pub anchors: BallJoint,
    pub kind: JointKind,
}

#[derive(Debug, Clone)]
pub struct Spring {
    pub anchors: BallJoint,
    pub rest_length: f64,
    /// Force per unit of extension; integrated over one PSI.
    pub stiffness: f64,
    /// Force per unit of relative axial speed.
    pub damping: f64,
    /// Damping of the full relative anchor velocity.
    pub global_damping: f64,
}

impl Spring {
    pub(super) fn accumulate(
        &self,
        bodies: [&Body; 2],
        pending: &mut BTreeMap<u32, EnergyPush>,
        dt: f64,
    ) {
        let inactive = bodies.map(|body| body.fixed || body.sleeping);
        if inactive == [true; 2] {
            return;
        }
        let anchors = [self.anchors.anchor_a, self.anchors.anchor_b].map(|p| p.map(|v| v as f32));
        let positions = std::array::from_fn::<_, 2, _>(|i| anchor_position(bodies[i], anchors[i]));
        let direction = std::array::from_fn::<_, 3, _>(|i| {
            load(f64::from(store_single(
                load(positions[0][i]) - load(positions[1][i]),
            )))
        });
        let [x, y, z] = direction;
        let square = ((x * x) + (y * y)) + (z * z);
        if square < load(f64::from(1e-10_f32)) {
            return;
        }
        let factor = ccd::inverse_sqrt(square, 4);
        let length = store_single(square * factor);
        let direction = direction.map(|value| load(f64::from(store_single(value * factor))));
        let velocity = std::array::from_fn::<_, 2, _>(|i| {
            let body = bodies[i];
            Core::at_anchor(body, anchors[i])
                .surface_speed(body.velocity, body.motion.core_angular())
        });
        let relative =
            std::array::from_fn::<_, 3, _>(|i| load(f64::from(velocity[1][i] - velocity[0][i])));
        let parameter = |value: f64| load(f64::from(value as f32));
        let axial_force = store_double(
            (load(f64::from(length)) - parameter(self.rest_length)) * parameter(self.stiffness),
        );
        let [x, y, z] = std::array::from_fn(|i| direction[i] * relative[i]);
        let axial_speed = (z + y) + x;
        let dt = load(dt);
        let axial = (load(axial_force) - (axial_speed * parameter(self.damping))) * dt;
        let lateral = -(parameter(self.global_damping) * dt);
        let force = std::array::from_fn::<_, 3, _>(|i| {
            let axial = direction[i] * axial;
            let axial = if i == 2 {
                axial
            } else {
                load(f64::from(store_single(axial)))
            };
            let sum = (relative[i] * lateral) + axial;
            store_single(if i == 0 { sum } else { load(store_double(sum)) })
        });
        for (i, body) in bodies.into_iter().enumerate() {
            if inactive[i] {
                continue;
            }
            let impulse = if i == 0 { force.map(|v| -v) } else { force };
            let total = pending.entry(body.id).or_default();
            crate::rotation::accumulate_offset_impulse(
                body.motion.core_matrix(),
                body.inverse_inertia.map(|value| value as f32),
                std::array::from_fn(|axis| {
                    (positions[i][axis] - body.motion.core_position[axis]) as f32
                }),
                impulse,
                &mut total.angular,
            );
            let inverse_mass = load(f64::from(1.0_f32 / body.mass));
            for (axis, speed) in total.linear.iter_mut().enumerate() {
                let delta = load(f64::from(impulse[axis])) * inverse_mass;
                let sum = delta + load(f64::from(*speed));
                *speed = store_single(if axis == 0 {
                    sum
                } else {
                    load(store_double(sum))
                });
            }
        }
    }
}

fn anchor_position(body: &Body, anchor: [f32; 3]) -> V {
    transform_position(body.motion.core_matrix(), body.motion.core_position, anchor)
}

fn transform_position(matrix: M, origin: V, anchor: [f32; 3]) -> V {
    let anchor = anchor.map(|v| load(f64::from(v)));
    std::array::from_fn(|axis| {
        let products = std::array::from_fn::<_, 3, _>(|i| load(matrix[axis][i]) * anchor[i]);
        let mut sum = products[0];
        if axis != 2 {
            sum = load(store_double(sum));
        }
        for (column, product) in products.into_iter().enumerate().skip(1) {
            sum = product + sum;
            if axis == 0 || (axis == 1 && column == 1) {
                sum = load(store_double(sum));
            }
        }
        store_double(sum + load(origin[axis]))
    })
}

#[derive(Debug, Clone)]
pub(super) struct Joint {
    pub anchors: BallJoint,
    pub kind: JointKind,
    pub relative: [[f64; 3]; 3],
    pub(super) script_frames: Option<[M; 2]>,
    pub limits: Option<(f64, f64)>,
}

impl Joint {
    pub(super) fn initialize_script_frame(&mut self, a: M, b: M) {
        let axis = match self.kind {
            JointKind::Hinge { axis_a, .. } | JointKind::Slider { axis_a } => axis_a,
            _ => return,
        };
        let relative = constraint_product(transpose(a), b);
        let reference = constraint_frame(axis);
        self.script_frames = Some([reference, constraint_product(reference, relative)]);
    }

    pub(super) fn is_coupled(&self) -> bool {
        match self.kind {
            JointKind::Ball | JointKind::Slider { .. } => true,
            JointKind::Hinge { .. } => self.limits.is_none(),
            JointKind::Fixed => false,
        }
    }

    /// Solve all rows against the same velocities. A linear impulse can
    /// change a constrained angular velocity and vice versa.
    pub(super) fn solve_coupled(&self, a: &mut Body, b: &mut Body, dt: f64) {
        let axis = match self.kind {
            JointKind::Ball => None,
            JointKind::Hinge { axis_a, .. } | JointKind::Slider { axis_a } => Some(axis_a),
            JointKind::Fixed => return,
        };
        let reference = self.script_frames.map_or_else(
            || axis.map_or([[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]], constraint_frame),
            |frames| frames[0],
        );
        let bodies = [&*a, &*b];
        let pose = bodies.map(|body| body.motion.core_matrix());
        let anchors = [self.anchors.anchor_a, self.anchors.anchor_b].map(|p| p.map(|v| v as f32));
        let cores = std::array::from_fn::<_, 2, _>(|i| Core::at_anchor(bodies[i], anchors[i]));
        let positions = std::array::from_fn::<_, 2, _>(|i| anchor_position(bodies[i], anchors[i]));
        let world = constraint_product(reference, transpose(pose[0]));
        let local = [reference, constraint_product(world, pose[1])];
        let projection = |frame: M, v: [f32; 3]| impact::project(frame, v, false);
        let spin = bodies.map(|body| body.motion.core_angular());
        let velocity = std::array::from_fn::<_, 2, _>(|i| {
            projection(world, cores[i].surface_speed(bodies[i].velocity, spin[i]))
        });
        let angular = std::array::from_fn::<_, 2, _>(|i| projection(local[i], spin[i]));
        let relative_position = sub(positions[1], positions[0]);
        let position = project_double(world, relative_position);
        let angle = match self.kind {
            JointKind::Ball => [0.; 3],
            JointKind::Hinge { axis_b, .. } => {
                let relative = self.script_frames.map_or_else(
                    || project_double(local[1], unit(axis_b)),
                    |frames| constraint_product(local[1], transpose(frames[1])).map(|row| row[2]),
                );
                [
                    -relative[1].atan2(relative[2]),
                    relative[0].atan2(relative[2]),
                    0.,
                ]
            }
            JointKind::Slider { .. } => {
                let initial = self.script_frames.map_or_else(
                    || constraint_product(local[0], self.relative),
                    |frames| frames[1],
                );
                rotation_error(constraint_product(local[1], transpose(initial)))
            }
            JointKind::Fixed => unreachable!(),
        };
        // IVP_Environment::set_delta_PSI_time (0x10013240) stores the
        // reciprocal as a double, which the controller reads from the event.
        let inv_dt = load(store_double(load(1.) / load(dt)));
        let dt = f64::from(dt as f32);
        let relative_speed = |after: f32, before: f32| {
            store_double(load(f64::from(after)) - load(f64::from(before)))
        };
        let dx = std::array::from_fn::<_, 3, _>(|i| relative_speed(velocity[1][i], velocity[0][i]));
        let da = std::array::from_fn::<_, 3, _>(|i| relative_speed(angular[1][i], angular[0][i]));
        let mut predicted = std::array::from_fn::<_, 6, _>(|i| {
            if i < 3 {
                predict_constraint_error(position[i], dx[i], dt)
            } else {
                predict_constraint_error(angle[i - 3], da[i - 3], dt)
            }
        });
        let axes: &[usize] = match self.kind {
            JointKind::Ball => &[0, 1, 2],
            JointKind::Hinge { .. } => &[0, 1, 2, 3, 4],
            JointKind::Slider { .. } => {
                let limit = self.limits.map(|(low, high)| {
                    let next = predicted[2];
                    (next, next.clamp(low, high))
                });
                if let Some((next, boundary)) = limit
                    && next != boundary
                {
                    let offset = load(position[2]) - load(boundary);
                    let error = offset * load(f64::from(0.3_f32));
                    let displacement = load(dx[2]) * load(dt);
                    predicted[2] = store_double(error + displacement);
                    &[0, 1, 2, 3, 4, 5]
                } else {
                    &[0, 1, 3, 4, 5]
                }
            }
            JointKind::Fixed => unreachable!(),
        };
        let n = axes.len();
        let mut desired = [0.; 6];
        for (&axis, value) in axes.iter().zip(&mut desired) {
            *value = store_double(load(predicted[axis]) * inv_dt);
        }
        let inertia = bodies.map(|body| body.inverse_inertia.map(|v| v as f32));
        // The retail joint controller allocates the selected matrix and
        // vectors on the stack (0x10029b19–0x10029b71). Build in axis order.
        let mut matrix = [[0.; 6]; 6];
        for (column_index, &column) in axes.iter().enumerate() {
            let responses = std::array::from_fn::<_, 2, _>(|i| {
                let sign = if i == 0 { 1. } else { -1. };
                if column < 3 {
                    let (linear, angular) = cores[i].test_push_local(
                        local[i][column].map(|v| (v * sign) as f32),
                        world[column].map(|v| (v * sign) as f32),
                    );
                    (
                        projection(world, cores[i].surface_speed(linear, angular)),
                        projection(local[i], angular),
                    )
                } else {
                    let angular = std::array::from_fn(|axis| {
                        (local[i][column - 3][axis] * sign) as f32 * inertia[i][axis]
                    });
                    // The rotational test column measures surface speed in
                    // core space and projects it straight into the joint.
                    let arm = anchors[i];
                    let surface = std::array::from_fn(|axis| {
                        let y = (axis + 1) % 3;
                        let z = (axis + 2) % 3;
                        (f64::from(angular[y]) * f64::from(arm[z])
                            - f64::from(arm[y]) * f64::from(angular[z]))
                            as f32
                    });
                    (projection(local[i], surface), projection(local[i], angular))
                }
            });
            for (&row, line) in axes.iter().zip(&mut matrix) {
                let value = |i: usize| {
                    if row < 3 {
                        responses[i].0[row]
                    } else {
                        responses[i].1[row - 3]
                    }
                };
                line[column_index] = f64::from(value(0)) - f64::from(value(1));
            }
        }
        if !lcp::solve_joint_equalities(&mut matrix[..n], &mut desired[..n]) {
            return;
        }
        let mut impulses = [0.; 6];
        for (&axis, impulse) in axes.iter().zip(desired) {
            impulses[axis] = impulse as f32;
        }
        let [x, y, z, rx, ry, rz] = impulses;
        let force = [x, y, z];
        let torque = [rx, ry, rz];
        for (i, body) in [a, b].into_iter().enumerate() {
            if body.fixed {
                continue;
            }
            let sign = if i == 0 { 1. } else { -1. };
            let impulse = impact::project(local[i], force.map(|v| v * sign), true);
            let torque = impact::project(local[i], torque.map(|v| v * sign), true);
            let (linear, angular) =
                cores[i].test_push_local(impulse, impact::project(pose[i], impulse, false));
            body.velocity =
                std::array::from_fn(|axis| add_single(body.velocity[axis], linear[axis]));
            body.set_core_angular(std::array::from_fn(|axis| {
                let spin = add_single(spin[i][axis], angular[axis]);
                let delta = load(f64::from(torque[axis])) * load(f64::from(inertia[i][axis]));
                let delta = if axis == 0 {
                    delta
                } else {
                    load(f64::from(store_single(delta)))
                };
                store_single(load(f64::from(spin)) + delta)
            }));
        }
    }
}

fn predict_constraint_error(error: f64, speed: f64, dt: f64) -> f64 {
    // IVP_Constraint_Local::do_simulation_controller spills the predicted
    // position or angle after adding the displacement (0x10029113, 0x100292d6).
    let displacement = load(speed) * load(dt);
    store_double(load(error) + displacement)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constraint_prediction_keeps_displacement_wide_until_accumulated() {
        let speed = f64::from(0.271_f32) - f64::from(1.25e-8_f32);
        let dt = f64::from((1.0_f64 / 66.0) as f32);
        let error = predict_constraint_error(-0.004106060506525175, speed, dt);
        let native_demand = store_double(load(error) * load(-66.));

        // The translation and rotation prediction blocks write the same bits.
        assert_eq!(native_demand.to_bits(), 0xbc78_7e00_0000_0000);
    }

    #[test]
    fn constraint_frame_matches_original_orthonormal_basis() {
        let frame = constraint_frame([0.75, 1.05, 1.975]);
        assert_eq!(
            frame.map(|axis| axis.map(f64::to_bits)),
            [
                [
                    0x3fe8_d0f5_f847_e709,
                    0xbfe4_2949_9499_d1a4,
                    0x3fa4_b757_5947_2743
                ],
                [
                    0x3fe1_745d_1745_d174,
                    0x3fe4_5d17_45d1_745d,
                    0xbfe1_745d_1745_d174
                ],
                [
                    0x3fd4_58a3_80d3_98d9,
                    0x3fdc_7c18_1ac1_d5fd,
                    0x3fea_ca0a_7ab0_33eb
                ],
            ]
        );
    }
}

fn transpose(matrix: M) -> M {
    std::array::from_fn(|i| std::array::from_fn(|j| matrix[j][i]))
}

fn constraint_product(left: M, right: M) -> M {
    left.map(|row| {
        std::array::from_fn(|j| {
            let order = if j == 0 { [1, 0, 2] } else { [2, 1, 0] };
            let [a, b, c] = order.map(|i| load(row[i]) * load(right[i][j]));
            store_double((a + b) + c)
        })
    })
}

fn project_double(matrix: M, v: V) -> V {
    std::array::from_fn(|i| {
        let order = if i == 0 { [2, 1, 0] } else { [0, 2, 1] };
        let [a, b, c] = order.map(|j| load(matrix[i][j]) * load(v[j]));
        store_double((a + b) + c)
    })
}

impl Body {
    pub fn constraint_axis(&self, axis: V) -> V {
        project_double(transpose(self.motion.core_matrix()), axis)
    }
}

fn normalized_axis(axis: V) -> Option<V> {
    let [x, y, z] = axis.map(load);
    let square = ((x * x) + (y * y)) + (z * z);
    (square >= load(1e-19)).then(|| {
        let factor = ccd::inverse_sqrt(square, 4);
        axis.map(|v| store_double(load(v) * factor))
    })
}

fn constraint_frame(axis: V) -> M {
    let axis = normalized_axis(axis).unwrap_or_else(|| unit(axis));
    let y = normalized_axis([axis[1], axis[2] - axis[0], -axis[1]])
        .or_else(|| normalized_axis([axis[2], -axis[2], axis[1] - axis[0]]))
        .expect("normalized axis has an orthogonal direction");
    // IVP_U_Matrix3::init_normized3_col (0x1000ebd5–0x1000ec3b)
    // subtracts the two extended products before storing each component.
    [cross_double(y, axis), y, axis]
}

fn rotation_error(matrix: M) -> V {
    let [x, y, z, w] = crate::rotation::from_matrix(matrix);
    let sign = if w < 0. { -1. } else { 1. };
    let cubic = load(f64::from(0.24_f32));
    let quintic = load(f64::from(0.58_f32));
    std::array::from_fn(|i| {
        let value = load([x, y, z][i]);
        let single = |v| load(f64::from(store_single(v)));
        let component = if i == 0 { single(value) } else { value };
        let square = value * component;
        let cube = square * component;
        let (square, coefficient) = if i == 0 {
            (single(square), single(cube))
        } else {
            (square, cube)
        };
        let fifth = (cube * square) * quintic;
        let error = (fifth + (coefficient * cubic)) + (component + component);
        sign * store_double(error)
    })
}

#[derive(Default)]
struct ConstraintUnit {
    cores: Vec<u32>,
    controllers: Vec<ConstraintId>,
}

impl PhysicsWorld {
    pub(super) fn script_axis_frames(
        &self,
        joint: &BallJoint,
        anchor: V,
        axis: V,
    ) -> ([M; 2], [V; 2]) {
        let bodies = [joint.a, joint.b].map(|id| &self.bodies[&id]);
        let offsets = bodies.map(|body| body.center_offset.map(|value| -value));
        let objects = std::array::from_fn(|i| {
            let body = bodies[i];
            let (position, basis) = body.core_pose_for_constraint(self.clock.time_seconds);
            let origin = if offsets[i] == [0.; 3] {
                position
            } else {
                // IVP_Real_Object::calc_at_matrix uses vmult4 with the
                // float shift (0x10009e25) to recover the object origin.
                transform_position(basis, position, offsets[i].map(|v| v as f32))
            };
            frame::Frame { basis, origin }
        });
        let frames = frame::Frame::from_world_axis(objects, offsets, anchor, axis);
        (
            frames.map(|frame| frame.basis),
            frames.map(frame::Frame::local_anchor),
        )
    }

    pub(super) fn constraint_order(&self) -> Vec<ConstraintId> {
        let mut registration: BTreeMap<u32, Vec<ConstraintId>> = BTreeMap::new();
        let mut owners = BTreeMap::new();
        let mut units: BTreeMap<u32, ConstraintUnit> = BTreeMap::new();
        let controllers: BTreeMap<_, _> = self
            .joints
            .iter()
            .map(|(&id, joint)| (id, &joint.anchors))
            .chain(
                self.springs
                    .iter()
                    .map(|(&id, spring)| (id, &spring.anchors)),
            )
            .collect();
        for (id, joint) in controllers {
            let cores = [joint.b, joint.a]
                .into_iter()
                .filter(|core| !self.bodies[core].fixed);
            let mut unit_key = None;
            let mut fused = false;
            for core in cores {
                let owner = *owners.entry(core).or_insert_with(|| {
                    units.insert(
                        core,
                        ConstraintUnit {
                            cores: vec![core],
                            controllers: vec![],
                        },
                    );
                    core
                });
                registration.entry(core).or_default().push(id);
                if let Some(key) = unit_key {
                    if key != owner {
                        let appended = units.remove(&owner).unwrap();
                        for &body in &appended.cores {
                            owners.insert(body, key);
                        }
                        units.get_mut(&key).unwrap().cores.extend(appended.cores);
                        fused = true;
                    }
                } else {
                    unit_key = Some(owner);
                }
            }
            let Some(key) = unit_key else { continue };
            let unit = units.get_mut(&key).unwrap();
            if fused {
                // The merged unit rebuilds its controller list from the
                // reverse core order and each core's reverse registration.
                let mut seen = BTreeSet::new();
                unit.controllers = unit
                    .cores
                    .iter()
                    .rev()
                    .flat_map(|core| registration[core].iter().copied().rev())
                    .filter(|id| seen.insert(*id))
                    .collect();
            } else {
                unit.controllers.push(id);
            }
        }
        units
            .into_values()
            .flat_map(|unit| unit.controllers.into_iter().rev())
            .filter(|id| self.joints.contains_key(id))
            .collect()
    }
}
