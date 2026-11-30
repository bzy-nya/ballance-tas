//! BML+ SR arithmetic, driven by ordered engine callbacks, not inferred from
//! ball position, game pause flags, or the sum of a whole input recording.

use serde::{Deserialize, Serialize};

use crate::physics::DeltaTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SrTimerVersion {
    /// BML+ v0.3.4 HUD: f32 accumulation; level reset preserves running flag.
    BmlPlus034,
    /// Audited a6300084 SRTimer: f64 accumulation; reset also stops the timer.
    BmlPlusA6300084,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TimerEvent {
    LevelStart,
    PauseLevel,
    UnpauseLevel,
    CounterActive,
    CounterInactive,
}

#[derive(Debug, Clone, Copy)]
pub struct SrTimer {
    version: SrTimerVersion,
    running: bool,
    legacy_ms: f32,
    modern_ms: f64,
}

impl SrTimer {
    pub fn new(version: SrTimerVersion) -> Self {
        Self {
            version,
            running: false,
            legacy_ms: 0.0,
            modern_ms: 0.0,
        }
    }

    /// Call at the exact callback position. In particular, this is deliberately
    /// last-event-wins: Unpause starts counting even after CounterInactive.
    pub fn event(&mut self, event: TimerEvent) {
        match event {
            TimerEvent::LevelStart => {
                self.legacy_ms = 0.0;
                self.modern_ms = 0.0;
                if self.version == SrTimerVersion::BmlPlusA6300084 {
                    self.running = false;
                }
            }
            TimerEvent::PauseLevel | TimerEvent::CounterInactive => self.running = false,
            TimerEvent::UnpauseLevel | TimerEvent::CounterActive => self.running = true,
        }
    }

    /// Call once at the BML HUD OnProcess point (not automatically after step).
    pub fn on_hud_process(&mut self, delta: DeltaTime) {
        if self.running {
            match self.version {
                SrTimerVersion::BmlPlus034 => self.legacy_ms += delta.millis(),
                SrTimerVersion::BmlPlusA6300084 => self.modern_ms += f64::from(delta.millis()),
            }
        }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    /// The public BML API returns f32 milliseconds in both audited versions.
    pub fn api_millis(&self) -> f32 {
        match self.version {
            SrTimerVersion::BmlPlus034 => self.legacy_ms,
            SrTimerVersion::BmlPlusA6300084 => self.modern_ms as f32,
        }
    }

    /// Internal accumulator, for diagnostics and HUD formatting. Not wall time.
    pub fn accumulated_millis(&self) -> f64 {
        match self.version {
            SrTimerVersion::BmlPlus034 => f64::from(self.legacy_ms),
            SrTimerVersion::BmlPlusA6300084 => self.modern_ms,
        }
    }
}
