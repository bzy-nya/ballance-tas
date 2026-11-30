//! Export the stock checkpoint and starting platform definitions.
use super::{Graph, SceneResource, emitters, object_refs, platform_sensors};
use ballance_runtime::{
    mechanism::platform::{Platform, PlatformKind},
    scene::{Gameplay, Mechanism},
};
use std::collections::BTreeMap;
use virtools_runtime::{Error, Result};

pub fn platform(s: &SceneResource, checkpoint: bool) -> Result<Gameplay> {
    let name: &[u8] = if checkpoint {
        b"PC_TwoFlames_MF Script"
    } else {
        b"PS_FourFlames_MF Script"
    };
    let controller = s.find(name, 8)?;
    let graph = &s.graph;
    let root = &graph.behaviors[&controller];
    let known = if checkpoint {
        platform_sensors::checkpoint(s, graph, controller).map(PlatformKind::Checkpoint)
    } else {
        platform_sensors::start_flames(s, graph, controller).map(PlatformKind::Start)
    };
    let Some(kind) = known else {
        return Err(Error("unrecognized platform controller".into()));
    };
    let mut covered = Default::default();
    let references = object_refs::extract(s, &mut covered);
    let emitters = emitters::extract(s, &mut covered);
    if covered.len() + root.children.len() + 1 != graph.behaviors.len()
        || !s.operations.is_empty()
        || root
            .input_ports
            .first()
            .is_none_or(|id| graph.ports[id].flags & 0x100 == 0)
    {
        return Err(Error("unrecognized platform actors".into()));
    }
    Ok(Gameplay {
        mechanism: Some(Mechanism::Platform(Platform { controller, kind }.into())),
        members: super::template_members(s),
        emitters,
        references,
        ..Default::default()
    })
}

pub(super) fn linear_children(graph: &Graph, root: u32) -> Option<Vec<u32>> {
    let scope = &graph.behaviors[&root];
    if scope.input_ports.len() != 1
        || !scope.output_ports.is_empty()
        || scope.links.len() != scope.children.len()
    {
        return None;
    }
    let mut routes = BTreeMap::new();
    for id in &scope.links {
        let edge = &graph.links[id];
        if edge.initial_delay != 0
            || edge.current_delay != 0
            || routes
                .insert(edge.source_port?, edge.destination_port?)
                .is_some()
        {
            return None;
        }
    }
    let mut ordered = Vec::new();
    let mut next = scope.input_ports[0];
    while let Some(dest) = routes.remove(&next) {
        let id = *scope
            .children
            .iter()
            .find(|id| graph.behaviors[id].input_ports.first() == Some(&dest))?;
        if ordered.contains(&id) {
            return None;
        }
        ordered.push(id);
        next = *graph.behaviors[&id].output_ports.first()?;
    }
    (ordered.len() == scope.children.len() && routes.is_empty()).then_some(ordered)
}
