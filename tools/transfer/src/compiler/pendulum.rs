//! Extract the swinging weight and its two ball joints.
use super::{
    SceneResource,
    moving_fixture::body,
    object_refs,
    swing::{duration, stroke, wired},
};
use ballance_host::binding::Effect;
use ballance_host::rigid_body::Joint;
use ballance_runtime::{
    mechanism::{
        moving_fixture::{Mount, MovingFixture},
        swing::{Cycle, Swing},
    },
    scene::{Gameplay, Mechanism},
};
use virtools_runtime::{Error, Result, query::Query};

pub fn pendulum(scene: &SceneResource) -> Result<Gameplay> {
    extract(scene).ok_or_else(|| Error("unrecognized pendulum or joint parameters".into()))
}

fn extract(scene: &SceneResource) -> Option<Gameplay> {
    use Effect::*;
    if !scene.operations.is_empty() {
        return None;
    }
    let mut init = Default::default();
    let references = object_refs::extract(scene, &mut init);
    let q = Query::new(scene);
    let effects = super::source_effects(scene);
    let g = &scene.graph;
    let node = |id| g.behaviors.get(&id);
    let val = |id| scene.parameters.value(id).ok();
    let one = |scope, kind| {
        let mut it = node(scope)?
            .children
            .iter()
            .copied()
            .filter(|id| effects.get(id) == Some(&kind));
        it.next().filter(|_| it.next().is_none())
    };
    let via = |scope, id, out: usize, kind, input: usize| {
        let pin = *node(id)?.output_ports.get(out)?;
        let mut targets = node(scope)?.children.iter().copied().filter(|&n| {
            effects.get(&n) == Some(&kind)
                && node(n)
                    .and_then(|b| b.input_ports.get(input))
                    .is_some_and(|dest| {
                        node(scope).unwrap().links.iter().any(|e| {
                            g.links[e].source_port == Some(pin)
                                && g.links[e].destination_port == Some(*dest)
                        })
                    })
        });
        targets.next().filter(|_| targets.next().is_none())
    };
    let roots: Vec<_> = scene
        .owners
        .iter()
        .flat_map(|(&owner, o)| o.scripts.iter().map(move |&s| (owner, s)))
        .filter(|(_, s)| !references.contains_key(s))
        .collect();
    let [(owner, root)] = *roots.as_slice() else {
        return None;
    };
    let cell = one(root, GetCell)?;
    let switch = one(root, BinarySwitch)?;
    let restore = one(root, RestoreIc7E0F)?;
    let group = |name: &[u8]| {
        node(root)?.children.iter().copied().find(|&n| {
            node(n).is_some_and(|b| b.prototype.is_none()) && scene.objects[n as usize].name == name
        })
    };
    let rig = group(b"Physicalize")?;
    let motor = group(b"Swing")?;
    let enter = |scope, slot: usize| q.next(scope, *node(scope)?.input_ports.get(slot)?).ok();
    let weight = enter(rig, 0)?;
    let rope = via(rig, weight, 0, Physicalize, 0)?;
    let upper = via(rig, rope, 0, SetPhysicsBallJoint, 0)?;
    let lower = via(rig, upper, 0, SetPhysicsBallJoint, 0)?;
    let enable = enter(motor, 0)?;
    let disable = enter(motor, 1)?;
    let seq = one(motor, Sequencer)?;
    let timer = one(motor, Delayer)?;
    let gate = via(motor, timer, 0, BinarySwitch, 0)?;
    let positive = via(motor, seq, 1, SetPhysicsForce, 0)?;
    let negative = via(motor, seq, 2, SetPhysicsForce, 0)?;
    let wake = one(motor, PhysicsWakeUp)?;
    let off1 = via(motor, positive, 1, BinarySwitch, 0)?;
    let off2 = via(motor, negative, 1, BinarySwitch, 0)?;
    let done = one(motor, WaitForAll)?;
    if g.behaviors.len() != 21 + init.len()
        || effects.get(&weight) != Some(&Physicalize)
        || effects.get(&enable) != Some(&Identity)
        || effects.get(&disable) != Some(&Identity)
        || !wired(
            scene,
            root,
            &[
                (root, 0, cell, 0, 0),
                (cell, 0, switch, 0, 0),
                (switch, 0, rig, 0, 0),
                (switch, 1, motor, 1, 0),
                (rig, 0, motor, 0, 0),
                (motor, 0, rig, 1, 0),
                (rig, 1, restore, 0, 1),
            ],
        )?
        || !wired(
            scene,
            rig,
            &[
                (rig, 0, weight, 0, 0),
                (weight, 0, rope, 0, 0),
                (rope, 0, upper, 0, 0),
                (upper, 0, lower, 0, 0),
                (lower, 0, rig, 0, 0),
                (rig, 1, upper, 1, 0),
                (upper, 1, lower, 1, 0),
                (lower, 1, weight, 1, 0),
                (weight, 1, rope, 1, 0),
                (rope, 1, rig, 1, 0),
            ],
        )?
        || !wired(
            scene,
            motor,
            &[
                (motor, 0, enable, 0, 0),
                (motor, 1, disable, 0, 0),
                (enable, 0, seq, 1, 0),
                (enable, 0, timer, 0, 0),
                (timer, 0, gate, 0, 1),
                (gate, 0, seq, 1, 0),
                (gate, 0, timer, 0, 0),
                (seq, 1, positive, 0, 0),
                (seq, 1, negative, 1, 0),
                (seq, 2, positive, 1, 0),
                (seq, 2, negative, 0, 0),
                (positive, 0, wake, 0, 0),
                (disable, 0, positive, 1, 0),
                (disable, 0, negative, 1, 0),
                (positive, 1, off1, 0, 0),
                (negative, 1, off2, 0, 0),
                (off1, 1, done, 0, 0),
                (off2, 1, done, 1, 0),
                (done, 0, motor, 0, 0),
            ],
        )?
    {
        return None;
    }
    let [row, col] = *node(cell)?.input_parameters.as_slice() else {
        return None;
    };
    let [sector_active] = *node(cell)?.output_parameters.as_slice() else {
        return None;
    };
    if val(row)?.as_int().ok()? != 0
        || val(col)?.as_int().ok()? != 4
        || q.source(node(switch)?.input_parameters[0]).ok()? != sector_active
        || !val(node(enable)?.input_parameters[0])?.boolean().ok()?
        || val(node(disable)?.input_parameters[0])?.boolean().ok()?
    {
        return None;
    }
    let mount = |handle| {
        let b = node(handle)?;
        let [other, position, reference] = *b.input_parameters.as_slice() else {
            return None;
        };
        Some(Mount {
            handle,
            entity: b.target?,
            joint: Joint::Ball {
                other,
                position,
                reference,
            },
        })
    };
    let target = node(weight)?.target?;
    let id = val(target)?.object_id().ok()??;
    if val(node(wake)?.target?)?.object_id().ok()? != Some(id) {
        return None;
    }
    let initial_direction = match val(node(seq)?.output_parameters[0])?.as_int().ok()? {
        -1 | 1 => 0,
        0 => 1,
        _ => return None,
    };
    Some(Gameplay {
        mechanism: Some(Mechanism::MovingFixture(
            MovingFixture {
                controller: root,
                owner,
                level: node(cell)?.target?,
                sector_active,
                parts: vec![body(scene, node(weight)?)?, body(scene, node(rope)?)?],
                mounts: vec![mount(upper)?, mount(lower)?],
                wake: None,
                swing: Some(Swing {
                    target,
                    wake,
                    strokes: [stroke(scene, id, positive)?, stroke(scene, id, negative)?],
                    cycle: Cycle::Pendulum {
                        half_period_ms: duration(scene, timer)?,
                        initial_direction,
                    },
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
