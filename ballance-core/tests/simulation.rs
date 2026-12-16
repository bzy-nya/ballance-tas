//! Engine-frame contracts on fixed synthetic resource data, not game parity.
use ballance_core::{
    Error, Result, Simulation, SimulationConfig,
    input::InputFrame,
    physics::{
        BodyParameters, DeltaTime,
        world::{BodyDefinition, Material, Shape},
    },
    resources::ResourcePack,
    simulation::{FrameContext, SimulationHooks},
};
use ballance_host::{assets::parameter::Value, host::RuntimeContext};
use std::{cell::Cell, ops::ControlFlow, sync::Arc};

fn resources() -> ResourcePack {
    ResourcePack::empty_native(["test"])
}
fn config() -> SimulationConfig {
    SimulationConfig {
        entry_resource: "test".into(),
        ..Default::default()
    }
}
fn input(ms: f32) -> InputFrame {
    InputFrame {
        delta: DeltaTime::from_millis(ms).unwrap(),
        state: Default::default(),
    }
}
#[derive(Default)]
struct Probe {
    parameter: Option<u32>,
    body: Option<u32>,
    loads: u64,
    before: u64,
    before_physics: u64,
    after: u64,
    fail_at: Option<u64>,
}
impl SimulationHooks for Probe {
    fn loaded(&mut self, _: &RuntimeContext<'_>) -> Result<()> {
        self.loads += 1;
        Ok(())
    }
    fn before_scripts(&mut self, frame: FrameContext<'_>) -> Result<()> {
        self.before += 1;
        if self.body.is_none() {
            let mut scene = frame.scene.borrow_mut();
            let id = scene.create(41, b"probe".to_vec(), "test", true)?;
            frame
                .physics
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters {
                        velocity: [1.0, 0.0, 0.0],
                        ..Default::default()
                    },
                    shape: Shape::Sphere(0.5),
                    material: Material {
                        friction: 0.0,
                        elasticity: 0.0,
                    },
                    fixed: false,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .map_err(|error| ballance_core::Error(error.0))?;
            self.body = Some(id);
            let parameter = scene.create(3, b"variable".to_vec(), "test", true)?;
            frame.parameters.insert(parameter, Value::integer(0))?;
            self.parameter = Some(parameter);
        }
        let parameter = self.parameter.unwrap();
        let value = frame.parameters.read(parameter)?.as_int()?;
        frame
            .parameters
            .write(parameter, Value::integer(value + 1))?;
        Ok(())
    }
    fn before_physics(&mut self, _: FrameContext<'_>) -> Result<()> {
        assert_eq!(self.before, self.after + 1);
        self.before_physics += 1;
        Ok(())
    }
    fn after_physics(&mut self, _: FrameContext<'_>) -> Result<()> {
        assert_eq!(self.before_physics, self.after + 1);
        if self.fail_at == Some(self.after) {
            return Err(Error("injected manager failure".into()));
        }
        self.after += 1;
        Ok(())
    }
}
fn simulation() -> Simulation<Probe> {
    Simulation::with_hooks(resources(), config(), Probe::default()).unwrap()
}
#[test]
fn first_step_consumes_one_input_and_runs_each_manager_once() {
    let mut simulation = simulation();
    assert_eq!(simulation.next_frame(), 0);
    let input = input(3.787879);
    let observed = simulation.step(&input).unwrap();
    assert_eq!(observed.frame, 0);
    assert_eq!(
        observed.delta.millis().to_bits(),
        input.delta.millis().to_bits()
    );
    assert_eq!(observed.input, Some(input.state));
    assert!(observed.world.as_ref().unwrap().level.is_none());
    assert!(observed.events.is_empty());
    assert_eq!(simulation.next_frame(), 1);
    assert_eq!(
        (
            simulation.hooks().loads,
            simulation.hooks().before,
            simulation.hooks().before_physics,
            simulation.hooks().after
        ),
        (1, 1, 1, 1)
    );
}
#[test]
fn batch_matches_individual_steps_with_variable_and_zero_dt() {
    let inputs: Vec<_> = [0.0, 3.787879, 1.0, 16.666668, 0.0, 27.3]
        .into_iter()
        .map(input)
        .collect();
    let mut single = simulation();
    let expected: Vec<_> = inputs
        .iter()
        .map(|i| single.step(i).unwrap().clone())
        .collect();
    let mut batch = simulation();
    let mut actual = Vec::new();
    let report = batch
        .step_batch(&inputs, |o| {
            actual.push(o.clone());
            ControlFlow::Continue(())
        })
        .unwrap();
    assert_eq!(actual, expected);
    assert_eq!(
        batch.physics_world().progress(),
        single.physics_world().progress()
    );
    assert_eq!(report.processed_frames, inputs.len() as u64);
    assert_eq!(
        report.simulation_ms,
        inputs
            .iter()
            .map(|i| f64::from(i.delta.millis()))
            .sum::<f64>()
    );
    assert!(!report.interrupted);
    for (observation, input) in actual.iter().zip(&inputs) {
        assert_eq!(
            observation.delta.millis().to_bits(),
            input.delta.millis().to_bits()
        );
    }
}
#[test]
fn early_stop_does_not_fetch_the_next_input_and_resumes_at_the_next_frame() {
    let reads = Cell::new(0);
    let inputs = (0..100).map(|_| {
        reads.set(reads.get() + 1);
        input(4.0)
    });
    let mut simulation = simulation();
    let report = simulation
        .step_batch(inputs, |_| ControlFlow::Break(()))
        .unwrap();
    assert_eq!(reads.get(), 1);
    assert_eq!(report.processed_frames, 1);
    assert!(report.interrupted);
    assert_eq!(simulation.step(&input(7.0)).unwrap().frame, 1);
    let empty = simulation
        .step_batch(std::iter::empty::<InputFrame>(), |_| unreachable!())
        .unwrap();
    assert_eq!(empty.processed_frames, 0);
    assert_eq!(simulation.next_frame(), 2);
}
#[test]
fn shared_resources_have_independent_variables_objects_physics_and_clocks() {
    let pack = resources();
    let source = pack.resource("test").unwrap();
    let mut a = Simulation::with_hooks(pack.clone(), config(), Probe::default()).unwrap();
    let mut b = Simulation::with_hooks(pack, config(), Probe::default()).unwrap();
    assert!(Arc::ptr_eq(
        &source,
        &a.runtime_state().scene().borrow().resources["test"].source
    ));
    a.step(&input(16.0)).unwrap();
    assert_eq!(b.next_frame(), 0);
    assert_eq!(b.physics_world().progress().time_seconds, 0.0);
    assert!(
        b.runtime_state()
            .scene()
            .borrow()
            .objects()
            .all(|o| o.name != b"probe")
    );
    b.step(&input(4.0)).unwrap();
    let p = a.hooks().parameter.unwrap();
    a.runtime_state_mut()
        .edit_world()
        .parameters
        .write(p, Value::integer(99))
        .unwrap();
    assert_eq!(
        b.runtime_state()
            .parameter(b.hooks().parameter.unwrap())
            .unwrap()
            .as_int()
            .unwrap(),
        1
    );
    assert_ne!(a.physics_world().progress(), b.physics_world().progress());
    assert_eq!(source.objects.len(), 0);
}
#[test]
fn batch_failure_reports_completed_prefix_and_execution_failure_invalidates_instance() {
    let mut simulation = Simulation::with_hooks(
        resources(),
        config(),
        Probe {
            fail_at: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    let error = simulation
        .step_batch([input(4.0), input(7.0), input(9.0)], |_| {
            ControlFlow::Continue(())
        })
        .unwrap_err();
    assert_eq!(error.completed.processed_frames, 1);
    assert_eq!(error.completed.simulation_ms, 4.0);
    assert_eq!(error.failed_frame, 1);
    assert!(error.source.0.contains("injected manager failure"));
    assert!(
        simulation
            .step(&input(4.0))
            .unwrap_err()
            .0
            .contains("invalid")
    );
}

#[test]
fn caller_workers_share_resource_definitions_and_create_independent_instances() {
    let pack = resources();
    let workers: Vec<_> = (0..2)
        .map(|_| {
            let resources = pack.clone();
            std::thread::spawn(move || {
                let mut simulation =
                    Simulation::with_hooks(resources, config(), Probe::default()).unwrap();
                (0..4)
                    .map(|_| simulation.step(&input(4.0)).unwrap().clone())
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(results[0], results[1]);
}

#[test]
fn borrowed_observation_reuses_body_storage_and_owned_history_stays_independent() {
    let mut simulation = simulation();
    assert!(simulation.observation().is_none());
    let first = simulation.step(&input(4.)).unwrap();
    let body_storage = first.world.as_ref().unwrap().bodies.as_ptr();
    let saved = first.clone();
    let second = simulation.step(&input(7.)).unwrap();
    assert_eq!(second.world.as_ref().unwrap().bodies.as_ptr(), body_storage);
    assert_eq!(saved.frame, 0);
    assert_eq!(second.frame, 1);
    assert_eq!(simulation.observation().unwrap().frame, 1);
    assert_ne!(simulation.observation(), Some(&saved));
    let mut bad = input(4.);
    bad.state.mouse.wheel = f32::NAN;
    assert!(simulation.step(&bad).is_err());
    assert_eq!(
        simulation.observation().unwrap().frame,
        1,
        "invalid input must not discard the last completed frame"
    );
}

#[test]
fn hook_events_are_per_frame_and_failed_steps_publish_no_partial_observation() {
    struct Events;
    impl SimulationHooks for Events {
        fn finish_frame(
            &mut self,
            frame: u64,
            o: &mut ballance_core::observation::FrameOutput,
        ) -> Result<()> {
            o.events.push(ballance_core::observation::GameEvent {
                name: "event".into(),
                data: frame.to_string(),
            });
            if frame == 2 {
                return Err(Error("failed observation hook".into()));
            }
            Ok(())
        }
    }
    let mut simulation = Simulation::with_hooks(resources(), config(), Events).unwrap();
    let first = simulation.step(&input(0.)).unwrap();
    let events_storage = first.events.as_ptr();
    assert_eq!(first.events.len(), 1);
    let second = simulation.step(&input(0.)).unwrap();
    assert_eq!(second.events.len(), 1);
    assert_eq!(second.events[0].data, "1");
    assert_eq!(second.events.as_ptr(), events_storage);
    assert!(simulation.step(&input(0.)).is_err());
    assert!(simulation.observation().is_none());
    assert!(simulation.events().is_empty());
    assert!(simulation.sample_gameplay().is_err());
    assert!(
        simulation
            .step(&input(0.))
            .unwrap_err()
            .0
            .contains("invalid")
    );
}

#[test]
fn external_commands_keep_their_delivery_boundary_without_a_queue_hint() {
    use ballance_host::{
        host::Command,
        scene::{Message, Recipient},
    };

    #[derive(Default, Clone)]
    struct External {
        target: Option<u32>,
        group: Option<u32>,
        sent: bool,
    }

    impl SimulationHooks for External {
        fn before_scripts(&mut self, frame: FrameContext<'_>) -> Result<()> {
            if self.target.is_none() {
                let mut scene = frame.scene.borrow_mut();
                let target = scene.create(41, b"target".to_vec(), "test", true)?;
                let group = scene.create(23, b"listeners".to_vec(), "test", true)?;
                scene.insert_group_member(group, target)?;
                self.target = Some(target);
                self.group = Some(group);
            }
            Ok(())
        }

        fn commands(&mut self) -> Vec<Command> {
            if std::mem::replace(&mut self.sent, true) {
                return Vec::new();
            }
            [
                Recipient::Single(self.target.unwrap()),
                Recipient::Group(self.group.unwrap()),
                Recipient::Broadcast(41),
            ]
            .map(|recipient| {
                Command::Send(Message {
                    kind: b"Refresh".to_vec(),
                    sender: None,
                    recipient,
                    values: vec![],
                })
            })
            .into()
        }
    }

    let mut sim = Simulation::with_hooks(resources(), config(), External::default()).unwrap();
    sim.step_headless(&input(4.0)).unwrap();
    let id = sim.hooks().target.unwrap();
    let group = sim.hooks().group.unwrap();
    assert_eq!(sim.runtime_state().received_kind_count(id, b"Refresh"), 0);
    let pending = sim.checkpoint().unwrap();
    for _ in 0..2 {
        sim.restore_checkpoint(&pending).unwrap();
        sim.step_headless(&input(4.0)).unwrap();
        assert_eq!(sim.runtime_state().received_kind_count(id, b"Refresh"), 3);
        assert_eq!(
            sim.runtime_state().received_kind_count(group, b"Refresh"),
            1
        );
        assert_eq!(sim.gameplay_runtime_stats().unwrap().class_broadcasts, 1);
        sim.step_headless(&input(4.0)).unwrap();
        assert_eq!(sim.runtime_state().received_kind_count(id, b"Refresh"), 0);
    }
}

#[test]
fn output_is_published_once_even_when_a_headless_tick_is_never_sampled() {
    #[derive(Clone, Default)]
    struct Counter(u32);
    impl SimulationHooks for Counter {
        fn finish_frame(
            &mut self,
            _: u64,
            out: &mut ballance_core::observation::FrameOutput,
        ) -> Result<()> {
            self.0 += 1;
            out.events.push(ballance_core::observation::GameEvent {
                name: "publish".into(),
                data: self.0.to_string(),
            });
            Ok(())
        }
    }
    let mut sim = Simulation::with_hooks(resources(), config(), Counter::default()).unwrap();
    let dt = input(4.);
    assert!(sim.sample_gameplay().is_err());
    sim.step_headless(&input(17.)).unwrap();
    sim.step_headless(&dt).unwrap();
    assert_eq!(sim.sample_gameplay().unwrap().delta, dt.delta);
    for _ in 0..3 {
        assert_eq!(sim.sample_gameplay().unwrap().events[0].data, "2");
    }
    assert!(sim.observation().is_none());
    let full = sim.step(&dt).unwrap().clone();
    assert_eq!(full.events[0].data, "3");
    assert_eq!(sim.sample_gameplay().unwrap().events, full.events);
    assert_eq!(sim.observation(), Some(&full));
}
