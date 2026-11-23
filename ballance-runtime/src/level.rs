//! File format and host-neutral frame flow for an imported level.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    InitializeResources,
    SampleDevicesAndMedia,
    ApplyTransitions,
    RunMechanisms,
    DeliverMessages,
    AdvancePhysics,
    ApplyHostCommands,
    RemoveDestroyed,
}

impl Phase {
    pub const ORDER: [Self; 8] = [
        Self::InitializeResources,
        Self::SampleDevicesAndMedia,
        Self::ApplyTransitions,
        Self::RunMechanisms,
        Self::DeliverMessages,
        Self::AdvancePhysics,
        Self::ApplyHostCommands,
        Self::RemoveDestroyed,
    ];
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FramePlan {
    pub entry: String,
    pub scene: String,
    pub phases: [Phase; 8],
}

impl FramePlan {
    pub fn valid(&self) -> bool {
        !self.entry.is_empty() && !self.scene.is_empty() && self.phases == Phase::ORDER
    }

    pub fn run<E>(&self, dispatch: impl FnMut(Phase) -> Result<(), E>) -> Result<(), E> {
        run_phases(self.phases, dispatch)
    }
}

fn run_phases<E>(
    phases: [Phase; 8],
    mut dispatch: impl FnMut(Phase) -> Result<(), E>,
) -> Result<(), E> {
    for phase in phases {
        dispatch(phase)?;
    }
    Ok(())
}
