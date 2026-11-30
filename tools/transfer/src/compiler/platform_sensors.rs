//! Extract checkpoint flames, proximity sensors and their authored settings.
use super::{Graph, SceneResource};
use ballance_host::binding::Effect;
use ballance_runtime::mechanism::{Checkpoint, StartFlames, proximity::DistanceRule};
use std::collections::BTreeSet;

pub(super) fn checkpoint(scene: &SceneResource, graph: &Graph, root: u32) -> Option<Checkpoint> {
    use Effect::*;
    let scope = &graph.behaviors[&root];
    let nodes = &scope.children;
    let expected = [
        ActivateScript,
        ScaleableProximity,
        ActivateScript,
        DeactivateScript,
        ScaleableProximity,
        DeactivateScript,
        ScaleableProximity,
        ActivateScript,
        DeactivateScript,
        DeactivateScript,
        SendMessage,
        GetCell,
        BinarySwitch,
        DeactivateScript,
        SendMessage,
    ];
    if !match_routine(graph, root, &expected, 1) {
        return None;
    }
    // Roles in this asset are selected by wiring. Values such as the radii,
    // sampling intervals, scene references and flame templates are read below.
    let wiring = [
        (4, 0, 2, 0),
        (4, 1, 5, 0),
        (2, 0, 1, 0),
        (5, 0, 1, 1),
        (0, 0, 7, 0),
        (6, 0, 0, 0),
        (6, 1, 8, 0),
        (8, 0, 9, 0),
        (3, 0, 10, 0),
        (11, 0, 12, 0),
        (15, 0, 11, 0),
        (12, 0, 4, 0),
        (12, 1, 4, 1),
        (12, 1, 1, 1),
        (12, 1, 6, 1),
        (12, 1, 8, 0),
        (12, 1, 13, 0),
        (1, 0, 3, 0),
        (1, 0, 1, 1),
        (1, 0, 4, 1),
        (10, 0, 14, 0),
        (14, 0, 6, 0),
        (14, 0, 0, 0),
    ];
    verify_wiring(graph, root, &wiring)?;
    let node = |i: usize| &graph.behaviors[&nodes[i]];
    let query = virtools_runtime::query::Query::new(scene);
    let source = |i: usize, n: usize| query.source(*node(i).input_parameters.get(n)?).ok();
    let value = |i: usize, n: usize| scene.parameters.value(source(i, n)?).ok();
    let object = |i, n| value(i, n)?.object_id().ok().flatten();
    let local = |i: usize, n: usize| {
        scene
            .parameters
            .value(*node(i).local_parameters.get(n)?)
            .ok()
    };
    let ball_position = source(1, 1)?;
    let center_flame = object(2, 1)?;
    let side_flames = [object(0, 1)?, object(7, 1)?];
    for i in [0, 2, 7] {
        if !value(i, 0)?.boolean().ok()? || !local(i, 0)?.boolean().ok()? {
            return None;
        }
    }
    if source(4, 1)? != ball_position
        || source(6, 1)? != ball_position
        || ![4, 6].into_iter().all(|i| {
            matches!(
                source(i, 2).and_then(|id| scene.parameters.entries.get(&id)),
                Some(virtools_runtime::assets::parameter::Parameter::Owner)
            )
        })
        || [3, 5, 13]
            .into_iter()
            .any(|i| object(i, 0) != Some(center_flame))
        || [object(8, 0)?, object(9, 0)?] != side_flames
        || value(11, 0)?.as_int().ok()? != 0
        || value(11, 1)?.as_int().ok()? != 4
        || source(12, 0)? != *node(11).output_parameters.first()?
    {
        return None;
    }
    for i in [10, 14] {
        if node(i).input_parameters.len() != 2 {
            return None;
        }
        let virtools_runtime::assets::parameter::StoredValue::Manager { index, .. } =
            value(i, 0)?.stored
        else {
            return None;
        };
        if scene.messages.get(index as usize)?.as_slice() != b"Checkpoint reached" {
            return None;
        }
    }
    Some(Checkpoint {
        platform: *scene
            .owners
            .iter()
            .find(|(_, owner)| owner.scripts.contains(&root))?
            .0,
        ball_position,
        level_table: query.source(node(11).target?).ok()?,
        gameplay_recipient: source(10, 1)?,
        sound_recipient: source(14, 1)?,
        center: object(1, 2)?,
        center_flame,
        side_flames,
        approach: distance_rule(scene, node(4), 12)?,
        touch: distance_rule(scene, node(1), 4)?,
        after_touch: distance_rule(scene, node(6), 12)?,
    })
}

pub(super) fn distance_rule(
    scene: &SceneResource,
    node: &virtools_runtime::assets::behavior::Behavior,
    outputs: u32,
) -> Option<DistanceRule> {
    distance_rule_with_previous(scene, node, outputs, 2)
}

pub(super) fn distance_rule_with_previous(
    scene: &SceneResource,
    node: &virtools_runtime::assets::behavior::Behavior,
    outputs: u32,
    previous: i32,
) -> Option<DistanceRule> {
    let value = |n: usize| scene.parameters.value(*node.input_parameters.get(n)?).ok();
    let local = |n: usize| scene.parameters.value(*node.local_parameters.get(n)?).ok();
    if value(3)?.boolean().ok()?
        || local(0)?.as_int().ok()? != previous
        || local(1)?.as_int().ok()? != 1
        || local(2)?.as_word().ok()? != outputs
    {
        return None;
    }
    Some(DistanceRule {
        threshold: value(0)?.float().ok()?,
        axes: local(3)?.as_word().ok()?,
        squared: local(4)?.boolean().ok()?,
        min_distance: value(4)?.float().ok()?,
        max_distance: value(5)?.float().ok()?,
        min_delay: value(6)?.as_int().ok()?,
        max_delay: value(7)?.as_int().ok()?,
    })
}

pub(super) fn start_flames(scene: &SceneResource, graph: &Graph, root: u32) -> Option<StartFlames> {
    use Effect::*;
    let scope = &graph.behaviors[&root];
    let nodes = &scope.children;
    let expected = [
        DeactivateScript,
        ActivateScript,
        ActivateScript,
        Op,
        ActivateScript,
        ActivateScript,
        DeactivateScript,
        ScaleableProximity,
        DeactivateScript,
        DeactivateScript,
        GetCell,
        BinarySwitch,
    ];
    if !match_routine(graph, root, &expected, 1) {
        return None;
    }
    verify_wiring(
        graph,
        root,
        &[
            (3, 0, 7, 0),
            (7, 0, 1, 0),
            (1, 0, 5, 0),
            (5, 0, 4, 0),
            (4, 0, 2, 0),
            (7, 1, 6, 0),
            (6, 0, 0, 0),
            (0, 0, 8, 0),
            (8, 0, 9, 0),
            (10, 0, 11, 0),
            (12, 0, 10, 0),
            (11, 0, 3, 0),
            (11, 1, 7, 1),
        ],
    )?;
    let q = virtools_runtime::query::Query::new(scene);
    let node = |i: usize| &graph.behaviors[&nodes[i]];
    let input = |i: usize, n: usize| q.source(*node(i).input_parameters.get(n)?).ok();
    let value = |i, n| scene.parameters.value(input(i, n)?).ok();
    let target = |i, n| value(i, n)?.object_id().ok().flatten();
    let enable = [1, 5, 4, 2];
    let disable = [6, 0, 8, 9];
    let mut flames = [0; 4];
    for ((id, on), off) in flames.iter_mut().zip(enable).zip(disable) {
        *id = target(on, 1)?;
        if target(off, 0)? != *id
            || !value(on, 0)?.boolean().ok()?
            || !scene
                .parameters
                .value(*node(on).local_parameters.first()?)
                .ok()?
                .boolean()
                .ok()?
        {
            return None;
        }
    }
    let texture = *node(3).output_parameters.first()?;
    let words = &node(3).local_parameters;
    if virtools_runtime::assets::operation::operator([
        scene
            .parameters
            .value(*words.get(1)?)
            .ok()?
            .as_word()
            .ok()?,
        scene
            .parameters
            .value(*words.get(2)?)
            .ok()?
            .as_word()
            .ok()?,
    ]) != ballance_host::scene::operation::Operator::Convert
        || ballance_host::scene::value::class_for_type(scene.parameters.value(texture).ok()?.guid)
            != Some(31)
        || value(10, 0)?.as_int().ok()? != 0
        || value(10, 1)?.as_int().ok()? != 4
        || input(11, 0)? != *node(10).output_parameters.first()?
    {
        return None;
    }
    Some(StartFlames {
        level_table: q.source(node(10).target?).ok()?,
        ball_position: input(7, 1)?,
        platform: target(7, 2)?,
        texture_name: value(3, 0)?.string().ok()?.to_vec(),
        texture,
        flames,
        approach: distance_rule(scene, node(7), 12)?,
    })
}

fn match_routine(graph: &Graph, root: u32, effects: &[Effect], inputs: usize) -> bool {
    let scope = &graph.behaviors[&root];
    if scope.children.len() != effects.len()
        || graph.ordered_children(root) != scope.children
        || scope.input_ports.len() != inputs
        || !scope.output_ports.is_empty()
    {
        return false;
    }
    scope.children.iter().zip(effects).all(|(id, kind)| {
        graph.behaviors[id].effect() == Some(*kind) && graph.behaviors[id].priority == 0
    })
}

/// The boundary is numbered immediately after the direct children. All the
/// equations here are zero-delay routes; a delayed route changes gameplay.
fn verify_wiring(graph: &Graph, root: u32, wiring: &[(usize, usize, usize, usize)]) -> Option<()> {
    let scope = &graph.behaviors[&root];
    let nodes = &scope.children;
    let node = |i: usize| &graph.behaviors[&nodes[i]];
    let mut edges = BTreeSet::new();
    for id in &scope.links {
        let edge = graph.links.get(id)?;
        if edge.initial_delay != 0 {
            return None;
        }
        edges.insert((edge.source_port?, edge.destination_port?));
    }
    if edges.len() != wiring.len() || edges.len() != scope.links.len() {
        return None;
    }
    for &(a, out, b, input) in wiring {
        let source = if a == nodes.len() {
            *scope.input_ports.get(out)?
        } else {
            *node(a).output_ports.get(out)?
        };
        if !edges.contains(&(source, *node(b).input_ports.get(input)?)) {
            return None;
        }
    }
    Some(())
}
