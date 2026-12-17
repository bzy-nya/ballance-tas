//! Allocation-free gameplay event and SR timer tracker for high-throughput native TAS search.
use super::{
    TimerState, bootstrap,
    events::ScriptEdits,
    sr_timer::{SrTimer, TimerEvent},
};
use crate::{
    Result,
    error::physics_error,
    observation::LevelPhase,
    physics::DeltaTime,
    simulation::{FrameContext, SimulationHooks},
};
use ballance_host::host::{LevelEvent, RuntimeContext};

/// Bitmask of level events observed during the most recent simulation frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameEventFlags(u32);

impl FrameEventFlags {
    pub const EMPTY: Self = Self(0);
    pub const PRE_START_MENU: Self = Self(1 << 0);
    pub const POST_START_MENU: Self = Self(1 << 1);
    pub const PRE_LOAD: Self = Self(1 << 2);
    pub const POST_LOAD: Self = Self(1 << 3);
    pub const START: Self = Self(1 << 4);
    pub const PAUSE: Self = Self(1 << 5);
    pub const RESUME: Self = Self(1 << 6);
    pub const DEAD: Self = Self(1 << 7);
    pub const QUIT: Self = Self(1 << 8);
    pub const PRE_RESET: Self = Self(1 << 9);
    pub const POST_RESET: Self = Self(1 << 10);
    pub const PRE_EXIT: Self = Self(1 << 11);
    pub const POST_EXIT: Self = Self(1 << 12);
    pub const PRE_NEXT: Self = Self(1 << 13);
    pub const POST_NEXT: Self = Self(1 << 14);
    pub const PRE_END: Self = Self(1 << 15);
    pub const END_MENU: Self = Self(1 << 16);
    pub const HIGH_SCORE: Self = Self(1 << 17);
    pub const COUNTER_ACTIVE: Self = Self(1 << 18);
    pub const COUNTER_INACTIVE: Self = Self(1 << 19);
    pub const PRE_CHECKPOINT: Self = Self(1 << 20);
    pub const POST_CHECKPOINT: Self = Self(1 << 21);
    pub const FINISH_REACHED: Self = Self(1 << 22);
    pub const GAME_OVER: Self = Self(1 << 23);

    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    const fn from_level_event(event: LevelEvent) -> Self {
        match event {
            LevelEvent::PreStartMenu => Self::PRE_START_MENU,
            LevelEvent::PostStartMenu => Self::POST_START_MENU,
            LevelEvent::PreLoad => Self::PRE_LOAD,
            LevelEvent::PostLoad => Self::POST_LOAD,
            LevelEvent::Start => Self::START,
            LevelEvent::Pause => Self::PAUSE,
            LevelEvent::Resume => Self::RESUME,
            LevelEvent::Dead => Self::DEAD,
            LevelEvent::Quit => Self::QUIT,
            LevelEvent::PreReset => Self::PRE_RESET,
            LevelEvent::PostReset => Self::POST_RESET,
            LevelEvent::PreExit => Self::PRE_EXIT,
            LevelEvent::PostExit => Self::POST_EXIT,
            LevelEvent::PreNext => Self::PRE_NEXT,
            LevelEvent::PostNext => Self::POST_NEXT,
            LevelEvent::PreEnd => Self::PRE_END,
            LevelEvent::EndMenu => Self::END_MENU,
            LevelEvent::HighScore => Self::HIGH_SCORE,
            LevelEvent::CounterActive => Self::COUNTER_ACTIVE,
            LevelEvent::CounterInactive => Self::COUNTER_INACTIVE,
            LevelEvent::CheckpointReached => Self::PRE_CHECKPOINT,
            LevelEvent::CheckpointReady => Self::POST_CHECKPOINT,
            LevelEvent::FinishReached => Self::FINISH_REACHED,
            LevelEvent::GameOver => Self::GAME_OVER,
        }
    }
}

/// Minimal, `Copy + Send + Sync` hook for native TAS branch search after the startup anchor.
/// Preserves exact CK ID side effects during deferred level loading and the Env_A frame-0
/// physics clock reset while avoiding `String`/`Vec<GameEvent>` allocations and menu/audio logic.
#[derive(Clone, Copy, Debug)]
pub struct SearchTracker {
    timer: SrTimer,
    edits: ScriptEdits,
    phase: Option<LevelPhase>,
    checkpoints: u32,
    checkpoint_pending: bool,
    frame_events: FrameEventFlags,
    tas_startup: bool,
    tas_link_endpoint_registered: bool,
    pending_clock_reset: bool,
}

const _: fn() = || {
    fn assert_send_sync_copy<T: Send + Sync + Copy>() {}
    assert_send_sync_copy::<FrameEventFlags>();
    assert_send_sync_copy::<SearchTracker>();
};

impl SearchTracker {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_bootstrap(
        timer: SrTimer,
        edits: ScriptEdits,
        phase: Option<LevelPhase>,
        checkpoints: u32,
        checkpoint_pending: bool,
        tas_startup: bool,
        tas_link_endpoint_registered: bool,
        pending_clock_reset: bool,
    ) -> Self {
        Self {
            timer,
            edits,
            phase,
            checkpoints,
            checkpoint_pending,
            frame_events: FrameEventFlags::EMPTY,
            tas_startup,
            tas_link_endpoint_registered,
            pending_clock_reset,
        }
    }

    /// Events emitted during the most recent frame.
    pub fn frame_events(&self) -> FrameEventFlags {
        self.frame_events
    }

    pub fn checkpoints(&self) -> u32 {
        self.checkpoints
    }

    pub fn phase(&self) -> Option<LevelPhase> {
        self.phase
    }

    pub fn version(&self) -> super::BmlVersion {
        self.timer.version()
    }

    pub fn hs_api_score(&self, points: i32, lives: i32) -> i32 {
        self.version().hs_api_score(self.phase, points, lives)
    }

    pub fn timer_state(&self) -> TimerState {
        TimerState {
            sr_api_ms: self.timer.api_millis(),
            sr_accumulated_ms: self.timer.accumulated_millis(),
            sr_running: self.timer.is_running(),
            external_elapsed_ms: None,
        }
    }
}

impl SimulationHooks for SearchTracker {
    fn has_commands(&self) -> bool {
        false
    }

    fn trace_unbound_flow(&self) -> bool {
        false
    }

    fn after_load(&mut self, r: &RuntimeContext<'_>) -> Result<()> {
        if self.tas_startup
            && !self.tas_link_endpoint_registered
            && r.resource
                .split('#')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case("Balls"))
        {
            bootstrap::register_tas_nop_endpoint(r)?;
            self.tas_link_endpoint_registered = true;
        }
        let modern = self.timer.version() == super::BmlVersion::BmlPlusA6300084;
        self.edits.after_load(r, modern, self.tas_startup)
    }

    fn level_event(&mut self, event: LevelEvent, _r: &RuntimeContext<'_>) -> Result<()> {
        self.frame_events = self
            .frame_events
            .union(FrameEventFlags::from_level_event(event));
        match event {
            LevelEvent::Start => {
                self.phase = Some(LevelPhase::Playing);
                self.timer.event(TimerEvent::LevelStart);
            }
            LevelEvent::Pause => {
                self.phase = Some(LevelPhase::Paused);
                self.timer.event(TimerEvent::PauseLevel);
            }
            LevelEvent::Resume => {
                self.phase = Some(LevelPhase::Playing);
                self.timer.event(TimerEvent::UnpauseLevel);
            }
            LevelEvent::CounterActive => self.timer.event(TimerEvent::CounterActive),
            LevelEvent::CounterInactive => self.timer.event(TimerEvent::CounterInactive),
            LevelEvent::PostStartMenu => self.phase = Some(LevelPhase::Menu),
            LevelEvent::PreLoad => self.phase = Some(LevelPhase::Loading),
            LevelEvent::Dead | LevelEvent::GameOver => self.phase = Some(LevelPhase::Dead),
            LevelEvent::FinishReached => self.phase = Some(LevelPhase::Finished),
            LevelEvent::CheckpointReached => self.checkpoint_pending = true,
            LevelEvent::CheckpointReady if std::mem::take(&mut self.checkpoint_pending) => {
                self.checkpoints += 1;
            }
            _ => (),
        }
        Ok(())
    }

    fn before_scripts(&mut self, frame: FrameContext<'_>) -> Result<()> {
        self.frame_events = FrameEventFlags::EMPTY;
        self.edits.flush(&frame)
    }

    fn after_physics(&mut self, frame: FrameContext<'_>) -> Result<()> {
        let delta = DeltaTime::from_millis(frame.input.delta_millis()).map_err(physics_error)?;
        if std::mem::take(&mut self.pending_clock_reset) {
            frame.physics.reset_simulation_clock(delta);
        }
        self.timer.on_hud_process(delta);
        Ok(())
    }

    fn finish_frame(
        &mut self,
        _frame: u64,
        output: &mut crate::observation::FrameOutput,
    ) -> Result<()> {
        output.phase = self.phase;
        Ok(())
    }
}
