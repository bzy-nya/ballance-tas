//! Iterated impact response, distinct from the PSI friction/constraint solver.
//!
//! Algorithm derived from Ipion's IVP_Impact_Solver (1999–2000), as published
//! in doyaGu/ivp c13d9697. Original-game samples remain the parity oracle.
use super::{Body, Contact, math::*};
use crate::numerics::Extended as E;
use crate::numerics::{
    add, certify_single, dot_single_xyz, load, load_single, mul, spill_double, square_root,
    store_double, store_single, sub, sub_double,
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
    let factor_f64 = store_double(factor);
    if factor_f64.is_finite() {
        return a.map(|v| {
            if !v.is_finite() {
                return store_single(mul(f(v), factor));
            }
            if v == 0. || factor_f64 == 0. {
                return (f64::from(v) * factor_f64) as f32;
            }
            let p = f64::from(v) * factor_f64;
            certify_single(p, p.abs() * (8. * f64::EPSILON) + f64::MIN_POSITIVE)
                .unwrap_or_else(|| store_single(mul(f(v), factor)))
        });
    }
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
#[cold]
#[inline(never)]
fn norm_slow(a: F) -> F {
    let square = dot_single_xyz(a, a);
    // IVP_U_Float_Point::fast_normize and normize (ivu_linear.cxx)
    // both compare against P_DOUBLE_EPS (0x1000e051, constant 0x10063480).
    if square < load(1e-19) {
        return a;
    }
    super::ccd::normalized_single(a.map(f64::from), square, 3)
}

#[inline]
pub(super) fn norm(a: F) -> F {
    let [x, y, z] = a.map(f64::from);
    let sq = (x * x + y * y) + z * z;
    if sq.is_finite() {
        if sq < 0.99e-19 {
            return a;
        }
        if sq > 1.01e-19 {
            let inv = 1.0_f64 / sq.sqrt();
            if inv.is_finite() {
                let mut out = [0.0_f32; 3];
                let mut ok = true;
                for (i, &c) in [x, y, z].iter().enumerate() {
                    let p = c * inv;
                    if c == 0. {
                        out[i] = p as f32;
                    } else if let Some(val) = certify_single(
                        p,
                        p.abs() * 2.0_f64.powi(-45) + f64::MIN_POSITIVE,
                    ) {
                        out[i] = val;
                    } else {
                        ok = false;
                        break;
                    }
                }
                if ok {
                    return out;
                }
            }
        }
    }
    norm_slow(a)
}
#[cold]
#[inline(never)]
fn project_row_slow(row: V, p: F, index: usize) -> f32 {
    let [x, y, z] = std::array::from_fn(|i| mul(load(row[i]), load_single(p[i])));
    let value = if index == 0 {
        add(add(y, z), x)
    } else {
        add(add(x, y), z)
    };
    store_single(if index == 2 {
        spill_double(value)
    } else {
        value
    })
}

#[inline]
pub(super) fn project(matrix: M, p: F, inverse: bool) -> F {
    let rows = if inverse {
        std::array::from_fn(|i| matrix.map(|row| row[i]))
    } else {
        matrix
    };
    let [vx, vy, vz] = p.map(f64::from);
    std::array::from_fn(|i| {
        let row = rows[i];
        let x = row[0] * vx;
        let y = row[1] * vy;
        let z = row[2] * vz;
        let sum = if i == 0 { (y + z) + x } else { (x + y) + z };
        // The bound covers the three products, two additions and the third
        // row's double store. Only ambiguous rows need extended arithmetic.
        // Preserve signed zeros when all products are exactly zero.
        let mag = (x.abs() + y.abs()) + z.abs();
        if mag == 0.
            && (row[0] == 0. || vx == 0.)
            && (row[1] == 0. || vy == 0.)
            && (row[2] == 0. || vz == 0.)
        {
            return sum as f32;
        }
        certify_single(sum, mag * (16. * f64::EPSILON) + f64::MIN_POSITIVE)
            .unwrap_or_else(|| project_row_slow(row, p, i))
    })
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
        let d = [
            point[0] - body.motion.core_position[0],
            point[1] - body.motion.core_position[1],
            point[2] - body.motion.core_position[2],
        ];
        let mut fast = [0.0_f32; 3];
        let mut ok = d[0].is_finite() && d[1].is_finite() && d[2].is_finite();
        if ok {
            for axis in 0..3 {
                let x = matrix[0][axis] * d[0];
                let y = matrix[1][axis] * d[1];
                let z = matrix[2][axis] * d[2];
                let sum = if axis == 0 || !second {
                    (y + z) + x
                } else {
                    (x + y) + z
                };
                let mag = x.abs() + y.abs() + z.abs();
                if mag == 0.
                    && matrix[0][axis].is_finite()
                    && matrix[1][axis].is_finite()
                    && matrix[2][axis].is_finite()
                {
                    fast[axis] = sum as f32;
                } else if let Some(v) =
                    certify_single(sum, mag * (16. * f64::EPSILON) + f64::MIN_POSITIVE)
                {
                    fast[axis] = v;
                } else {
                    ok = false;
                    break;
                }
            }
        }
        let point = if ok {
            fast
        } else {
            let delta = d.map(load);
            std::array::from_fn(|axis| {
                let order = if axis == 0 || !second {
                    [1, 2, 0]
                } else {
                    [0, 1, 2]
                };
                let p = order.map(|i| mul(load(matrix[i][axis]), delta[i]));
                store_single(add(add(p[0], p[1]), p[2]))
            })
        };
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
        // Product of two f32 values is exact in binary64 (<= 48 bits), so
        // rounding to f32 matches PC64 store_single bit-for-bit.
        let im = f64::from(self.inverse_mass);
        let linear = [
            (f64::from(world[0]) * im) as f32,
            (f64::from(world[1]) * im) as f32,
            (f64::from(world[2]) * im) as f32,
        ];
        let p = self.point.map(f64::from);
        let l = local.map(f64::from);
        let inv_i = self.inverse_inertia.map(f64::from);
        let fast_ang = (|| -> Option<F> {
            let mut out = [0.0_f32; 3];
            for i in 0..3 {
                let j = (i + 1) % 3;
                let k = (i + 2) % 3;
                let a = p[j] * l[k];
                let b = l[j] * p[k];
                if !inv_i[i].is_finite() {
                    return None;
                }
                if a == b && a.is_finite() {
                    out[i] = ((a - b) * inv_i[i]) as f32;
                    continue;
                }
                let diff = a - b;
                let c_val = if i == 2 {
                    f64::from(certify_single(
                        diff,
                        (a.abs() + b.abs()) * (8. * f64::EPSILON) + f64::MIN_POSITIVE,
                    )?)
                } else {
                    diff
                };
                let prod = c_val * inv_i[i];
                let err = ((a.abs() + b.abs()) * inv_i[i].abs() + prod.abs())
                    * (16. * f64::EPSILON)
                    + f64::MIN_POSITIVE;
                out[i] = certify_single(prod, err)?;
            }
            Some(out)
        })();
        let angular = fast_ang.unwrap_or_else(|| {
            let c = cross(self.point, local);
            std::array::from_fn(|i| {
                let p = mul(c[i], f(self.inverse_inertia[i]));
                store_single(if i == 2 { load(store_double(p)) } else { p })
            })
        });
        (linear, angular)
    }
    pub(super) fn surface_speed(&self, linear: F, angular: F) -> F {
        if self.fixed {
            return [0.; 3];
        }
        if let Some(fast) = self.surface_speed_fast(linear, angular) {
            return fast;
        }
        self.surface_speed_slow(linear, angular)
    }

    #[inline]
    fn surface_speed_fast(&self, linear: F, angular: F) -> Option<F> {
        let a = angular.map(f64::from);
        let p = self.point.map(f64::from);
        let p0a = a[1] * p[2];
        let p0b = a[2] * p[1];
        let c0 = p0a - p0b;
        let c0_exact = p0a == p0b && p0a.is_finite();
        let c0_err = if c0_exact {
            0.0
        } else {
            (p0a.abs() + p0b.abs()) * (2. * f64::EPSILON)
        };
        let p1a = a[2] * p[0];
        let p1b = a[0] * p[2];
        let c1 = p1a - p1b;
        let c1_exact = p1a == p1b && p1a.is_finite();
        let c1_err = if c1_exact {
            0.0
        } else {
            (p1a.abs() + p1b.abs()) * (2. * f64::EPSILON)
        };
        let p2a = a[0] * p[1];
        let p2b = a[1] * p[0];
        let c2_raw = p2a - p2b;
        let c2_exact = p2a == p2b && p2a.is_finite();
        let c2 = if c2_exact {
            f64::from(c2_raw as f32)
        } else {
            let c2_err = (p2a.abs() + p2b.abs()) * (8. * f64::EPSILON) + f64::MIN_POSITIVE;
            f64::from(certify_single(c2_raw, c2_err)?)
        };
        let mut out = [0.0_f32; 3];
        for i in 0..3 {
            let m = self.matrix[i];
            let lin = f64::from(linear[i]);
            if !lin.is_finite() {
                return None;
            }
            let t2 = c2 * m[2];
            let t1 = c1 * m[1];
            let t0 = c0 * m[0];
            let val = (t2 + t1) + t0;
            let dot_exact_zero = t2 == 0.
                && t1 == 0.
                && t0 == 0.
                && m[0].is_finite()
                && m[1].is_finite()
                && m[2].is_finite()
                && (c1_exact || m[1] == 0.)
                && (c0_exact || m[0] == 0.);
            if dot_exact_zero {
                out[i] = if i != 2 {
                    crate::numerics::add_single(val as f32, linear[i])
                } else {
                    (val + lin) as f32
                };
                continue;
            }
            let mut err = (t2.abs() + t1.abs() + t0.abs()) * (16. * f64::EPSILON)
                + c1_err * m[1].abs()
                + c0_err * m[0].abs()
                + f64::MIN_POSITIVE;
            if i != 2 {
                let v32 = certify_single(val, err)?;
                out[i] = crate::numerics::add_single(v32, linear[i]);
            } else {
                let sum = val + lin;
                err += (sum.abs() + lin.abs()) * (4. * f64::EPSILON);
                out[2] = certify_single(sum, err)?;
            }
        }
        Some(out)
    }

    #[cold]
    #[inline(never)]
    fn surface_speed_slow(&self, linear: F, angular: F) -> F {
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
    angular_limit: &crate::rotation::AngularSpeedLimit,
    system: bool,
    prepared: Option<([F; 2], f32, u32)>,
) -> Impact {
    let pushes = prepared.map_or(0, |(_, _, count)| count);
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
        prepared.map_or_else(|| contact_anchors(a, b, contact), |(anchors, _, _)| anchors);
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
    let addon = prepared.map_or_else(|| rescue_addon(a, b, contact, psi), |(_, addon, _)| addon);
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
    // IVP bounds each contact response before delay selection and before
    // propagating the impulse to the next contact (0x100232d4–0x10023505).
    for core in &mut solver.cores {
        if !core.fixed {
            angular_limit.apply(&mut core.angular);
            crate::rotation::limit_linear_speed(&mut core.velocity);
        }
    }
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

#[cfg(test)]
#[test]
fn projection_matches_extended_rows_in_both_directions() {
    let mut seed = 0xed51_4b78_0c62_593d_u64;
    let mut sample = || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        (seed as i64 as f64) / (1_u64 << 63) as f64
    };
    for _ in 0..2048 {
        let [a, b, c, d, e, f, x, y, z] = std::array::from_fn(|_| sample());
        let matrix = [[a, b, c], [d, -d, e], [0., f, -0.]];
        for p in [
            [x as f32, y as f32, z as f32],
            [1., 1., 0.],
            [-0., 0., -0.],
            [f32::MIN_POSITIVE; 3],
        ] {
            let expected = std::array::from_fn(|i| project_row_slow(matrix[i], p, i).to_bits());
            let transposed = std::array::from_fn(|i| matrix.map(|row| row[i]));
            assert_eq!(project(matrix, p, false).map(f32::to_bits), expected);
            assert_eq!(project(transposed, p, true).map(f32::to_bits), expected);
        }
    }
}
