//! The level checks one group member per frame for falls or contact with the player ball.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LevelCheck {
    pub group: u32,
    pub member: u32,
    pub cursor: u32,
    pub condition: Condition,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Condition {
    BelowDepth {
        height: u32,
        limit: u32,
    },
    BallIntersection {
        ball: u32,
        member_hierarchy: u32,
        ball_hierarchy: u32,
    },
}

impl LevelCheck {
    pub(crate) fn valid(&self, parameter: impl Fn(u32) -> bool) -> bool {
        [self.group, self.member, self.cursor]
            .into_iter()
            .all(&parameter)
            && match self.condition {
                Condition::BelowDepth { height, limit } => parameter(height) && parameter(limit),
                Condition::BallIntersection {
                    ball,
                    member_hierarchy,
                    ball_hierarchy,
                } => [ball, member_hierarchy, ball_hierarchy]
                    .into_iter()
                    .all(parameter),
            }
    }
}

/// End of group takes one frame, just like a miss. A hit runs its response immediately.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    End,
    Next,
    Hit(u32),
}

/// Typed live cursor and cached scan targets replacing per-frame `ParameterStore`
/// reads and writes during fall-depth and ball-loss group scans.
#[derive(Clone, Default)]
pub(crate) struct CheckState {
    pub(crate) group: Option<u32>,
    pub(crate) cursor: i32,
    pub(crate) limit: f32,
    pub(crate) ball: Option<u32>,
    member_hierarchy: Option<bool>,
    ball_hierarchy: Option<bool>,
}

impl LevelCheck {
    /// Poll one group member per frame using typed `CheckState` without touching `ParameterStore`
    /// on the steady-state hot path.
    pub(crate) fn poll(
        &self,
        state: &mut CheckState,
        restart: bool,
        parameters: &ballance_host::scene::parameters::ParameterView<'_>,
        game: &mut crate::runtime::ActionHost<'_, impl crate::host::Host>,
    ) -> crate::Result<Option<Outcome>> {
        use ballance_host::assets::parameter::Value;
        #[cfg(feature = "runtime-profile")]
        let _span = {
            use crate::profiling::{Component, component};
            component(match self.condition {
                Condition::BelowDepth { .. } => Component::DepthScan,
                Condition::BallIntersection { .. } => Component::BallScan,
            })
        };
        let (polls, hits) = match self.condition {
            Condition::BelowDepth { .. } => (
                &mut game.stats.depth_scan_polls,
                &mut game.stats.depth_scan_hits,
            ),
            Condition::BallIntersection { .. } => (
                &mut game.stats.ball_scan_polls,
                &mut game.stats.ball_scan_hits,
            ),
        };
        *polls += 1;
        let Some(group) = state.group else {
            return Ok(None);
        };
        let index = if restart {
            0
        } else {
            state.cursor.wrapping_add(1)
        };
        let scene = game.scene.borrow();
        let Some(&id) = scene.object(group)?.group.get(index as usize) else {
            return Ok(Some(Outcome::End));
        };
        state.cursor = index;
        let member = scene.object(id).ok();
        let hit = match self.condition {
            Condition::BelowDepth { .. } => match member {
                Some(object) => {
                    let y = object
                        .matrix
                        .ok_or_else(|| crate::Error("object has no entity transform".into()))?[3]
                        [1];
                    y < state.limit
                }
                None => false,
            },
            Condition::BallIntersection {
                member_hierarchy,
                ball_hierarchy,
                ..
            } => {
                let mh = match state.member_hierarchy {
                    Some(v) => v,
                    None => {
                        let v = parameters.read_with(member_hierarchy, Value::boolean)?;
                        state.member_hierarchy = Some(v);
                        v
                    }
                };
                let bh = match state.ball_hierarchy {
                    Some(v) => v,
                    None => {
                        let v = parameters.read_with(ball_hierarchy, Value::boolean)?;
                        state.ball_hierarchy = Some(v);
                        v
                    }
                };
                if let (Some(_), Some(ball)) = (member, state.ball) {
                    scene.boxes_intersect(id, mh, ball, bh)?
                } else {
                    false
                }
            }
        };
        *hits += u64::from(hit);
        Ok(Some(if hit { Outcome::Hit(id) } else { Outcome::Next }))
    }
}
