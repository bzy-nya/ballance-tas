//! Import the player movement axes, depth sensors and camera curve from the game assets.
use super::SceneResource;
use ballance_runtime::{
    level::{
        checks::{Condition, LevelCheck},
        ingame::Ingame,
    },
    player::{ControlBindings, Drive},
};
use virtools_runtime::{Result, query::Query};

pub(super) fn bind(s: &SceneResource) -> Result<Ingame> {
    let q = Query::new(s);
    let mut drives = Vec::new();
    for slot in [1658, 1640, 1580, 1618, 1673] {
        let node = q.behavior(slot)?;
        drives.push(Drive {
            handle: slot,
            direction: s.parameters.value(node.input_parameters[2])?.vector()?,
        });
    }
    let movement = ControlBindings {
        ball: 12,
        camera: 1574,
        strength: 1576,
        keys: [1585, 1593, 1601, 1623, 1678],
        drives: drives.try_into().unwrap(),
        wake_handle: 1644,
        lift_enabled: 1687,
        lift_strength: 211,
        lift_sample: 1669,
        lift_divisor: 1.,
    };
    Ok(Ingame {
        controller: s.find(b"Gameplay_Ingame", 8)?,
        movement: movement.into(),
        fall: LevelCheck {
            group: 1877,
            member: 1878,
            cursor: 1879,
            condition: Condition::BelowDepth {
                height: 1886,
                limit: 1907,
            },
        },
        ball_loss: LevelCheck {
            group: 2185,
            member: 2186,
            cursor: 2187,
            condition: Condition::BallIntersection {
                ball: 2193,
                member_hierarchy: 2195,
                ball_hierarchy: 2197,
            },
        },
        ball_frame: 124,
        fall_group: 1834,
        loss_group: 1271,
        limit: 881,
        material_attribute: s
            .attribute_types
            .iter()
            .position(|a| a.as_ref().is_some_and(|a| a.name == b"TrafoType"))
            .ok_or_else(|| virtools_runtime::Error("missing transformer attribute".into()))?
            as u32,
        turn_curve: s.parameters.value(1975)?.clone().into_curve()?,
    })
}
