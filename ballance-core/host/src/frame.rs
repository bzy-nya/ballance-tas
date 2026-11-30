use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    InitializeResources,
    SampleDevicesAndMedia,
    ApplyTransitions,
    RunGameplay,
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
        Self::RunGameplay,
        Self::DeliverMessages,
        Self::AdvancePhysics,
        Self::ApplyHostCommands,
        Self::RemoveDestroyed,
    ];
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ExtraRewardMode {
    #[default]
    Simulate,
    /// Award the trigger bonus and all remaining pieces through the authored outputs.
    Instant,
}
