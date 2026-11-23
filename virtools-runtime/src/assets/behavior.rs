//! Decode authored graph structure, retaining file-local indices and link order.
//! This is a resource decoder, not an implementation of every building block.

use std::collections::BTreeMap;

use super::geometry::reference;
use super::nmo::{Cursor, Document};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Behavior {
    pub flags: u32,
    pub prototype: Option<[u32; 2]>,
    pub version: Option<u32>,
    pub priority: i32,
    pub compatible_class: u32,
    pub target: Option<u32>,
    pub children: Vec<u32>,
    pub links: Vec<u32>,
    pub operations: Vec<u32>,
    pub input_parameters: Vec<u32>,
    pub output_parameters: Vec<u32>,
    pub local_parameters: Vec<u32>,
    pub input_ports: Vec<u32>,
    pub output_ports: Vec<u32>,
}

impl Behavior {
    pub(crate) fn owned_dependencies<'a>(
        &'a self,
        map: impl Fn(u32) -> u32 + Copy + 'a,
        inputs: &'a [Option<u32>],
        locals: &'a [Option<u32>],
    ) -> impl Iterator<Item = u32> + 'a {
        // CKBehavior::PrepareDependencies walks the target and the arrays
        // in this order during copy and deletion.
        self.target
            .iter()
            .chain(&self.input_ports)
            .chain(&self.output_ports)
            .chain(&self.links)
            .chain(&self.children)
            .chain(&self.operations)
            .chain(&self.input_parameters)
            .copied()
            .map(map)
            .chain(inputs.iter().flatten().copied())
            .chain(self.output_parameters.iter().copied().map(map))
            .chain(self.local_parameters.iter().copied().map(map))
            .chain(locals.iter().flatten().copied())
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
    pub fn decode(document: &Document) -> Result<Self> {
        let mut graph = Self::default();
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
                            target,
                            children: cursor.list(mask & 0x100 != 0)?,
                            links: cursor.list(mask & 0x80000 != 0)?,
                            operations: cursor.list(mask & 0x4000 != 0)?,
                            input_parameters: cursor.list(mask & 0x200 != 0)?,
                            output_parameters: cursor.list(mask & 0x400 != 0)?,
                            local_parameters: cursor.list(mask & 0x20000 != 0)?,
                            input_ports: cursor.list(mask & 0x800 != 0)?,
                            output_ports: cursor.list(mask & 0x1000 != 0)?,
                        },
                    );
                }
                _ => unreachable!(),
            }
            cursor.finish()?;
        }
        graph.validate(document)?;
        Ok(graph)
    }

    pub(crate) fn validate(&self, document: &Document) -> Result<()> {
        let check = |index: u32, expected: &[u32]| -> Result<()> {
            if !document
                .objects
                .get(index as usize)
                .is_some_and(|o| expected.contains(&o.class_id))
            {
                return invalid(&format!(
                    "reference {index} has the wrong class or is outside the file"
                ));
            }
            Ok(())
        };
        for (&index, behavior) in &self.behaviors {
            check(index, &[8])?;
            for &r in &behavior.children {
                check(r, &[8])?;
                if !self.behaviors.contains_key(&r) {
                    return invalid("missing child behavior definition");
                }
            }
            for &r in &behavior.links {
                check(r, &[6])?;
                if !self.links.contains_key(&r) {
                    return invalid("missing link definition");
                }
            }
            for &r in &behavior.operations {
                check(r, &[4])?;
            }
            for &r in behavior.input_ports.iter().chain(&behavior.output_ports) {
                check(r, &[9])?;
                if !self.ports.contains_key(&r) {
                    return invalid("missing port definition");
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
        for (&index, port) in &self.ports {
            check(index, &[9])?;
            if port.flags & 3 == 3 {
                return invalid("port has conflicting input/output flags");
            }
        }
        for (&index, link) in &self.links {
            check(index, &[6])?;
            if let Some(r) = link.source_port {
                check(r, &[9])?;
                if !self.ports.contains_key(&r) {
                    return invalid("missing link source port");
                }
            }
            if let Some(r) = link.destination_port {
                check(r, &[9])?;
                if !self.ports.contains_key(&r) {
                    return invalid("missing link destination port");
                }
            }
        }
        for (parent, order) in &self.prepared_child_order {
            let children = &self
                .behaviors
                .get(parent)
                .ok_or_else(|| Error("prepared child order has no parent".into()))?
                .children;
            if order.len() != children.len()
                || order.iter().collect::<std::collections::BTreeSet<_>>()
                    != children.iter().collect()
            {
                return invalid("prepared order disagrees with graph children");
            }
        }
        Ok(())
    }
}

fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("invalid NMO graph: {why}")))
}
