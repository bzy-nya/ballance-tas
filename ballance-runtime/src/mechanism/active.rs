//! One lifecycle and one dispatch site for each built-in fixture type.
use crate::{
    FrameInput, Result,
    host::{Host, Lifecycle},
    mechanism::{
        extra_life::{ExtraLife, LifeState},
        fan::{Fan, FanState},
        finish::{BalloonState, FinishBalloon},
        moving_fixture::{FixtureState, MovingFixture},
        platform::{Platform, PlatformState},
        point::{PointCrystal, PointState},
        transformation::{Transformation, TransformationState},
    },
    runtime::{ActionHost, StepOutcome},
    scene::Mechanism,
};
use ballance_host::scene::parameters::ParameterView;
use std::{collections::BTreeSet, sync::Arc};

#[derive(Clone)]
pub(crate) enum ActiveMechanism {
    Platform(Arc<Platform>, PlatformState),
    Fixture(Arc<MovingFixture>, FixtureState),
    Finish(Arc<FinishBalloon>, BalloonState),
    Transformation(Arc<Transformation>, TransformationState),
    Life(Arc<ExtraLife>, LifeState),
    Point(Arc<PointCrystal>, PointState),
    Fan(Arc<Fan>, FanState),
}

impl ActiveMechanism {
    pub(crate) fn new(def: &Mechanism) -> Self {
        match def {
            Mechanism::Platform(d) => Self::Platform(d.clone(), PlatformState::new(d)),
            Mechanism::MovingFixture(d) => Self::Fixture(d.clone(), FixtureState::default()),
            Mechanism::Finish(d) => Self::Finish(d.clone(), BalloonState::new(d)),
            Mechanism::Transformation(d) => {
                Self::Transformation(d.clone(), TransformationState::default())
            }
            Mechanism::ExtraLife(d) => Self::Life(d.clone(), LifeState::new()),
            Mechanism::PointCrystal(d) => Self::Point(d.clone(), PointState::default()),
            Mechanism::Fan(d) => Self::Fan(d.clone(), FanState::new(d)),
        }
    }

    pub(crate) fn is_active(&self, actor: u32) -> bool {
        match self {
            Self::Platform(d, s) => actor == d.controller && s.active,
            Self::Fixture(d, s) => actor == d.controller && s.active,
            Self::Finish(d, s) => actor == d.controller && s.active,
            Self::Transformation(d, s) => actor == d.controller && s.active,
            Self::Point(d, s) => actor == d.controller && s.active,
            Self::Life(d, s) => s.active(d, actor),
            Self::Fan(d, s) => s.active(d, actor),
        }
    }
}

impl ActiveMechanism {
    pub(crate) fn has_live_crystal(&self) -> bool {
        matches!(self, Self::Point(_,s) if s.initialized())
    }

    pub(crate) fn handles(&self, slots: &mut BTreeSet<u32>) {
        match self {
            Self::Fan(d, _) => slots.extend(d.handles()),
            Self::Fixture(d, _) => slots.extend(d.handles()),
            Self::Finish(d, _) => slots.extend(d.handles()),
            Self::Point(d, _) => {
                slots.insert(d.pieces_handle);
            }
            _ => {}
        }
    }

    pub(crate) fn notify(
        &mut self,
        slot: u32,
        event: Lifecycle,
        p: &mut ParameterView<'_>,
        host: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        match self {
            Self::Fixture(d, _) => d.release_selected(event, [slot], host)?,
            Self::Finish(d, _) => d.release(event, [slot], host)?,
            Self::Fan(d, _) => d.notify(slot, event, p, host)?,
            Self::Point(d, s) if slot == d.pieces_handle => s.notify(event, host)?,
            _ => {}
        }
        Ok(())
    }

    pub(crate) fn activate(
        &mut self,
        slot: u32,
        active: bool,
        reset: bool,
        p: &mut ParameterView<'_>,
        host: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        match self {
            Self::Platform(_, s) => s.activate(active, reset),
            Self::Fixture(d, s) => s.activate(active, reset, d, host)?,
            Self::Finish(d, s) => s.activate(d, active, reset, host)?,
            Self::Transformation(_, s) => s.activate(active, reset),
            Self::Point(_, s) => s.activate(active, reset, host)?,
            Self::Life(d, s) => s.activate(d, slot, active, reset)?,
            Self::Fan(d, s) => s.activate(d, slot, active, reset, p, host)?,
        }
        Ok(())
    }

    pub(crate) fn fast_forward_sleep(&mut self, skipped: u32) {
        match self {
            Self::Point(_, s) => s.fast_forward_sleep(skipped),
            Self::Life(_, s) => s.fast_forward_sleep(skipped),
            Self::Platform(_, s) => s.fast_forward_sleep(skipped),
            Self::Finish(_, s) => s.fast_forward_sleep(skipped),
            Self::Fixture(_, s) => s.fast_forward_sleep(skipped),
            Self::Fan(_, s) => s.fast_forward_controller_sleep(skipped),
            Self::Transformation(..) => {}
        }
    }

    pub(crate) fn tick(
        &mut self,
        slot: u32,
        input: &dyn FrameInput,
        p: &mut ParameterView<'_>,
        host: &mut ActionHost<'_, impl Host>,
    ) -> Result<StepOutcome> {
        let dt = input.delta_millis();
        let (active, sleep) = match self {
            Self::Platform(d, s) => (s.advance(d, p, host)?, s.sleep_frames()),
            Self::Fixture(d, s) => (s.advance(d, dt, p, host)?, s.sleep_frames()),
            Self::Finish(d, s) => (s.advance(d, dt, p, host)?, s.sleep_frames()),
            Self::Point(d, s) => (s.advance(d, dt, p, host)?, s.sleep_frames()),
            Self::Transformation(d, s) => (s.advance(d, dt, host)?, 0),
            Self::Life(d, s) => (
                s.advance(d, slot, dt, p, host)?,
                if slot == d.controller {
                    s.sleep_frames()
                } else {
                    0
                },
            ),
            Self::Fan(d, s) => (
                s.advance(d, slot, input, p, host)?,
                if slot == d.controller {
                    s.controller_sleep_frames()
                } else {
                    0
                },
            ),
        };
        Ok(StepOutcome::from_active_or_sleep(active, sleep))
    }
}
