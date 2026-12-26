//! Mutable state belongs to this playthrough. Static placements are shared
//! by checkpoints and branches, including repeated uses of a pooled model.
use super::placement::BoundFixtures;
use crate::{Error, Result};
use ballance_host::scene::Matrix;
use std::{collections::BTreeSet, sync::Arc};

/// Zero-based map placement. After the ordinary placements come the start
/// and finish (when present), then the checkpoints in traversal order.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
#[serde(transparent)]
pub struct FixtureId(pub u32);

/// The counter can stop on death or pause as well as on finish. Timed pieces
/// can still be awarded after the finish counter has stopped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Settlement {
    #[default]
    Playing,
    FinishReached,
    AfterTick,
}

#[derive(Clone, Default)]
pub(crate) struct LevelRun {
    pub fixtures: Option<Arc<BoundFixtures>>,
    pub checkpoints: Arc<[(u32, Matrix)]>,
    pub respawns: Arc<[Matrix]>,
    collected: Arc<BTreeSet<FixtureId>>,
    pub clock: super::energy::ScoreClock,
    settlement: Settlement,
}

impl LevelRun {
    pub fn restore_from(&mut self, source: &Self) {
        match (self.fixtures.as_ref(), source.fixtures.as_ref()) {
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => {}
            (None, None) => {}
            _ => self.fixtures = source.fixtures.clone(),
        }
        if !Arc::ptr_eq(&self.checkpoints, &source.checkpoints) {
            self.checkpoints = Arc::clone(&source.checkpoints);
        }
        if !Arc::ptr_eq(&self.respawns, &source.respawns) {
            self.respawns = Arc::clone(&source.respawns);
        }
        if !Arc::ptr_eq(&self.collected, &source.collected) {
            self.collected = Arc::clone(&source.collected);
        }
        self.clock.clone_from(&source.clock);
        self.settlement = source.settlement;
    }

    pub fn fixture_count(&self) -> usize {
        self.fixtures
            .as_ref()
            .map_or(0, |f| f.rows.len() + self.checkpoints.len())
    }

    pub fn checkpoint_id(&self, sector: i32) -> Option<FixtureId> {
        let index = usize::try_from(sector).ok()?.checked_sub(1)?;
        self.checkpoints.get(index)?;
        Some(FixtureId(
            (self.fixtures.as_ref()?.rows.len() + index) as u32,
        ))
    }

    pub fn finish_id(&self) -> Option<FixtureId> {
        let f = self.fixtures.as_ref()?;
        f.finish?;
        Some(FixtureId(f.rows.len().checked_sub(1)? as u32))
    }

    pub fn pickup(&self, owner: u32, sector: i32) -> Option<(FixtureId, u32)> {
        self.fixtures.as_ref()?.pickups.lookup(owner, sector)
    }

    pub fn respawn(&self, index: i32) -> Result<Matrix> {
        self.respawns
            .get(index as usize)
            .copied()
            .ok_or_else(|| Error(format!("missing respawn point {index}")))
    }

    pub fn collected(&self, id: FixtureId) -> bool {
        self.collected.contains(&id)
    }

    pub fn collect(&mut self, id: FixtureId) {
        Arc::make_mut(&mut self.collected).insert(id);
    }

    pub fn restart(&mut self) {
        self.collected = Arc::default();
        self.settlement = Settlement::Playing;
    }

    pub fn finish_reached(&mut self) {
        self.settlement = Settlement::FinishReached;
    }

    pub fn counter_stopped(&mut self, mode: ballance_host::frame::ExtraRewardMode) {
        if self.settlement == Settlement::FinishReached
            && mode == ballance_host::frame::ExtraRewardMode::Instant
        {
            self.settlement = Settlement::AfterTick;
        }
    }

    pub fn pre_end(&mut self) {
        self.settlement = Settlement::AfterTick;
    }

    pub fn finish_tick(&mut self, values: &ballance_host::scene::progress::ProgressStore) {
        if self.settlement == Settlement::AfterTick {
            values.update(crate::LevelProgress::settle);
            self.settlement = Settlement::Playing;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_host::{frame::ExtraRewardMode, scene::progress::ProgressStore};

    #[test]
    fn collection_belongs_to_a_placement_and_forks_on_write() {
        let mut run = LevelRun::default();
        run.collect(FixtureId(2));
        let saved = run.clone();
        run.collect(FixtureId(6));
        assert!(saved.collected(FixtureId(2)));
        assert!(!saved.collected(FixtureId(6)));
        run.restart();
        assert!(!run.collected(FixtureId(2)));
        assert!(saved.collected(FixtureId(2)));
    }

    #[test]
    fn settle_after_deductions_and_the_last_eligible_reward() {
        use ExtraRewardMode::*;
        for mode in [Instant, Simulate] {
            let mut run = LevelRun::default();
            let values = ProgressStore::default();
            values.update(|state| {
                state.initial_score = 100;
                state.initial_lives = 2;
                state.life_bonus = 200;
                state.begin(17, ballance_host::scene::identity(), 50);
            });
            run.counter_stopped(mode);
            run.finish_tick(&values);
            assert!(values.get().result.is_none());
            run.finish_reached();
            run.counter_stopped(mode);
            values.update(|state| state.score -= 1);
            run.finish_tick(&values);
            assert_eq!(values.get().result.is_some(), mode == Instant);
            values.update(|state| state.score += 10);
            run.pre_end();
            run.finish_tick(&values);
            assert_eq!(
                values.get().result.unwrap().total(),
                if mode == Instant { 549 } else { 559 }
            );
            values.update(|state| state.begin(17, ballance_host::scene::identity(), 50));
            assert!(values.get().result.is_none());
        }
    }
}
