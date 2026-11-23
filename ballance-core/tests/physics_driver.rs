//! An external solver is exclusive, receives original manager operations, and
//! survives Physics Globals reset. These tests do not assert IVP parity.
use ballance_core::{
    Error, Result,
    backend::{BodyParameters, ForceController, world::*},
    utility::DeltaTime,
};
use std::sync::{Arc, Mutex};

type Calls = Arc<Mutex<Vec<(Vec<WorldCommand>, f32)>>>;
struct Probe {
    calls: Calls,
    ids: Vec<u32>,
    fail: bool,
}
impl PhysicsDriver for Probe {
    fn name(&self) -> &str {
        "test external solver"
    }
    fn advance(&mut self, commands: &[WorldCommand], dt: f32) -> Result<DriverOutput> {
        self.calls.lock().unwrap().push((commands.to_vec(), dt));
        if self.fail {
            return Err(Error("native solver failed".into()));
        }
        for c in commands {
            match c {
                WorldCommand::Reset(_) => self.ids.clear(),
                WorldCommand::Insert(d) => self.ids.push(d.id),
                WorldCommand::Remove(id) => self.ids.retain(|i| i != id),
                _ => (),
            }
        }
        Ok(DriverOutput {
            bodies: self
                .ids
                .iter()
                .map(|&id| DriverBody {
                    id,
                    position: [42.0, 43.0, 44.0],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                    velocity: [1.0, 2.0, 3.0],
                    angular_velocity: [4.0, 5.0, 6.0],
                    sleeping: false,
                    object_matrix: None,
                    core_matrix: None,
                })
                .collect(),
            time_seconds: 7.0,
            last_psi_seconds: 6.0,
            psi_steps: 99,
            ..Default::default()
        })
    }
}
fn definition() -> BodyDefinition {
    BodyDefinition {
        id: 7,
        body: BodyParameters::default(),
        shape: Shape::Sphere(1.0),
        material: Material {
            friction: 0.8,
            elasticity: 0.2,
        },
        fixed: false,
        frozen: false,
        collision_enabled: true,
        group: String::new(),
    }
}
#[test]
fn external_solver_receives_operations_once_and_owns_the_result() {
    let calls = Calls::default();
    let mut world = PhysicsWorld::with_driver(
        WorldConfig::default(),
        Box::new(Probe {
            calls: calls.clone(),
            ids: vec![],
            fail: false,
        }),
    )
    .unwrap();
    let mut invalid = definition();
    invalid.shape = Shape::Sphere(0.0);
    assert!(world.insert(invalid).is_err());
    world.insert(definition()).unwrap();
    assert!(world.insert(definition()).is_err());
    world
        .force(
            7,
            ForceController::from_direction(9, [0.0; 3], [1.0, 0.0, 0.0], 0.43).unwrap(),
        )
        .unwrap();
    world.advance(DeltaTime::from_millis(4.0).unwrap()).unwrap();
    assert_eq!(world.body(7).unwrap().position, [42.0, 43.0, 44.0]);
    assert_eq!(world.body(7).unwrap().velocity, [1.0, 2.0, 3.0]);
    assert_eq!(world.clock.time_seconds, 7.0);
    assert_eq!(world.clock.psi_steps, 99);
    world.advance(DeltaTime::from_millis(8.0).unwrap()).unwrap();
    let calls = calls.lock().unwrap();
    assert!(matches!(
        calls[0].0.as_slice(),
        [
            WorldCommand::Reset(_),
            WorldCommand::Insert(_),
            WorldCommand::Force(7, _)
        ]
    ));
    assert!(calls[1].0.is_empty());
    assert_eq!(calls[0].1.to_bits(), 0.001f32.to_bits());
    assert_eq!(
        calls[1].1.to_bits(),
        ((2.75f64 * f64::from(0.001_f32)) as f32).to_bits()
    );
}
#[test]
fn global_reset_and_clock_reset_keep_the_external_solver() {
    let calls = Calls::default();
    let mut world = PhysicsWorld::with_driver(
        WorldConfig::default(),
        Box::new(Probe {
            calls: calls.clone(),
            ids: vec![],
            fail: false,
        }),
    )
    .unwrap();
    world.insert(definition()).unwrap();
    world.advance(DeltaTime::from_millis(4.0).unwrap()).unwrap();
    world.reset(WorldConfig::default()).unwrap();
    world.reset_simulation_clock(DeltaTime::from_millis(4.0).unwrap());
    world.advance(DeltaTime::from_millis(0.0).unwrap()).unwrap();
    assert_eq!(world.bodies().count(), 0);
    assert!(matches!(
        calls.lock().unwrap()[1].0.as_slice(),
        [WorldCommand::Reset(_), WorldCommand::ResetClock]
    ));
}
#[test]
fn native_failure_propagates_without_advancing_the_rust_solver() {
    let mut world = PhysicsWorld::with_driver(
        WorldConfig::default(),
        Box::new(Probe {
            calls: Default::default(),
            ids: vec![],
            fail: true,
        }),
    )
    .unwrap();
    world.insert(definition()).unwrap();
    assert!(
        world
            .advance(DeltaTime::from_millis(4.0).unwrap())
            .unwrap_err()
            .0
            .contains("native solver failed")
    );
    assert_eq!(world.body(7).unwrap().position, [0.0; 3]);
}
