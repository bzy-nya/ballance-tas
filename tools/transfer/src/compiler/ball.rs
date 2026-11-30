//! Read the three breakable ball models, their materials and the paper wind forces.
use super::{SceneResource, emitters, moving_fixture::body_shape, template_members};
use ballance_host::rigid_body::AppliedForce;
use ballance_runtime::{
    ball::fragments::{BallPieces, Fragments, PieceMaterial},
    ball::{BallEffects, ImpactSet, ImpactSounds, LightColor, Lightning, Shadow},
    scene::Gameplay,
    scene::object_refs::ObjectReferences,
};
use virtools_runtime::{Error, Result, query::Query};

pub fn extract(source: &SceneResource) -> Result<Gameplay> {
    let invalid = |name| Error(format!("unsupported ball resource {}", name));
    let ball = BallEffects {
        fragments: fragments(source).ok_or_else(|| invalid("fragments"))?,
        lightning: lightning(source).ok_or_else(|| invalid("lightning sphere"))?,
        shadow: shadow(source).ok_or_else(|| invalid("shadow"))?,
        impacts: impacts(source).ok_or_else(|| invalid("fragment impact sounds"))?,
    };
    Ok(Gameplay {
        ball: Some(ball.into()),
        vacant_slots: super::vacant_slots(source),
        members: template_members(source),
        emitters: emitters::extract(source, &mut Default::default()),
        ..Default::default()
    })
}
fn fragments(s: &SceneResource) -> Option<BallPieces> {
    let q = Query::new(s);
    let node = |n| s.graph.behaviors.get(&n);
    let input = |n, i: usize| node(n)?.input_parameters.get(i).copied();
    let val = |n, i| s.parameters.value(input(n, i)?).ok();
    let channel = |n, i| q.source(input(n, i)?).ok();
    let local = |n, i: usize| s.parameters.value(*node(n)?.local_parameters.get(i)?).ok();
    let object = |n, i| val(n, i)?.object_id().ok()?;
    let target = |n| {
        s.parameters
            .value(node(n)?.target?)
            .ok()?
            .object_id()
            .ok()?
    };
    let range = |n| Some([val(n, 0)?.float().ok()?, val(n, 1)?.float().ok()?]);
    let color = |n, i| val(n, i)?.float_values().ok()?.try_into().ok();
    let material = |n, interp| {
        Some(PieceMaterial {
            material: target(n)?,
            from: color(interp, 0)?,
            to: color(interp, 1)?,
        })
    };
    // The ball break patch disconnects all three explosion entries together.
    let enabled = |n| {
        let entry = node(n)?.input_ports.first()?;
        Some(
            node(n)?
                .links
                .iter()
                .any(|id| s.graph.links[id].source_port == Some(*entry)),
        )
    };
    let play_explosion = enabled(705)?;
    if enabled(555)? != play_explosion || enabled(822)? != play_explosion {
        return None;
    }
    let fragments =
        |scatter, reset, placement, group, physics, impulse, random, fade, materials| {
            if local(impulse, 0)?.boolean().ok()? || local(impulse, 1)?.boolean().ok()? {
                return None;
            }
            Some(Fragments {
                scatter,
                reset,
                group: object(group, 0)?,
                frame: target(placement)?,
                body: body_shape(s, node(physics)?, true)?.body,
                impulse_point: val(impulse, 0)?.vector().ok()?,
                impulse_direction: val(impulse, 2)?.vector().ok()?,
                impulse_range: range(random)?,
                fade_ms: f32::from_bits(val(fade, 0)?.as_word().ok()?),
                fade: val(fade, 3)?.clone().into_curve().ok()?,
                materials,
            })
        };
    let wind_forces = [
        1257, 1241, 1369, 1273, 1289, 1305, 1321, 1337, 1353, 1225, 1385, 1401, 1417, 1433, 1449,
        1465, 1481, 1497,
    ]
    .into_iter()
    .map(|id| {
        Some(AppliedForce {
            handle: id,
            target: node(id)?.target?,
            position: input(id, 0)?,
            position_frame: input(id, 1)?,
            direction: input(id, 2)?,
            direction_frame: input(id, 3)?,
            magnitude: input(id, 4)?,
        })
    })
    .collect::<Option<Vec<_>>>()?;
    let references = ObjectReferences {
        startup: None,
        objects: [166, 144, 133, 155, 10]
            .into_iter()
            .map(|id| {
                super::object_refs::named(s, channel(id, 0)?, *node(id)?.output_parameters.first()?)
            })
            .collect::<Option<Vec<_>>>()?,
        ball: None,
        initially_requested: true,
    };
    let pieces = BallPieces {
        initialize: s.find(b"Balls_Init", 8).ok()?,
        references,
        prewarm: body_shape(s, node(82)?, true)?.body,
        center: object(527, 1)?,
        play_explosion,
        impact_sounds: object(535, 1)?,
        sound_group: channel(1957, 0)?,
        wind: object(563, 1)?,
        wind_enabled: channel(1208, 0)?,
        wind_forces,
        paper_mass: range(571)?,
        paper_friction: range(634)?,
        pieces: [
            fragments(
                705,
                1064,
                675,
                594,
                627,
                586,
                641,
                1025,
                vec![material(1007, 1034)?],
            )?,
            fragments(
                822,
                1203,
                795,
                722,
                756,
                769,
                713,
                1091,
                vec![material(1073, 1109)?, material(1100, 1118)?],
            )?,
            fragments(
                555,
                935,
                527,
                460,
                501,
                452,
                467,
                911,
                vec![material(893, 920)?],
            )?,
        ],
    };
    Some(pieces)
}

fn lightning(s: &SceneResource) -> Option<Lightning> {
    let q = Query::new(s);
    let b = |id| s.graph.behaviors.get(&id);
    let pin = |id, i: usize| b(id)?.input_parameters.get(i).copied();
    let value = |id, i| s.parameters.value(pin(id, i)?).ok();
    let object = |id, i| value(id, i)?.object_id().ok()?;
    let target = |id| s.parameters.value(b(id)?.target?).ok()?.object_id().ok()?;
    let time = |id| Some(f32::from_bits(value(id, 0)?.as_word().ok()?));
    let curve = |id| value(id, 3)?.clone().into_curve().ok();
    let color = |id, i| value(id, i)?.float_values().ok()?.try_into().ok();
    let flash = |progress, interp| {
        Some(LightColor {
            duration_ms: time(progress)?,
            curve: curve(progress)?,
            start: color(interp, 0)?,
            end: color(interp, 1)?,
        })
    };
    Some(Lightning {
        controller: s.find(b"Ball_LightningSphere", 8).ok()?,
        sphere: target(360)?,
        light: target(302)?,
        material: target(202)?,
        textures: [object(192, 0)?, object(192, 1)?, object(192, 2)?],
        texture_mode: value(202, 2)?.clone(),
        spin_axis: value(223, 0)?.vector().ok()?,
        spin_rate: f32::from_bits(value(180, 0)?.as_word().ok()?),
        spin_ms: time(211)?,
        scale_ms: time(412)?,
        scale_curve: curve(412)?,
        scale: [value(395, 0)?.vector().ok()?, value(395, 1)?.vector().ok()?],
        flashes: [flash(326, 295)?, flash(285, 262)?],
        particles: object(427, 1)?,
        burst_ms: time(353)?,
        sound: q.source(b(374)?.target?).ok()?,
    })
}
fn shadow(s: &SceneResource) -> Option<Shadow> {
    let q = Query::new(s);
    let controller = s.find(b"Ball_Shadow", 8).ok()?;
    let owner = s
        .owners
        .iter()
        .find(|(_, o)| o.scripts.contains(&controller))?
        .0;
    let shadow = s.graph.behaviors.get(&2009)?;
    Some(Shadow {
        controller,
        owner: *owner,
        material_handle: 2009,
        level: q.source(s.graph.behaviors.get(&1987)?.target?).ok()?,
        texture: *shadow.input_parameters.first()?,
        size_scale: *shadow.input_parameters.get(1)?,
        maximum_height: *shadow.input_parameters.get(2)?,
    })
}
fn impacts(s: &SceneResource) -> Option<ImpactSounds> {
    use ballance_host::rigid_body::ImpactFilter;
    let q = Query::new(s);
    let b = |id| s.graph.behaviors.get(&id);
    let v = |id, i: usize| s.parameters.value(*b(id)?.input_parameters.get(i)?).ok();
    let object = |id, i| v(id, i)?.object_id().ok()?;
    let target_channel = |id| q.source(b(id)?.target?).ok();
    let listeners = |nodes: [u32; 6]| {
        nodes
            .into_iter()
            .map(|id| {
                Some((
                    id,
                    s.parameters
                        .value(b(id)?.target?)
                        .ok()?
                        .object_id()
                        .ok()??,
                ))
            })
            .collect::<Option<Vec<_>>>()?
            .try_into()
            .ok()
    };
    let set = |group, nodes: [u32; 6], cue: [u32; 3], timer| {
        let id = nodes[0];
        let enabled = cue
            .iter()
            .filter(|id| b(**id).is_some_and(|node| node.prototype.is_some()))
            .count();
        let filter = ImpactFilter {
            material: None,
            min_speed: v(id, 0)?.float().ok()?,
            max_speed: v(id, 1)?.float().ok()?,
            cooldown_seconds: v(id, 2)?.float().ok()?,
        };
        if nodes.iter().any(|id| {
            b(*id)
                .and_then(|b| b.local_parameters.get(1))
                .and_then(|&p| s.parameters.value(p).ok())
                .and_then(|x| x.boolean().ok())
                != Some(false)
        }) {
            return None;
        }
        Some(ImpactSet {
            group: object(1957, group)?,
            listeners: listeners(nodes)?,
            filter,
            duration_ms: f32::from_bits(v(timer, 0)?.as_word().ok()?),
            sound: match enabled {
                0 => None,
                3 => {
                    let sound = target_channel(cue[0])?;
                    if cue[1..].iter().any(|&id| target_channel(id) != Some(sound)) {
                        return None;
                    }
                    Some(sound)
                }
                _ => return None,
            },
        })
    };
    Some(ImpactSounds {
        controller: s.find(b"Ball_CollSound_Pieces", 8).ok()?,
        group: q.source(*b(1957)?.input_parameters.first()?).ok()?,
        paper: object(1957, 1)?,
        paper_sound: target_channel(1971)?,
        sets: [
            set(
                2,
                [1571, 1588, 1608, 1628, 1683, 1700],
                [1651, 1666, 1715],
                1547,
            )?,
            set(
                3,
                [1772, 1789, 1809, 1829, 1884, 1901],
                [1852, 1867, 1916],
                1748,
            )?,
        ],
    })
}
