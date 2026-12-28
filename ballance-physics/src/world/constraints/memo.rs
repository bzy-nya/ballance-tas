//! Optional per-thread memoization for independent beam siblings. Keys are
//! solver inputs, never frame numbers, object addresses or proximity. A hash
//! chooses one slot; a hit requires equality of every input bit, including -0.
//! Nothing here is part of the world or its checkpoint.
use super::{Body, Joint, JointKind, M, V};
use std::cell::RefCell;

type Vector = [u64; 3];
type Matrix = [Vector; 3];
fn bits(v: V) -> Vector {
    v.map(f64::to_bits)
}
fn matrix(m: M) -> Matrix {
    m.map(bits)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Rigid {
    pose: Matrix,
    center: Vector,
    velocity: [u32; 3],
    spin: [u32; 3],
    impact_velocity: [u32; 3],
    impact_spin: [u32; 3],
    inverse_inertia: Vector,
    mass: u32,
    fixed: bool,
}

impl Rigid {
    fn new(b: &Body) -> Self {
        Self {
            pose: matrix(b.motion.core_matrix()),
            center: bits(b.motion.core_position),
            velocity: b.velocity.map(f32::to_bits),
            spin: b.motion.core_angular().map(f32::to_bits),
            impact_velocity: b.motion.impact_velocity_change.map(f32::to_bits),
            impact_spin: b.motion.impact_angular_change.map(f32::to_bits),
            inverse_inertia: bits(b.inverse_inertia),
            mass: b.mass.to_bits(),
            fixed: b.fixed,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Ball,
    Hinge(Vector, Vector),
    Slider(Vector, Matrix, Option<(u64, u64)>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    pair: [Rigid; 2],
    dt: u64,
    anchors: [Vector; 2],
    kind: Kind,
    frames: Option<[Matrix; 2]>,
}

impl Key {
    fn new(j: &Joint, a: &Body, b: &Body, dt: f64) -> Option<Self> {
        let kind = match j.kind {
            JointKind::Ball => Kind::Ball,
            JointKind::Hinge { axis_a, axis_b } if j.limits.is_none() => {
                Kind::Hinge(bits(axis_a), bits(axis_b))
            }
            JointKind::Slider { axis_a } => Kind::Slider(
                bits(axis_a),
                matrix(j.relative),
                j.limits.map(|(lo, hi)| (lo.to_bits(), hi.to_bits())),
            ),
            _ => return None,
        };
        Some(Self {
            pair: [Rigid::new(a), Rigid::new(b)],
            dt: dt.to_bits(),
            anchors: [bits(j.anchors.anchor_a), bits(j.anchors.anchor_b)],
            kind,
            frames: j.script_frames.map(|f| f.map(matrix)),
        })
    }

    fn index(&self) -> usize {
        let [a, b] = &self.pair;
        let mix = |body: &Rigid| {
            body.center[0]
                ^ body.center[1].rotate_left(17)
                ^ body.center[2].rotate_left(39)
                ^ u64::from(body.velocity[1])
                ^ u64::from(body.spin[0]).rotate_left(32)
        };
        let hash = mix(a) ^ mix(b).rotate_left(13) ^ self.anchors[0][1] ^ self.anchors[1][0];
        (hash.wrapping_mul(0x9e3779b97f4a7c15) >> (64 - LOG_SIZE)) as usize
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reply {
    velocity: [u32; 3],
    spin: [u32; 3],
}

impl Reply {
    fn read(b: &Body) -> Self {
        Self {
            velocity: b.velocity.map(f32::to_bits),
            spin: b.motion.core_angular().map(f32::to_bits),
        }
    }

    fn publish(self, b: &mut Body) {
        if !b.fixed {
            b.velocity = self.velocity.map(f32::from_bits);
            b.set_core_angular(self.spin.map(f32::from_bits));
        }
    }
}

const LOG_SIZE: usize = 12;
struct Cache {
    slots: Vec<Option<(Key, [Reply; 2])>>,
    audit: bool,
    hits: u64,
    misses: u64,
}

impl Drop for Cache {
    fn drop(&mut self) {
        if self.audit {
            eprintln!("joint audit hits={} misses={}", self.hits, self.misses);
        }
    }
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache {
        slots: vec![None; 1 << LOG_SIZE],
        audit: std::env::var_os("BALLANCE_CHECK_JOINT_CACHE").is_some(),
        hits: 0,
        misses: 0,
    });
}

pub(super) fn solve(j: &Joint, a: &mut Body, b: &mut Body, dt: f64) {
    let Some(key) = Key::new(j, a, b, dt) else {
        j.solve_direct(a, b, dt);
        return;
    };
    CACHE.with_borrow_mut(|cache| {
        let slot = &mut cache.slots[key.index()];
        if let Some((old, reply)) = slot.as_ref()
            && *old == key
        {
            if cache.audit {
                cache.hits += 1;
                assert!(j.solve_direct(a, b, dt));
                assert_eq!([Reply::read(a), Reply::read(b)], *reply);
                if cache.hits.is_multiple_of(65536) {
                    eprintln!("joint audit hits={} misses={}", cache.hits, cache.misses);
                }
            } else {
                reply[0].publish(a);
                reply[1].publish(b);
            }
            return;
        }
        cache.misses += 1;
        // Singular rows leave publication state untouched. Do not memoize them.
        if j.solve_direct(a, b, dt) {
            *slot = Some((key, [Reply::read(a), Reply::read(b)]));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::{
        BallJoint, BodyDefinition, BodyParameters, Material, PhysicsWorld, Shape, WorldConfig,
    };

    fn fixture(kind: JointKind, fixed: bool) -> (Joint, Body, Body) {
        let mut w = PhysicsWorld::new(WorldConfig::default()).unwrap();
        for id in [1, 2] {
            let mut body = BodyParameters::default();
            body.position = [f64::from(id), 2., -3.];
            w.insert(BodyDefinition {
                id,
                body,
                shape: Shape::Sphere(0.5),
                material: Material {
                    friction: 0.8,
                    elasticity: 0.2,
                },
                fixed: fixed && id == 1,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        }
        let a = w.body(1).unwrap().clone();
        let mut b = w.body(2).unwrap().clone();
        b.velocity = [0.5, 0.25, -0.5];
        b.set_core_angular([1.25, -0.125, 0.]);
        let mut joint = Joint {
            anchors: BallJoint {
                a: 1,
                b: 2,
                anchor_a: [0.5, 0.15, 0.25],
                anchor_b: [-0.5, 0.15, 0.25],
            },
            kind,
            relative: [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            limits: None,
            script_frames: None,
        };
        joint.initialize_script_frame(a.motion.core_matrix(), b.motion.core_matrix());
        (joint, a, b)
    }

    #[test]
    fn hash_match_never_substitutes_for_input_equality() {
        let (j, a, mut b) = fixture(JointKind::Ball, false);
        let dt = 1. / 66.;
        b.velocity[0] = 0.;
        let key = Key::new(&j, &a, &b, dt).unwrap();
        b.velocity[0] = -0.;
        let other = Key::new(&j, &a, &b, dt).unwrap();
        assert_eq!(key.index(), other.index());
        assert!(key != other);
        assert!(other != Key::new(&j, &a, &b, dt.next_up()).unwrap());
    }

    #[test]
    fn hits_publish_identical_velocity_and_spin_after_a_fork() {
        let axis = [0., 1., 0.];
        for kind in [
            JointKind::Ball,
            JointKind::Hinge {
                axis_a: axis,
                axis_b: axis,
            },
            JointKind::Slider { axis_a: axis },
        ] {
            for fixed in [true, false] {
                let (j, a, b) = fixture(kind.clone(), fixed);
                let dt = 1. / 66.;
                let (mut left, mut right) = (a.clone(), b.clone());
                assert!(j.solve_direct(&mut left, &mut right, dt));
                let check = |mut x: Body, mut y: Body| {
                    solve(&j, &mut x, &mut y, dt);
                    assert_eq!(Reply::read(&x), Reply::read(&left));
                    assert_eq!(Reply::read(&y), Reply::read(&right));
                    assert_eq!(
                        x.angular_velocity.map(f32::to_bits),
                        left.angular_velocity.map(f32::to_bits)
                    );
                    assert_eq!(
                        y.angular_velocity.map(f32::to_bits),
                        right.angular_velocity.map(f32::to_bits)
                    );
                };
                check(a.clone(), b.clone());
                let before = CACHE.with_borrow(|c| c.misses);
                check(a, b);
                assert_eq!(before, CACHE.with_borrow(|c| c.misses));
            }
        }
    }
}
