//! Recognize the sector-controlled body and joint templates at import time.
use super::{SceneResource, object_refs, platform_sensors};
use ballance_host::binding::Effect;
use ballance_host::rigid_body::{CollisionShape, Joint, RigidBody};
use ballance_runtime::{
    mechanism::moving_fixture::{DepthRegistration, Mount, MovingFixture, Part, WakeArea},
    scene::{Gameplay, Mechanism},
};
use std::collections::{BTreeMap, BTreeSet};
use virtools_runtime::{
    Error, Result,
    assets::{behavior::Behavior, operation::operator},
    query::Query,
};

pub fn moving_fixture(scene: &SceneResource) -> Result<Gameplay> {
    extract(scene).ok_or_else(|| Error("unrecognized moving fixture or physics properties".into()))
}

fn extract(scene: &SceneResource) -> Option<Gameplay> {
    if !scene.operations.is_empty() {
        return None;
    }
    let graph = &scene.graph;
    let mut initializers = Default::default();
    let references = object_refs::extract(scene, &mut initializers);
    let controllers: Vec<_> = scene
        .owners
        .iter()
        .flat_map(|(&owner, o)| o.scripts.iter().map(move |&id| (owner, id)))
        .filter(|(_, id)| !references.contains_key(id))
        .collect();
    let [(owner, controller)] = controllers.as_slice() else {
        return None;
    };
    let (owner, controller) = (*owner, *controller);
    let root = &graph.behaviors[&controller];
    let nested = root
        .children
        .iter()
        .map(|id| graph.behaviors[id].children.len())
        .sum::<usize>();
    if root.children.len() + nested + 1 + initializers.len() != graph.behaviors.len()
        || root.input_ports.len() != 1
        || !root.output_ports.is_empty()
        || graph.ports[&root.input_ports[0]].flags & 0x100 == 0
    {
        return None;
    }
    let effects = super::source_effects(scene);
    let single = |kind| {
        let mut ids = root
            .children
            .iter()
            .copied()
            .filter(|k| effects.get(k) == Some(&kind));
        ids.next().filter(|_| ids.next().is_none())
    };
    let cell = single(Effect::GetCell)?;
    let switch = single(Effect::BinarySwitch)?;
    let restore = single(Effect::RestoreIc7E0F)?;
    let q = Query::new(scene);
    let node = |k| graph.behaviors.get(&k);
    let val = |k| scene.parameters.value(k).ok();
    let c = node(cell)?;
    let [row, column] = c.input_parameters.as_slice() else {
        return None;
    };
    let [sector_active] = *c.output_parameters.as_slice() else {
        return None;
    };
    if val(*row)?.as_int().ok()? != 0
        || val(*column)?.as_int().ok()? != 4
        || q.source(*node(switch)?.input_parameters.first()?).ok()? != sector_active
        || node(restore)?.target.is_some()
    {
        return None;
    }
    // Consume the complete wiring of this known template. An extra branch,
    // different reset delay or unmatched child must not silently disappear.
    let mut wires = BTreeSet::new();
    for id in &root.links {
        let e = &graph.links[id];
        if e.current_delay != 0 && e.current_delay != e.initial_delay {
            return None;
        }
        if !wires.insert((e.source_port?, e.destination_port?, e.initial_delay)) {
            return None;
        }
    }
    let mut expected = BTreeSet::new();
    expected.insert((root.input_ports[0], node(cell)?.input_ports[0], 0));
    let mut wire = |a: u32, out: usize, b: u32, input: usize, delay: i16| -> Option<()> {
        expected.insert((
            *node(a)?.output_ports.get(out)?,
            *node(b)?.input_ports.get(input)?,
            delay,
        ));
        Some(())
    };
    wire(cell, 0, switch, 0, 0)?;
    let mut parts = Vec::new();
    let mut mounts = Vec::new();
    let mut body_ids = Vec::new();
    let mut joint_ids = Vec::new();
    let mut next = switch;
    let mut seen = BTreeSet::from([controller, cell, switch, restore]);
    let area = single(Effect::ScaleableProximity);
    let wake = single(Effect::PhysicsWakeUp);
    loop {
        let out = node(next)?.output_ports[0];
        let Some(&(_, dest, _)) = wires
            .iter()
            .find(|&&(src, _, delay)| src == out && delay == 0)
        else {
            break;
        };
        let id = *root
            .children
            .iter()
            .find(|&&id| node(id).is_some_and(|b| b.input_ports.first() == Some(&dest)))?;
        if Some(id) == area {
            break;
        }
        if !seen.insert(id) {
            return None;
        }
        let b = node(id)?;
        match effects.get(&id).copied() {
            None if !b.children.is_empty() && mounts.is_empty() => {
                parts.extend(walls(scene, &effects, id)?);
                body_ids.push(id);
            }
            Some(Effect::Physicalize) if mounts.is_empty() => {
                parts.push(body(scene, b)?);
                body_ids.push(id);
            }
            Some(Effect::SetPhysicsHinge | Effect::SetPhysicsSlider | Effect::SetPhysicsSpring) => {
                mounts.push(Mount {
                    handle: id,
                    entity: b.target?,
                    joint: joint(effects[&id], &b.input_parameters)?,
                });
                joint_ids.push(id);
            }
            _ => return None,
        }
        wire(next, 0, id, 0, 0)?;
        next = id;
    }
    if parts.is_empty() {
        return None;
    }
    let last = next;
    let mut previous = switch;
    for &id in joint_ids.iter().chain(&body_ids) {
        wire(previous, 1, id, 1, 0)?;
        previous = id;
    }
    wire(previous, 1, restore, 0, 1)?;
    let wake = match (area, wake) {
        (Some(area), Some(wake)) => {
            let stop = joint_ids.last().copied().unwrap_or(*body_ids.last()?);
            wire(last, 0, area, 0, 0)?;
            wire(stop, 1, area, 1, 0)?;
            wire(area, 0, wake, 0, 0)?;
            wire(area, 0, area, 1, 0)?;
            seen.extend([area, wake]);
            let b = node(area)?;
            let depth_test = if let Some(lookup) = single(Effect::Op) {
                use ballance_host::scene::{operation::Operator, value::class_for_type};
                let group = node(lookup)?;
                let each = single(Effect::GroupIterator)?;
                let add = single(Effect::AddToGroup)?;
                let [_, hi, lo, ..] = *group.local_parameters.as_slice() else {
                    return None;
                };
                let [destination] = *group.output_parameters.as_slice() else {
                    return None;
                };
                let [member, _] = *node(each)?.output_parameters.as_slice() else {
                    return None;
                };
                let target = node(add)?.target;
                if !matches!(
                    operator([val(hi)?.as_word().ok()?, val(lo)?.as_word().ok()?]),
                    Operator::FindObject | Operator::Convert
                ) || class_for_type(val(destination)?.guid) != Some(23)
                    || q.source(node(add)?.input_parameters[0]).ok()? != destination
                    || target.is_some_and(|t| q.source(t).ok() != Some(member))
                {
                    return None;
                }
                wire(wake, 0, lookup, 0, 1)?;
                wire(lookup, 0, each, 0, 1)?;
                wire(each, 1, add, 0, 0)?;
                wire(add, 0, each, 1, 1)?;
                seen.extend([lookup, each, add]);
                Some(DepthRegistration {
                    group_name: group.input_parameters[0],
                    pieces: node(each)?.input_parameters[0],
                    use_member: target.is_some(),
                })
            } else {
                None
            };
            Some(WakeArea {
                depth_test,
                breakaway: None,
                ball: *b.input_parameters.get(1)?,
                center: *b.input_parameters.get(2)?,
                entity: node(wake)?.target?,
                handle: wake,
                distance: platform_sensors::distance_rule(scene, b, 4)?,
            })
        }
        (None, None) => None,
        _ => return None,
    };
    if wires != expected || seen.len() != root.children.len() + 1 {
        return None;
    }
    let fixture = MovingFixture {
        controller,
        owner,
        level: c.target?,
        sector_active,
        parts,
        mounts,
        swing: None,
        wake,
        restore_children: val(*node(restore)?.input_parameters.first()?)?
            .boolean()
            .ok()?,
    };
    Some(Gameplay {
        mechanism: Some(Mechanism::MovingFixture(fixture.into())),
        references,
        members: super::template_members(scene),
        ..Default::default()
    })
}

/// The walls are physicalized in the same order on activation and removal.
pub(super) fn walls(
    scene: &SceneResource,
    effects: &BTreeMap<u32, Effect>,
    scope: u32,
) -> Option<Vec<Part>> {
    let q = Query::new(scene);
    let walls = &scene.graph.behaviors[&scope];
    if walls.input_ports.len() != 2 || walls.output_ports.len() != 2 {
        return None;
    }
    let mut next = walls.input_ports[0];
    let mut previous = scope;
    let mut edges = Vec::new();
    let mut parts = Vec::new();
    let mut seen = BTreeSet::new();
    while parts.len() < walls.children.len() {
        let id = q.next(scope, next).ok()?;
        if effects.get(&id) != Some(&Effect::Physicalize) || !seen.insert(id) {
            return None;
        }
        let part = &scene.graph.behaviors[&id];
        parts.push(body(scene, part)?);
        for i in 0..2 {
            edges.push((previous, i, id, i, 0));
        }
        next = part.output_ports[0];
        previous = id;
    }
    for i in 0..2 {
        edges.push((previous, i, scope, i, 0));
    }
    super::swing::wired(scene, scope, &edges)?.then_some(parts)
}

pub(super) fn joint(effect: Effect, inputs: &[u32]) -> Option<Joint> {
    Some(match (effect, inputs) {
        (Effect::SetPhysicsHinge, &[other, axis, limited, min_angle, max_angle]) => Joint::Hinge {
            other,
            axis,
            limited,
            min_angle,
            max_angle,
        },
        (Effect::SetPhysicsSlider, &[other, start, end, limited, min_length, max_length]) => {
            Joint::Slider {
                other,
                start,
                end,
                limited,
                min_length,
                max_length,
            }
        }
        (
            Effect::SetPhysicsSpring,
            &[
                other,
                position,
                reference,
                other_position,
                other_reference,
                length,
                stiffness,
                damping,
                global_damping,
            ],
        ) => Joint::Spring {
            other,
            position,
            reference,
            other_position,
            other_reference,
            length,
            stiffness,
            damping,
            global_damping,
        },
        _ => return None,
    })
}

pub(super) fn body(scene: &SceneResource, b: &Behavior) -> Option<Part> {
    body_shape(scene, b, false)
}

pub(super) fn body_shape(scene: &SceneResource, b: &Behavior, current_mesh: bool) -> Option<Part> {
    let input = |i: usize| scene.parameters.value(*b.input_parameters.get(i)?).ok();
    let local = |i: usize| scene.parameters.value(*b.local_parameters.get(i)?).ok();
    let convex = usize::try_from(local(0)?.as_int().ok()?).ok()?;
    let (balls, concave, shift) = match b.local_parameters.len() {
        3 => (0, 1, 2),
        4 => (usize::try_from(local(1)?.as_int().ok()?).ok()?, 2, 3),
        _ => return None,
    };
    let concave = usize::try_from(local(concave)?.as_int().ok()?).ok()?;
    if 11 + convex + 2 * balls + concave != b.input_parameters.len() {
        return None;
    }
    let surface = if current_mesh {
        Vec::new()
    } else {
        input(10)?.string().ok()?.to_vec()
    };
    let collision = input(6)?.as_word().ok()? != 0 && (current_mesh || !surface.is_empty());
    let shape = if current_mesh {
        match (convex, balls, concave) {
            (1, 0, 0) => CollisionShape::CurrentMesh,
            (0, 0, 1) => CollisionShape::CurrentConcaveMesh,
            _ => return None,
        }
    } else if balls > 0 || surface.is_empty() {
        let radius = if balls > 0 {
            input(11 + convex + 2 * balls - 1)?.float().ok()?
        } else {
            1.
        };
        CollisionShape::Sphere { radius }
    } else {
        CollisionShape::Mesh {
            surface,
            convex: b.input_parameters[11..11 + convex].to_vec(),
            concave: b.input_parameters[11 + convex..].to_vec(),
        }
    };
    let mass_center = if input(7)?.as_word().ok()? == 0 {
        Some(local(shift)?.vector().ok()?)
    } else {
        None
    };
    Some(Part {
        entity: b.target?,
        body: RigidBody {
            mass: input(3)?.float().ok()?,
            friction: input(1)?.float().ok()?,
            elasticity: input(2)?.float().ok()?,
            linear_damping: input(8)?.float().ok()?,
            angular_damping: input(9)?.float().ok()?,
            fixed: input(0)?.as_word().ok()? != 0,
            frozen: input(5)?.as_word().ok()? != 0,
            collision,
            group: String::from_utf8(input(4)?.string().ok()?.to_vec()).ok()?,
            mass_center,
            shape,
        },
    })
}
