//! Exercise authored Session graphs through the real level physics host.
use super::*;
use std::sync::Arc;
use virtools_runtime::assets::{
    behavior::{Behavior, Graph, Link, Port},
    geometry::Entity,
    nmo::{Document, Object},
    parameter::{ENTITY_3D, FLOAT, Parameter, Parameters, VECTOR, Value},
    scene::{BehaviorOwner, SceneResource},
};
use virtools_runtime::session::Session;
struct Build(SceneResource);
impl Build {
    fn new(padding: usize) -> Self {
        let mut b = Self(SceneResource {
            document: Document {
                engine_version: 0,
                product_version: 0,
                product_build: 0,
                objects: vec![],
                managers: vec![],
                dependencies: vec![],
                attachments: vec![],
            },
            meshes: Default::default(),
            entities: Default::default(),
            groups: Default::default(),
            tables: Default::default(),
            parameters: Parameters {
                entries: Default::default(),
            },
            graph: Graph {
                prepared_child_order: Default::default(),
                behaviors: Default::default(),
                links: Default::default(),
                ports: Default::default(),
            },
            operations: Default::default(),
            lifecycle: Default::default(),
            owners: Default::default(),
            attribute_types: vec![],
            messages: vec![],
            frozen: None,
            execution: None,
        });
        for _ in 0..padding {
            b.object(1);
        }
        b
    }
    fn object(&mut self, class_id: u32) -> u32 {
        let id = self.0.document.objects.len() as u32;
        self.0.document.objects.push(Object {
            saved_id: id + 1,
            class_id,
            file_offset: 0,
            name: format!("test-{id}").into_bytes(),
            chunk: None,
        });
        id
    }
    fn entity(&mut self, x: f32) -> u32 {
        let id = self.object(41);
        let mut matrix = virtools_runtime::context::identity();
        matrix[3][0] = x;
        self.0.entities.insert(
            id,
            Entity {
                pickable: true,
                world_matrix: matrix,
                parent: None,
                current_mesh: None,
                meshes: vec![],
            },
        );
        id
    }
    fn node(&mut self, guid: Option<Guid>, nin: usize, nout: usize, version: u32) -> u32 {
        let id = self.object(8);
        let mut ports = |n, flags| {
            (0..n)
                .map(|_| {
                    let id = self.object(9);
                    self.0.graph.ports.insert(id, Port { flags });
                    id
                })
                .collect()
        };
        let input_ports = ports(nin, 1);
        let output_ports = ports(nout, 2);
        self.0.graph.behaviors.insert(
            id,
            Behavior {
                flags: if guid.is_some() { 0x8008 } else { 2 },
                prototype: guid,
                version: guid.map(|_| version),
                priority: 0,
                compatible_class: 19,
                target: None,
                children: vec![],
                links: vec![],
                operations: vec![],
                input_parameters: vec![],
                output_parameters: vec![],
                local_parameters: vec![],
                input_ports,
                output_ports,
            },
        );
        id
    }
    fn value(&mut self, v: Value) -> u32 {
        let id = self.object(3);
        self.0.parameters.entries.insert(
            id,
            Parameter::Data {
                value: v,
                destinations: vec![],
            },
        );
        id
    }
    fn input(&mut self, node: u32, value: Value) -> u32 {
        let guid = value.guid;
        let data = self.value(value);
        let id = self.object(2);
        self.0.parameters.entries.insert(
            id,
            Parameter::Input {
                guid,
                source: Some(data),
                shared: false,
                disabled: false,
            },
        );
        self.0
            .graph
            .behaviors
            .get_mut(&node)
            .unwrap()
            .input_parameters
            .push(id);
        data
    }
    fn local(&mut self, node: u32, value: Value) {
        let id = self.value(value);
        self.0.document.objects[id as usize].class_id = 45;
        self.0
            .graph
            .behaviors
            .get_mut(&node)
            .unwrap()
            .local_parameters
            .push(id);
    }
    fn script(&mut self, owner: u32, guid: Guid, version: u32) -> (u32, u32) {
        let root = self.node(None, 1, 0, version);
        let child = self.node(Some(guid), 2, 2, version);
        self.0
            .graph
            .behaviors
            .get_mut(&root)
            .unwrap()
            .children
            .push(child);
        let link = self.object(6);
        let source = self.0.graph.behaviors[&root].input_ports[0];
        let dest = self.0.graph.behaviors[&child].input_ports[0];
        self.0.graph.links.insert(
            link,
            Link {
                source_port: Some(source),
                destination_port: Some(dest),
                current_delay: 0,
                initial_delay: 0,
            },
        );
        self.0
            .graph
            .behaviors
            .get_mut(&root)
            .unwrap()
            .links
            .push(link);
        self.0
            .owners
            .entry(owner)
            .or_insert(BehaviorOwner {
                scripts: vec![],
                attributes: vec![],
                priority: 0,
                scene_flags: None,
            })
            .scripts
            .push(root);
        (root, child)
    }
    fn physicalize(&mut self, owner: u32, fixed: bool) -> u32 {
        let (root, node) = self.script(owner, [0x7522370e, 0x37ec15ec], 0x10000);
        for value in [
            Value::truth(fixed),
            Value::real(FLOAT, 0.5),
            Value::real(FLOAT, 0.0),
            Value::real(FLOAT, 2.0),
            Value::text(b"test"),
            Value::truth(false),
            Value::truth(false),
            Value::truth(true),
            Value::real(FLOAT, 0.0),
            Value::real(FLOAT, 0.0),
            Value::text(b"sphere"),
        ] {
            self.input(node, value);
        }
        for v in [
            Value::integer(0),
            Value::integer(1),
            Value::integer(0),
            Value::floats(VECTOR, [0.0; 3]),
        ] {
            self.local(node, v);
        }
        self.input(node, Value::floats(VECTOR, [0.0; 3]));
        self.input(node, Value::real(FLOAT, 0.5));
        root
    }
}
struct Input;
impl FrameInput for Input {
    fn delta_millis(&self) -> f32 {
        1.0
    }
    fn key_held(&self, _: u8) -> bool {
        false
    }
}
fn global(s: &Session, id: u32) -> u32 {
    s.scene().borrow().resolve("test", id).unwrap()
}

#[test]
fn sleeping_physics_does_not_republish_a_different_core_anchor() {
    let mut b = Build::new(0);
    let local = b.entity(3.0);
    let mut session = Session::default();
    session.load("test", Arc::new(b.0), None).unwrap();
    let id = global(&session, local);
    let mut host = LevelHost::new(WorldConfig {
        gravity: [0.; 3],
        ..Default::default()
    })
    .unwrap();
    host.world
        .insert(crate::physics::world::BodyDefinition {
            id,
            body: crate::physics::BodyParameters {
                position: [5., 0., 0.],
                ..Default::default()
            },
            shape: Shape::Sphere(0.5),
            material: crate::physics::world::Material {
                friction: 0.7,
                elasticity: 0.2,
            },
            fixed: false,
            frozen: true,
            collision_enabled: false,
            group: String::new(),
        })
        .unwrap();
    let scene = session.scene();
    let previous = scene.borrow().matrix(id).unwrap();
    host.postprocess(&Input, &scene, &session.parameters())
        .unwrap();
    assert_eq!(scene.borrow().matrix(id).unwrap(), previous);
    host.world.wake(id).unwrap();
    host.postprocess(&Input, &scene, &session.parameters())
        .unwrap();
    assert_eq!(scene.borrow().matrix(id).unwrap()[3][0], 5.);
}

#[test]
fn physicalize_resolves_saved_schema_without_a_ball_count_channel() {
    let mut b = Build::new(23);
    let entity = b.entity(3.0);
    let (root, node) = b.script(entity, [0x7522370e, 0x37ec15ec], 0x10000);
    for value in [
        Value::truth(false),
        Value::real(FLOAT, 0.8),
        Value::real(FLOAT, 0.2),
        Value::real(FLOAT, 1.9),
        Value::text(b"test"),
        Value::truth(false),
        Value::truth(false),
        Value::truth(true),
        Value::real(FLOAT, 0.9),
        Value::real(FLOAT, 0.1),
        Value::text(b""),
    ] {
        b.input(node, value);
    }
    for value in [
        Value::integer(0),
        Value::integer(0),
        Value::floats(VECTOR, [0.0; 3]),
    ] {
        b.local(node, value);
    }
    let mut session = Session::default();
    session.load("test", Arc::new(b.0), None).unwrap();
    let mut host = LevelHost::new(WorldConfig::default()).unwrap();
    session
        .activate(global(&session, root), true, true, true)
        .unwrap();
    session.step(&Input, &mut host).unwrap();
    let body = host.world.body(global(&session, entity)).unwrap();
    assert!(matches!(body.shape, Shape::Sphere(1.0)));
    assert_eq!(body.origin()[0], 3.0);
    assert!(!body.collision_enabled);
}

#[test]
fn physicalize_bakes_local_scale_when_parent_cancels_it_in_world_space() {
    use virtools_runtime::assets::geometry::Mesh;
    let mut b = Build::new(17);
    let parent = b.entity(0.);
    b.0.entities.get_mut(&parent).unwrap().world_matrix[0][0] = 2.;
    let entity = b.entity(0.);
    b.0.entities.get_mut(&entity).unwrap().parent = Some(parent);
    let mesh = b.object(32);
    b.0.meshes.insert(
        mesh,
        Mesh {
            flags: 2,
            positions: vec![[0., 0., 0.], [2., 0., 0.], [0., 2., 0.], [0., 0., 2.]],
            normals: vec![],
            uvs: vec![],
            colors: vec![],
            triangles: vec![],
            material_indices: vec![],
            materials: vec![],
        },
    );
    let root = b.physicalize(entity, false);
    let node = b.0.graph.behaviors[&root].children[0];
    b.0.graph
        .behaviors
        .get_mut(&node)
        .unwrap()
        .input_parameters
        .truncate(11);
    b.0.graph
        .behaviors
        .get_mut(&node)
        .unwrap()
        .local_parameters
        .clear();
    for value in [
        Value::integer(1),
        Value::integer(0),
        Value::integer(0),
        Value::floats(VECTOR, [0.; 3]),
    ] {
        b.local(node, value);
    }
    b.input(node, Value::object([0x24535345, 0x65d15229], Some(mesh)));
    let mut s = Session::default();
    s.load("test", Arc::new(b.0), None).unwrap();
    let mut host = LevelHost::new(WorldConfig::default()).unwrap();
    s.activate(global(&s, root), true, true, true).unwrap();
    s.step(&Input, &mut host).unwrap();
    let body = host.world.body(global(&s, entity)).unwrap();
    let Shape::Convex(mesh) = &body.shape else {
        panic!("expected physicalized convex mesh");
    };
    assert!(mesh.vertices.contains(&[1., 0., 0.]));
    assert!(!mesh.vertices.contains(&[2., 0., 0.]));
    assert_eq!(
        body.matrix()[0][0],
        1.,
        "world render scale is independent of the baked collision scale"
    );
}
#[test]
fn session_defers_force_and_reads_live_channels_at_creation() {
    // Padding changes every file-local handle; there is no resource-version ID.
    for padding in [0, 19] {
        let mut b = Build::new(padding);
        let entity = b.entity(0.0);
        let (root, force) = b.script(entity, [0x56e20c57, 0x0b926068], 0x10000);
        for v in [
            Value::floats(VECTOR, [0.0; 3]),
            Value::object(ENTITY_3D, None),
            Value::floats(VECTOR, [1.0, 0.0, 0.0]),
            Value::object(ENTITY_3D, None),
        ] {
            b.input(force, v);
        }
        let magnitude = b.input(force, Value::real(FLOAT, 1.0));
        b.local(force, Value::integer(0));
        let physicalize = b.physicalize(entity, false);
        let mut s = Session::default();
        s.load("test", Arc::new(b.0), None).unwrap();
        let mut h = LevelHost::new(WorldConfig::default()).unwrap();
        h.world.set_globals([0.0; 3], 1.0).unwrap();
        s.activate(global(&s, root), true, true, true).unwrap();
        s.step(&Input, &mut h).unwrap();
        assert_eq!(h.pending.len(), 1);
        assert_eq!(h.world.bodies().count(), 0);
        s.set_parameter(global(&s, magnitude), Value::real(FLOAT, 6.0))
            .unwrap();
        s.activate(global(&s, physicalize), true, true, true)
            .unwrap();
        s.step(&Input, &mut h).unwrap();
        assert!(h.pending.is_empty());
        let entity = global(&s, entity);
        assert!(h.has_handle(global(&s, force)));
        for _ in 0..30 {
            s.step(&Input, &mut h).unwrap();
            if h.world.body(entity).unwrap().velocity[0] != 0.0 {
                break;
            }
        }
        assert_eq!(h.world.body(entity).unwrap().velocity, [3.0, 0.0, 0.0]);
        h.destroyed(&[entity], &s.scene(), &s.parameters()).unwrap();
        assert!(!h.has_handle(global(&s, force)));
        assert_eq!(h.world.bodies().count(), 0);
    }
}
#[test]
fn session_assembles_joint_when_both_bodies_exist_and_cleans_it_up() {
    let mut b = Build::new(7);
    let a = b.entity(0.0);
    let other = b.entity(2.0);
    let (root, node) = b.script(a, [0x5e624f0a, 0x35160450], 0x10001);
    b.input(node, Value::object(ENTITY_3D, Some(other)));
    b.input(node, Value::floats(VECTOR, [1.0, 0.0, 0.0]));
    b.input(node, Value::object(ENTITY_3D, None));
    b.local(node, Value::integer(0));
    b.local(node, Value::truth(false));
    let pa = b.physicalize(a, true);
    let pb = b.physicalize(other, false);
    let mut s = Session::default();
    s.load("test", Arc::new(b.0), None).unwrap();
    let mut h = LevelHost::new(WorldConfig::default()).unwrap();
    s.activate(global(&s, root), true, true, true).unwrap();
    s.step(&Input, &mut h).unwrap();
    assert_eq!(h.pending.len(), 1);
    for root in [pa, pb] {
        s.activate(global(&s, root), true, true, true).unwrap();
        s.step(&Input, &mut h).unwrap();
    }
    assert!(h.pending.is_empty());
    assert_eq!(h.world.constraint_count(), 1);
    for _ in 0..100 {
        s.step(&Input, &mut h).unwrap();
    }
    h.destroyed(&[global(&s, other)], &s.scene(), &s.parameters())
        .unwrap();
    assert_eq!(h.world.constraint_count(), 0);
    assert!(!h.has_handle(global(&s, node)));
}

#[test]
fn collision_listener_delivers_real_impacts_and_stop_removes_the_registration() {
    use crate::physics::{
        BodyParameters,
        world::{BodyDefinition, Material},
    };
    let mut b = Build::new(13);
    let a = b.entity(0.0);
    let other = b.entity(1.5);
    let (root, node) = b.script(a, [0x7435488d, 0x201d1188], 0x10001);
    for value in [
        Value::real(FLOAT, 0.1),
        Value::real(FLOAT, 10.0),
        Value::real(FLOAT, 0.0),
        Value::integer(1),
    ] {
        b.input(node, value);
    }
    b.local(node, Value::integer(0));
    b.local(node, Value::truth(false));
    let mut outputs = vec![];
    for value in [
        Value::object(ENTITY_3D, None),
        Value::real(FLOAT, 0.0),
        Value::floats(VECTOR, [0.0; 3]),
        Value::floats(VECTOR, [0.0; 3]),
    ] {
        let parameter = b.value(value);
        b.0.graph
            .behaviors
            .get_mut(&node)
            .unwrap()
            .output_parameters
            .push(parameter);
        outputs.push(parameter);
    }
    let mut s = Session::default();
    s.load("test", Arc::new(b.0), None).unwrap();
    let mut h = LevelHost::new(WorldConfig {
        gravity: [0.0; 3],
        ..Default::default()
    })
    .unwrap();
    for (local, position, velocity, fixed) in [
        (a, [0.0; 3], [0.0; 3], true),
        (other, [1.5, 0.0, 0.0], [-5.0, 0.0, 0.0], false),
    ] {
        h.world
            .insert(BodyDefinition {
                id: global(&s, local),
                body: BodyParameters {
                    position,
                    velocity,
                    linear_damping: 0.0,
                    ..Default::default()
                },
                shape: Shape::Sphere(0.5),
                material: Material {
                    friction: 0.0,
                    elasticity: 0.0,
                },
                fixed,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
    }
    s.activate(global(&s, root), true, true, true).unwrap();
    let entity = global(&s, outputs[0]);
    for _ in 0..300 {
        s.step(&Input, &mut h).unwrap();
        if s.parameter(entity).unwrap().object_id().unwrap().is_some() {
            break;
        }
    }
    assert_eq!(
        s.parameter(entity).unwrap().object_id().unwrap(),
        Some(global(&s, other))
    );
    assert!(
        s.parameter(global(&s, outputs[1]))
            .unwrap()
            .float()
            .unwrap()
            > 0.4
    );
    assert_eq!(h.listeners.len(), 1);
    s.signal(global(&s, node), 1, false).unwrap();
    s.step(&Input, &mut h).unwrap();
    assert!(h.listeners.is_empty());
}
