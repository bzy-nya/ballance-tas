//! Prune the straight-through PlayMinion shapes found in the retail resources.
use crate::{Result, resources::ResourcePack};
#[cfg(feature = "virtools")]
use ballance_host::assets::{
    parameter::{Parameter, StoredValue},
    table::Cell,
};
#[cfg(feature = "virtools")]
use std::collections::BTreeSet;
#[cfg(feature = "virtools")]
use virtools_runtime::assets::{effect_contract::PLAY_MINION, scene::SceneResource};

pub fn prepare(resources: &mut ResourcePack) -> Result<usize> {
    #[cfg(feature = "ballance-runtime")]
    use crate::resources::Preparation::RewritePlayMinion;
    #[cfg(feature = "ballance-runtime")]
    if let Some(removed) = resources.use_native_preparation(RewritePlayMinion)? {
        return Ok(removed);
    }
    #[cfg(not(feature = "virtools"))]
    return Err(crate::Error(
        "missing compiled PlayMinion preparation".into(),
    ));
    #[cfg(feature = "virtools")]
    original::prepare(resources)
}

#[cfg(feature = "virtools")]
mod original {
    use super::*;
    struct Rewrite {
        node: u32,
        parent: u32,
        ports: [u32; 2],
        incoming: u32,
        outgoing: Option<(u32, u32)>,
    }

    pub(super) fn prepare(resources: &mut ResourcePack) -> Result<usize> {
        use crate::resources::Preparation::RewritePlayMinion;
        let edits: Vec<_> = resources
            .entries()
            .filter_map(|entry| {
                let rewrites = rewrites(entry.original().ok()?);
                (!rewrites.is_empty()).then(|| (entry.namespace.clone(), rewrites))
            })
            .collect();
        let mut removed = 0;
        for (resource, edits) in edits {
            removed += edits.len();
            resources.prepare_original(&resource, RewritePlayMinion.description(), |scene| {
                for edit in edits {
                    apply(scene, edit);
                }
                Ok(())
            })?;
        }
        Ok(removed)
    }

    fn rewrites(scene: &SceneResource) -> Vec<Rewrite> {
        let graph = &scene.graph;
        let operations: BTreeSet<_> = scene.operations.values().map(|op| op.output).collect();
        graph
            .behaviors
            .iter()
            .filter(|(_, b)| (b.prototype, b.version) == (Some(PLAY_MINION.0), Some(PLAY_MINION.1)))
            .filter_map(|(&node, behavior)| {
                let ([input], [output]) = (
                    behavior.input_ports.as_slice(),
                    behavior.output_ports.as_slice(),
                ) else {
                    return None;
                };
                if !behavior.output_parameters.is_empty()
                    || graph.ports.get(input)?.flags != 1
                    || graph.ports.get(output)?.flags != 2
                    || behavior
                        .target
                        .iter()
                        .chain(&behavior.input_parameters)
                        .any(|&id| !pure_parameter_read(scene, &operations, id))
                {
                    return None;
                }
                let mut parents = graph
                    .behaviors
                    .iter()
                    .filter(|(_, b)| b.children.contains(&node));
                let (&parent, compound) = parents.next()?;
                if parents.next().is_some() {
                    return None;
                }
                let ports = [*input, *output];
                let mut incident = graph.links.iter().filter(|(_, link)| {
                    [link.source_port, link.destination_port]
                        .into_iter()
                        .flatten()
                        .any(|port| ports.contains(&port))
                });
                let mut incoming = None;
                let mut outgoing = None;
                for (&id, link) in &mut incident {
                    if !compound.links.contains(&id)
                        || link.initial_delay != 0
                        || link.current_delay != 0
                    {
                        return None;
                    }
                    match (link.source_port?, link.destination_port?) {
                        (source, destination) if destination == *input && incoming.is_none() => {
                            // A direct edge from an exclusive producer can be dropped
                            // or bypass this block without reordering other activations.
                            if !compound.children.iter().any(|&child| {
                                child != node
                                    && graph.behaviors[&child].output_ports.contains(&source)
                            }) || graph
                                .links
                                .values()
                                .filter(|l| l.source_port == Some(source))
                                .count()
                                != 1
                            {
                                return None;
                            }
                            incoming = Some(id);
                        }
                        (source, destination) if source == *output && outgoing.is_none() => {
                            // Parent outputs are observed after the compound returns.
                            // A downstream sibling could execute at a different priority.
                            if !compound.output_ports.contains(&destination) {
                                return None;
                            }
                            outgoing = Some((id, destination));
                        }
                        _ => return None,
                    }
                }
                let incoming = incoming?;
                let mut removed = BTreeSet::from([node, *input, *output]);
                removed.insert(outgoing.map_or(incoming, |(id, _)| id));
                if has_external_references(scene, &removed) {
                    return None;
                }
                Some(Rewrite {
                    node,
                    parent,
                    ports,
                    incoming,
                    outgoing,
                })
            })
            .collect()
    }

    fn pure_parameter_read(scene: &SceneResource, operations: &BTreeSet<u32>, mut id: u32) -> bool {
        for _ in 0..1024 {
            if operations.contains(&id) {
                return false;
            }
            match scene.parameters.entries.get(&id) {
                Some(Parameter::Input {
                    source: Some(source),
                    ..
                }) => id = *source,
                Some(Parameter::Owner | Parameter::Input { source: None, .. }) => return true,
                Some(Parameter::Data { value, .. }) => {
                    return value.stored != StoredValue::Deferred;
                }
                None => return false,
            }
        }
        false
    }

    fn has_external_references(scene: &SceneResource, removed: &BTreeSet<u32>) -> bool {
        scene
            .owners
            .values()
            .any(|owner| owner.scripts.iter().any(|id| removed.contains(id)))
            || scene
                .groups
                .values()
                .flatten()
                .any(|id| removed.contains(id))
            || scene
                .tables
                .values()
                .flat_map(|t| t.rows.iter().flatten())
                .any(|cell| matches!(cell, Cell::Object(Some(id)) if removed.contains(id)))
            || scene.parameters.entries.values().any(|p| match p {
                Parameter::Data { value, .. } => match &value.stored {
                    StoredValue::Object(Some(id)) => removed.contains(id),
                    StoredValue::Objects(ids) => {
                        ids.iter().flatten().any(|id| removed.contains(id))
                    }
                    _ => false,
                },
                _ => false,
            })
    }

    fn apply(scene: &mut SceneResource, edit: Rewrite) {
        let graph = &mut scene.graph;
        let mut child_order = graph.ordered_children(edit.parent);
        child_order.retain(|&id| id != edit.node);
        graph.prepared_child_order.insert(edit.parent, child_order);
        let removed_link = if let Some((outgoing, destination)) = edit.outgoing {
            graph
                .links
                .get_mut(&edit.incoming)
                .unwrap()
                .destination_port = Some(destination);
            outgoing
        } else {
            edit.incoming
        };
        let compound = graph.behaviors.get_mut(&edit.parent).unwrap();
        compound.children.retain(|&id| id != edit.node);
        compound.links.retain(|&id| id != removed_link);
        graph.links.remove(&removed_link);
        graph.behaviors.remove(&edit.node);
        for port in edit.ports {
            graph.ports.remove(&port);
        }
    }
}
