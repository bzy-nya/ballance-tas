//! Contract checks for graph scheduling, not full original-game parity.
use ballance_core::Result;
use ballance_core::input::{InputFrame, InputState};
use ballance_core::physics::DeltaTime;
use virtools_runtime::assets::{
    behavior::{Behavior, Link, Port},
    parameter::{BOOL, Parameter, StoredValue, Value},
    scene::SceneResource,
};
use virtools_runtime::behavior::{BasicBlocks, BlockContext, BlockResult, BlockRunner, Executor};

const NOP: [u32; 2] = [0x302561c4, 0x0d282980];
const KEY: [u32; 2] = [0x1af2274b, 0x6b8c1524];
const DELAYER: [u32; 2] = [0x15d472a5, 0x3bea409f];

#[test]
fn numeric_test_uses_boolean_normalization_and_f32_integer_conversion() {
    use virtools_runtime::assets::parameter::{COMP_OPERATOR, FLOAT, INT};
    let cases = [
        (1, BOOL, 2, BOOL, 1, Some(true)),
        (
            1,
            INT,
            16_777_217,
            FLOAT,
            16_777_216_f32.to_bits(),
            Some(true),
        ),
        (1, INT, 3, INT, 5, Some(false)),
        (2, INT, 3, INT, 5, Some(true)),
        (3, INT, 3, INT, 5, Some(true)),
        (4, INT, 3, INT, 5, Some(true)),
        (5, INT, 3, INT, 5, Some(false)),
        (6, INT, 3, INT, 5, Some(false)),
        (0, INT, 3, INT, 5, None),
        (u32::MAX, INT, 3, INT, 5, None),
    ];
    for (operator, a_type, a_word, b_type, b_word, expected) in cases {
        let mut b = Builder::new();
        let node = b.node(None, Some([0x17d66d26, 0x726b7dec]), 1, 2, 0);
        for (guid, word) in [
            (COMP_OPERATOR, operator),
            (a_type, a_word),
            (b_type, b_word),
        ] {
            let parameter = b.data(guid, word);
            b.input_parameter(node, parameter, guid);
        }
        let mut executor = Executor::new(&b.0, 100).unwrap();
        executor.activate(node, 0).unwrap();
        executor
            .execute(node, &frame(4.0, false), &mut BasicBlocks)
            .unwrap();
        assert_eq!(
            executor.port_active(b.output(node, 0)).unwrap(),
            expected == Some(true)
        );
        assert_eq!(
            executor.port_active(b.output(node, 1)).unwrap(),
            expected == Some(false)
        );
    }
}

fn frame(dt: f32, held: bool) -> InputFrame {
    let mut state = InputState::default();
    state.keyboard.set(0xc8, held, held); // Look-ahead released does not override held.
    InputFrame {
        delta: DeltaTime::from_millis(dt).unwrap(),
        state,
    }
}

struct Builder(SceneResource);
impl Builder {
    fn new() -> Self {
        let mut resource = virtools_runtime::assets::scene::decode(include_bytes!(
            "../../fixtures/assets/two-nodes.nmo"
        ))
        .unwrap();
        resource.objects.clear();
        resource.graph.behaviors.clear();
        resource.graph.ports.clear();
        resource.graph.links.clear();
        Self(resource)
    }
    fn object(&mut self, class_id: u32) -> u32 {
        let id = self.0.objects.len() as u32;
        self.0
            .objects
            .push(ballance_host::assets::scene::ObjectSlot {
                class: class_id,
                name: format!("object-{id}").into_bytes(),
            });
        id
    }
    fn node(
        &mut self,
        parent: Option<u32>,
        prototype: Option<[u32; 2]>,
        n_in: usize,
        n_out: usize,
        priority: i32,
    ) -> u32 {
        let node = self.object(8);
        let mut ports = |n, flags| -> Vec<u32> {
            (0..n)
                .map(|_| {
                    let id = self.object(9);
                    self.0.graph.ports.insert(id, Port { flags });
                    id
                })
                .collect()
        };
        let input_ports = ports(n_in, 1);
        let output_ports = ports(n_out, 2);
        self.0.graph.behaviors.insert(
            node,
            Behavior {
                flags: if prototype.is_some() { 0x8008 } else { 2 },
                prototype,
                version: prototype.map(|p| if p == DELAYER { 0x20000 } else { 0x10000 }),
                priority,
                compatible_class: 19,
                children: vec![],
                links: vec![],
                operations: vec![],
                operands: ballance_host::binding::Operands {
                    target: None,
                    input_parameters: vec![],
                    output_parameters: vec![],
                    local_parameters: vec![],
                    input_ports,
                    output_ports,
                },
            },
        );
        if let Some(parent) = parent {
            self.0
                .graph
                .behaviors
                .get_mut(&parent)
                .unwrap()
                .children
                .push(node);
        }
        node
    }
    fn input(&self, node: u32, slot: usize) -> u32 {
        self.0.graph.behaviors[&node].input_ports[slot]
    }
    fn output(&self, node: u32, slot: usize) -> u32 {
        self.0.graph.behaviors[&node].output_ports[slot]
    }
    fn link(&mut self, parent: u32, from: u32, to: u32, delay: i16) {
        let id = self.object(6);
        self.0.graph.links.insert(
            id,
            Link {
                source_port: Some(from),
                destination_port: Some(to),
                current_delay: delay,
                initial_delay: delay,
            },
        );
        self.0
            .graph
            .behaviors
            .get_mut(&parent)
            .unwrap()
            .links
            .push(id);
    }
    fn data(&mut self, guid: [u32; 2], word: u32) -> u32 {
        let id = self.object(3);
        self.0.parameters.entries.insert(
            id,
            Parameter::Data {
                value: Value {
                    guid,
                    stored: StoredValue::Bytes(word.to_le_bytes().to_vec()),
                },
                destinations: vec![],
            },
        );
        id
    }
    fn input_parameter(&mut self, node: u32, source: u32, guid: [u32; 2]) {
        let id = self.object(2);
        self.0.parameters.entries.insert(
            id,
            Parameter::Input {
                guid,
                source: Some(source),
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
    }
}

#[derive(Default)]
struct Recorder {
    calls: Vec<(u32, Vec<bool>)>,
}
impl BlockRunner for Recorder {
    fn execute(&mut self, context: &mut BlockContext<'_>) -> Result<BlockResult> {
        let inputs = (0..context.behavior.input_ports.len())
            .map(|i| context.input_active(i))
            .collect::<Result<Vec<_>>>()?;
        self.calls.push((context.node, inputs));
        BasicBlocks.execute(context)
    }
}

#[test]
fn fanout_coalesces_inputs_and_runs_new_equal_priority_destination_first() {
    let mut b = Builder::new();
    let root = b.node(None, None, 1, 0, 0);
    let a = b.node(Some(root), Some(NOP), 1, 1, 0);
    let left = b.node(Some(root), Some(NOP), 2, 0, 0);
    let right = b.node(Some(root), Some(NOP), 1, 0, 0);
    b.link(root, b.input(root, 0), b.input(a, 0), 0);
    b.link(root, b.output(a, 0), b.input(left, 0), 0);
    b.link(root, b.output(a, 0), b.input(left, 1), 0);
    b.link(root, b.output(a, 0), b.input(right, 0), 0);
    let mut invalid = b.0.clone();
    invalid.graph.ports.remove(&b.input(root, 0));
    assert!(Executor::new(&invalid, 100).is_err());
    let mut executor = Executor::new(&b.0, 100).unwrap();
    let mut runner = Recorder::default();
    executor.activate(root, 0).unwrap();
    executor
        .execute(root, &frame(4.0, false), &mut runner)
        .unwrap();
    assert_eq!(
        runner.calls,
        [
            (a, vec![true]),
            (right, vec![true]),
            (left, vec![true, true])
        ]
    );
    assert!(!executor.is_active(root).unwrap());
    assert_eq!(executor.executed_blocks(), 3);
}

#[test]
fn delayed_links_count_at_graph_end_and_ignore_retrigger_until_expiry() {
    let mut b = Builder::new();
    let root = b.node(None, None, 1, 0, 0);
    let target = b.node(Some(root), Some(NOP), 1, 0, 0);
    b.link(root, b.input(root, 0), b.input(target, 0), 2);
    let mut executor = Executor::new(&b.0, 100).unwrap();
    let mut runner = Recorder::default();
    executor.activate(root, 0).unwrap();
    executor
        .execute(root, &frame(4.0, false), &mut runner)
        .unwrap();
    assert!(runner.calls.is_empty());
    assert!(executor.is_active(root).unwrap());
    executor.activate(root, 0).unwrap();
    executor
        .execute(root, &frame(4.0, false), &mut runner)
        .unwrap();
    assert!(runner.calls.is_empty());
    executor
        .execute(root, &frame(4.0, false), &mut runner)
        .unwrap();
    assert_eq!(runner.calls, [(target, vec![true])]);
    assert!(!executor.is_active(root).unwrap());
}

#[test]
fn key_event_tracks_transitions_holds_state_on_off_and_uses_held_bit() {
    let mut b = Builder::new();
    let root = b.node(None, None, 2, 0, 0);
    let key = b.node(Some(root), Some(KEY), 2, 2, 0);
    let press = b.node(Some(root), Some(NOP), 1, 0, 0);
    let release = b.node(Some(root), Some(NOP), 1, 0, 0);
    b.link(root, b.input(root, 0), b.input(key, 0), 0);
    b.link(root, b.input(root, 1), b.input(key, 1), 0);
    b.link(root, b.output(key, 0), b.input(press, 0), 0);
    b.link(root, b.output(key, 1), b.input(release, 0), 0);
    let state = b.data(BOOL, 0);
    b.0.graph
        .behaviors
        .get_mut(&key)
        .unwrap()
        .output_parameters
        .push(state);
    let source = b.data([0, 1], 0xc8);
    b.input_parameter(key, source, [0, 1]);
    let mut executor = Executor::new(&b.0, 100).unwrap();
    let mut runner = Recorder::default();
    executor.activate(root, 0).unwrap();
    for held in [false, true, true, false, true] {
        executor
            .execute(root, &frame(4.0, held), &mut runner)
            .unwrap();
    }
    let outputs = runner
        .calls
        .iter()
        .filter_map(|(id, _)| (*id != key).then_some(*id))
        .collect::<Vec<_>>();
    assert_eq!(outputs, [press, release, press]);
    executor.activate(root, 1).unwrap();
    executor
        .execute(root, &frame(4.0, false), &mut runner)
        .unwrap();
    assert!(
        executor
            .parameters()
            .read(state)
            .unwrap()
            .boolean()
            .unwrap()
    );
    assert!(!executor.is_active(root).unwrap());
}

#[test]
fn delayer_accumulates_float_frame_time_including_activation_frame() {
    let mut b = Builder::new();
    let root = b.node(None, None, 1, 0, 0);
    let delay = b.node(Some(root), Some(DELAYER), 1, 1, 0);
    let sink = b.node(Some(root), Some(NOP), 1, 0, 0);
    b.link(root, b.input(root, 0), b.input(delay, 0), 0);
    b.link(root, b.output(delay, 0), b.input(sink, 0), 0);
    let time = [0x54b4422b, 0x730f0f4f];
    let limit = b.data(time, 10.0_f32.to_bits());
    b.input_parameter(delay, limit, time);
    let elapsed = b.data(time, 999.0_f32.to_bits());
    b.0.graph
        .behaviors
        .get_mut(&delay)
        .unwrap()
        .output_parameters
        .push(elapsed);
    let mut executor = Executor::new(&b.0, 100).unwrap();
    let mut runner = Recorder::default();
    executor.activate(root, 0).unwrap();
    for _ in 0..3 {
        executor
            .execute(root, &frame(4.0, false), &mut runner)
            .unwrap();
    }
    assert_eq!(
        runner.calls.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [delay, delay, delay, sink]
    );
    assert_eq!(
        executor.parameters().read(elapsed).unwrap().stored,
        StoredValue::Bytes(12.0_f32.to_le_bytes().to_vec())
    );
    assert!(!executor.is_active(root).unwrap());
}

#[test]
fn unsupported_activated_blocks_and_loops_fail_without_reusing_partial_state() {
    let mut b = Builder::new();
    let root = b.node(None, None, 1, 0, 0);
    let unknown = b.node(Some(root), Some([1, 2]), 1, 0, 0);
    b.link(root, b.input(root, 0), b.input(unknown, 0), 0);
    let mut executor = Executor::new(&b.0, 100).unwrap();
    let mut runner = BasicBlocks;
    executor.activate(root, 0).unwrap();
    let error = executor
        .execute(root, &frame(4.0, false), &mut runner)
        .unwrap_err();
    assert!(
        error
            .0
            .contains("unsupported building block 00000001:00000002")
    );
    assert!(
        executor
            .execute(root, &frame(4.0, false), &mut runner)
            .unwrap_err()
            .0
            .contains("invalidated")
    );
    let mut b = Builder::new();
    let root = b.node(None, None, 1, 0, 0);
    let cycle = b.node(Some(root), Some(NOP), 1, 1, 0);
    b.link(root, b.input(root, 0), b.input(cycle, 0), 0);
    b.link(root, b.output(cycle, 0), b.input(cycle, 0), 0);
    let mut executor = Executor::new(&b.0, 3).unwrap();
    executor.activate(root, 0).unwrap();
    assert!(
        executor
            .execute(root, &frame(4.0, false), &mut BasicBlocks)
            .unwrap_err()
            .0
            .contains("iteration limit")
    );
}

#[test]
fn output_copy_propagates_channels_and_rejects_invalid_graphs_before_mutation() {
    use virtools_runtime::behavior::ParameterStore;
    let mut b = Builder::new();
    let a = b.data(BOOL, 0);
    let dest = b.data(BOOL, 0);
    let Parameter::Data { destinations, .. } = b.0.parameters.entries.get_mut(&a).unwrap() else {
        unreachable!()
    };
    destinations.push(dest);
    let value = Value {
        guid: BOOL,
        stored: StoredValue::Bytes(1_u32.to_le_bytes().to_vec()),
    };
    let mut store = ParameterStore::new(&b.0.parameters);
    store.write(a, value.clone()).unwrap();
    assert!(store.read(dest).unwrap().boolean().unwrap());
    let Parameter::Data { destinations, .. } = b.0.parameters.entries.get_mut(&dest).unwrap()
    else {
        unreachable!()
    };
    destinations.push(a);
    let mut store = ParameterStore::new(&b.0.parameters);
    assert!(
        store
            .write(a, value.clone())
            .unwrap_err()
            .0
            .contains("cyclic")
    );
    assert!(!store.read(a).unwrap().boolean().unwrap());
    assert!(!store.read(dest).unwrap().boolean().unwrap());
    let Parameter::Data {
        destinations,
        value: target,
    } = b.0.parameters.entries.get_mut(&dest).unwrap()
    else {
        unreachable!()
    };
    destinations.clear();
    target.guid = [0, 1];
    let mut store = ParameterStore::new(&b.0.parameters);
    assert!(store.write(a, value).unwrap_err().0.contains("conversion"));
    assert!(!store.read(a).unwrap().boolean().unwrap());
}
