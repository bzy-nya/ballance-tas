//! Main-path wiring, not TAS acceptance evidence.
use ballance_core::{Simulation, SimulationConfig, resources::ResourcePack};
use std::{path::Path, sync::OnceLock};

#[test]
fn main_path_loads_only_the_requested_entry_resource_without_selecting_a_level() {
    static ASSETS: OnceLock<ResourcePack> = OnceLock::new();
    let assets = ASSETS.get_or_init(|| {
        ResourcePack::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets")).unwrap()
    });
    let simulation = Simulation::new(assets.clone(), SimulationConfig::default()).unwrap();
    assert_eq!(simulation.identity().assets.len(), 52);
    let scene = simulation.session().scene();
    assert_eq!(scene.borrow().resources.len(), 1);
    assert!(scene.borrow().resources.contains_key("base"));
    assert_eq!(simulation.physics_world().bodies().count(), 0);
    assert_eq!(simulation.next_frame(), 0);
    assert!(!simulation.identity().settings.contains_key("tas_bootstrap"));
    assert!(!simulation.identity().settings.contains_key("sr_timer"));
    assert!(
        Simulation::new(
            assets.clone(),
            SimulationConfig {
                entry_resource: "absent".into(),
                ..Default::default()
            }
        )
        .is_err()
    );
}

#[test]
fn explicit_lifecycle_separates_level_instancing_from_body_and_mechanism_activation() {
    use ballance_core::{
        backend::{
            BodyParameters,
            world::{BallJoint, BodyDefinition, JointDefinition, JointKind, Material, Shape},
        },
        input::InputFrame,
        utility::DeltaTime,
    };

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (assets, system) = ResourcePack::load_with_guest_files(&root, b"..").unwrap();
    let level = assets.resource("Level_04").unwrap();
    let local = level.entities.keys().copied().take(2).collect::<Vec<_>>();
    let config = SimulationConfig {
        auto_start: false,
        system,
        ..Default::default()
    };
    let mut sim = Simulation::new(assets, config).unwrap();
    let input = InputFrame {
        delta: DeltaTime::from_millis(20.).unwrap(),
        state: Default::default(),
    };
    assert!(sim.session().scene().borrow().resources.is_empty());
    assert!(sim.instantiate_resource("missing", "level", None).is_err());
    sim.instantiate_resource("Level_04", "level", None).unwrap();
    assert!(sim.instantiate_resource("Level_04", "level", None).is_err());
    let a = sim.instance_entity("level", local[0]).unwrap();
    let b = sim.instance_entity("level", local[1]).unwrap();
    assert_eq!(sim.next_frame(), 0);
    assert_eq!(sim.physics_world().bodies().count(), 0);
    sim.step(&input).unwrap();
    assert_eq!(sim.physics_world().bodies().count(), 0);

    let scene = sim.session().scene();
    scene
        .borrow_mut()
        .set_matrix(
            b,
            [
                [2., 0., 0., 0.],
                [0., 1., 0., 0.],
                [0., 0., 1., 0.],
                [3., 0., 0., 1.],
            ],
            true,
        )
        .unwrap();
    let body = |id, x| BodyDefinition {
        id,
        body: BodyParameters {
            position: [x, 0., 0.],
            ..Default::default()
        },
        shape: Shape::Sphere(0.5),
        material: Material {
            friction: 0.,
            elasticity: 0.,
        },
        fixed: id == a,
        frozen: false,
        collision_enabled: true,
        group: String::new(),
    };
    sim.activate_body(body(a, 0.)).unwrap();
    sim.activate_body(body(b, 3.)).unwrap();
    let constraint = sim
        .add_constraint(JointDefinition {
            anchors: BallJoint {
                a,
                b,
                anchor_a: [3., 0., 0.],
                anchor_b: [0.; 3],
            },
            kind: JointKind::Hinge {
                axis_a: [1., 0., 0.],
                axis_b: [1., 0., 0.],
            },
        })
        .unwrap();
    assert_eq!(sim.next_frame(), 1);
    sim.step(&input).unwrap();
    assert!(sim.physics_world().has_constraint(constraint));
    assert_eq!(sim.physics_world().bodies().count(), 2);
    let matrix = scene.borrow().matrix(b).unwrap();
    let scale_squared: f32 = matrix[0][..3].iter().map(|x| x * x).sum();
    assert!((scale_squared - 4.).abs() < 1e-5);
    sim.deactivate_body(b).unwrap();
    assert!(!sim.physics_world().has_constraint(constraint));
    assert_eq!(sim.physics_world().bodies().count(), 1);
    assert_eq!(sim.instance_entity("level", local[1]).unwrap(), b);
}

#[test]
fn explicit_activation_reaches_the_core_hook_before_builtin_dispatch() {
    use ballance_core::{
        Error, Result, input::InputFrame, simulation::SimulationHooks, utility::DeltaTime,
    };
    use virtools_runtime::{
        behavior::{BlockContext, BlockResult},
        host::RuntimeContext,
    };

    struct OverrideStartup;
    impl SimulationHooks for OverrideStartup {
        fn override_block(
            &mut self,
            c: &mut BlockContext<'_>,
            r: &RuntimeContext<'_>,
        ) -> Result<Option<BlockResult>> {
            if r.resource == "manual"
                && r.scene.borrow().resources[r.resource]
                    .source
                    .document
                    .objects[c.node as usize]
                    .name
                    == b"Set Background Color"
            {
                return Err(Error("intercepted background node".into()));
            }
            Ok(None)
        }
    }

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let assets = ResourcePack::load(&root).unwrap();
    let entry = assets
        .resource("base")
        .unwrap()
        .find(b"Default Level", 8)
        .unwrap();
    let config = SimulationConfig {
        auto_start: false,
        ..Default::default()
    };
    let mut sim = Simulation::with_hooks(assets, config, OverrideStartup).unwrap();
    let input = InputFrame {
        delta: DeltaTime::from_millis(20.).unwrap(),
        state: Default::default(),
    };
    sim.instantiate_resource("base", "manual", None).unwrap();
    sim.step(&input).unwrap();
    let script = sim.instance_entity("manual", entry).unwrap();
    assert!(!sim.session().is_active(script));
    sim.set_script_active(script, true, true).unwrap();
    assert!(
        sim.step(&input)
            .unwrap_err()
            .0
            .contains("intercepted background node")
    );
}

#[test]
fn play_minion_preparation_removes_graph_objects_and_preserves_existing_order() {
    use ballance_core::tas_support::{BmlCompatibility, PlayMinionMode, sr_timer::SrTimerVersion};
    use std::collections::BTreeSet;
    use virtools_runtime::media::PLAY_MINION;

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let assets = ResourcePack::load(&root).unwrap();
    let sound = assets.resource("Sound").unwrap();
    let minions: BTreeSet<_> = sound
        .graph
        .behaviors
        .iter()
        .filter_map(|(&id, b)| {
            ((b.prototype, b.version) == (Some(PLAY_MINION.0), Some(PLAY_MINION.1))).then_some(id)
        })
        .collect();
    let mode = BmlCompatibility::new(SrTimerVersion::BmlPlus034)
        .with_play_minion_mode(PlayMinionMode::Rewrite);
    let config = SimulationConfig {
        auto_start: false,
        ..Default::default()
    };
    let mut sim = Simulation::with_hooks(assets, config, mode).unwrap();
    assert_eq!(sim.hooks().rewritten_play_minion_nodes(), 20);
    sim.instantiate_resource("Sound", "sound", None).unwrap();
    let scene = sim.session().scene();
    let scene = scene.borrow();
    let prepared = &scene.resources["sound"].source.graph;
    for &node in &minions {
        assert!(!prepared.behaviors.contains_key(&node));
        assert!(sim.instance_entity("sound", node).is_err());
    }
    for (&parent, b) in &prepared.behaviors {
        if sound.graph.behaviors[&parent].children != b.children {
            let expected: Vec<_> = sound
                .graph
                .ordered_children(parent)
                .into_iter()
                .filter(|id| !minions.contains(id))
                .collect();
            assert_eq!(prepared.ordered_children(parent), expected);
        }
    }
    let input_ports: BTreeSet<_> = minions
        .iter()
        .flat_map(|id| &sound.graph.behaviors[id].input_ports)
        .copied()
        .collect();
    let redirected: Vec<_> = prepared
        .links
        .iter()
        .filter_map(|(id, link)| {
            let original = &sound.graph.links[id];
            (original != link).then_some((original, link))
        })
        .collect();
    assert_eq!(redirected.len(), 1);
    let (before, after) = redirected[0];
    assert_eq!(after.source_port, before.source_port);
    assert!(input_ports.contains(&before.destination_port.unwrap()));
    assert!(prepared.behaviors.values().any(|b| {
        b.output_ports.contains(&after.destination_port.unwrap()) && b.prototype.is_none()
    }));
}
