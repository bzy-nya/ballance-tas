use std::sync::Arc;
use virtools_runtime::assets::{
    behavior::{Behavior, Link, Port},
    nmo::Object,
    parameter::*,
    scene::{BehaviorOwner, MESSAGE_MANAGER, SceneResource},
};
use virtools_runtime::behavior::{BlockContext, BlockResult};
use virtools_runtime::session::{Message, Recipient, Session};
use virtools_runtime::{Error, FrameInput, Result};

const MARK: [u32; 2] = [0x12345678, 0x9abcdef0];
const MESSAGE: Guid = [0x03881e12, 0x5ba34e2b];
const SCRIPT: Guid = [0x7ea4176d, 0x1b405d30];
const OBJECT: Guid = [0x30ec20ab, 0x6df6517d];
struct Input(f32);
impl FrameInput for Input {
    fn delta_millis(&self) -> f32 {
        self.0
    }
    fn key_held(&self, _: u8) -> bool {
        false
    }
}

#[test]
fn text_file_tokens_drive_an_integer_switch_without_a_float_setting() {
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    b.attach(root);
    let load = b.node(Some(root), Some([0x391555d6, 0x42f2500e]), 1, 2);
    b.input(load, Value::text("Text\\chapters.txt"));
    let loaded = b.output(load, Value::text("unchanged"));
    let split = b.node(Some(root), Some([0x5ae74e2f, 0x799c49b5]), 1, 1);
    b.input(split, Value::text(""));
    let split_input = b.0.graph.behaviors[&split].input_parameters[0];
    if let Parameter::Input { source, .. } = b.0.parameters.entries.get_mut(&split_input).unwrap() {
        *source = Some(loaded);
    }
    b.input(split, Value::text("*"));
    let count = b.output(split, Value::integer(-1));
    let first = b.output(split, Value::text(""));
    let second = b.output(split, Value::text(""));
    let switch = b.node(Some(root), Some([0x4c42aace, 0x1da45635]), 1, 2);
    b.input(switch, Value::integer(0));
    let test = b.0.graph.behaviors[&switch].input_parameters[0];
    if let Parameter::Input { source, .. } = b.0.parameters.entries.get_mut(&test).unwrap() {
        *source = Some(count);
    }
    b.input(switch, Value::integer(2));
    let ok = b.node(Some(root), Some(MARK), 1, 1);
    let missing = b.node(Some(root), Some(MARK), 1, 1);
    b.link(root, b.port(root, true, 0), b.port(load, true, 0));
    b.link(root, b.port(load, false, 0), b.port(split, true, 0));
    b.link(root, b.port(load, false, 1), b.port(missing, true, 0));
    b.link(root, b.port(split, false, 0), b.port(switch, true, 0));
    b.link(root, b.port(switch, false, 1), b.port(ok, true, 0));
    let mut session = Session::default();
    session.load("text", b.finish(), None).unwrap();
    session
        .scene()
        .borrow_mut()
        .system
        .search_paths
        .push(b"..".to_vec());
    session.scene().borrow_mut().system.files.insert(
        b"../Text/chapters.txt",
        b"*first\r\nline**second*\x1aignored".as_slice(),
    );
    let mut host = Host::default();
    session
        .activate(resolve(&session, "text", root), true, true, true)
        .unwrap();
    session.step(&Input(4.0), &mut host).unwrap();
    assert_eq!(host.calls, [ok]);
    assert_eq!(
        session
            .parameter(resolve(&session, "text", first))
            .unwrap()
            .string()
            .unwrap(),
        b"first\nline"
    );
    assert_eq!(
        session
            .parameter(resolve(&session, "text", second))
            .unwrap()
            .string()
            .unwrap(),
        b"second"
    );
    session.scene().borrow_mut().system.files = Default::default();
    session
        .signal(resolve(&session, "text", load), 0, false)
        .unwrap();
    session.step(&Input(4.0), &mut host).unwrap();
    assert_eq!(host.calls, [ok, missing]);
    assert_eq!(
        session
            .parameter(resolve(&session, "text", loaded))
            .unwrap()
            .string()
            .unwrap(),
        b"*first\nline**second*"
    );
}

#[test]
fn texture_slot_rejection_keeps_the_previous_image_and_emits_out() {
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    b.attach(root);
    let texture = b.object(31);
    let set = b.node(Some(root), Some([0xaaaa213a, 0xeaa8d52a]), 1, 1);
    b.input(set, Value::object([0x155b2870, 0x183679f8], Some(texture)));
    let behavior = b.0.graph.behaviors.get_mut(&set).unwrap();
    behavior.target = behavior.input_parameters.pop();
    let index = b.input(set, Value::integer(1));
    let done = b.node(Some(root), Some(MARK), 1, 1);
    b.link(root, b.port(root, true, 0), b.port(set, true, 0));
    b.link(root, b.port(set, false, 0), b.port(done, true, 0));
    let mut session = Session::default();
    session.load("texture", b.finish(), None).unwrap();
    let texture = resolve(&session, "texture", texture);
    session
        .scene()
        .borrow_mut()
        .object_mut(texture)
        .unwrap()
        .properties
        .insert("slot_count".into(), Value::integer(2));
    let mut host = Host::default();
    session
        .activate(resolve(&session, "texture", root), true, true, true)
        .unwrap();
    for slot in [1, -1, 2] {
        session
            .set_parameter(resolve(&session, "texture", index), Value::integer(slot))
            .unwrap();
        session
            .signal(resolve(&session, "texture", set), 0, false)
            .unwrap();
        session.step(&Input(4.0), &mut host).unwrap();
        assert_eq!(
            session.scene().borrow().object(texture).unwrap().properties["current_slot"]
                .as_int()
                .unwrap(),
            1
        );
    }
    assert_eq!(host.calls, [done; 3]);
}
#[derive(Default)]
struct Host {
    calls: Vec<u32>,
    fail: bool,
    points: Vec<virtools_runtime::behavior::FlowPoint>,
    loaded: Vec<String>,
    commands: Vec<virtools_runtime::host::Command>,
    suppress_sound_instances: bool,
}
impl virtools_runtime::host::Host for Host {
    fn override_block(
        &mut self,
        c: &mut BlockContext<'_>,
        r: &virtools_runtime::host::RuntimeContext<'_>,
    ) -> Result<Option<BlockResult>> {
        let (guid, version) = virtools_runtime::media::PLAY_MINION;
        if self.suppress_sound_instances
            && (c.behavior.prototype, c.behavior.version) == (Some(guid), Some(version))
        {
            return virtools_runtime::media::execute_play_minion(c, r, false).map(Some);
        }
        Ok(None)
    }
    fn commands(&mut self) -> Vec<virtools_runtime::host::Command> {
        std::mem::take(&mut self.commands)
    }
    fn loaded(&mut self, r: &virtools_runtime::host::RuntimeContext<'_>) -> Result<()> {
        self.loaded.push(r.resource.into());
        Ok(())
    }
    fn flow(
        &mut self,
        p: virtools_runtime::behavior::FlowPoint,
        _: &virtools_runtime::host::RuntimeContext<'_>,
    ) -> Result<()> {
        self.points.push(p);
        Ok(())
    }
    fn execute(
        &mut self,
        c: &mut BlockContext<'_>,
        _runtime: &virtools_runtime::host::RuntimeContext<'_>,
    ) -> Result<BlockResult> {
        if self.fail {
            return Err(Error("host failed".into()));
        }
        if c.behavior.prototype != Some(MARK) {
            return Err(Error("unsupported host block".into()));
        }
        c.consume_input(0)?;
        self.calls.push(c.node);
        c.activate_output(0)?;
        Ok(BlockResult::Done)
    }
}
struct Build(SceneResource);
impl Build {
    fn new() -> Self {
        let mut r =
            SceneResource::decode(include_bytes!("../../fixtures/assets/two-nodes.nmo")).unwrap();
        r.document.objects.clear();
        r.graph.behaviors.clear();
        r.graph.ports.clear();
        r.graph.links.clear();
        r.messages = vec![b"GO".to_vec()];
        Self(r)
    }
    fn object(&mut self, class_id: u32) -> u32 {
        let id = self.0.document.objects.len() as u32;
        self.0.document.objects.push(Object {
            saved_id: id + 1,
            class_id,
            file_offset: 0,
            name: format!("object-{id}").into_bytes(),
            chunk: None,
        });
        id
    }
    fn node(&mut self, parent: Option<u32>, guid: Option<Guid>, nin: usize, nout: usize) -> u32 {
        let id = self.object(8);
        let mut ports = |count, flags| {
            (0..count)
                .map(|_| {
                    let p = self.object(9);
                    self.0.graph.ports.insert(p, Port { flags });
                    p
                })
                .collect()
        };
        let inputs = ports(nin, 1);
        let outputs = ports(nout, 2);
        self.0.graph.behaviors.insert(
            id,
            Behavior {
                flags: if guid.is_some() { 0x8008 } else { 2 },
                prototype: guid,
                version: guid.map(|_| 0x10000),
                priority: 0,
                compatible_class: 19,
                target: None,
                children: vec![],
                links: vec![],
                operations: vec![],
                input_parameters: vec![],
                output_parameters: vec![],
                local_parameters: vec![],
                input_ports: inputs,
                output_ports: outputs,
            },
        );
        if let Some(p) = parent {
            self.0
                .graph
                .behaviors
                .get_mut(&p)
                .unwrap()
                .children
                .push(id);
        }
        id
    }
    fn attach(&mut self, root: u32) -> u32 {
        let id = self.object(19);
        self.0.owners.insert(
            id,
            BehaviorOwner {
                scripts: vec![root],
                attributes: vec![],
                priority: 0,
                scene_flags: None,
            },
        );
        id
    }
    fn port(&self, node: u32, input: bool, slot: usize) -> u32 {
        let b = &self.0.graph.behaviors[&node];
        if input {
            b.input_ports[slot]
        } else {
            b.output_ports[slot]
        }
    }
    fn link(&mut self, root: u32, source: u32, dest: u32) {
        let id = self.object(6);
        self.0.graph.links.insert(
            id,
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
            .push(id);
    }
    fn value(&mut self, value: Value) -> u32 {
        let id = self.object(3);
        self.0.parameters.entries.insert(
            id,
            Parameter::Data {
                value,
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
    fn output(&mut self, node: u32, value: Value) -> u32 {
        let id = self.value(value);
        self.0
            .graph
            .behaviors
            .get_mut(&node)
            .unwrap()
            .output_parameters
            .push(id);
        id
    }
    fn local(&mut self, node: u32, value: Value) -> u32 {
        let id = self.value(value);
        self.0.document.objects[id as usize].class_id = 45;
        self.0
            .graph
            .behaviors
            .get_mut(&node)
            .unwrap()
            .local_parameters
            .push(id);
        id
    }
    fn finish(self) -> Arc<SceneResource> {
        Arc::new(self.0)
    }
}
fn resolve(s: &Session, key: &str, id: u32) -> u32 {
    s.scene().borrow().resolve(key, id).unwrap()
}
fn message_value() -> Value {
    Value {
        guid: MESSAGE,
        stored: StoredValue::Manager {
            guid: MESSAGE_MANAGER,
            index: 0,
        },
    }
}

#[test]
fn object_copier_preserves_individual_script_activation_when_waking_the_copy() {
    for awake in [false, true] {
        for source_owner_active in [false, true] {
            let mut b = Build::new();
            let active_script = b.node(None, None, 1, 0);
            let inactive_script = b.node(None, None, 1, 0);
            let owner = b.attach(active_script);
            b.0.owners
                .get_mut(&owner)
                .unwrap()
                .scripts
                .push(inactive_script);
            let controller = b.node(None, None, 1, 0);
            let copier = b.node(Some(controller), Some([0x3f6b0ac7, 0x47d20f78]), 1, 1);
            b.0.graph.behaviors.get_mut(&copier).unwrap().version = Some(0x20000);
            b.attach(controller);
            // Serialized CKDependencies FULL: embedded chunk header followed
            // by its empty 0x12248767 section.
            let words: [u32; 10] = [9, 0, 0x0007_0000, 2, 0, 0, 0, 0, 0x12248767, 0];
            b.input(
                copier,
                Value {
                    guid: [0, 0],
                    stored: StoredValue::Custom(
                        words.into_iter().flat_map(u32::to_le_bytes).collect(),
                    ),
                },
            );
            b.input(copier, Value::object(OBJECT, Some(owner)));
            let output = b.output(copier, Value::object(OBJECT, None));
            b.local(copier, Value::truth(true));
            b.local(copier, Value::truth(awake));
            b.link(
                controller,
                b.port(controller, true, 0),
                b.port(copier, true, 0),
            );
            let mut session = Session::default();
            session.load("copy", b.finish(), None).unwrap();
            let original_owner = resolve(&session, "copy", owner);
            let original_script = resolve(&session, "copy", active_script);
            {
                let shared = session.scene();
                let mut scene = shared.borrow_mut();
                scene.object_mut(original_script).unwrap().activity |= 8;
                if source_owner_active {
                    scene.object_mut(original_owner).unwrap().activity |= 8;
                }
            }
            session
                .activate(resolve(&session, "copy", controller), true, true, true)
                .unwrap();
            session.step(&Input(4.), &mut Host::default()).unwrap();
            let copied_owner = session
                .parameter(resolve(&session, "copy", output))
                .unwrap()
                .object_id()
                .unwrap()
                .unwrap();
            let shared = session.scene();
            let scene = shared.borrow();
            let copied = scene.object(copied_owner).unwrap();
            assert_eq!(copied.activity & 8 != 0, awake || source_owner_active);
            let copied_scripts: Vec<_> = copied
                .scripts
                .iter()
                .map(|id| {
                    let script = scene.object(*id).unwrap();
                    (script.local, script.activity & 8 != 0)
                })
                .collect();
            assert_eq!(
                copied_scripts,
                [(active_script, true), (inactive_script, false)],
                "awake={awake}, source_owner_active={source_owner_active}"
            );
        }
    }
}

#[test]
fn object_lookups_follow_identity_order_creation_renaming_copying_and_deletion() {
    use virtools_runtime::{assets::lifecycle::Dependencies, context::SceneContext};
    let mut scene = SceneContext::default();
    assert_eq!(scene.find_global(b"same", 33), None);
    let first = scene.create(37, b"same".to_vec(), "test", true).unwrap();
    let second = scene.create(33, b"same".to_vec(), "test", true).unwrap();
    assert_eq!(scene.find_global(b"same", 33), Some(first));
    assert_eq!(scene.find_global(b"same", 37), Some(first));
    scene.set_name(first, b"other".to_vec()).unwrap();
    assert_eq!(scene.find_global(b"same", 33), Some(second));
    scene.delete(&[second].into());
    assert_eq!(scene.find_global(b"same", 33), None);

    let mut build = Build::new();
    let root = build.node(None, None, 1, 0);
    let owner = build.attach(root);
    scene.load("module", build.finish(), None).unwrap();
    let script = scene.resolve("module", root).unwrap();
    let owner = scene.resolve("module", owner).unwrap();
    assert_eq!(scene.script_owner(script), Some(owner));
    let copy = scene
        .copy_objects(&[owner], &Dependencies::Full, true)
        .unwrap();
    let copied_script = copy.mapping[&script];
    let copied_owner = copy.mapping[&owner];
    assert_eq!(scene.script_owner(copied_script), Some(copied_owner));
    scene.delete(&[copied_owner].into());
    assert_eq!(scene.script_owner(copied_script), None);
    assert_eq!(scene.script_owner(script), Some(owner));
}

#[test]
fn appended_behavior_input_copies_and_deletes_with_its_script() {
    use virtools_runtime::{assets::lifecycle::Dependencies, host::RuntimeContext};

    let mut build = Build::new();
    let script = build.node(None, None, 1, 0);
    let node = build.node(Some(script), Some(MARK), 1, 0);
    build.attach(script);
    let mut session = Session::default();
    session.load("module", build.finish(), None).unwrap();
    let scene = session.scene();
    let parameters = session.parameters();
    RuntimeContext {
        resource: "module",
        scene: &scene,
        parameters: &parameters,
    }
    .append_behavior_input(script, node, b"Time Mode", Value::word(BOOL, 1))
    .unwrap();
    let mut scene = scene.borrow_mut();
    let script = scene.resolve("module", script).unwrap();
    let source = scene.find_global(b"Time Mode", 45).unwrap();
    let input = scene.find_global(b"Time Mode", 2).unwrap();
    assert_eq!(
        scene.object(source).unwrap().ck_id + 1,
        scene.object(input).unwrap().ck_id
    );
    assert!(parameters.read(input).unwrap().boolean().unwrap());

    let copy = scene
        .copy_objects(&[script], &Dependencies::None, true)
        .unwrap();
    parameters.copy_channels(&copy.mapping).unwrap();
    let copied_source = copy.mapping[&source];
    let copied_input = copy.mapping[&input];
    parameters
        .write(copied_source, Value::word(BOOL, 0))
        .unwrap();
    assert!(!parameters.read(copied_input).unwrap().boolean().unwrap());
    assert!(parameters.read(input).unwrap().boolean().unwrap());
    let deleted = scene.deletion_set(copy.mapping[&script], false).unwrap();
    assert!(deleted.contains(&copied_input));
    assert!(deleted.contains(&copied_source));
    assert!(!deleted.contains(&input));
    scene.delete(&deleted);
    parameters.remove(&deleted);
    assert!(scene.object(copied_input).is_err());
    assert!(parameters.read(copied_input).is_err());
}

#[test]
fn dependency_copy_allocates_ck_ids_in_bucket_chain_order() {
    use virtools_runtime::{assets::lifecycle::Dependencies, context::SceneContext};

    let mut build = Build::new();
    let first = build.object(31);
    for _ in 0..15 {
        build.object(31);
    }
    let second = build.object(31);
    let mut scene = SceneContext::default();
    scene.load("copy_ids", build.finish(), None).unwrap();
    let first = scene.resolve("copy_ids", first).unwrap();
    let second = scene.resolve("copy_ids", second).unwrap();
    let first_id = scene.object(first).unwrap().ck_id;
    let second_id = scene.object(second).unwrap().ck_id;
    assert_eq!(second_id - first_id, 16);
    scene.save_initial(second, false).unwrap();

    let copy = scene
        .copy_objects(&[first, second], &Dependencies::None, true)
        .unwrap();
    let copied_first = copy.mapping[&first];
    let copied_second = copy.mapping[&second];
    assert!(copied_first < copied_second);
    assert_eq!(scene.object(copied_second).unwrap().ck_id, second_id + 1);
    assert_eq!(scene.object(copied_first).unwrap().ck_id, second_id + 2);

    scene.restore_initial(copied_second).unwrap();
    assert_eq!(scene.object(copied_second).unwrap().ck_id, second_id + 1);
    assert_eq!(scene.object(second).unwrap().ck_id, second_id);
}

#[test]
fn reused_assets_preserve_first_exact_class_and_name_matches() {
    use virtools_runtime::context::{LoadPolicy, SceneContext};
    let mut build = Build::new();
    let texture = build.object(31);
    let material = build.object(30);
    let mut scene = SceneContext::default();
    let name = format!("object-{texture}").into_bytes();
    let first = scene.create(31, name.clone(), "old", true).unwrap();
    let second = scene.create(31, name.clone(), "old", true).unwrap();
    let different_class = scene
        .create(32, format!("object-{material}").into_bytes(), "old", true)
        .unwrap();
    let source = build.finish();
    let policy = LoadPolicy {
        reuse_materials: true,
        ..Default::default()
    };
    scene
        .load_with_policy("one", source.clone(), None, policy)
        .unwrap();
    assert_eq!(scene.resolve("one", texture).unwrap(), first);
    assert_ne!(scene.resolve("one", material).unwrap(), different_class);
    scene.delete(&[first].into());
    scene.load_with_policy("two", source, None, policy).unwrap();
    assert_eq!(scene.resolve("two", texture).unwrap(), second);
}

#[test]
fn disabling_a_finished_particle_script_removes_its_render_callback_until_reactivated() {
    use virtools_runtime::particles::{Emitter, Particle};
    let mut build = Build::new();
    let root = build.node(None, None, 1, 0);
    let node = build.node(Some(root), Some([0x3d7453f9, 0x1dba691f]), 3, 3);
    for _ in 0..3 {
        build.local(node, Value::real(FLOAT, 0.));
    }
    build.attach(root);
    let mut session = Session::default();
    session.load("reward", build.finish(), None).unwrap();
    let mut host = Host::default();
    session.step(&Input(0.), &mut host).unwrap();
    let script = resolve(&session, "reward", root);
    let emitter = resolve(&session, "reward", node);
    session.scene().borrow_mut().emitters.insert(
        emitter,
        Emitter {
            visible: true,
            frozen: true,
            particles: vec![Particle {
                position: [0.; 3],
                velocity: [0.; 3],
                color: [1.; 4],
                color_delta: [0.; 4],
                size: 1.,
                size_delta: 0.,
                life_ms: 100.,
                angle: 0.,
                angular_speed: 0.,
                texture_frame: 0,
                texture_time: 0.,
                texture_interval: 0.,
            }],
            ..Default::default()
        },
    );
    session.activate(script, false, false, false).unwrap();
    session.step(&Input(0.), &mut host).unwrap();
    assert!(!session.scene().borrow().emitters[&emitter].visible);
    assert_eq!(
        session.scene().borrow().emitters[&emitter].particles.len(),
        1
    );
    session.activate(script, true, false, false).unwrap();
    session.step(&Input(0.), &mut host).unwrap();
    let scene = session.scene();
    let scene = scene.borrow();
    assert!(scene.emitters[&emitter].visible);
    assert_eq!(scene.emitters[&emitter].particles[0].life_ms, 100.);
}

#[test]
fn a_suspended_message_wait_survives_script_resume_without_reset() {
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    let wait = b.node(Some(root), Some([0x4587ffee, 0x4587ffdd]), 2, 1);
    b.input(wait, message_value());
    let mark = b.node(Some(root), Some(MARK), 1, 1);
    let owner = b.attach(root);
    b.link(root, b.port(root, true, 0), b.port(wait, true, 0));
    b.link(root, b.port(wait, false, 0), b.port(mark, true, 0));
    let mut session = Session::default();
    session.load("receiver", b.finish(), None).unwrap();
    let script = resolve(&session, "receiver", root);
    let owner = resolve(&session, "receiver", owner);
    let mut host = Host::default();
    session.activate(script, true, true, true).unwrap();
    session.step(&Input(4.), &mut host).unwrap();
    session.activate(script, false, false, false).unwrap();
    session.step(&Input(4.), &mut host).unwrap();
    session.activate(script, true, false, false).unwrap();
    session.step(&Input(4.), &mut host).unwrap();
    assert!(host.calls.is_empty());
    session
        .send(Message {
            kind: b"GO".to_vec(),
            sender: None,
            recipient: Recipient::Single(owner),
            values: Vec::new(),
        })
        .unwrap();
    session.step(&Input(4.), &mut host).unwrap();
    assert!(host.calls.is_empty());
    session.step(&Input(4.), &mut host).unwrap();
    assert_eq!(host.calls, [mark]);
    session.step(&Input(4.), &mut host).unwrap();
    assert_eq!(host.calls, [mark]);
}

#[test]
fn cross_resource_message_runs_successor_on_next_frame_and_only_once() {
    let mut receiver = Build::new();
    let root = receiver.node(None, None, 1, 0);
    let wait = receiver.node(Some(root), Some([0x4587ffee, 0x4587ffdd]), 2, 1);
    receiver.input(wait, message_value());
    let mark = receiver.node(Some(root), Some(MARK), 1, 1);
    let owner = receiver.attach(root);
    receiver.link(
        root,
        receiver.port(root, true, 0),
        receiver.port(wait, true, 0),
    );
    receiver.link(
        root,
        receiver.port(wait, false, 0),
        receiver.port(mark, true, 0),
    );
    let mut sender = Build::new();
    let sendroot = sender.node(None, None, 1, 0);
    let send = sender.node(Some(sendroot), Some([0xa20e8d5b, 0xdf002150]), 1, 1);
    // The sender's manager slot differs from the receiver's. Matching must
    // use the context registry after load, not either file's local index.
    sender.0.messages = vec![b"OTHER".to_vec(), b"GO".to_vec()];
    sender.input(
        send,
        Value {
            guid: MESSAGE,
            stored: StoredValue::Manager {
                guid: MESSAGE_MANAGER,
                index: 1,
            },
        },
    );
    let recipient = sender.input(send, Value::object(OBJECT, None));
    sender.attach(sendroot);
    sender.link(
        sendroot,
        sender.port(sendroot, true, 0),
        sender.port(send, true, 0),
    );
    let mut session = Session::default();
    session.load("receiver", receiver.finish(), None).unwrap();
    session.load("sender", sender.finish(), None).unwrap();
    let recipient = resolve(&session, "sender", recipient);
    let owner = resolve(&session, "receiver", owner);
    session
        .set_parameter(recipient, Value::object(OBJECT, Some(owner)))
        .unwrap();
    session
        .activate(resolve(&session, "receiver", root), true, true, true)
        .unwrap();
    session
        .activate(resolve(&session, "sender", sendroot), true, true, true)
        .unwrap();
    let mut host = Host::default();
    session.step(&Input(4.0), &mut host).unwrap();
    assert!(host.calls.is_empty());
    assert_eq!(session.received(owner).len(), 1);
    session.step(&Input(3.5), &mut host).unwrap();
    assert_eq!(host.calls, [mark]);
    session.step(&Input(7.0), &mut host).unwrap();
    assert_eq!(host.calls, [mark]);
    assert!(session.received(owner).is_empty());
}

#[test]
fn activate_and_execute_scripts_defer_across_resources_and_wait_for_completion() {
    let mut target = Build::new();
    let targetroot = target.node(None, None, 1, 0);
    let mark = target.node(Some(targetroot), Some(MARK), 1, 1);
    target.attach(targetroot);
    target.link(
        targetroot,
        target.port(targetroot, true, 0),
        target.port(mark, true, 0),
    );
    let mut caller = Build::new();
    let callerroot = caller.node(None, None, 1, 0);
    let execute = caller.node(Some(callerroot), Some([0x706c5a40, 0x5bb31a0b]), 1, 1);
    caller.input(execute, Value::truth(true));
    let script = caller.input(execute, Value::object(SCRIPT, None));
    caller.local(execute, Value::truth(true));
    let end = caller.node(Some(callerroot), Some(MARK), 1, 1);
    let caller_owner = caller.attach(callerroot);
    caller.0.owners.get_mut(&caller_owner).unwrap().priority = 10;
    caller.link(
        callerroot,
        caller.port(callerroot, true, 0),
        caller.port(execute, true, 0),
    );
    caller.link(
        callerroot,
        caller.port(execute, false, 0),
        caller.port(end, true, 0),
    );
    let mut s = Session::default();
    s.load("target", target.finish(), None).unwrap();
    s.load("caller", caller.finish(), None).unwrap();
    s.set_parameter(
        resolve(&s, "caller", script),
        Value::object(SCRIPT, Some(resolve(&s, "target", targetroot))),
    )
    .unwrap();
    let callerroot = resolve(&s, "caller", callerroot);
    s.activate(callerroot, true, true, true).unwrap();
    let mut host = Host::default();
    s.step(&Input(4.0), &mut host).unwrap();
    assert!(host.calls.is_empty());
    s.step(&Input(4.0), &mut host).unwrap();
    assert_eq!(host.calls, [mark]);
    s.step(&Input(4.0), &mut host).unwrap();
    assert_eq!(host.calls, [mark, end]);
    assert!(!s.is_active(callerroot));
}

#[test]
fn variable_duration_lazy_operations_propagate_and_instances_have_private_channels() {
    let mut b = Build::new();
    let left = b.value(Value::integer(3));
    let right = b.value(Value::integer(4));
    let make_input = |b: &mut Build, source: u32| {
        let id = b.object(2);
        b.0.parameters.entries.insert(
            id,
            Parameter::Input {
                guid: INT,
                source: Some(source),
                shared: false,
                disabled: false,
            },
        );
        id
    };
    let a = make_input(&mut b, left);
    let rhs = make_input(&mut b, right);
    let result = b.value(Value {
        guid: INT,
        stored: StoredValue::Deferred,
    });
    let destination = b.value(Value::real(FLOAT, 0.0));
    if let Parameter::Data { destinations, .. } = b.0.parameters.entries.get_mut(&result).unwrap() {
        destinations.push(destination);
    }
    let operation = b.object(4);
    b.0.operations.insert(
        operation,
        virtools_runtime::assets::operation::Operation {
            guid: [0x33cc6b49, 0x3589282b],
            inputs: [Some(a), Some(rhs)],
            output: result,
        },
    );
    let mut s = Session::default();
    s.load("first", b.finish(), None).unwrap();
    s.copy_resource("first", "second", None).unwrap();
    s.set_parameter(resolve(&s, "first", left), Value::integer(10))
        .unwrap();
    assert_eq!(
        s.parameter(resolve(&s, "first", result))
            .unwrap()
            .as_int()
            .unwrap(),
        14
    );
    assert_eq!(
        s.parameter(resolve(&s, "first", destination))
            .unwrap()
            .float()
            .unwrap(),
        14.0
    );
    assert_eq!(
        s.parameter(resolve(&s, "second", result))
            .unwrap()
            .as_int()
            .unwrap(),
        7
    );
}

#[test]
fn invalid_frame_is_rejected_before_mutation_and_failed_execution_cannot_resume() {
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    let mark = b.node(Some(root), Some(MARK), 1, 1);
    b.attach(root);
    b.link(root, b.port(root, true, 0), b.port(mark, true, 0));
    let mut s = Session::default();
    s.load("resource", b.finish(), None).unwrap();
    s.activate(resolve(&s, "resource", root), true, true, true)
        .unwrap();
    let mut host = Host {
        fail: true,
        ..Default::default()
    };
    assert!(s.step(&Input(f32::NAN), &mut host).is_err());
    assert_eq!(s.frame(), 0);
    assert!(
        s.step(&Input(4.0), &mut host)
            .unwrap_err()
            .0
            .contains("host failed")
    );
    host.fail = false;
    assert!(
        s.step(&Input(4.0), &mut host)
            .unwrap_err()
            .0
            .contains("invalidated")
    );
    assert!(host.calls.is_empty());
}

#[test]
fn live_name_queries_follow_renaming_and_class_inheritance() {
    let mut b = Build::new();
    let object = b.object(41);
    let name = b.value(Value::text(format!("object-{object}")));
    let pin = b.object(2);
    b.0.parameters.entries.insert(
        pin,
        Parameter::Input {
            guid: STRING,
            source: Some(name),
            shared: false,
            disabled: false,
        },
    );
    let output = b.value(Value {
        guid: ENTITY_3D,
        stored: StoredValue::Deferred,
    });
    let op = b.object(4);
    b.0.operations.insert(
        op,
        virtools_runtime::assets::operation::Operation {
            guid: [0x599203f6, 0x23b06096],
            inputs: [Some(pin), None],
            output,
        },
    );
    let mut s = Session::default();
    s.load("resource", b.finish(), None).unwrap();
    let output = resolve(&s, "resource", output);
    let object = resolve(&s, "resource", object);
    assert_eq!(
        s.parameter(output).unwrap().object_id().unwrap(),
        Some(object)
    );
    s.scene()
        .borrow_mut()
        .set_name(object, b"new".to_vec())
        .unwrap();
    assert_eq!(s.parameter(output).unwrap().object_id().unwrap(), None);
    s.send(Message {
        kind: b"GO".to_vec(),
        sender: None,
        recipient: Recipient::Single(object),
        values: vec![],
    })
    .unwrap();
    s.step(&Input(0.0), &mut Host::default()).unwrap();
    assert_eq!(s.received(object).len(), 1);
}

#[test]
fn object_load_uses_catalog_and_allocates_distinct_live_instances() {
    let mut model = Build::new();
    let body = model.object(41);
    let name = model.0.document.objects[body as usize].name.clone();
    let mut caller = Build::new();
    let root = caller.node(None, None, 1, 0);
    let mut loaders = Vec::new();
    for _ in 0..2 {
        let load = caller.node(Some(root), Some([0x7bd977d7, 0x26396c0c]), 2, 3);
        caller.input(load, Value::text("Models\\model.nmo"));
        caller.input(load, Value::text(&name));
        caller.input(load, Value::integer(33));
        for flag in [true, false, false] {
            caller.input(load, Value::truth(flag));
        }
        caller.local(load, Value::truth(true));
        let array = caller.output(load, Value::objects(OBJECT_ARRAY, []));
        let master = caller.output(load, Value::object(ENTITY_3D, None));
        loaders.push((load, array, master));
    }
    caller.attach(root);
    caller.link(
        root,
        caller.port(root, true, 0),
        caller.port(loaders[0].0, true, 0),
    );
    caller.link(
        root,
        caller.port(loaders[0].0, false, 0),
        caller.port(loaders[1].0, true, 0),
    );
    let mut session = Session::default();
    session.register("model", model.finish()).unwrap();
    session.load("caller", caller.finish(), None).unwrap();
    session
        .activate(resolve(&session, "caller", root), true, true, true)
        .unwrap();
    session.step(&Input(4.0), &mut Host::default()).unwrap();
    let first = resolve(&session, "model", body);
    let second = resolve(&session, "model#1", body);
    assert_ne!(first, second);
    for ((_, array, master), id) in loaders.iter().zip([first, second]) {
        assert_eq!(
            session
                .parameter(resolve(&session, "caller", *array))
                .unwrap()
                .object_array()
                .unwrap(),
            &[Some(id)]
        );
        assert_eq!(
            session
                .parameter(resolve(&session, "caller", *master))
                .unwrap()
                .object_id()
                .unwrap(),
            Some(id)
        );
        assert!(session.scene().borrow().object(id).unwrap().dynamic);
    }
}

#[test]
fn structural_queries_resolve_shifted_ids_and_reject_ambiguous_handles() {
    use virtools_runtime::query::Query;
    for unrelated in [0, 37, 1024] {
        let mut b = Build::new();
        for _ in 0..unrelated {
            b.object(1);
        }
        let script = b.node(None, None, 1, 0);
        b.0.document.objects[script as usize].name = b"script".to_vec();
        b.attach(script);
        let graph = b.node(Some(script), None, 1, 1);
        b.0.document.objects[graph as usize].name = b"control".to_vec();
        let primitive = b.node(Some(graph), Some(MARK), 1, 1);
        let source = b.input(primitive, Value::real(FLOAT, 2.0));
        b.0.document.objects[source as usize].name = b"strength".to_vec();
        let q = Query::new(&b.0);
        let resolved = q.graph(q.script(b"script").unwrap(), b"control").unwrap();
        assert_eq!(resolved, graph);
        assert_eq!(
            q.unique(q.nodes(resolved, MARK).unwrap(), "primitive")
                .unwrap(),
            primitive
        );
        assert_eq!(q.data(resolved, b"strength", FLOAT).unwrap(), source);
        assert!(q.signature(primitive, Some(MARK), 2, 1).is_err());
        let duplicate = b.node(Some(script), None, 1, 1);
        b.0.document.objects[duplicate as usize].name = b"control".to_vec();
        assert!(
            Query::new(&b.0)
                .graph(script, b"control")
                .unwrap_err()
                .0
                .contains("found 2")
        );
    }
}

#[test]
fn flow_observer_emits_outputs_once_and_delayed_edges_only_when_they_fire() {
    use virtools_runtime::behavior::FlowPoint;
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    b.attach(root);
    let first = b.node(Some(root), Some(MARK), 1, 1);
    let second = b.node(Some(root), Some(MARK), 1, 1);
    b.link(root, b.port(root, true, 0), b.port(first, true, 0));
    b.link(root, b.port(first, false, 0), b.port(second, true, 0));
    let delayed = *b.0.graph.behaviors[&root].links.last().unwrap();
    let link = b.0.graph.links.get_mut(&delayed).unwrap();
    link.initial_delay = 2;
    link.current_delay = 2;
    let mut s = Session::default();
    s.load("test", b.finish(), None).unwrap();
    let mut host = Host::default();
    s.activate(resolve(&s, "test", root), true, true, true)
        .unwrap();
    s.step(&Input(4.0), &mut host).unwrap();
    assert_eq!(host.calls, vec![first]);
    assert_eq!(
        host.points
            .iter()
            .filter(|p| **p
                == FlowPoint::Output {
                    node: first,
                    slot: 0
                })
            .count(),
        1
    );
    assert!(!host.points.contains(&FlowPoint::Link(delayed)));
    s.step(&Input(4.0), &mut host).unwrap();
    assert!(host.points.contains(&FlowPoint::Link(delayed)));
    assert_eq!(host.calls, vec![first]);
    s.step(&Input(4.0), &mut host).unwrap();
    assert_eq!(host.calls, vec![first, second]);
    assert_eq!(host.loaded, vec!["test"]);
}
#[test]
fn manager_output_signal_resumes_the_authored_successor_without_reexecuting_its_source() {
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    b.attach(root);
    let source = b.node(Some(root), Some(MARK), 1, 1);
    let successor = b.node(Some(root), Some(MARK), 1, 1);
    b.link(root, b.port(source, false, 0), b.port(successor, true, 0));
    let mut s = Session::default();
    s.load("test", b.finish(), None).unwrap();
    let mut host = Host::default();
    host.commands
        .push(virtools_runtime::host::Command::ActivateOutput {
            behavior: resolve(&s, "test", source),
            slot: 0,
        });
    s.step(&Input(4.0), &mut host).unwrap();
    assert!(host.calls.is_empty());
    s.step(&Input(4.0), &mut host).unwrap();
    assert_eq!(host.calls, vec![successor]);
}

#[test]
fn mini_calculator_handles_both_operator_encodings_and_propagates_before_its_successor() {
    struct VerifyHost {
        host: Host,
        destination: u32,
        observed: Vec<u32>,
    }
    impl virtools_runtime::host::Host for VerifyHost {
        fn execute(
            &mut self,
            c: &mut BlockContext<'_>,
            r: &virtools_runtime::host::RuntimeContext<'_>,
        ) -> Result<BlockResult> {
            self.observed
                .push(r.parameters.read(self.destination)?.as_word()?);
            virtools_runtime::host::Host::execute(&mut self.host, c, r)
        }
    }
    const MINI: Guid = [0x55bc3115, 0x1dfe1e40];
    // Expected f32 bits are fixed, not computed using the implementation under test.
    let cases = [
        (1, b"+".as_slice(), 1.25_f32, 2.5_f32, 0x40700000),
        (2, b"-", 1.25, 2.5, 0xbfa00000),
        (3, b"*ignored suffix", -0.0, 2.0, 0x80000000),
        (4, b"/", 1.0, 3.0, 0x3eaaaaab),
        (1, b"+", 16_777_216.0, 1.0, 0x4b800000),
        (4, b"/", 1.0, -0.0, 0xff800000),
        (3, b"*", f32::MAX, 2.0, 0x7f800000),
        (4, b"/", f32::from_bits(1), 2.0, 0x00000000),
    ];
    for (enum_op, text_op, a, b_value, expected) in cases {
        for operator in [Value::word(BINARY_OPERATOR, enum_op), Value::text(text_op)] {
            let mut b = Build::new();
            let root = b.node(None, None, 1, 0);
            b.attach(root);
            let calc = b.node(Some(root), Some(MINI), 1, 1);
            let operator_source = b.input(calc, operator);
            b.input(calc, Value::real(ANGLE, a));
            b.input(calc, Value::real(PERCENTAGE, b_value));
            let output = b.output(calc, Value::real(FLOAT, 99.0));
            let destination = b.value(Value::real(FLOAT, 0.0));
            if let Parameter::Data { destinations, .. } =
                b.0.parameters.entries.get_mut(&output).unwrap()
            {
                destinations.push(destination);
            }
            let mark = b.node(Some(root), Some(MARK), 1, 1);
            b.link(root, b.port(root, true, 0), b.port(calc, true, 0));
            b.link(root, b.port(calc, false, 0), b.port(mark, true, 0));
            let mut s = Session::default();
            s.load("test", b.finish(), None).unwrap();
            let mut host = VerifyHost {
                host: Host::default(),
                destination: resolve(&s, "test", destination),
                observed: vec![],
            };
            s.activate(resolve(&s, "test", root), true, true, true)
                .unwrap();
            s.step(&Input(4.0), &mut host).unwrap();
            assert_eq!(
                s.parameter(resolve(&s, "test", output))
                    .unwrap()
                    .as_word()
                    .unwrap(),
                expected
            );
            assert_eq!(
                s.parameter(resolve(&s, "test", destination))
                    .unwrap()
                    .as_word()
                    .unwrap(),
                expected
            );
            assert_eq!(host.host.calls, vec![mark]);
            assert_eq!(host.observed, vec![expected]);
            // A second untriggered frame must not rerun a consumed input.
            s.set_parameter(
                resolve(&s, "test", operator_source),
                if s.parameter(resolve(&s, "test", operator_source))
                    .unwrap()
                    .guid
                    == STRING
                {
                    Value::text("%")
                } else {
                    Value::word(BINARY_OPERATOR, 99)
                },
            )
            .unwrap();
            s.step(&Input(4.0), &mut host).unwrap();
            assert_eq!(host.host.calls, vec![mark]);
            assert_eq!(host.observed, vec![expected]);
        }
    }
}

#[test]
fn mini_calculator_rejects_invalid_operators_and_unknown_versions() {
    const MINI: Guid = [0x55bc3115, 0x1dfe1e40];
    for operator in [
        Value::word(BINARY_OPERATOR, 0),
        Value::word(BINARY_OPERATOR, 5),
        Value::text(""),
        Value::text("%"),
    ] {
        let mut b = Build::new();
        let root = b.node(None, None, 1, 0);
        b.attach(root);
        let calc = b.node(Some(root), Some(MINI), 1, 1);
        b.input(calc, operator);
        b.input(calc, Value::real(FLOAT, 1.0));
        b.input(calc, Value::real(FLOAT, 2.0));
        b.output(calc, Value::real(FLOAT, 99.0));
        b.link(root, b.port(root, true, 0), b.port(calc, true, 0));
        let mut s = Session::default();
        s.load("test", b.finish(), None).unwrap();
        s.activate(resolve(&s, "test", root), true, true, true)
            .unwrap();
        assert!(
            s.step(&Input(4.0), &mut Host::default())
                .unwrap_err()
                .0
                .contains("invalid Mini Calculator operator")
        );
    }
    assert!(virtools_runtime::behavior::BasicBlocks::supports(
        MINI, 0x10000
    ));
    assert!(!virtools_runtime::behavior::BasicBlocks::supports(
        MINI, 0x20000
    ));
}

#[test]
fn threshold_preserves_native_branch_order_boundary_values_and_nan_payloads() {
    use virtools_runtime::behavior::FlowPoint;
    const THRESHOLD: Guid = [0x655e6af4, 0x08c0596f];
    let cases = [
        ((-3.0_f32).to_bits(), 0.0_f32, 2.0_f32, 0, 0.0_f32.to_bits()),
        (3.0_f32.to_bits(), 0.0, 2.0, 1, 2.0_f32.to_bits()),
        (0.0_f32.to_bits(), 0.0, 2.0, 2, 0.0_f32.to_bits()),
        (2.0_f32.to_bits(), 0.0, 2.0, 2, 2.0_f32.to_bits()),
        ((-0.0_f32).to_bits(), 0.0, 2.0, 2, (-0.0_f32).to_bits()),
        (1.0_f32.to_bits(), 3.0, -2.0, 0, 3.0_f32.to_bits()),
        (0x7fc12345, 0.0, 2.0, 2, 0x7fc12345),
    ];
    for (x, min, max, slot, expected) in cases {
        let mut b = Build::new();
        let root = b.node(None, None, 1, 0);
        b.attach(root);
        let threshold = b.node(Some(root), Some(THRESHOLD), 1, 3);
        for value in [
            Value::word(FLOAT, x),
            Value::real(FLOAT, min),
            Value::real(FLOAT, max),
        ] {
            b.input(threshold, value);
        }
        let result = b.output(threshold, Value::real(ANGLE, 99.0));
        b.link(root, b.port(root, true, 0), b.port(threshold, true, 0));
        let mut s = Session::default();
        s.load("test", b.finish(), None).unwrap();
        s.activate(resolve(&s, "test", root), true, true, true)
            .unwrap();
        let mut host = Host::default();
        s.step(&Input(4.0), &mut host).unwrap();
        let value = s.parameter(resolve(&s, "test", result)).unwrap();
        assert_eq!(value.guid, ANGLE);
        assert_eq!(value.as_word().unwrap(), expected);
        let outputs: Vec<_> = host
            .points
            .iter()
            .filter_map(|p| match p {
                FlowPoint::Output { node, slot } if *node == threshold => Some(*slot),
                _ => None,
            })
            .collect();
        assert_eq!(outputs, [slot]);
    }
}

#[test]
fn database_blocks_load_register_save_and_report_deleted_arrays_without_host_io() {
    use virtools_runtime::{
        assets::table::{Cell, Column, ColumnType, Table},
        database::encode_arrays,
    };
    let table = Table {
        columns: vec![Column {
            name: b"points".to_vec(),
            kind: ColumnType::Integer,
        }],
        rows: vec![vec![Cell::Integer(123)]],
        order: 0,
        column_index: 0,
        key_column: -1,
    };
    let bytes = encode_arrays([(b"scores".as_slice(), &table)], true).unwrap();
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    b.attach(root);
    let props = b.node(Some(root), Some([0x1436624f, 0x34e1290a]), 1, 2);
    b.input(props, Value::text("DB.tdb"));
    b.input(props, Value::truth(true));
    let load = b.node(Some(root), Some([0x05441494, 0x38ac7789]), 1, 2);
    b.input(load, Value::truth(true));
    b.input(load, Value::text("scores"));
    let save = b.node(Some(root), Some([0x5d303e9d, 0x552c0af2]), 1, 2);
    let success = b.node(Some(root), Some(MARK), 1, 1);
    let failure = b.node(Some(root), Some(MARK), 1, 1);
    b.link(root, b.port(root, true, 0), b.port(props, true, 0));
    b.link(root, b.port(props, false, 0), b.port(load, true, 0));
    b.link(root, b.port(load, false, 0), b.port(save, true, 0));
    b.link(root, b.port(save, false, 0), b.port(success, true, 0));
    b.link(root, b.port(save, false, 1), b.port(failure, true, 0));
    let mut s = Session::default();
    s.load("test", b.finish(), None).unwrap();
    s.scene()
        .borrow_mut()
        .system
        .files
        .insert(b"db.TDB", bytes.clone());
    let mut host = Host::default();
    s.activate(resolve(&s, "test", root), true, true, true)
        .unwrap();
    s.step(&Input(4.0), &mut host).unwrap();
    assert_eq!(host.calls, [success]);
    let scene = s.scene();
    let id = scene
        .borrow()
        .objects()
        .find(|o| o.class == 52 && o.name == b"scores")
        .unwrap()
        .id;
    assert_eq!(scene.borrow().tables[&id], table);
    assert_eq!(scene.borrow().database.registered, [b"scores".to_vec()]);
    assert_eq!(
        &*scene.borrow().system.files.get(b"db.tdb").unwrap(),
        &bytes
    );
    scene
        .borrow_mut()
        .delete(&std::collections::BTreeSet::from([id]));
    s.signal(resolve(&s, "test", save), 0, false).unwrap();
    s.step(&Input(4.0), &mut host).unwrap();
    assert_eq!(host.calls, [success, failure]);
    assert_eq!(
        &*scene.borrow().system.files.get(b"db.tdb").unwrap(),
        &bytes
    );
}

#[test]
fn register_array_duplicate_fails_and_clear_forgets_both_names_and_filename() {
    let mut b = Build::new();
    let root = b.node(None, None, 2, 0);
    b.attach(root);
    let array = b.object(52);
    let register = b.node(Some(root), Some([0x348773dc, 0x19ae6322]), 2, 2);
    b.input(
        register,
        Value::object(
            virtools_runtime::value::type_for_class(52).unwrap(),
            Some(array),
        ),
    );
    let ok = b.node(Some(root), Some(MARK), 1, 1);
    let error = b.node(Some(root), Some(MARK), 1, 1);
    b.link(root, b.port(root, true, 0), b.port(register, true, 0));
    b.link(root, b.port(root, true, 1), b.port(register, true, 1));
    b.link(root, b.port(register, false, 0), b.port(ok, true, 0));
    b.link(root, b.port(register, false, 1), b.port(error, true, 0));
    let mut s = Session::default();
    s.load("test", b.finish(), None).unwrap();
    let mut host = Host::default();
    s.scene().borrow_mut().database.set_properties(b"db", false);
    for (slot, expected) in [(0, ok), (0, error), (1, ok)] {
        s.signal(resolve(&s, "test", root), slot, false).unwrap();
        s.step(&Input(4.0), &mut host).unwrap();
        assert_eq!(host.calls.last(), Some(&expected));
    }
    assert!(s.scene().borrow().database.filename.is_none());
    assert!(s.scene().borrow().database.registered.is_empty());
}

#[test]
fn time_settings_preserves_process_dt_and_applies_native_optional_and_limit_rules() {
    use virtools_runtime::timing::{BehaviorRate, FrameRate};
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    b.attach(root);
    let time = b.node(Some(root), Some([0x060a0f8c, 0x09203b5f]), 1, 1);
    let mut sources = Vec::new();
    for value in [
        Value::integer(3),
        Value::integer(-144),
        Value::real(FLOAT, -2.0),
        Value::integer(2),
        Value::integer(-80),
        Value::real(FLOAT, -5.0),
        Value::real(FLOAT, -10.0),
    ] {
        sources.push(b.input(time, value));
    }
    // An unconnected limit uses the existing manager value (integer-truncated).
    let limit_pin = b.0.graph.behaviors[&time].input_parameters[1];
    if let Parameter::Input { source, .. } = b.0.parameters.entries.get_mut(&limit_pin).unwrap() {
        *source = None;
    }
    let done = b.node(Some(root), Some(MARK), 1, 1);
    b.link(root, b.port(root, true, 0), b.port(time, true, 0));
    b.link(root, b.port(time, false, 0), b.port(done, true, 0));
    let mut s = Session::default();
    s.load("test", b.finish(), None).unwrap();
    s.scene().borrow_mut().timing.frame_limit = 144.75;
    let mut host = Host::default();
    s.activate(resolve(&s, "test", root), true, true, true)
        .unwrap();
    let input = Input(0.25);
    s.step(&input, &mut host).unwrap();
    let settings = s.scene().borrow().timing.clone();
    assert_eq!(
        (settings.frame_rate, settings.frame_limit),
        (FrameRate::Limited, 144.0)
    );
    assert_eq!(
        (settings.behavior_rate, settings.behavior_limit),
        (BehaviorRate::Limited, 80.0)
    );
    assert_eq!(
        (settings.scale, settings.minimum_ms, settings.maximum_ms),
        (2.0, 5.0, 10.0)
    );
    assert_eq!(settings.delta_from_elapsed(0.25), 10.0);
    assert_eq!(settings.delta_from_elapsed(99.0), 20.0);
    assert_eq!(input.delta_millis(), 0.25);
    assert_eq!(s.frame(), 1);
    assert_eq!(host.calls, [done]);
    // Zero min/max setters are ignored, while zero scale is allowed.
    for slot in [2, 5, 6] {
        s.set_parameter(resolve(&s, "test", sources[slot]), Value::real(FLOAT, 0.0))
            .unwrap();
    }
    s.signal(resolve(&s, "test", time), 0, false).unwrap();
    s.step(&input, &mut host).unwrap();
    assert_eq!(s.scene().borrow().timing.scale, 0.0);
    assert_eq!(
        (
            s.scene().borrow().timing.minimum_ms,
            s.scene().borrow().timing.maximum_ms
        ),
        (5.0, 10.0)
    );
}

#[test]
fn mini_calculator_uses_native_default_add_for_an_unconnected_enum_operator() {
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    b.attach(root);
    let calc = b.node(Some(root), Some([0x55bc3115, 0x1dfe1e40]), 1, 1);
    b.input(calc, Value::word(BINARY_OPERATOR, 4));
    b.input(calc, Value::real(FLOAT, 1.25));
    b.input(calc, Value::real(FLOAT, 2.5));
    let output = b.output(calc, Value::real(FLOAT, 0.0));
    let pin = b.0.graph.behaviors[&calc].input_parameters[0];
    if let Parameter::Input { source, .. } = b.0.parameters.entries.get_mut(&pin).unwrap() {
        *source = None;
    }
    b.link(root, b.port(root, true, 0), b.port(calc, true, 0));
    let mut s = Session::default();
    s.load("test", b.finish(), None).unwrap();
    s.activate(resolve(&s, "test", root), true, true, true)
        .unwrap();
    s.step(&Input(4.0), &mut Host::default()).unwrap();
    assert_eq!(
        s.parameter(resolve(&s, "test", output))
            .unwrap()
            .as_word()
            .unwrap(),
        0x40700000
    );
}

#[test]
fn dependency_copy_keeps_external_channels_and_isolates_live_internal_state() {
    use virtools_runtime::assets::lifecycle::Dependencies;
    let mut b = Build::new();
    let root = b.node(None, None, 1, 1);
    let node = b.node(Some(root), Some(MARK), 1, 1);
    let owner = b.attach(root);
    let external = b.input(node, Value::integer(1));
    let local = b.local(node, Value::integer(2));
    let output = b.output(node, Value::integer(3));
    let mut session = Session::default();
    session.load("module", b.finish(), None).unwrap();
    let external = resolve(&session, "module", external);
    let local = resolve(&session, "module", local);
    let output = resolve(&session, "module", output);
    let owner = resolve(&session, "module", owner);
    session.set_parameter(local, Value::integer(42)).unwrap();
    let copy = session
        .scene()
        .borrow_mut()
        .copy_objects(&[owner], &Dependencies::Custom(Default::default()), true)
        .unwrap();
    session.parameters().copy_channels(&copy.mapping).unwrap();
    assert!(!copy.mapping.contains_key(&external));
    assert_eq!(
        session
            .parameters()
            .read(copy.mapping[&local])
            .unwrap()
            .as_int()
            .unwrap(),
        42
    );
    session
        .parameters()
        .write(copy.mapping[&local], Value::integer(99))
        .unwrap();
    assert_eq!(
        session.parameters().read(local).unwrap().as_int().unwrap(),
        42
    );
    let input = resolve(
        &session,
        "module",
        session.scene().borrow().resources["module"]
            .source
            .graph
            .behaviors[&node]
            .input_parameters[0],
    );
    session.set_parameter(external, Value::integer(7)).unwrap();
    assert_eq!(
        session
            .parameters()
            .read(copy.mapping[&input])
            .unwrap()
            .as_int()
            .unwrap(),
        7
    );
    assert!(copy.mapping.contains_key(&output));
    let scene = session.scene();
    let scene = scene.borrow();
    assert_eq!(scene.object(copy.mapping[&owner]).unwrap().scripts.len(), 1);
    assert_eq!(scene.object(owner).unwrap().scripts.len(), 1);
    assert_eq!(
        scene.resources[&copy.resources[0].0].mapping.len(),
        scene.resources["module"].mapping.len()
    );
}

#[test]
fn scan_string_uses_whole_delimiters_and_converts_output_types() {
    let mut b = Build::new();
    let root = b.node(None, None, 1, 1);
    let scan = b.node(Some(root), Some([0x4afa2f11, 0x034872e2]), 1, 1);
    let owner = b.attach(root);
    b.input(scan, Value::text("__PC__Flames__012"));
    b.input(scan, Value::text("__"));
    let count = b.output(scan, Value::integer(0));
    let first = b.output(scan, Value::text(""));
    let second = b.output(scan, Value::text(""));
    let third = b.output(scan, Value::integer(0));
    b.link(root, b.port(root, true, 0), b.port(scan, true, 0));
    let mut session = Session::default();
    session.load("text", b.finish(), None).unwrap();
    session
        .activate(resolve(&session, "text", root), true, true, true)
        .unwrap();
    session.step(&Input(1.0), &mut Host::default()).unwrap();
    assert_eq!(
        session
            .parameters()
            .read(resolve(&session, "text", count))
            .unwrap()
            .as_int()
            .unwrap(),
        3
    );
    assert_eq!(
        session
            .parameters()
            .read(resolve(&session, "text", first))
            .unwrap()
            .string()
            .unwrap(),
        b"PC"
    );
    assert_eq!(
        session
            .parameters()
            .read(resolve(&session, "text", second))
            .unwrap()
            .string()
            .unwrap(),
        b"Flames"
    );
    assert_eq!(
        session
            .parameters()
            .read(resolve(&session, "text", third))
            .unwrap()
            .as_int()
            .unwrap(),
        12
    );
    assert!(
        session
            .scene()
            .borrow()
            .object(resolve(&session, "text", owner))
            .is_ok()
    );
}

#[test]
fn scalable_proximity_observes_its_sampling_delay_and_range_edges() {
    use virtools_runtime::{behavior::FlowPoint, context::identity};
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    let node = b.node(Some(root), Some([0x2a2a63ca, 0x00826175]), 2, 4);
    b.attach(root);
    let a = b.object(33);
    let other = b.object(33);
    for value in [
        Value::real(FLOAT, 4.0),
        Value::object(ENTITY_3D, Some(a)),
        Value::object(ENTITY_3D, Some(other)),
        Value::truth(false),
        Value::real(FLOAT, 0.0),
        Value::real(FLOAT, 10.0),
        Value::integer(2),
        Value::integer(10),
    ] {
        b.input(node, value);
    }
    let distance = b.output(node, Value::real(FLOAT, 0.0));
    for value in [
        Value::integer(2),
        Value::integer(1),
        Value::integer(15),
        Value::integer(7),
        Value::truth(true),
    ] {
        b.local(node, value);
    }
    b.link(root, b.port(root, true, 0), b.port(node, true, 0));
    let mut s = Session::default();
    s.load("range", b.finish(), None).unwrap();
    let scene = s.scene();
    let (a, other) = (resolve(&s, "range", a), resolve(&s, "range", other));
    scene.borrow_mut().object_mut(a).unwrap().matrix = Some(identity());
    let mut m = identity();
    m[3][0] = 5.0;
    scene.borrow_mut().object_mut(other).unwrap().matrix = Some(m);
    s.activate(resolve(&s, "range", root), true, true, true)
        .unwrap();
    let mut host = Host::default();
    s.step(&Input(1.0), &mut host).unwrap();
    assert!(host.points.contains(&FlowPoint::Output { node, slot: 3 }));
    assert_eq!(
        s.parameters()
            .read(resolve(&s, "range", distance))
            .unwrap()
            .float()
            .unwrap(),
        25.0
    );
    scene
        .borrow_mut()
        .set_matrix(other, identity(), false)
        .unwrap();
    host.points.clear();
    for _ in 0..3 {
        s.step(&Input(1.0), &mut host).unwrap();
    }
    assert!(host.points.is_empty());
    s.step(&Input(1.0), &mut host).unwrap();
    assert_eq!(host.points, vec![FlowPoint::Output { node, slot: 2 }]);
    assert_eq!(
        s.parameters()
            .read(resolve(&s, "range", distance))
            .unwrap()
            .float()
            .unwrap(),
        0.0
    );
}

#[test]
fn save_initial_records_the_live_hierarchy_without_rewinding_identity_or_activity() {
    use virtools_runtime::context::{SceneContext, identity};
    let mut scene = SceneContext::default();
    let root = scene.create(33, b"root".to_vec(), "test", true).unwrap();
    let child = scene.create(33, b"child".to_vec(), "test", true).unwrap();
    scene.set_parent(child, Some(root)).unwrap();
    let mut initial = identity();
    initial[3][0] = 2.0;
    scene.set_matrix(child, initial, false).unwrap();
    scene.save_initial(root, true).unwrap();
    let mut moved = identity();
    moved[3][0] = 9.0;
    scene.set_matrix(root, moved, true).unwrap();
    scene.object_mut(child).unwrap().hidden = true;
    scene.object_mut(child).unwrap().activity |= 8;
    scene.restore_initial(root).unwrap();
    scene.restore_initial(child).unwrap();
    assert_eq!(scene.matrix(root).unwrap(), identity());
    assert_eq!(scene.matrix(child).unwrap(), initial);
    assert_eq!(scene.object(child).unwrap().parent, Some(root));
    assert!(!scene.object(child).unwrap().hidden);
    assert_eq!(scene.object(child).unwrap().activity & 8, 8);
}

#[test]
fn native_block_failure_preserves_outputs_and_does_not_invalidate_the_session() {
    use virtools_runtime::behavior::BehaviorError;
    struct FailingBlock {
        first: u32,
        calls: Vec<u32>,
    }
    impl virtools_runtime::host::Host for FailingBlock {
        fn execute(
            &mut self,
            c: &mut BlockContext<'_>,
            _: &virtools_runtime::host::RuntimeContext<'_>,
        ) -> Result<BlockResult> {
            c.consume_input(0)?;
            c.activate_output(0)?;
            self.calls.push(c.node);
            Ok(if c.node == self.first {
                BlockResult::Fault {
                    error: BehaviorError::Parameter,
                    retry: false,
                }
            } else {
                BlockResult::Done
            })
        }
    }
    let mut b = Build::new();
    let root = b.node(None, None, 1, 1);
    let first = b.node(Some(root), Some(MARK), 1, 1);
    let second = b.node(Some(root), Some(MARK), 1, 1);
    b.attach(root);
    b.link(root, b.port(root, true, 0), b.port(first, true, 0));
    b.link(root, b.port(first, false, 0), b.port(second, true, 0));
    let mut s = Session::default();
    s.load("fault", b.finish(), None).unwrap();
    s.activate(resolve(&s, "fault", root), true, true, true)
        .unwrap();
    let mut host = FailingBlock {
        first,
        calls: vec![],
    };
    s.step(&Input(1.0), &mut host).unwrap();
    s.step(&Input(1.0), &mut host).unwrap();
    assert_eq!(host.calls, vec![first, second]);
    assert_eq!(s.scene().borrow().diagnostics.len(), 1);
    assert!(String::from_utf8_lossy(&s.scene().borrow().diagnostics[0].2).contains("0xa008"));
}

#[test]
fn copied_generated_meshes_and_initial_states_belong_to_the_new_instance() {
    use virtools_runtime::{
        assets::{geometry::Mesh, lifecycle::Dependencies},
        context::identity,
    };
    let mut s = Session::default();
    let b = Build::new();
    s.load("dynamic", b.finish(), None).unwrap();
    let scene = s.scene();
    let mut scene = scene.borrow_mut();
    let entity = scene
        .create(33, b"entity".to_vec(), "dynamic", true)
        .unwrap();
    let mesh = scene.create(32, b"mesh".to_vec(), "dynamic", true).unwrap();
    scene.object_mut(entity).unwrap().current_mesh = Some(mesh);
    scene.generated_meshes.insert(
        mesh,
        (
            Mesh {
                flags: 2,
                positions: vec![[0.0, 0.0, 0.0]],
                normals: vec![[0.0, 1.0, 0.0]],
                uvs: vec![[0.25, 0.75]],
                colors: vec![],
                triangles: vec![],
                material_indices: vec![],
                materials: vec![],
            },
            vec![],
        ),
    );
    scene.save_initial(entity, false).unwrap();
    let copied = scene
        .copy_objects(&[entity], &Dependencies::Full, true)
        .unwrap();
    let entity2 = copied.mapping[&entity];
    let mesh2 = copied.mapping[&mesh];
    assert_eq!(scene.object(entity2).unwrap().current_mesh, Some(mesh2));
    scene.generated_meshes.get_mut(&mesh).unwrap().0.uvs[0] = [9.0, 9.0];
    assert_eq!(scene.mesh(mesh2).unwrap().0.uvs[0], [0.25, 0.75]);
    let mut moved = identity();
    moved[3][2] = 8.0;
    scene.set_matrix(entity2, moved, false).unwrap();
    scene.restore_initial(entity2).unwrap();
    assert_eq!(scene.matrix(entity2).unwrap(), identity());
    assert_eq!(scene.object(entity2).unwrap().current_mesh, Some(mesh2));
}

#[test]
fn saved_bounds_cache_uses_live_pose_and_generated_mesh_overrides() {
    use virtools_runtime::{assets::geometry::Mesh, context::identity};

    let mut b = Build::new();
    let mesh = b.object(32);
    let saved = Mesh {
        flags: 2,
        positions: vec![[-1.0; 3], [1.0; 3]],
        normals: vec![],
        uvs: vec![],
        colors: vec![],
        triangles: vec![],
        material_indices: vec![],
        materials: vec![],
    };
    b.0.meshes.insert(mesh, saved.clone());
    let mut s = Session::default();
    s.load("bounds", b.finish(), None).unwrap();
    let mesh = resolve(&s, "bounds", mesh);
    let scene = s.scene();
    let mut scene = scene.borrow_mut();
    let a = scene.create(33, b"a".to_vec(), "bounds", true).unwrap();
    let b = scene.create(33, b"b".to_vec(), "bounds", true).unwrap();
    for id in [a, b] {
        scene.object_mut(id).unwrap().current_mesh = Some(mesh);
    }
    let mut pose = identity();
    pose[3][0] = 3.0;
    scene.set_matrix(b, pose, true).unwrap();
    assert!(!scene.boxes_intersect(a, false, b, false).unwrap());
    assert_eq!(scene.local_matrix(b).unwrap(), pose);

    let generated = Mesh {
        positions: vec![[-2.0; 3], [2.0; 3]],
        ..saved
    };
    scene.generated_meshes.insert(mesh, (generated, vec![]));
    assert!(scene.boxes_intersect(a, false, b, false).unwrap());
    scene.generated_meshes.get_mut(&mesh).unwrap().0.positions[1][0] = 0.0;
    assert!(!scene.boxes_intersect(a, false, b, false).unwrap());
    scene.generated_meshes.remove(&mesh);
    pose[3][0] = 1.0;
    scene.set_matrix(b, pose, true).unwrap();
    assert!(scene.boxes_intersect(a, false, b, false).unwrap());
}

#[test]
fn skipped_script_body_keeps_the_authored_activation() {
    let mut b = Build::new();
    let skipped = b.node(None, None, 1, 0);
    let enabled = b.node(None, None, 1, 0);
    let muted_child = b.node(Some(skipped), Some(MARK), 1, 1);
    let enabled_child = b.node(Some(enabled), Some(MARK), 1, 1);
    b.link(
        skipped,
        b.port(skipped, true, 0),
        b.port(muted_child, true, 0),
    );
    b.link(
        enabled,
        b.port(enabled, true, 0),
        b.port(enabled_child, true, 0),
    );
    b.attach(skipped);
    b.attach(enabled);

    let mut session = Session::default();
    session.register("test", b.finish()).unwrap();
    assert!(session.suppress_script_body("test", b"object-0").unwrap());
    session.load_registered("test").unwrap();
    let skipped = resolve(&session, "test", skipped);
    let enabled = resolve(&session, "test", enabled);
    session.activate(skipped, true, true, true).unwrap();
    session.activate(enabled, true, true, true).unwrap();
    let mut host = Host::default();
    session.step(&Input(1.0), &mut host).unwrap();
    assert!(session.is_active(skipped));
    assert_eq!(host.calls, [enabled_child]);

    session.activate(skipped, false, false, false).unwrap();
    session.step(&Input(1.0), &mut host).unwrap();
    assert!(!session.is_active(skipped));
    assert_eq!(host.calls, [enabled_child]);
}

#[test]
fn native_wave_cue_keeps_its_start_and_completion_frames_when_muted() {
    use ballance_runtime::{
        effect::Effect,
        level::{FramePlan, Phase},
        machines::{Action, FlowPoint, Image, Transition},
        signals::{Destination, Link, Output},
    };
    use virtools_runtime::assets::frozen::Schedule;

    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    b.attach(root);
    let wave = b.node(Some(root), None, 3, 3);
    let start = b.node(Some(root), None, 1, 1);
    let finish = b.node(Some(root), None, 1, 1);
    let after_delay = b.node(Some(root), None, 1, 1);
    let sound = b.object(25);
    b.input(wave, Value::object(OBJECT, Some(sound)));
    let behavior = b.0.graph.behaviors.get_mut(&wave).unwrap();
    behavior.target = behavior.input_parameters.pop();
    behavior.compatible_class = 25;
    b.link(root, b.port(root, true, 0), b.port(wave, true, 0));
    b.link(root, b.port(wave, false, 0), b.port(start, true, 0));
    b.link(root, b.port(wave, false, 1), b.port(finish, true, 0));
    b.link(root, b.port(wave, false, 1), b.port(after_delay, true, 0));
    let delayed = *b.0.graph.behaviors[&root].links.last().unwrap();
    b.0.graph.links.get_mut(&delayed).unwrap().initial_delay = 2;

    let edge = |id, source, owner, delay| Link {
        id,
        source,
        destination: Some(Destination {
            port: b.port(owner, true, 0),
            owner,
            input: true,
        }),
        delay,
    };
    let link_ids = &b.0.graph.behaviors[&root].links;
    let start_edge = edge(link_ids[1], b.port(wave, false, 0), start, 0);
    let end_edge = edge(link_ids[2], b.port(wave, false, 1), finish, 0);
    let delayed_edge = edge(delayed, b.port(wave, false, 1), after_delay, 2);
    let actions = [start, finish, after_delay];
    let report = |node| FlowPoint::Output { node, slot: 0 };
    let plan = Image {
        slots: b.0.document.objects.len(),
        // Exercise conversion of archives written before WaveCue existed.
        actions: std::iter::once((wave, Action::Effect(Effect::WavePlayer)))
            .chain(actions.map(|node| (node, Action::Effect(Effect::Nop))))
            .collect(),
        events: actions.map(report).to_vec(),
        arithmetic_continuations: vec![],
        scans: vec![],
        transitions: vec![Transition {
            slot: root,
            signals: 0..1,
            ready: 0..4,
        }],
        signals: vec![edge(link_ids[0], b.port(root, true, 0), wave, 0)],
        activations: b.0.graph.ordered_children(root).to_vec(),
        publications: std::iter::once((
            wave,
            vec![
                Output {
                    port: b.port(wave, false, 0),
                    links: vec![start_edge],
                },
                Output {
                    port: b.port(wave, false, 1),
                    links: vec![end_edge, delayed_edge],
                },
                Output {
                    port: b.port(wave, false, 2),
                    links: vec![],
                },
            ],
        ))
        .chain(actions.map(|node| {
            (
                node,
                vec![Output {
                    port: b.port(node, false, 0),
                    links: vec![],
                }],
            )
        }))
        .collect(),
        ranks: [root, wave, start, finish, after_delay]
            .map(|node| (node, 0))
            .to_vec(),
    };
    let schedule = Schedule {
        graph: b.0.graph.clone(),
        plan,
    };
    schedule.apply(&mut b.0).unwrap();
    let resource = b.finish();
    let frame = FramePlan {
        entry: "test".into(),
        scene: "test".into(),
        phases: Phase::ORDER,
    };
    for wave_audio in [false, true] {
        let mut session = Session::mechanisms();
        session.set_wave_audio(wave_audio).unwrap();
        session.load("test", resource.clone(), None).unwrap();
        let sound = resolve(&session, "test", sound);
        session.scene().borrow_mut().sounds.insert(
            sound,
            virtools_runtime::media::Sound {
                duration_ms: 10.0,
                pitch: 2.0,
                ..Default::default()
            },
        );
        let mut host = Host::default();
        session
            .activate(resolve(&session, "test", root), true, true, true)
            .unwrap();
        for (index, dt) in [40.0, 2.0, 3.0, 7.0, 8.0].into_iter().enumerate() {
            host.points.clear();
            session
                .step_mechanisms(&frame, false, &Input(dt), &mut host)
                .unwrap();
            let observed: Vec<_> = host
                .points
                .iter()
                .copied()
                .filter(|point| actions.iter().any(|&node| *point == report(node)))
                .collect();
            let expected = match index {
                0 => vec![report(start)],
                2 => vec![report(finish)],
                4 => vec![report(after_delay)],
                _ => vec![],
            };
            assert_eq!(observed, expected, "frame {index}, audio {wave_audio}");
            let scene = session.scene();
            let scene = scene.borrow();
            assert_eq!(scene.sounds[&sound].playing, wave_audio && index < 2);
        }
    }
}

#[test]
fn sound_instances_overlap_without_restarting_the_source_and_respect_minimum_delay() {
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    let play = b.node(Some(root), Some([0x00283a35, 0x38ef6b48]), 1, 1);
    let next = b.node(Some(root), Some(MARK), 1, 1);
    let sound = b.object(25);
    let data = b.value(Value::object([0x4bf74e5e, 0x45f409ef], Some(sound)));
    let target = b.object(2);
    b.0.parameters.entries.insert(
        target,
        Parameter::Input {
            guid: [0x4bf74e5e, 0x45f409ef],
            source: Some(data),
            shared: false,
            disabled: false,
        },
    );
    b.0.graph.behaviors.get_mut(&play).unwrap().target = Some(target);
    b.input(play, Value::truth(false));
    b.input(play, Value::object(ENTITY_3D, None));
    b.input(play, Value::floats(VECTOR, [1.0, 2.0, 3.0]));
    b.input(play, Value::floats(VECTOR, [0.0, 0.0, 1.0]));
    b.input(play, Value::real(FLOAT, 50.0));
    b.input(play, Value::real(FLOAT, 0.25));
    b.link(root, b.port(root, true, 0), b.port(play, true, 0));
    b.link(root, b.port(play, false, 0), b.port(next, true, 0));
    b.attach(root);
    let resource = b.finish();
    for suppress_sound_instances in [false, true] {
        let mut s = Session::default();
        s.load("sound", resource.clone(), None).unwrap();
        let sound = resolve(&s, "sound", sound);
        s.scene().borrow_mut().sounds.insert(
            sound,
            virtools_runtime::media::Sound {
                duration_ms: 200.0,
                playing: true,
                position_ms: 20.0,
                ..Default::default()
            },
        );
        let root = resolve(&s, "sound", root);
        let mut host = Host {
            suppress_sound_instances,
            ..Default::default()
        };
        s.play(&Input(10.0), &mut host).unwrap();
        for dt in [10.0, 20.0, 40.0] {
            s.activate(root, true, true, true).unwrap();
            s.step(&Input(dt), &mut host).unwrap();
        }
        let scene = s.scene();
        let scene = scene.borrow();
        assert_eq!(host.calls, [next; 3]);
        assert_eq!(scene.sounds[&sound].position_ms, 90.0);
        if suppress_sound_instances {
            assert!(scene.sound_instances.is_empty());
            continue;
        }
        assert_eq!(scene.sound_instances.len(), 2);
        assert!(
            scene
                .sound_instances
                .iter()
                .all(|s| s.sound.gain == 0.25 && s.position == [1.0, 2.0, 3.0])
        );
        assert_eq!(scene.sound_instances[0].sound.position_ms, 60.0);
        assert_eq!(scene.sound_instances[1].sound.position_ms, 0.0);
    }
}

#[test]
fn fill_group_preserves_native_inclusive_class_range_without_derived_flag() {
    for class in [24, 33] {
        let mut b = Build::new();
        let root = b.node(None, None, 1, 0);
        b.attach(root);
        let fill = b.node(Some(root), Some([0x4445257b, 0x70016c57]), 1, 1);
        let group = b.object(23);
        b.input(fill, Value::object([0x5c0f151b, 0x6f0547fd], Some(group)));
        let behavior = b.0.graph.behaviors.get_mut(&fill).unwrap();
        behavior.target = behavior.input_parameters.pop();
        let objects: Vec<_> = (class..class + 3).map(|c| b.object(c as u32)).collect();
        b.input(fill, Value::integer(class));
        b.input(fill, Value::truth(false));
        b.input(fill, Value::truth(true));
        b.link(root, b.port(root, true, 0), b.port(fill, true, 0));
        let mut session = Session::default();
        session.load("classes", b.finish(), None).unwrap();
        session
            .activate(resolve(&session, "classes", root), true, true, true)
            .unwrap();
        session.step(&Input(1.0), &mut Host::default()).unwrap();
        let scene = session.scene();
        let scene = scene.borrow();
        let expected: Vec<_> = objects[..2]
            .iter()
            .map(|id| scene.resolve("classes", *id).unwrap())
            .collect();
        let group = scene.resolve("classes", group).unwrap();
        assert_eq!(scene.object(group).unwrap().group, expected);
    }
}

#[test]
fn set_attribute_copies_a_supplied_structure_without_a_default_constructor() {
    use virtools_runtime::assets::scene::{ATTRIBUTE_MANAGER, AttributeType};
    let mut b = Build::new();
    let root = b.node(None, None, 1, 0);
    let set = b.node(Some(root), Some([0x373040f2, 0x05e01b34]), 1, 1);
    let owner = b.attach(root);
    let guid = [0xabcdef01, 0x10203040];
    // Serialized, reference-free structure with zero members.
    let value = Value {
        guid,
        stored: StoredValue::Custom(
            [10_u32, 0, 7, 3, 0, 0, 0, 0, 0x12348765, 0, 0]
                .into_iter()
                .flat_map(u32::to_le_bytes)
                .collect(),
        ),
    };
    b.0.attribute_types = vec![Some(AttributeType {
        name: b"structure".to_vec(),
        parameter_type: guid,
        category: 0,
        compatible_class: 19,
        flags: 0,
    })];
    b.input(
        set,
        Value {
            guid: [0x3ea52ae9, 0x09fa5166],
            stored: StoredValue::Manager {
                guid: ATTRIBUTE_MANAGER,
                index: 0,
            },
        },
    );
    b.input(set, value.clone());
    b.link(root, b.port(root, true, 0), b.port(set, true, 0));
    let mut session = Session::default();
    session.load("structure", b.finish(), None).unwrap();
    session
        .activate(resolve(&session, "structure", root), true, true, true)
        .unwrap();
    session.step(&Input(1.0), &mut Host::default()).unwrap();
    let scene = session.scene();
    let scene = scene.borrow();
    let owner = scene.resolve("structure", owner).unwrap();
    let parameter = scene.object(owner).unwrap().attributes[b"structure".as_slice()].unwrap();
    assert_eq!(session.parameters().read(parameter).unwrap(), value);
}

#[test]
fn material_list_operations_remap_mesh_references_and_preserve_empty_slots() {
    use virtools_runtime::{
        assets::geometry::Mesh, operation::Environment, session::ContextEnvironment,
    };
    let mut s = Session::default();
    s.load("materials", Build::new().finish(), None).unwrap();
    let scene = s.scene();
    let mesh;
    let materials;
    {
        let mut scene = scene.borrow_mut();
        mesh = scene
            .create(32, b"mesh".to_vec(), "materials", true)
            .unwrap();
        materials = [
            scene
                .create(30, b"one".to_vec(), "materials", true)
                .unwrap(),
            scene
                .create(30, b"two".to_vec(), "materials", true)
                .unwrap(),
        ];
        scene.generated_meshes.insert(
            mesh,
            (
                Mesh {
                    flags: 0,
                    positions: vec![],
                    normals: vec![],
                    uvs: vec![],
                    colors: vec![],
                    triangles: vec![],
                    material_indices: vec![],
                    // The first slot is the reserved render group. A later
                    // empty slot must still be preserved in the script list.
                    materials: vec![None, Some(0), None, Some(1)],
                },
                materials.to_vec(),
            ),
        );
    }
    let env = ContextEnvironment { scene };
    env.scene
        .borrow_mut()
        .object_mut(materials[0])
        .unwrap()
        .properties
        .insert("diffuse".into(), Value::floats(COLOR, [0.1, 0.2, 0.3, 0.4]));
    let color = env
        .operation(
            [0x0f9e20cc, 0x6ea10a47],
            &Value::object([0x30ec20ab, 0x6df6517d], Some(materials[0])),
            &Value::integer(0),
            COLOR,
        )
        .unwrap()
        .unwrap();
    assert_eq!(color.float_values().unwrap(), [0.1, 0.2, 0.3, 0.4]);
    let list = env
        .operation(
            [0x765f7aa3, 0x33d679b2],
            &Value::object([0x24535345, 0x65d15229], Some(mesh)),
            &Value::integer(0),
            OBJECT_ARRAY,
        )
        .unwrap()
        .unwrap();
    assert_eq!(
        list.object_array().unwrap(),
        [Some(materials[0]), None, Some(materials[1])]
    );
    let element = |index| {
        env.operation(
            [0x660f5c52, 0x0adf7be9],
            &list,
            &Value::integer(index),
            OBJECT,
        )
        .unwrap()
        .unwrap()
        .object_id()
        .unwrap()
    };
    assert_eq!(element(0), Some(materials[0]));
    assert_eq!(element(1), None);
    assert_eq!(element(-1), None);
    assert_eq!(element(3), None);
    for (index, expected) in [
        (-1, None),
        (0, Some(materials[0])),
        (1, None),
        (2, Some(materials[1])),
        (3, None),
    ] {
        assert_eq!(
            env.operation(
                [0x6b8c78bd, 0x7b846d3c],
                &Value::object([0x24535345, 0x65d15229], Some(mesh)),
                &Value::integer(index),
                OBJECT,
            )
            .unwrap()
            .unwrap()
            .object_id()
            .unwrap(),
            expected,
        );
    }
    assert_eq!(
        env.operation([0x44df6f61, 0x5f8f55c8], &list, &Value::integer(0), INT)
            .unwrap()
            .unwrap()
            .as_int()
            .unwrap(),
        3
    );
    assert!(
        env.operation(
            [0x765f7aa3, 0x33d679b2],
            &Value::object([0x24535345, 0x65d15229], None),
            &Value::integer(0),
            OBJECT_ARRAY
        )
        .unwrap()
        .is_none()
    );
}
