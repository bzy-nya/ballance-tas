//! Optional map rules use Ballance events and actions. They have no access to
//! scene IDs, wall time, file I/O or the mutable physics world.
use serde::{Deserialize, Serialize};

/// A physical trigger, before the next update of the level controller.
/// Crystal notifications occur only when points were actually credited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MechanismTrigger {
    CheckpointTouched,
    FinishBoarded,
    ExtraLifePickedUp,
    CrystalHit,
    CrystalPiecesCollected,
}

/// Recorded once per occurrence, independently of audio and recipient count.
/// The sector is the one active at contact, before a checkpoint handoff.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MechanismEvent {
    pub level: i32,
    pub sector: i32,
    /// The placement at contact. Standalone, unbound entities have no placement.
    pub source: Option<crate::FixtureId>,
    pub trigger: MechanismTrigger,
}

/// Requests go through the same controllers and timing as built-in actions.
/// In particular, GrantLife requests a pickup, it does not edit the life count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum GameplayAction {
    GrantLife,
    SetBallControl(bool),
    SetCameraControl(bool),
}

/// Applied in declaration order. Omitting the sector matches the entire level.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapRule {
    pub level: i32,
    pub sector: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<crate::FixtureId>,
    pub on: MechanismTrigger,
    pub action: GameplayAction,
}

impl MapRule {
    pub(crate) fn matches(&self, event: MechanismEvent) -> bool {
        self.level == event.level
            && self.sector.is_none_or(|sector| sector == event.sector)
            && self.source.is_none_or(|id| Some(id) == event.source)
            && self.on == event.trigger
    }
}
