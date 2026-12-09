//! Deterministic solver workloads independent of the behavior runtime.
//! Run in release mode. Timers include advance and dynamic pose extraction;
//! per-frame state hashing is deliberately outside them.
use ballance_core::physics::{
    BodyParameters, DeltaTime, ForceController,
    world::{BodyDefinition, Material, PhysicsWorld, Shape, WorldConfig, collision::CollisionMesh},
};
use sha2::{Digest, Sha256};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn body(id: u32, position: [f64; 3], shape: Shape, fixed: bool) -> BodyDefinition {
    BodyDefinition {
        id,
        body: BodyParameters {
            position,
            ..Default::default()
        },
        shape,
        material: Material {
            friction: 0.8,
            elasticity: 0.2,
        },
        fixed,
        frozen: false,
        collision_enabled: true,
        group: String::new(),
    }
}
fn world(kind: &str) -> PhysicsWorld {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0., -20., 0.],
        ..Default::default()
    })
    .unwrap();
    let p = [
        [-500., 0., -500.],
        [-500., 0., 500.],
        [500., 0., 500.],
        [500., 0., -500.],
    ];
    let mesh = Arc::new(CollisionMesh::new(&p, &[[0, 1, 2], [0, 2, 3]]).unwrap());
    world
        .insert(body(1, [0.; 3], Shape::TriangleMesh(mesh), true))
        .unwrap();
    if kind == "sphere" {
        world
            .insert(body(2, [0., 0.5, 0.], Shape::Sphere(0.5), false))
            .unwrap();
    } else {
        let points = if kind == "convex" {
            (0..8)
                .map(|m| std::array::from_fn(|i| if m & (1 << i) == 0 { -1. } else { 1. }))
                .collect::<Vec<_>>()
        } else {
            // Irrational spacing avoids duplicate meridians and planar rings.
            (0..128)
                .map(|i| {
                    let y = 1. - 2. * (i as f64 + 0.5) / 128.;
                    let r = (1. - y * y).sqrt();
                    let a = i as f64 * 2.399963229728653;
                    [r * a.cos(), y, r * a.sin()]
                })
                .collect()
        };
        let hull = Arc::new(CollisionMesh::convex(&points).unwrap());
        world
            .insert(body(2, [0., 1., 0.], Shape::Convex(hull.clone()), true))
            .unwrap();
        world
            .insert(body(3, [0.4, 2.8, 0.], Shape::Convex(hull), false))
            .unwrap();
    }
    let target = if kind == "sphere" { 2 } else { 3 };
    world
        .force(
            target,
            ForceController {
                id: 1,
                position_cs: [0.; 3],
                impulse_ws: [0.0001, 0., 0.],
            },
        )
        .unwrap();
    world
}
fn main() {
    if cfg!(debug_assertions) {
        eprintln!("use --release");
        std::process::exit(1);
    }
    let args = std::env::args()
        .skip(1)
        .filter(|arg| arg != "--bench")
        .collect::<Vec<_>>();
    let count = args
        .first()
        .map(|s| s.parse::<usize>().unwrap())
        .unwrap_or(10_000);
    let kinds =
        args.get(1)
            .map(|s| vec![s.as_str()])
            .unwrap_or(vec!["sphere", "convex", "dense-convex"]);
    let mut results = Vec::new();
    for kind in kinds {
        let mut world = world(kind);
        let mut elapsed = Duration::ZERO;
        let mut psi = 0;
        let mut active = 0;
        let mut contacts = 0;
        let mut hash = Sha256::new();
        let dt = DeltaTime::from_hz(240.).unwrap();
        let target = if kind == "sphere" { 2 } else { 3 };
        for _ in 0..count {
            world.wake(target).unwrap();
            let old = world.progress().psi_steps;
            let start = Instant::now();
            world.advance(dt).unwrap();
            for b in world.bodies().filter(|b| !b.fixed) {
                std::hint::black_box(b.matrix());
            }
            elapsed += start.elapsed();
            psi += world.progress().psi_steps - old;
            active += world.bodies().filter(|b| !b.fixed && !b.sleeping).count();
            contacts += world.contacts().count();
            for b in world.bodies() {
                for x in b.position.into_iter().chain(b.orientation) {
                    hash.update(x.to_bits().to_le_bytes());
                }
                for x in b.velocity.into_iter().chain(b.angular_velocity) {
                    hash.update(x.to_bits().to_le_bytes());
                }
                hash.update([u8::from(b.sleeping)]);
            }
            for c in world.contacts() {
                hash.update(format!("{c:?}").as_bytes());
            }
            for c in world.collisions() {
                hash.update(format!("{c:?}").as_bytes());
            }
        }
        results.push(serde_json::json!({"workload":kind,"frames":count,"physics_mean_us":elapsed.as_secs_f64()*1e6/count as f64,"physics_frames_per_second":count as f64/elapsed.as_secs_f64(),"psi_steps":psi,"awake_body_frames":active,"contact_frames":contacts,"state_sha256":format!("{:x}",hash.finalize())}));
    }
    println!("{}", serde_json::to_string_pretty(&results).unwrap());
}
