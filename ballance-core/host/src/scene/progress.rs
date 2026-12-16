//! One source of truth for gameplay and the compatibility table projections.
use super::Matrix;
use crate::{
    Error, Result,
    assets::parameter::{MATRIX, TIME, Value},
};

/// Gameplay values frozen at the end of the last reward-bearing tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LevelResult {
    pub level_bonus: i32,
    pub time_points: i32,
    pub lives: i32,
    pub life_bonus: i32,
}

impl LevelResult {
    pub fn parts(self) -> [i32; 3] {
        [
            self.level_bonus,
            self.time_points,
            self.lives.wrapping_mul(self.life_bonus),
        ]
    }

    pub fn total(self) -> i32 {
        self.parts().into_iter().fold(0, i32::wrapping_add)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LevelProgress {
    pub ready: bool,
    pub level_id: i32,
    pub active_ball: Option<u32>,
    pub ball_frame: Option<u32>,
    pub transform_pad: Option<u32>,
    pub tutorial_active: bool,
    pub rolling_sound: bool,
    pub respawn: Matrix,
    pub previous_sector: i32,
    pub sector: i32,
    pub fixtures_enabled: bool,
    pub initial_score: i32,
    pub initial_lives: i32,
    pub score_interval_ms: f32,
    pub score: i32,
    pub lives: i32,
    pub life_bonus: i32,
    pub level_bonus: i32,
    pub result: Option<LevelResult>,
    /// CurrentLevel.Points becomes visible only after the score page fades out.
    pub published_points: i32,
}

/// Live game state. Only the owning world and its parameter projection share a
/// store. Checkpoints contain a plain LevelProgress and never a live handle.
#[derive(Debug, Default)]
pub struct ProgressStore(std::sync::Arc<std::sync::Mutex<LevelProgress>>);

impl ProgressStore {
    pub fn new(progress: LevelProgress) -> Self {
        Self(std::sync::Arc::new(std::sync::Mutex::new(progress)))
    }

    pub(super) fn project(&self) -> Self {
        Self(self.0.clone())
    }

    pub fn get(&self) -> LevelProgress {
        *self.0.lock().unwrap()
    }

    pub fn set(&self, value: LevelProgress) {
        *self.0.lock().unwrap() = value;
    }

    /// The callback may itself write a projected table cell. Do not hold the
    /// lock across it. Commit just the changed fields, in completion order.
    pub fn update<T>(&self, edit: impl FnOnce(&mut LevelProgress) -> T) -> T {
        let before = self.get();
        let mut next = before;
        let result = edit(&mut next);
        self.0.lock().unwrap().apply_changes(before, next);
        result
    }
}

// Cloning an independent parameter graph must never alias the source simulation.
impl Clone for ProgressStore {
    fn clone(&self) -> Self {
        Self::new(self.get())
    }
}

impl LevelProgress {
    fn apply_changes(&mut self, before: Self, next: Self) {
        macro_rules! fields {
            ($($name:ident),* $(,)?) => {
                // A new field must have a merge policy.
                let Self { $($name: _,)* respawn: _, score_interval_ms: _ } = before;
                $(if next.$name != before.$name { self.$name = next.$name; })*
            };
        }
        fields!(
            ready,
            level_id,
            active_ball,
            ball_frame,
            transform_pad,
            tutorial_active,
            rolling_sound,
            previous_sector,
            sector,
            fixtures_enabled,
            initial_score,
            initial_lives,
            score,
            lives,
            life_bonus,
            level_bonus,
            result,
            published_points
        );
        if next.score_interval_ms.to_bits() != before.score_interval_ms.to_bits() {
            self.score_interval_ms = next.score_interval_ms;
        }
        let bits = |m: Matrix| m.map(|row| row.map(f32::to_bits));
        if bits(next.respawn) != bits(before.respawn) {
            self.respawn = next.respawn;
        }
    }

    pub fn begin(&mut self, ball: u32, respawn: Matrix, level_bonus: i32) {
        self.active_ball = Some(ball);
        self.respawn = respawn;
        self.previous_sector = 1;
        self.sector = 1;
        self.score = self.initial_score;
        self.lives = self.initial_lives;
        self.level_bonus = level_bonus;
        self.result = None;
    }

    pub fn grant_life(&mut self) {
        self.lives = self.lives.wrapping_add(1);
    }
    pub fn lose_life(&mut self) {
        self.lives = self.lives.wrapping_sub(1);
    }
    pub fn add_points(&mut self, amount: i32) {
        self.score = self.score.wrapping_add(amount);
    }

    pub fn change_sector(&mut self, next: i32) {
        self.previous_sector = self.sector;
        self.sector = next;
    }

    pub fn settle(&mut self) {
        self.result.get_or_insert(LevelResult {
            level_bonus: self.level_bonus,
            time_points: self.score,
            lives: self.lives,
            life_bonus: self.life_bonus,
        });
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LevelField {
    LevelId,
    ActiveBall,
    BallFrame,
    TransformPad,
    TutorialActive,
    RollingSound,
    Respawn,
    FixturesEnabled,
    PublishedPoints,
    Sector,
    PreviousSector,
    Score,
    Lives,
    InitialScore,
    InitialLives,
    ScoreInterval,
    LifeBonus,
}

fn object(value: &Value) -> Result<Option<u32>> {
    let id = value.as_word()?;
    Ok((id != 0).then_some(id))
}

impl LevelField {
    pub(super) fn read(self, level: LevelProgress) -> Value {
        match self {
            Self::LevelId => Value::integer(level.level_id),
            Self::ActiveBall => Value::object(super::table::BEOBJECT, level.active_ball),
            Self::BallFrame => Value::object(super::table::BEOBJECT, level.ball_frame),
            Self::TransformPad => Value::object(super::table::BEOBJECT, level.transform_pad),
            Self::TutorialActive => Value::truth(level.tutorial_active),
            Self::RollingSound => Value::truth(level.rolling_sound),
            Self::Respawn => Value::floats(MATRIX, level.respawn.into_iter().flatten()),
            Self::FixturesEnabled => Value::truth(level.fixtures_enabled),
            Self::PublishedPoints => Value::integer(level.published_points),
            Self::Sector => Value::integer(level.sector),
            Self::PreviousSector => Value::integer(level.previous_sector),
            Self::Score => Value::integer(level.score),
            Self::Lives => Value::integer(level.lives),
            Self::InitialScore => Value::integer(level.initial_score),
            Self::InitialLives => Value::integer(level.initial_lives),
            Self::ScoreInterval => Value::real(TIME, level.score_interval_ms),
            Self::LifeBonus => Value::integer(level.life_bonus),
        }
    }

    pub fn write(self, level: &mut LevelProgress, value: &Value) -> Result<()> {
        match self {
            Self::LevelId => level.level_id = value.as_word()? as i32,
            Self::ActiveBall => level.active_ball = object(value)?,
            Self::BallFrame => level.ball_frame = object(value)?,
            Self::TransformPad => level.transform_pad = object(value)?,
            Self::TutorialActive => level.tutorial_active = value.boolean()?,
            Self::RollingSound => level.rolling_sound = value.boolean()?,
            Self::Respawn => {
                let floats = value.float_values()?;
                let (rows, rest) = floats.as_chunks::<4>();
                level.respawn = Matrix::try_from(rows)
                    .ok()
                    .filter(|_| rest.is_empty())
                    .ok_or_else(|| Error("invalid respawn matrix".into()))?;
            }
            Self::FixturesEnabled => level.fixtures_enabled = value.boolean()?,
            Self::PublishedPoints => level.published_points = value.as_word()? as i32,
            Self::Sector => level.sector = value.as_word()? as i32,
            Self::PreviousSector => level.previous_sector = value.as_word()? as i32,
            Self::Score => level.score = value.as_word()? as i32,
            Self::Lives => level.lives = value.as_word()? as i32,
            Self::InitialScore => level.initial_score = value.as_word()? as i32,
            Self::InitialLives => level.initial_lives = value.as_word()? as i32,
            Self::ScoreInterval => level.score_interval_ms = f32::from_bits(value.as_word()?),
            Self::LifeBonus => level.life_bonus = value.as_word()? as i32,
        }
        Ok(())
    }
}
