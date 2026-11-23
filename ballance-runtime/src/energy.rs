//! Ballance score, life and clock rules.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Points,
    Lives,
}

impl Field {
    pub fn column(self) -> i32 {
        match self {
            Self::Points => 0,
            Self::Lives => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Change {
    AwardPoints,
    GrantLife,
    SpendLife,
}

impl Change {
    pub fn field(self) -> Field {
        match self {
            Self::AwardPoints => Field::Points,
            Self::GrantLife | Self::SpendLife => Field::Lives,
        }
    }

    pub fn apply(self, previous: i32, amount: i32) -> i32 {
        match self {
            Self::AwardPoints | Self::GrantLife => previous.wrapping_add(amount),
            Self::SpendLife => previous.wrapping_sub(amount),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifeCheck {
    CanRespawn,
    UpdateDisplay,
}

impl LifeCheck {
    pub fn accepts(self, lives: i32) -> bool {
        match self {
            Self::CanRespawn => lives > 0,
            Self::UpdateDisplay => lives >= 0,
        }
    }
}

/// Keep the reads, calculations and commits at their authored queue positions.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Read(Field),
    RewardAmount,
    Apply(Change),
    Commit(Change),
    Check(LifeCheck),
}

pub fn reward_amount(points_per_hit: i32, hits: i32) -> i32 {
    points_per_hit.wrapping_mul(hits)
}

/// TT_Timer instances share one clock in the scene. Only timer visits
/// advance it. A paused sample still publishes elapsed time plus frame delta.
#[derive(Clone, Debug)]
pub struct Clock {
    pub elapsed_ms: f32,
    pub running: bool,
}

impl Default for Clock {
    fn default() -> Self {
        Self {
            elapsed_ms: 0.0,
            running: true,
        }
    }
}

#[derive(Clone, Copy)]
pub enum ClockControl {
    Pause,
    Play,
    Off,
}

impl Clock {
    pub fn sample(&mut self, delta_ms: f32) -> f32 {
        let sample = self.elapsed_ms + delta_ms;
        if self.running {
            self.elapsed_ms = sample;
        }
        sample
    }

    pub fn step(
        &mut self,
        reset: bool,
        control: Option<ClockControl>,
        delta_ms: f32,
    ) -> Option<f32> {
        if reset {
            *self = Self::default();
        }
        match control {
            Some(ClockControl::Pause) => self.running = false,
            Some(ClockControl::Play) => self.running = true,
            Some(ClockControl::Off) => *self = Self::default(),
            None => return Some(self.sample(delta_ms)),
        }
        None
    }
}

/// The state used by a regular score tick. The scene also exposes these
/// channels to authored initialization and consumers of the game clock.
#[derive(Clone, Copy, Debug)]
pub struct FrameBinding {
    pub elapsed: u32,
    pub deadline: u32,
    pub interval: u32,
    pub read_table: u32,
    pub write_table: u32,
    pub hud: ScoreView,
}

/// A presentation consumer may request the pre-deduction score sample.
#[derive(Clone, Copy, Debug)]
pub struct ScoreView {
    pub node: u32,
    pub table: u32,
    pub target: u32,
    pub properties: u32,
    pub sample: u32,
}

pub fn deadline_reached(elapsed_ms: f32, deadline_ms: f32) -> bool {
    (elapsed_ms - deadline_ms) >= 0.0
}

/// Ports on the original one-frame return edges. The host commits the
/// selected edge in the same transaction as the original poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Return {
    TimeNotDue,
    NoPoints,
    Deducted,
}

/// Values live in the authored parameter store and Energy data array.
pub trait Score {
    type Error;

    fn time(&self) -> Result<(f32, f32), Self::Error>;
    fn publish_difference(&mut self, difference_ms: f32) -> Result<(), Self::Error>;
    fn time_factor(&self) -> Result<f32, Self::Error>;
    fn publish_next_check(&mut self, next_ms: f32) -> Result<(), Self::Error>;
    fn points(&mut self) -> Result<Option<i32>, Self::Error>;
    fn deduct(&mut self, points: i32) -> Result<bool, Self::Error>;
}

pub fn poll<S: Score>(score: &mut S) -> Result<Option<Return>, S::Error> {
    let (elapsed_ms, next_ms) = score.time()?;
    let difference_ms = elapsed_ms - next_ms;
    score.publish_difference(difference_ms)?;
    if difference_ms < 0.0 || difference_ms.is_nan() {
        return Ok(Some(Return::TimeNotDue));
    }

    score.publish_next_check(next_ms + score.time_factor()?)?;
    let Some(points) = score.points()? else {
        return Ok(None);
    };
    if points == 0 {
        return Ok(Some(Return::NoPoints));
    }
    Ok(score
        .deduct(points.wrapping_sub(1))?
        .then_some(Return::Deducted))
}

/// File-local bindings for the live inputs and published outputs of the poll.
#[derive(Clone, Copy, Debug)]
pub struct Binding {
    pub elapsed: u32,
    pub next_check: u32,
    pub difference: u32,
    pub time_factor: u32,
    pub updated_check: u32,
    pub table: u32,
    pub write_table: u32,
    pub points: u32,
    pub read_points: u32,
    pub written_points: u32,
}
