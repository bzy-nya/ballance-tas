//! Native per-frame scans of the level's configured groups.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    /// The configured comparison supplies the hit and next-frame destinations.
    pub comparison: u32,
    pub condition: Condition,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub respawn: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Restart,
    Continue,
    Hit,
}

/// The exhausted slot gets its own frame before the next cycle starts.
pub fn next_member(restart: bool, previous: i32) -> i32 {
    if restart { 0 } else { previous.wrapping_add(1) }
}
