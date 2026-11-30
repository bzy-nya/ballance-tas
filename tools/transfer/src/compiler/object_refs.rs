//! Bind resource initializers that consist of named lookups and the current ball.
use super::{Graph, SceneResource, platform::linear_children};
use ballance_host::binding::Effect;
use ballance_host::{
    assets::parameter::STRING,
    scene::{operation::Operator, value::class_for_type},
};
use ballance_runtime::scene::object_refs::{BallReference, NamedObject, ObjectReferences, Startup};
use std::collections::{BTreeMap, BTreeSet};
use virtools_runtime::{assets::operation::operator, query::Query};

pub(super) fn named(s: &SceneResource, name: u32, output: u32) -> Option<NamedObject> {
    Some(NamedObject {
        name: s.parameters.value(name).ok()?.string().ok()?.to_vec(),
        class: class_for_type(s.parameters.value(output).ok()?.guid)?,
        output,
    })
}

pub(super) fn extract(
    source: &SceneResource,
    covered: &mut BTreeSet<u32>,
) -> BTreeMap<u32, ObjectReferences> {
    let graph = &source.graph;
    let actions = super::source_effects(source);
    let q = Query::new(source);
    let mut references = BTreeMap::new();
    for root in source
        .owners
        .values()
        .flat_map(|o| o.scripts.iter().copied())
    {
        if !source.objects[root as usize].name.ends_with(b"_Init") {
            continue;
        }
        if source.objects[root as usize].name == b"Gameplay_Init" {
            if let Some((binding, members)) = gameplay(source, root, &q) {
                covered.extend(members);
                references.insert(root, binding);
            }
            continue;
        }
        let Some(nodes) = linear_children(graph, root) else {
            continue;
        };
        let Some(binding) = bindings(source, graph, &q, &actions, &nodes, root) else {
            continue;
        };
        covered.extend(nodes.into_iter().chain([root]));
        references.insert(root, binding);
    }
    references
}

fn bindings(
    source: &SceneResource,
    graph: &Graph,
    q: &Query<'_>,
    actions: &BTreeMap<u32, Effect>,
    nodes: &[u32],
    root: u32,
) -> Option<ObjectReferences> {
    if nodes.is_empty() {
        return None;
    }
    let read = |id| source.parameters.value(q.source(id).ok()?).ok();
    let start = graph.behaviors[&root].input_ports[0];
    let mut def = ObjectReferences {
        startup: None,
        objects: Vec::new(),
        ball: None,
        initially_requested: graph.ports[&start].flags & 0x100 != 0,
    };
    for &id in nodes {
        let node = &graph.behaviors[&id];
        if source.objects[root as usize].name == b"Sound_Init"
            && nodes.last() == Some(&id)
            && actions.get(&id) == Some(&Effect::ActivateScript)
        {
            if !read(*node.input_parameters.first()?)?.boolean().ok()?
                || !read(*node.local_parameters.first()?)?.boolean().ok()?
            {
                return None;
            }
            def.startup = Some(Startup::Sound {
                manager: read(*node.input_parameters.get(1)?)?.object_id().ok()??,
            });
            continue;
        }
        let [output] = node.output_parameters.as_slice() else {
            return None;
        };
        let class = class_for_type(source.parameters.value(*output).ok()?.guid)?;
        match actions.get(&id)? {
            Effect::Op => {
                let [name, _] = node.input_parameters.as_slice() else {
                    return None;
                };
                let [_, hi, lo, ..] = node.local_parameters.as_slice() else {
                    return None;
                };
                let op = operator([
                    source.parameters.value(*hi).ok()?.as_word().ok()?,
                    source.parameters.value(*lo).ok()?.as_word().ok()?,
                ]);
                if !matches!(op, Operator::FindObject | Operator::Convert)
                    || read(*name)?.guid != STRING
                {
                    return None;
                }
                let objects = match &mut def.ball {
                    Some(ball) => &mut ball.objects,
                    None => &mut def.objects,
                };
                objects.push(named(source, *name, *output)?);
            }
            Effect::GetCell => {
                let [row, column] = node.input_parameters.as_slice() else {
                    return None;
                };
                if def.ball.is_some()
                    || read(*row)?.as_int().ok()? != 0
                    || read(*column)?.as_int().ok()? != 2
                {
                    return None;
                }
                def.ball = Some(BallReference {
                    class,
                    level_table: node.target?,
                    output: *output,
                    objects: Vec::new(),
                });
            }
            _ => return None,
        }
    }
    Some(def)
}

/// The gameplay initializer binds the cameras and gameplay tables, reads the two debug
/// settings, then resolves the HUD and sound objects used during play.
fn gameplay(
    s: &SceneResource,
    root: u32,
    q: &Query<'_>,
) -> Option<(ObjectReferences, BTreeSet<u32>)> {
    let node = |id| s.graph.behaviors.get(&id);
    let object = |id| {
        let b = node(id)?;
        named(
            s,
            *b.input_parameters.first()?,
            *b.output_parameters.first()?,
        )
    };
    let settings_from = |id, col| {
        let b = node(id)?;
        let number = |i: usize| {
            s.parameters
                .value(*b.input_parameters.get(i)?)
                .ok()?
                .as_int()
                .ok()
        };
        if number(0)? != 0 || number(1)? != col {
            return None;
        }
        Some((q.source(b.target?).ok()?, *b.output_parameters.first()?))
    };
    let (settings, god_mode) = settings_from(3169, 6)?;
    let (second, debug_mode) = settings_from(3458, 7)?;
    if second != settings {
        return None;
    }
    let sources = [
        3159, 3148, 3179, 3228, 3239, 3217, 3250, 3206, 3292, 3500, 3281, 3260, 3270, 3137, 3372,
        3302, 3322, 3352, 3332, 3312, 3342,
    ];
    let hud = [
        3190, 3383, 3394, 3415, 3426, 3437, 3447, 3404, 3480, 3469, 3490, 3510, 3521,
    ];
    let ids: BTreeSet<_> = sources
        .into_iter()
        .chain(hud)
        .chain([root, 3362, 3169, 3458, 3195])
        .collect();
    let mut reachable = BTreeSet::new();
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        if !reachable.insert(id) {
            return None;
        }
        pending.extend(&node(id)?.children);
    }
    if ids != reachable {
        return None;
    }
    Some((
        ObjectReferences {
            objects: sources.into_iter().map(object).collect::<Option<_>>()?,
            ball: None,
            initially_requested: s.graph.ports.get(node(root)?.input_ports.first()?)?.flags & 0x100
                != 0,
            startup: Some(Startup::Gameplay {
                settings,
                god_mode,
                debug_mode,
                interface: hud.into_iter().map(object).collect::<Option<_>>()?,
            }),
        },
        ids,
    ))
}
