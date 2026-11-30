use std::sync::Arc;
use virtools_runtime::{
    FrameInput,
    assets::{
        behavior::{Behavior, Link, Port},
        parameter::{Guid, Parameter, Value},
        scene::{BehaviorOwner, SceneResource},
    },
};
pub struct Input(pub f32);
impl FrameInput for Input {
    fn delta_millis(&self) -> f32 {
        self.0
    }
    fn key_held(&self, _: u8) -> bool {
        false
    }
}

pub struct Build(pub SceneResource);
impl Build {
    pub fn new() -> Self {
        let mut r = SceneResource::default();
        r.messages = vec![b"GO".to_vec()];
        Self(r)
    }
    pub fn object(&mut self, class_id: u32) -> u32 {
        let id = self.0.objects.len() as u32;
        self.0
            .objects
            .push(ballance_host::assets::scene::ObjectSlot {
                class: class_id,
                name: format!("object-{id}").into_bytes(),
            });
        id
    }
    pub fn node(
        &mut self,
        parent: Option<u32>,
        guid: Option<Guid>,
        nin: usize,
        nout: usize,
    ) -> u32 {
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
                children: vec![],
                links: vec![],
                operations: vec![],
                operands: ballance_host::binding::Operands {
                    target: None,
                    input_parameters: vec![],
                    output_parameters: vec![],
                    local_parameters: vec![],
                    input_ports: inputs,
                    output_ports: outputs,
                },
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
    pub fn attach(&mut self, root: u32) -> u32 {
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
    pub fn port(&self, node: u32, input: bool, slot: usize) -> u32 {
        let b = &self.0.graph.behaviors[&node];
        if input {
            b.input_ports[slot]
        } else {
            b.output_ports[slot]
        }
    }
    pub fn link(&mut self, root: u32, source: u32, dest: u32) {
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
    pub fn value(&mut self, value: Value) -> u32 {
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
    pub fn input(&mut self, node: u32, value: Value) -> u32 {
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
    pub fn output(&mut self, node: u32, value: Value) -> u32 {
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
    pub fn local(&mut self, node: u32, value: Value) -> u32 {
        let id = self.value(value);
        self.0.objects[id as usize].class = 45;
        self.0
            .graph
            .behaviors
            .get_mut(&node)
            .unwrap()
            .local_parameters
            .push(id);
        id
    }
    pub fn finish(mut self) -> Arc<SceneResource> {
        self.0.bind().unwrap();
        Arc::new(self.0)
    }
}
