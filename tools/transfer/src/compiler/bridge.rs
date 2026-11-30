//! Extract the two proximity zones, deck pieces and hinges of the breakaway bridge.
use super::{
    SceneResource,
    moving_fixture::{joint, walls},
    object_refs, platform_sensors,
    swing::wired,
};
use ballance_host::binding::Effect;
use ballance_runtime::{
    mechanism::{
        bridge::Breakaway,
        moving_fixture::{Mount, MovingFixture, WakeArea},
    },
    scene::{Gameplay, Mechanism},
};
use std::collections::BTreeSet;
use virtools_runtime::{Error, Result, assets::operation::operator, query::Query};

pub fn bridge(scene: &SceneResource) -> Result<Gameplay> {
    extract(scene).ok_or_else(|| Error("unrecognized breakaway bridge configuration".into()))
}

fn extract(scene: &SceneResource) -> Option<Gameplay> {
    use Effect::*;
    let mut initializers = Default::default();
    let references = object_refs::extract(scene, &mut initializers);
    let roots: Vec<_> = scene
        .owners
        .iter()
        .flat_map(|(&owner, o)| o.scripts.iter().map(move |&s| (owner, s)))
        .filter(|(_, s)| !references.contains_key(s))
        .collect();
    let [(owner, root)] = *roots.as_slice() else {
        return None;
    };
    let q = Query::new(scene);
    let g = &scene.graph;
    let node = |id| g.behaviors.get(&id);
    let val = |id| scene.parameters.value(id).ok();
    let effects = super::source_effects(scene);
    let first = |scope| q.next(scope, node(scope)?.input_ports[0]).ok();
    let next = |scope, id| q.next(scope, node(id)?.output_ports[0]).ok();
    let unique = |kind| {
        let mut found = node(root)?
            .children
            .iter()
            .copied()
            .filter(|n| effects.get(n) == Some(&kind));
        found.next().filter(|_| found.next().is_none())
    };
    let active = first(root)?;
    let switch = unique(BinarySwitch)?;
    let wake = unique(PhysicsWakeUp)?;
    let inner = next(root, wake)?;
    let outer = node(root)?
        .children
        .iter()
        .copied()
        .find(|id| *id != inner && effects.get(id) == Some(&ScaleableProximity))?;
    let kind = next(root, inner)?;
    let test = unique(Test)?;
    let sound = unique(WavePlayer)?;
    let restore = unique(RestoreIc7E0F)?;
    let decks = node(root)?
        .children
        .iter()
        .copied()
        .find(|&n| node(n).is_some_and(|b| b.children.len() == 9))?;
    let hinges = next(root, decks)?;
    if node(root)?.children.len() != 11
        || node(hinges)?.children.len() != 10
        || g.behaviors.len() != 31 + initializers.len()
        || effects.get(&active) != Some(&GetCell)
        || effects.get(&kind) != Some(&GetCell)
        || effects.get(&inner) != Some(&ScaleableProximity)
        || !wired(
            scene,
            root,
            &[
                (root, 0, active, 0, 0),
                (active, 0, switch, 0, 0),
                (switch, 0, decks, 0, 0),
                (decks, 0, hinges, 0, 0),
                (switch, 1, hinges, 1, 0),
                (hinges, 0, decks, 1, 0),
                (decks, 1, restore, 0, 1),
                (switch, 0, outer, 0, 0),
                (switch, 1, outer, 1, 0),
                (outer, 0, outer, 1, 0),
                (outer, 0, wake, 0, 0),
                (wake, 0, inner, 0, 0),
                (switch, 1, inner, 1, 0),
                (inner, 0, kind, 0, 0),
                (kind, 0, test, 0, 0),
                (test, 0, sound, 0, 0),
                (test, 0, inner, 1, 0),
                (test, 0, hinges, 2, 0),
            ],
        )?
    {
        return None;
    }
    let parts = walls(scene, &effects, decks)?;
    let mut mounts = Vec::new();
    let mut links = Vec::new();
    let mut seen = BTreeSet::new();
    let mut previous = hinges;
    let mut hinge = first(hinges)?;
    for i in 0..10 {
        if effects.get(&hinge) != Some(&SetPhysicsHinge) || !seen.insert(hinge) {
            return None;
        }
        let b = node(hinge)?;
        mounts.push(Mount {
            handle: hinge,
            entity: b.target?,
            joint: joint(SetPhysicsHinge, &b.input_parameters)?,
        });
        links.extend([(previous, 0, hinge, 0, 0), (previous, 1, hinge, 1, 0)]);
        if i == 9 {
            links.extend([(hinges, 2, hinge, 1, 0), (previous, 1, hinges, 0, 0)]);
        } else {
            previous = hinge;
            hinge = next(hinges, hinge)?;
        }
    }
    if !wired(scene, hinges, &links)? {
        return None;
    }
    let sector_active = *node(active)?.output_parameters.first()?;
    let kind_out = *node(kind)?.output_parameters.first()?;
    let [test_op, ball_name, required_name] = *node(test)?.input_parameters.as_slice() else {
        return None;
    };
    let [name] = *scene.operations.values().collect::<Vec<_>>().as_slice() else {
        return None;
    };
    let [fade_in, fade_out, looping] = *node(sound)?.input_parameters.as_slice() else {
        return None;
    };
    if ![(active, 4), (kind, 1)].into_iter().all(|(id, col)| {
        node(id).is_some_and(|b| {
            matches!(b.input_parameters.as_slice(), &[r,c]
            if val(r).and_then(|v| v.as_int().ok()) == Some(0)
            && val(c).and_then(|v| v.as_int().ok()) == Some(col))
        })
    }) || q.source(node(switch)?.input_parameters[0]).ok()? != sector_active
        || val(test_op)?.as_int().ok()? != 1
        || q.source(ball_name).ok()? != name.output
        || operator(name.guid) != ballance_host::scene::operation::Operator::Name
        || q.source(name.inputs[0]?).ok()? != kind_out
        || node(restore)?.target.is_some()
        || val(fade_in)?.float().ok()? != 0.
        || val(fade_out)?.float().ok()? != 0.
        || val(looping)?.boolean().ok()?
        || node(sound)?.input_ports.len() != 3
        || node(sound)?.output_ports.len() != 3
    {
        return None;
    }
    let sensor = node(outer)?;
    let near = node(inner)?;
    Some(Gameplay {
        mechanism: Some(Mechanism::MovingFixture(
            MovingFixture {
                controller: root,
                owner,
                level: node(active)?.target?,
                sector_active,
                parts,
                mounts,
                wake: Some(WakeArea {
                    ball: sensor.input_parameters[1],
                    center: sensor.input_parameters[2],
                    distance: platform_sensors::distance_rule(scene, sensor, 4)?,
                    entity: node(wake)?.target?,
                    handle: wake,
                    depth_test: None,
                    breakaway: Some(Breakaway {
                        ball: near.input_parameters[1],
                        center: near.input_parameters[2],
                        distance: platform_sensors::distance_rule(scene, near, 4)?,
                        level: node(kind)?.target?,
                        ball_kind: kind_out,
                        required_name,
                        crack_sound: node(sound)?.target?,
                    }),
                }),
                swing: None,
                restore_children: val(node(restore)?.input_parameters[0])?.boolean().ok()?,
            }
            .into(),
        )),
        references,
        members: super::template_members(scene),
        ..Default::default()
    })
}
