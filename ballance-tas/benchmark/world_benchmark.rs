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

fn square(y: f64, r: f64) -> [[f64; 3]; 4] {
    [[-r, y, -r], [r, y, -r], [-r, y, r], [r, y, r]]
}

fn hull(points: &[[f64; 3]]) -> Shape {
    let mesh = CollisionMesh::convex(points).unwrap();
    assert_eq!(mesh.triangle_count(), 2 * points.len() - 4);
    Shape::Convex(Arc::new(mesh))
}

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
fn world(kind: &str) -> (PhysicsWorld, u32) {
    let mut world = PhysicsWorld::new(WorldConfig {
        gravity: [0., -20., 0.],
        ..Default::default()
    })
    .unwrap();
    let target = if kind == "sphere" {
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
        world
            .insert(body(2, [0., 0.5, 0.], Shape::Sphere(0.5), false))
            .unwrap();
        2
    } else {
        // Same square footprint and top, with extra vertices only along the sides.
        let layers = match kind {
            "convex" => 2,
            "dense-convex" => 32,
            _ => panic!("unknown workload: {kind}"),
        };
        let points: Vec<_> = (0..layers)
            .flat_map(|i| {
                let y = 2. * f64::from(i) / f64::from(layers - 1) - 1.;
                square(y, 1. + 0.125 * (1. - y * y))
            })
            .collect();
        // Both hulls start 0.05 above the same platform, clear of its edges.
        let platform = [square(-1., 20.), square(1., 20.)].concat();
        world
            .insert(body(2, [0., 1., 0.], hull(&platform), true))
            .unwrap();
        world
            .insert(body(3, [0.4, 3.05, 0.], hull(&points), false))
            .unwrap();
        3
    };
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
    (world, target)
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
    assert!(count > 0, "frame count must be positive");
    let kinds =
        args.get(1)
            .map(|s| vec![s.as_str()])
            .unwrap_or(vec!["sphere", "convex", "dense-convex"]);
    let mut results = Vec::new();
    for kind in kinds {
        let (mut world, target) = world(kind);
        let mut elapsed = Duration::ZERO;
        let mut psi = 0;
        let mut active = 0;
        let mut contacts = 0;
        let mut collisions = 0;
        let mut hash = Sha256::new();
        let dt = DeltaTime::from_hz(240.).unwrap();
        #[cfg(feature = "physics-profile")]
        ballance_core::physics::world::profiling::start();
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
            collisions += world.collisions().len();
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
        let result = serde_json::json!({
            "workload": kind,
            "frames": count,
            "physics_mean_us": elapsed.as_secs_f64() * 1e6 / count as f64,
            "physics_frames_per_second": count as f64 / elapsed.as_secs_f64(),
            "psi_steps": psi,
            "awake_body_frames": active,
            "contact_frames": contacts,
            "mean_contacts_per_frame": contacts as f64 / count as f64,
            "collisions": collisions,
            "state_sha256": format!("{:x}", hash.finalize()),
        });
        #[cfg(feature = "physics-profile")]
        let result = {
            let mut result = result;
            result["component_timings"] =
                serde_json::to_value(ballance_core::physics::world::profiling::finish()).unwrap();
            result
        };
        results.push(result);
    }
    println!("{}", serde_json::to_string_pretty(&results).unwrap());
}
