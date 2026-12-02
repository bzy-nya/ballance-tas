//! Iterated impact response, distinct from the PSI friction/constraint solver.
//!
//! Algorithm derived from Ipion's IVP_Impact_Solver (1999–2000), as published
//! in doyaGu/ivp c13d9697. Original-game samples remain the parity oracle.
use super::{Body, Contact, math::*};
use crate::numerics::Extended as E;
use crate::numerics::{
    add, dot_single_xyz, load, load_single, mul, spill_double, square_root, store_double,
    store_single, sub, sub_double,
};

type F = [f32; 3];
fn f(v: f32) -> E {
    load(f64::from(v))
}
fn div(a: E, b: E) -> E {
    a / b
}
use crate::numerics::dot_single as dot;
fn scaled(a: F, factor: E) -> F {
    a.map(|v| store_single(mul(f(v), factor)))
}
fn plus(a: F, b: F) -> F {
    std::array::from_fn(|i| a[i] + b[i])
}
fn minus(a: F, b: F) -> F {
    std::array::from_fn(|i| a[i] - b[i])
}
fn cross(a: F, b: F) -> [E; 3] {
    let mut c = std::array::from_fn(|i| {
        let j = (i + 1) % 3;
        let k = (i + 2) % 3;
        sub_double(
            f64::from(a[j]) * f64::from(b[k]),
            f64::from(b[j]) * f64::from(a[k]),
        )
    });
    c[2] = f(store_single(c[2]));
    c
}
pub(super) fn norm(a: F) -> F {
    let square = dot_single_xyz(a, a);
    // IVP_U_Float_Point::fast_normize and normize (ivu_linear.cxx)
    // both compare against P_DOUBLE_EPS (0x1000e051, constant 0x10063480).
    if square < load(1e-19) {
        return a;
    }
    super::ccd::normalized_single(a.map(f64::from), square, 3)
}
pub(super) fn project(matrix: M, p: F, inverse: bool) -> F {
    let rows = if inverse {
        std::array::from_fn(|i| [matrix[0][i], matrix[1][i], matrix[2][i]])
    } else {
        matrix
    };
    let [a, b, c] = rows;
    // The float-vector transforms at 0x1000f690 and 0x1000f7d0 add
    // Y + Z before X in the first row and spill the last row to f64.
    if (signed_diagonal(&matrix) && p.iter().all(|axis| axis.is_finite()))
        || (p == [0.; 3] && matrix.iter().flatten().all(|axis| axis.is_finite()))
    {
        let [x, y, z] = p.map(f64::from);
        return [
            ((a[1] * y + a[2] * z) + a[0] * x) as f32,
            ((b[0] * x + b[1] * y) + b[2] * z) as f32,
            ((c[0] * x + c[1] * y) + c[2] * z) as f32,
        ];
    }
    let values = p.map(f64::from);
    let mut rounded = [0.; 3];
    let certified = rows.iter().zip(&mut rounded).all(|(row, output)| {
        let [x, y, z] = std::array::from_fn(|i| row[i] * values[i]);
        let sum = (x + y) + z;
        let error = ((x.abs() + y.abs()) + z.abs()) * (16. * f64::EPSILON) + f64::MIN_POSITIVE;
        *output = sum as f32;
        ((sum - error) as f32).to_bits() == ((sum + error) as f32).to_bits() && sum.is_finite()
    });
    if certified {
        return rounded;
    }
    let [x, y, z] = p.map(load_single);
    let products = |[a, b, c]: V| (mul(load(a), x), mul(load(b), y), mul(load(c), z));
    let (ax, ay, az) = products(a);
    let (bx, by, bz) = products(b);
    let (cx, cy, cz) = products(c);
    [
        store_single(add(add(ay, az), ax)),
        store_single(add(add(bx, by), bz)),
        store_single(spill_double(add(add(cx, cy), cz))),
    ]
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Core {
    fixed: bool,
    matrix: M,
    point: F,
    inverse_mass: f32,
    inverse_inertia: F,
    velocity: F,
    angular: F,
}
impl Core {
    fn new(body: &Body, point: V, second: bool) -> Self {
        let matrix = body.motion.core_matrix();
        let delta =
            std::array::from_fn::<_, 3, _>(|i| load(point[i] - body.motion.core_position[i]));
        let point = std::array::from_fn(|axis| {
            let order = if axis == 0 || !second {
                [1, 2, 0]
            } else {
                [0, 1, 2]
            };
            let p = order.map(|i| mul(load(matrix[i][axis]), delta[i]));
            store_single(add(add(p[0], p[1]), p[2]))
        });
        Self::at_anchor(body, point)
    }
    pub(super) fn at_anchor(body: &Body, point: F) -> Self {
        Self {
            fixed: body.fixed,
            matrix: body.motion.core_matrix(),
            point,
            inverse_mass: if body.fixed { 0. } else { 1.0_f32 / body.mass },
            inverse_inertia: body.inverse_inertia.map(|v| v as f32),
            velocity: plus(body.velocity, body.motion.impact_velocity_change),
            angular: plus(
                body.motion.core_angular(),
                body.motion.impact_angular_change,
            ),
        }
    }
    fn test_push(&self, world: F) -> (F, F) {
        self.test_push_local(project(self.matrix, world, true), world)
    }
    pub(super) fn test_push_local(&self, local: F, world: F) -> (F, F) {
        if self.fixed {
            return ([0.; 3], [0.; 3]);
        }
        let c = cross(self.point, local);
        let angular = std::array::from_fn(|i| {
            let p = mul(c[i], f(self.inverse_inertia[i]));
            store_single(if i == 2 { load(store_double(p)) } else { p })
        });
        (scaled(world, f(self.inverse_mass)), angular)
    }
    pub(super) fn surface_speed(&self, linear: F, angular: F) -> F {
        if self.fixed {
            return [0.; 3];
        }
        let c = cross(angular, self.point);
        std::array::from_fn(|i| {
            let mut v = add(
                add(
                    mul(c[2], load(self.matrix[i][2])),
                    mul(c[1], load(self.matrix[i][1])),
                ),
                mul(c[0], load(self.matrix[i][0])),
            );
            if i != 2 {
                v = f(store_single(v));
            }
            v = add(v, f(linear[i]));
            store_single(if i == 2 { load(store_double(v)) } else { v })
        })
    }
    fn virtual_mass(&self, direction: F) -> f64 {
        let (v, w) = self.test_push(direction);
        let speed = self.surface_speed(v, w).map(f);
        let square = add(
            add(mul(speed[0], speed[0]), mul(speed[1], speed[1])),
            mul(speed[2], speed[2]),
        );
        store_double(div(load(1.), square_root(square)))
    }
}

struct Solver {
    cores: [Core; 2],
    normal: F,
    cos: f32,
    sin: f32,
    last_push: [(F, F); 2],
}
impl Solver {
    fn delayed_core(&self, before: [Core; 2], rescue: f32) -> Option<usize> {
        let mass = self.cores.map(|core| {
            if core.fixed {
                f64::INFINITY
            } else {
                core.virtual_mass(self.normal)
            }
        });
        let delayed = if mass[0] > mass[1] { 0 } else { 1 };
        if self.cores[delayed].fixed {
            return None;
        }
        let mut speeds = self
            .cores
            .map(|core| core.surface_speed(core.velocity, core.angular));
        speeds[delayed] =
            before[delayed].surface_speed(before[delayed].velocity, before[delayed].angular);
        let closing = dot(minus(speeds[0], speeds[1]), self.normal);
        (closing < mul(f(rescue), f(-0.8333333))).then_some(delayed)
    }
    fn relative(&self) -> F {
        minus(
            self.cores[1].surface_speed(self.cores[1].velocity, self.cores[1].angular),
            self.cores[0].surface_speed(self.cores[0].velocity, self.cores[0].angular),
        )
    }
    fn direction(&self) -> F {
        let direction = norm(self.relative());
        let angle = dot(direction, self.normal);
        if angle > load(0.) {
            return [0.; 3];
        }
        if angle > -f(self.cos) {
            let tangent = std::array::from_fn(|i| {
                store_single(add(f(direction[i]), mul(f(self.normal[i]), -angle)))
            });
            let tangent = scaled(norm(tangent), f(self.sin));
            std::array::from_fn(|i| {
                store_single(sub(f(tangent[i]), mul(f(self.normal[i]), f(self.cos))))
            })
        } else {
            direction
        }
    }
    fn push(&mut self, direction: F, magnitude: f64) {
        let world = scaled(direction, load(magnitude));
        for i in 0..2 {
            let signed = if i == 0 { world } else { world.map(|v| -v) };
            let (v, w) = self.cores[i].test_push(signed);
            self.last_push[i] = (v, w);
            self.cores[i].velocity = plus(self.cores[i].velocity, v);
            self.cores[i].angular = plus(self.cores[i].angular, w);
        }
    }
    fn undo(&mut self) {
        for i in 0..2 {
            self.cores[i].velocity = minus(self.cores[i].velocity, self.last_push[i].0);
            self.cores[i].angular = minus(self.cores[i].angular, self.last_push[i].1);
        }
    }
    fn rescue(&mut self, direction: F, minimum: f32, panic: bool) {
        let opposite = direction.map(|v| -v);
        // The rescue projection subtracts the two stored surface speeds
        // directly in the accumulator, then projects the difference.
        let [first, second] = self
            .cores
            .map(|core| core.surface_speed(core.velocity, core.angular));
        let p =
            std::array::from_fn::<_, 3, _>(|i| mul(sub(f(second[i]), f(first[i])), f(opposite[i])));
        let mut velocity = add(add(p[2], p[1]), p[0]);
        if panic && velocity > load(0.) {
            velocity = load(0.);
        }
        let desired = store_double(sub(f(minimum), velocity));
        if desired < 0. {
            return;
        }
        let mut response = load(0.);
        for i in (0..2).rev() {
            if self.cores[i].fixed {
                continue;
            }
            let signed = if i == 0 { direction } else { opposite };
            let (v, w) = self.cores[i].test_push(signed);
            response = add(response, dot(signed, self.cores[i].surface_speed(v, w)));
        }
        let magnitude = store_double(div(load(desired), response));
        if magnitude >= 0. {
            self.push(direction, magnitude);
        }
    }
    fn run(&mut self, conservation: f64, rescue: f32, system_pushes: u32) -> bool {
        let mut masses = [0.; 2];
        for i in 0..2 {
            if !self.cores[i].fixed {
                masses[i] = self.cores[i].virtual_mass(self.normal);
            }
        }
        if self.cores[0].fixed {
            masses[0] = masses[1] * 100000.;
        }
        if self.cores[1].fixed {
            masses[1] = masses[0] * 100000.;
        }
        let initial = -dot(self.relative(), self.normal);
        if initial < f(1e-4) {
            self.rescue(self.normal.map(|v| -v), rescue, true);
            // Apply both impulses immediately if repeated rescue pushes
            // have failed to separate this contact.
            return system_pushes <= 10;
        }
        let impulse = store_double(mul(
            div(
                mul(mul(load(2.), load(masses[1])), initial),
                add(load(masses[0]), load(masses[1])),
            ),
            load(masses[0]),
        )) * f64::from(0.1_f32);
        let mut give_back = store_double(add(
            mul(initial, square_root(load(conservation))),
            mul(f(0.01), square_root(load(f64::from(system_pushes)))),
        ));
        let mut speed = store_double(initial);
        let mut pushes = 0;
        while speed > 0. && pushes < 100 {
            pushes += 1;
            self.push(self.direction(), impulse);
            speed = store_double(-dot(self.relative(), self.normal));
        }
        give_back += speed;
        let normal = self.normal.map(|v| -v);
        if give_back > 0. && pushes != 100 {
            self.push(normal, 1.);
            let change = store_double(dot(self.normal, self.relative())) + speed;
            let magnitude = if change.abs() > f64::from(1e-4_f32) {
                give_back / change
            } else {
                0.
            };
            self.undo();
            self.push(normal, magnitude);
        }
        self.rescue(normal, rescue, false);
        true
    }
}

/// Resolve a single impact. Keep the contact's synapse order for moving cores;
/// a fixed core is moved to the first slot by the long-term solver.
pub(super) struct Impact {
    pub changed: bool,
    pub pushed: [Option<u32>; 2],
}
pub(super) fn contact_anchors(a: &Body, b: &Body, contact: &Contact) -> [F; 2] {
    let primary = contact
        .friction
        .as_ref()
        .map_or(a.id, |state| state.body_id());
    let point = contact.friction.as_ref().map_or(contact.point, |state| {
        state.surface_contact(if primary == a.id { a } else { b }).1
    });
    [a, b].map(|body| Core::new(body, point, body.id != primary).point)
}

pub(super) fn resolve(
    a: &mut Body,
    b: &mut Body,
    contact: &mut Contact,
    psi: f64,
    system: bool,
    pushes: u32,
    prepared: Option<([F; 2], f32)>,
) -> Impact {
    if let Some(friction) = &contact.friction {
        let sphere = if friction.body_id() == a.id { &*a } else { &*b };
        let (normal, point) = friction.surface_contact(sphere);
        contact.point = point;
        contact.normal = normal.map(|v| f64::from(if sphere.id == a.id { -v } else { v }));
    }
    super::friction::initialize(a, b, contact);
    let contact_first = contact
        .friction
        .as_ref()
        .map_or(a.id, |state| state.body_id());
    let swap = b.fixed || (!a.fixed && contact_first == b.id);
    let (first, second, normal) = if swap {
        (&*b, &*a, contact.normal)
    } else {
        (&*a, &*b, contact.normal.map(|v| -v))
    };
    let conservation = first.material.elasticity * second.material.elasticity;
    let friction = first.material.friction * second.material.friction;
    let impact_friction = mul(add(square_root(f(conservation)), load(1.)), f(friction));
    let angle = load(libm::atan(store_double(impact_friction)));
    let square = mul(angle, angle);
    let cosine = add(
        sub(load(1.), mul(square, load(0.5))),
        mul(mul(square, square), f(1.0_f32 / 24.)),
    );
    let [first_anchor, second_anchor] =
        prepared.map_or_else(|| contact_anchors(a, b, contact), |(anchors, _)| anchors);
    let points = if swap {
        [second_anchor, first_anchor]
    } else {
        [first_anchor, second_anchor]
    };
    let mut solver = Solver {
        cores: [
            Core::at_anchor(first, points[0]),
            Core::at_anchor(second, points[1]),
        ],
        normal: normal.map(|v| v as f32),
        cos: store_single(cosine),
        sin: store_single(mul(cosine, impact_friction)),
        last_push: [([0.; 3], [0.; 3]); 2],
    };
    let before = std::array::from_fn(|i| {
        let body = if i == 0 { first } else { second };
        Core {
            velocity: body.velocity,
            angular: body.motion.core_angular(),
            ..solver.cores[i]
        }
    });
    if !system && dot(solver.relative(), solver.normal) >= load(0.) {
        return Impact {
            changed: false,
            pushed: [None; 2],
        };
    }
    let addon = prepared.map_or_else(|| rescue_addon(a, b, contact, psi), |(_, addon)| addon);
    let rescue = store_single(mul(add(f(0.02), f(addon)), f(1.2)));
    let debug = super::trace::settings()
        .impact
        .is_some_and(|t| contact.last_seen >= t && contact.last_seen < t + 0.02);
    if debug {
        eprintln!(
            "IMPACT_ANCHORS {:?}",
            [first.integration_state(), second.integration_state()]
        );
        eprintln!(
            "IMPACT pre cores={:?} normal={:?} cos={} sin={} conservation={conservation} rescue={rescue} addon={addon} pushes={pushes} contact={contact:?}",
            solver.cores, solver.normal, solver.cos, solver.sin
        );
        eprintln!(
            "IMPACT_INPUT {{\"inverse_masses\":{:?},\"inverse_inertias\":{:?},\"matrices\":{:?},\"points\":{:?},\"velocities\":{:?},\"angular\":{:?},\"fixed\":{:?},\"normal\":{:?},\"cos\":{},\"sin\":{},\"conservation\":{conservation},\"rescue\":{rescue},\"addon\":{addon},\"pushes\":{pushes}}}",
            solver.cores.map(|c| f64::from(c.inverse_mass)),
            solver.cores.map(|c| c.inverse_inertia.map(f64::from)),
            solver.cores.map(|c| c.matrix),
            solver.cores.map(|c| c.point.map(f64::from)),
            solver.cores.map(|c| c.velocity.map(f64::from)),
            solver.cores.map(|c| c.angular.map(f64::from)),
            solver.cores.map(|c| c.fixed),
            solver.normal.map(f64::from),
            f64::from(solver.cos),
            f64::from(solver.sin)
        );
    }
    let used = store_double(sub(
        load(1.),
        mul(
            div(
                load(1.),
                add(mul(load(f64::from(pushes)), load(0.5)), load(1.)),
            ),
            sub(load(1.), f(conservation)),
        ),
    ));
    let allow_delay = solver.run(used, rescue, pushes);
    let delayed = if allow_delay {
        solver.delayed_core(before, rescue)
    } else {
        None
    };
    if debug {
        eprintln!("IMPACT post cores={:?}", solver.cores);
        eprintln!(
            "IMPACT_OUTPUT {{\"velocities\":{:?},\"angular\":{:?}}}",
            solver.cores.map(|c| c.velocity.map(f64::from)),
            solver.cores.map(|c| c.angular.map(f64::from))
        );
    }
    let mut changed = false;
    let mut pushed = [None; 2];
    for (index, (body, core)) in (if swap {
        [(&mut *b, solver.cores[0]), (&mut *a, solver.cores[1])]
    } else {
        [(&mut *a, solver.cores[0]), (&mut *b, solver.cores[1])]
    })
    .into_iter()
    .enumerate()
    {
        if core.fixed {
            continue;
        }
        changed |= core.velocity != body.velocity || core.angular != body.motion.core_angular();
        body.motion.impact_velocity_change = [0.; 3];
        body.motion.impact_angular_change = [0.; 3];
        if delayed == Some(index) {
            body.motion.impact_velocity_change = minus(core.velocity, body.velocity);
            body.motion.impact_angular_change = minus(core.angular, body.motion.core_angular());
            continue;
        }
        pushed[index] = Some(body.id);
        let impulse = std::array::from_fn(|i| {
            (f64::from(core.velocity[i]) - f64::from(body.velocity[i]))
                / f64::from(core.inverse_mass)
        });
        let signed = if body.id == contact.key.a { 1. } else { -1. };
        contact.normal_impulse = dot_f64(impulse, contact.normal) * signed;
        contact.friction_impulse = std::array::from_fn(|i| {
            impulse[i] * signed - contact.normal[i] * contact.normal_impulse
        });
        body.velocity = core.velocity;
        body.set_core_angular(core.angular);
        body.sleeping = false;
    }
    Impact { changed, pushed }
}
pub(super) fn rescue_addon(a: &Body, b: &Body, contact: &Contact, psi: f64) -> f32 {
    let addon = contact
        .friction
        .as_ref()
        .map_or(0., |friction| friction.penetration_speed(psi));
    let mut uncertainty = load(0.);
    for body in [a, b] {
        if body.fixed || matches!(body.shape, super::Shape::Sphere(_)) {
            continue;
        }
        let angular = body.motion.core_angular().map(f);
        let square = add(
            add(mul(angular[0], angular[0]), mul(angular[1], angular[1])),
            mul(angular[2], angular[2]),
        );
        let square = mul(square, load(0.000025)).min(load(0.25));
        let cosine = crate::numerics::cosine(square_root(square));
        uncertainty = add(
            uncertainty,
            mul(
                mul(sub(load(1.), cosine), f(body.radius() as f32)),
                load(1. / psi),
            ),
        );
    }
    store_single(mul(add(load(addon), uncertainty), load(2.)))
}
fn dot_f64(a: V, b: V) -> f64 {
    super::math::dot(a, b)
}

#[cfg(test)]
#[test]
fn float_vector_projection_preserves_the_third_row_double_write() {
    let row = [1., 2.0_f64.powi(-24), 2.0_f64.powi(-54)];
    let matrix = [row; 3];
    let transpose = row.map(|axis| [axis; 3]);
    let expected = [0x3f80_0001, 0x3f80_0001, 0x3f80_0000];
    assert_eq!(project(matrix, [1.; 3], false).map(f32::to_bits), expected);
    assert_eq!(
        project(transpose, [1.; 3], true).map(f32::to_bits),
        expected
    );
}
