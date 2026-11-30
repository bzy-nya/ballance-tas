//! Extract the two strokes, hinge and platform body of P_Modul_08.
use super::{
    SceneResource,
    moving_fixture::{body, joint},
    object_refs,
};
use ballance_host::binding::Effect;
use ballance_runtime::{
    mechanism::{
        moving_fixture::{Mount, MovingFixture},
        swing::{Cycle, Stroke, Swing},
    },
    scene::{Gameplay, Mechanism},
};
use std::collections::BTreeSet;
use virtools_runtime::{Error, Result, query::Query};

pub fn swing(scene: &SceneResource) -> Result<Gameplay> {
    extract(scene).ok_or_else(|| Error("unrecognized swinging platform or motor parameters".into()))
}
fn extract(scene: &SceneResource) -> Option<Gameplay> {
    if !scene.operations.is_empty() {
        return None;
    }
    let mut init = Default::default();
    let references = object_refs::extract(scene, &mut init);
    let q = Query::new(scene);
    let actors: Vec<_> = scene
        .owners
        .iter()
        .flat_map(|(&owner, o)| o.scripts.iter().map(move |&s| (owner, s)))
        .filter(|(_, s)| !references.contains_key(s))
        .collect();
    let [(owner, root)] = *actors.as_slice() else {
        return None;
    };
    let g = &scene.graph;
    let node = |id| g.behaviors.get(&id);
    let effects = super::source_effects(scene);
    let unique = |scope, kind| {
        let mut matched = node(scope)?
            .children
            .iter()
            .copied()
            .filter(|id| effects.get(id).copied() == kind);
        matched.next().filter(|_| matched.next().is_none())
    };
    let enter = unique(root, Some(Effect::GetCell))?;
    let gate = unique(root, Some(Effect::BinarySwitch))?;
    let motor = unique(root, None)?;
    let b = node(enter)?;
    let [row, col] = *b.input_parameters.as_slice() else {
        return None;
    };
    let [sector_active] = *b.output_parameters.as_slice() else {
        return None;
    };
    let val = |id| scene.parameters.value(id).ok();
    if node(root)?.children.len() != 3
        || val(row)?.as_int().ok()? != 0
        || val(col)?.as_int().ok()? != 4
        || q.source(node(gate)?.input_parameters[0]).ok()? != sector_active
        || g.ports[&node(root)?.input_ports[0]].flags & 0x100 == 0
    {
        return None;
    }
    let part = unique(motor, Some(Effect::Physicalize))?;
    let hinge = unique(motor, Some(Effect::SetPhysicsHinge))?;
    let wake = unique(motor, Some(Effect::PhysicsWakeUp))?;
    let stop = unique(motor, Some(Effect::DeactivateScript))?;
    let restore = unique(motor, Some(Effect::RestoreIc7E0F))?;
    let next = |id, output: usize, kind| {
        let pin = *node(id)?.output_ports.get(output)?;
        let mut found = node(motor)?.children.iter().copied().filter(|&target| {
            effects.get(&target) == Some(&kind) && q.link_to(motor, pin, target).is_ok()
        });
        found.next().filter(|_| found.next().is_none())
    };
    let on = next(hinge, 0, Effect::Identity)?;
    let positive = next(on, 0, Effect::SetPhysicsForce)?;
    let off = q.next(motor, *node(motor)?.input_ports.get(1)?).ok()?;
    if effects.get(&off) != Some(&Effect::Identity) {
        return None;
    }
    let push1 = next(wake, 0, Effect::Delayer)?;
    let coast1 = next(push1, 0, Effect::Delayer)?;
    let forward_gate = next(coast1, 0, Effect::BinarySwitch)?;
    let negative = next(forward_gate, 0, Effect::SetPhysicsForce)?;
    let push2 = next(negative, 0, Effect::Delayer)?;
    let coast2 = next(push2, 0, Effect::Delayer)?;
    let back_gate = next(coast2, 0, Effect::BinarySwitch)?;
    let remove_gate = next(negative, 1, Effect::BinarySwitch)?;
    let represented = BTreeSet::from([
        root,
        enter,
        gate,
        motor,
        part,
        hinge,
        on,
        off,
        positive,
        negative,
        push1,
        coast1,
        push2,
        coast2,
        forward_gate,
        back_gate,
        remove_gate,
        stop,
        restore,
        wake,
    ]);
    if represented.len() + init.len() != g.behaviors.len() {
        return None;
    }
    // Both endpoints of every source wire are checked before dropping that wire.
    if !wired(
        scene,
        root,
        &[
            (root, 0, enter, 0, 0),
            (enter, 0, gate, 0, 0),
            (gate, 0, motor, 0, 0),
            (gate, 1, motor, 1, 0),
        ],
    )? || !wired(
        scene,
        motor,
        &[
            (motor, 0, part, 0, 0),
            (part, 0, hinge, 0, 0),
            (hinge, 0, on, 0, 0),
            (on, 0, positive, 0, 1),
            (positive, 0, wake, 0, 0),
            (wake, 0, push1, 0, 0),
            (push1, 0, coast1, 0, 0),
            (push1, 0, positive, 1, 0),
            (coast1, 0, forward_gate, 0, 0),
            (forward_gate, 0, negative, 0, 0),
            (negative, 0, push2, 0, 0),
            (push2, 0, coast2, 0, 0),
            (push2, 0, negative, 1, 0),
            (coast2, 0, back_gate, 0, 0),
            (back_gate, 0, positive, 0, 0),
            (motor, 1, off, 0, 0),
            (off, 0, hinge, 1, 0),
            (hinge, 1, positive, 1, 0),
            (positive, 1, negative, 1, 0),
            (negative, 1, remove_gate, 0, 0),
            (remove_gate, 1, part, 1, 0),
            (part, 1, stop, 0, 1),
            (stop, 0, restore, 0, 0),
        ],
    )? {
        return None;
    }
    let target = node(part)?.target?;
    let id = |p| val(p)?.object_id().ok().flatten();
    let target_id = id(target)?;
    if id(node(wake)?.target?)? != target_id
        || id(node(hinge)?.target?)? != target_id
        || id(node(stop)?.input_parameters[0])? != root
        || val(node(off)?.input_parameters[0])?.boolean().ok()?
        || !val(node(on)?.input_parameters[0])?.boolean().ok()?
    {
        return None;
    }
    Some(Gameplay {
        mechanism: Some(Mechanism::MovingFixture(
            MovingFixture {
                controller: root,
                owner,
                level: b.target?,
                sector_active,
                parts: vec![body(scene, node(part)?)?],
                mounts: vec![Mount {
                    handle: hinge,
                    entity: node(hinge)?.target?,
                    joint: joint(Effect::SetPhysicsHinge, &node(hinge)?.input_parameters)?,
                }],
                wake: None,
                swing: Some(Swing {
                    target,
                    wake,
                    cycle: Cycle::Platform {
                        push_ms: [duration(scene, push1)?, duration(scene, push2)?],
                        coast_ms: [duration(scene, coast1)?, duration(scene, coast2)?],
                    },
                    strokes: [
                        stroke(scene, target_id, positive)?,
                        stroke(scene, target_id, negative)?,
                    ],
                }),
                restore_children: val(node(restore)?.input_parameters[0])?.boolean().ok()?,
            }
            .into(),
        )),
        references,
        members: super::template_members(scene),
        ..Default::default()
    })
}

pub(super) fn duration(scene: &SceneResource, timer: u32) -> Option<f32> {
    let value = scene
        .parameters
        .value(
            *scene
                .graph
                .behaviors
                .get(&timer)?
                .input_parameters
                .first()?,
        )
        .ok()?;
    (value.guid == ballance_host::assets::parameter::TIME)
        .then_some(f32::from_bits(value.as_word().ok()?))
}

pub(super) fn stroke(scene: &SceneResource, target: u32, handle: u32) -> Option<Stroke> {
    let f = scene.graph.behaviors.get(&handle)?;
    let [position, reference, direction, basis, strength] = *f.input_parameters.as_slice() else {
        return None;
    };
    let val = |id| scene.parameters.value(id).ok();
    if val(f.target?)?.object_id().ok()? != Some(target)
        || val(reference)?.object_id().ok()? != Some(target)
        || val(position)?.vector().ok()? != [0.; 3]
    {
        return None;
    }
    Some(Stroke {
        handle,
        basis,
        strength,
        direction: val(direction)?.vector().ok()?,
    })
}

pub(super) fn wired(
    scene: &SceneResource,
    scope: u32,
    connections: &[(u32, usize, u32, usize, i16)],
) -> Option<bool> {
    let g = &scene.graph;
    let node = |id| g.behaviors.get(&id);
    let actual: BTreeSet<_> = node(scope)?
        .links
        .iter()
        .map(|id| {
            let l = g.links.get(id)?;
            (l.current_delay == 0 || l.current_delay == l.initial_delay).then_some((
                l.source_port?,
                l.destination_port?,
                l.initial_delay,
            ))
        })
        .collect::<Option<_>>()?;
    let expected: BTreeSet<_> = connections
        .iter()
        .map(|&(src, out, dst, input, delay)| {
            let source = if src == scope {
                &node(src)?.input_ports
            } else {
                &node(src)?.output_ports
            };
            Some((
                *source.get(out)?,
                *(if dst == scope {
                    &node(dst)?.output_ports
                } else {
                    &node(dst)?.input_ports
                })
                .get(input)?,
                delay,
            ))
        })
        .collect::<Option<_>>()?;
    Some(
        actual == expected
            && actual.len() == connections.len()
            && actual.len() == node(scope)?.links.len(),
    )
}
