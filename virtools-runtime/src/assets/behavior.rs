//! Decode CKBehavior nodes, IO ports and links from their saved state chunks.
use super::{
    geometry::reference,
    nmo::{Cursor, Document},
};
use crate::{Error, Result};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Behavior {
    pub flags: u32,
    pub prototype: Option<[u32; 2]>,
    pub version: Option<u32>,
    pub priority: i32,
    pub compatible_class: u32,
    pub children: Vec<u32>,
    pub links: Vec<u32>,
    pub operations: Vec<u32>,
    #[serde(flatten)]
    pub operands: ballance_host::binding::Operands,
}

impl std::ops::Deref for Behavior {
    type Target = ballance_host::binding::Operands;
    fn deref(&self) -> &Self::Target {
        &self.operands
    }
}
impl std::ops::DerefMut for Behavior {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.operands
    }
}

impl Behavior {
    pub fn owned_slots(&self) -> impl Iterator<Item = u32> + '_ {
        self.target
            .iter()
            .chain(&self.input_ports)
            .chain(&self.output_ports)
            .chain(&self.links)
            .chain(&self.children)
            .chain(&self.operations)
            .chain(&self.input_parameters)
            .copied()
    }
    pub fn effect(&self) -> Option<crate::effect::Effect> {
        super::effect_contract::identify(self.prototype?, self.version?)
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Link {
    pub source_port: Option<u32>,
    pub destination_port: Option<u32>,
    pub current_delay: i16,
    pub initial_delay: i16,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Port {
    pub flags: u32,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Graph {
    pub behaviors: BTreeMap<u32, Behavior>,
    pub links: BTreeMap<u32, Link>,
    pub ports: BTreeMap<u32, Port>,
    /// Dispatch order retained by preparations that remove children. Sorting
    /// the shortened saved array could permute surviving equal priorities.
    pub prepared_child_order: BTreeMap<u32, Vec<u32>>,
}

impl Graph {
    /// Return the executor's priority order for a known parent, including
    /// the original tie order retained when a resource preparation prunes it.
    pub fn ordered_children(&self, parent: u32) -> Vec<u32> {
        if let Some(order) = self.prepared_child_order.get(&parent) {
            return order.clone();
        }
        let mut ordered = self.behaviors[&parent].children.clone();
        crate::behavior::sort_objects(&mut ordered, |a, b| {
            self.behaviors[b]
                .priority
                .wrapping_sub(self.behaviors[a].priority)
                .cmp(&0)
        });
        ordered
    }
}

pub fn decode(document: &Document) -> Result<Graph> {
    let mut graph = Graph::default();
    for (index, object) in document.objects.iter().enumerate() {
        if ![6, 8, 9].contains(&object.class_id) {
            continue;
        }
        let index = index as u32;
        let chunk = object
            .chunk
            .as_ref()
            .ok_or_else(|| Error("missing behavior state chunk".into()))?;
        let section = chunk
            .section(if object.class_id == 9 { 8 } else { 0x20 })?
            .ok_or_else(|| Error("unsupported legacy behavior layout".into()))?;
        let mut cursor = Cursor::new(section);
        match object.class_id {
            6 => {
                let delays = cursor.word()?;
                let source_port = reference(cursor.word()?);
                let destination_port = reference(cursor.word()?);
                graph.links.insert(
                    index,
                    Link {
                        source_port,
                        destination_port,
                        current_delay: delays as i16,
                        initial_delay: (delays >> 16) as i16,
                    },
                );
            }
            9 => {
                graph.ports.insert(
                    index,
                    Port {
                        flags: cursor.word()?,
                    },
                );
            }
            8 => {
                if chunk.data_version < 5 {
                    return invalid("behavior data before v5 is unsupported");
                }
                let flags = cursor.word()?;
                let (prototype, version) = if flags & 0x8000 != 0 {
                    (Some([cursor.word()?, cursor.word()?]), Some(cursor.word()?))
                } else {
                    (None, None)
                };
                let priority = if flags & 4 != 0 {
                    cursor.word()? as i32
                } else {
                    0
                };
                let compatible_class = if flags & 16 != 0 { cursor.word()? } else { 19 };
                let target = if flags & 0x40000 != 0 {
                    reference(cursor.word()?)
                } else {
                    None
                };
                let mask = cursor.word()?;
                if mask & !0xa5f00 != 0 {
                    return invalid("unknown behavior array mask");
                }
                if prototype.is_some() && mask & (0x100 | 0x80000 | 0x4000) != 0 {
                    return invalid("building block contains graph arrays");
                }
                graph.behaviors.insert(
                    index,
                    Behavior {
                        flags,
                        prototype,
                        version,
                        priority,
                        compatible_class,
                        children: cursor.list(mask & 0x100 != 0)?,
                        links: cursor.list(mask & 0x80000 != 0)?,
                        operations: cursor.list(mask & 0x4000 != 0)?,
                        operands: ballance_host::binding::Operands {
                            target,
                            input_parameters: cursor.list(mask & 0x200 != 0)?,
                            output_parameters: cursor.list(mask & 0x400 != 0)?,
                            local_parameters: cursor.list(mask & 0x20000 != 0)?,
                            input_ports: cursor.list(mask & 0x800 != 0)?,
                            output_ports: cursor.list(mask & 0x1000 != 0)?,
                        },
                    },
                );
            }
            _ => unreachable!(),
        }
        cursor.finish()?;
    }
    validate(&graph, |index| {
        document.objects.get(index).map(|o| o.class_id)
    })?;
    Ok(graph)
}

fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("invalid NMO graph: {why}")))
}

pub fn validate(graph: &Graph, class: impl Fn(usize) -> Option<u32>) -> Result<()> {
    let check = |index: u32, expected: &[u32]| -> Result<()> {
        if !class(index as usize).is_some_and(|class| expected.contains(&class)) {
            return invalid_graph(&format!(
                "reference {index} has the wrong class or is outside the file"
            ));
        }
        Ok(())
    };
    for (&index, behavior) in &graph.behaviors {
        check(index, &[8])?;
        for &r in &behavior.children {
            check(r, &[8])?;
            if !graph.behaviors.contains_key(&r) {
                return invalid_graph("missing child behavior definition");
            }
        }
        for &r in &behavior.links {
            check(r, &[6])?;
            if !graph.links.contains_key(&r) {
                return invalid_graph("missing link definition");
            }
        }
        for &r in &behavior.operations {
            check(r, &[4])?;
        }
        for &r in behavior.input_ports.iter().chain(&behavior.output_ports) {
            check(r, &[9])?;
            if !graph.ports.contains_key(&r) {
                return invalid_graph("missing port definition");
            }
        }
        for &r in &behavior.input_parameters {
            check(r, &[2])?;
        }
        for &r in &behavior.output_parameters {
            check(r, &[3])?;
        }
        for &r in &behavior.local_parameters {
            check(r, &[45])?;
        }
        if let Some(r) = behavior.target {
            check(r, &[2])?;
        }
    }
    for (&index, port) in &graph.ports {
        check(index, &[9])?;
        if port.flags & 3 == 3 {
            return invalid_graph("port has conflicting input/output flags");
        }
    }
    for (&index, link) in &graph.links {
        check(index, &[6])?;
        if let Some(r) = link.source_port {
            check(r, &[9])?;
            if !graph.ports.contains_key(&r) {
                return invalid_graph("missing link source port");
            }
        }
        if let Some(r) = link.destination_port {
            check(r, &[9])?;
            if !graph.ports.contains_key(&r) {
                return invalid_graph("missing link destination port");
            }
        }
    }
    for (parent, order) in &graph.prepared_child_order {
        let children = &graph
            .behaviors
            .get(parent)
            .ok_or_else(|| Error("prepared child order has no parent".into()))?
            .children;
        if order.len() != children.len()
            || order.iter().collect::<std::collections::BTreeSet<_>>() != children.iter().collect()
        {
            return invalid_graph("prepared order disagrees with graph children");
        }
    }
    Ok(())
}

fn invalid_graph<T>(why: &str) -> Result<T> {
    Err(Error(format!("invalid NMO graph: {why}")))
}
