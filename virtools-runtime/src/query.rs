//! Resolve authored graph handles by hierarchy, prototype and control flow.
use crate::{
    Error, Result,
    assets::{
        behavior::Behavior,
        parameter::{Guid, Parameter},
        scene::SceneResource,
    },
};
use std::{collections::BTreeSet, ops::Deref};
pub struct Query<'a> {
    scene: &'a SceneResource,
    objects: ballance_host::assets::query::Query<'a>,
}
impl<'a> Deref for Query<'a> {
    type Target = ballance_host::assets::query::Query<'a>;
    fn deref(&self) -> &Self::Target {
        &self.objects
    }
}
impl<'a> Query<'a> {
    pub fn new(resource: &'a SceneResource) -> Self {
        Self {
            scene: resource,
            objects: ballance_host::assets::query::Query::new(resource),
        }
    }
    pub fn behavior(&self, id: u32) -> Result<&'a Behavior> {
        self.scene
            .graph
            .behaviors
            .get(&id)
            .ok_or_else(|| Error("query target is not a behavior".into()))
    }
    pub fn descendants(&self, root: u32) -> Result<Vec<u32>> {
        let mut result = vec![];
        let mut pending = vec![root];
        let mut seen = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                return Err(Error(
                    "query encountered repeated/cyclic graph child".into(),
                ));
            }
            result.push(id);
            pending.extend(self.behavior(id)?.children.iter().rev().copied());
        }
        Ok(result)
    }
    pub fn graph(&self, root: u32, name: &[u8]) -> Result<u32> {
        self.unique(
            self.descendants(root)?.into_iter().filter(|&id| {
                self.behavior(id).unwrap().prototype.is_none()
                    && self.name(id).is_ok_and(|n| n == name)
            }),
            &format!("subgraph {}", String::from_utf8_lossy(name)),
        )
    }
    pub fn nodes(&self, root: u32, guid: Guid) -> Result<Vec<u32>> {
        Ok(self
            .descendants(root)?
            .into_iter()
            .filter(|&id| self.behavior(id).unwrap().prototype == Some(guid))
            .collect())
    }
    pub fn leaving(&self, graph: u32, port: u32) -> Result<u32> {
        self.unique(
            self.behavior(graph)?
                .links
                .iter()
                .copied()
                .filter(|id| self.scene.graph.links[id].source_port == Some(port)),
            "outgoing control link",
        )
    }
    pub fn next(&self, graph: u32, port: u32) -> Result<u32> {
        let link = self.leaving(graph, port)?;
        let destination = self.scene.graph.links[&link]
            .destination_port
            .ok_or_else(|| Error("control link has no destination".into()))?;
        self.unique(
            self.behavior(graph)?.children.iter().copied().filter(|id| {
                self.scene.graph.behaviors[id]
                    .input_ports
                    .contains(&destination)
            }),
            "next child behavior",
        )
    }
    pub fn link_to(&self, graph: u32, port: u32, node: u32) -> Result<u32> {
        let inputs = &self.behavior(node)?.input_ports;
        self.unique(
            self.behavior(graph)?.links.iter().copied().filter(|id| {
                let link = &self.scene.graph.links[id];
                link.source_port == Some(port)
                    && link.destination_port.is_some_and(|p| inputs.contains(&p))
            }),
            "link to selected behavior",
        )
    }
    pub fn next_named(&self, graph: u32, port: u32, name: &[u8]) -> Result<u32> {
        self.unique(
            self.behavior(graph)?.children.iter().copied().filter(|id| {
                self.name(*id).is_ok_and(|n| n == name) && self.link_to(graph, port, *id).is_ok()
            }),
            "named successor behavior",
        )
    }
    pub fn complete_path(
        &self,
        graph: u32,
        mut node: u32,
        mut slot: usize,
    ) -> Result<crate::behavior::FlowPoint> {
        let mut visited = BTreeSet::new();
        loop {
            let port = *self
                .behavior(node)?
                .output_ports
                .get(slot)
                .ok_or_else(|| Error("path output outside behavior".into()))?;
            if !visited.insert(port) {
                return Err(Error("cyclic control path".into()));
            }
            let links: Vec<_> = self
                .behavior(graph)?
                .links
                .iter()
                .copied()
                .filter(|id| self.scene.graph.links[id].source_port == Some(port))
                .collect();
            if links.is_empty() {
                return Ok(crate::behavior::FlowPoint::Output { node, slot });
            }
            let link = self.unique(links, "non-branching path link")?;
            let destination = self.scene.graph.links[&link]
                .destination_port
                .ok_or_else(|| Error("path link has no destination".into()))?;
            if self.behavior(graph)?.output_ports.contains(&destination) {
                return Ok(crate::behavior::FlowPoint::Link(link));
            }
            node = self.next(graph, port)?;
            if self.behavior(node)?.output_ports.len() != 1 {
                return Err(Error("control path reaches a branch".into()));
            }
            slot = 0;
        }
    }
    pub fn data(&self, root: u32, name: &[u8], guid: Guid) -> Result<u32> {
        let mut ids = BTreeSet::new();
        for node in self.descendants(root)? {
            let b = self.behavior(node)?;
            for id in b
                .target
                .iter()
                .chain(&b.input_parameters)
                .chain(&b.output_parameters)
                .chain(&b.local_parameters)
            {
                if let Ok(source) = self.source(*id)
                    && self.name(source)? == name
                    && let Some(Parameter::Data { value, .. }) =
                        self.scene.parameters.entries.get(&source)
                    && value.guid == guid
                {
                    ids.insert(source);
                }
            }
        }
        self.unique(
            ids,
            &format!(
                "parameter {} of type {guid:08x?}",
                String::from_utf8_lossy(name)
            ),
        )
    }
    pub fn downstream(&self, root: u32, source_port: u32, guid: Guid) -> Result<Vec<u32>> {
        let graph = self.behavior(root)?;
        let mut pending = vec![source_port];
        let mut seen = BTreeSet::new();
        let mut found = BTreeSet::new();
        while let Some(port) = pending.pop() {
            if !seen.insert(port) {
                continue;
            }
            for id in &graph.links {
                let link = &self.scene.graph.links[id];
                if link.source_port != Some(port) {
                    continue;
                }
                let Some(dest) = link.destination_port else {
                    continue;
                };
                for &child in &graph.children {
                    let b = self.behavior(child)?;
                    if b.input_ports.contains(&dest) {
                        if b.prototype == Some(guid) {
                            found.insert(child);
                        } else {
                            pending.extend(b.output_ports.iter().copied());
                        }
                    }
                }
            }
        }
        Ok(found.into_iter().collect())
    }
    pub fn signature(
        &self,
        node: u32,
        guid: Option<Guid>,
        inputs: usize,
        outputs: usize,
    ) -> Result<()> {
        let b = self.behavior(node)?;
        if b.prototype != guid || b.input_ports.len() != inputs || b.output_ports.len() != outputs {
            return Err(Error(format!(
                "graph signature mismatch for {}",
                String::from_utf8_lossy(self.name(node)?)
            )));
        }
        Ok(())
    }
}
