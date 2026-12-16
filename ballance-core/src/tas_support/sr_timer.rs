//! BML+ SR arithmetic, driven by ordered engine callbacks, not inferred from
//! ball position, game pause flags, or the sum of a whole input recording.

use serde::{Deserialize, Serialize};

use crate::physics::DeltaTime;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SrTimerVersion {
    /// BML+ 0.3.4 accumulates in f32 and preserves the running flag on reset.
    BmlPlus034,
    /// BML+ 0.3.14 (a6300084). Keep the original variant for saved data.
    #[default]
    BmlPlusA6300084,
}

impl SrTimerVersion {
    /// Select the retail BML+ revision when a new replay is opened.
    /// Existing simulations and their checkpoints retain their revision.
    pub fn from_env() -> crate::Result<Self> {
        match std::env::var("BALLANCE_BML_VERSION") {
            Ok(value) => value.parse(),
            Err(std::env::VarError::NotPresent) => Ok(Self::default()),
            Err(_) => Err(crate::Error(
                "BALLANCE_BML_VERSION must be 0.3.14 or 0.3.4".into(),
            )),
        }
    }

    pub const fn release(self) -> &'static str {
        match self {
            Self::BmlPlus034 => "0.3.4",
            Self::BmlPlusA6300084 => "0.3.14",
        }
    }
}

impl std::str::FromStr for SrTimerVersion {
    type Err = crate::Error;
    fn from_str(s: &str) -> crate::Result<Self> {
        match s {
            "0.3.4" => Ok(Self::BmlPlus034),
            "0.3.14" => Ok(Self::BmlPlusA6300084),
            _ => Err(crate::Error(format!(
                "unknown BML+ release {s:?}, expected 0.3.14 or 0.3.4"
            ))),
        }
    }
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
    pub const fn version(&self) -> SrTimerVersion {
        self.version
    }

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

#[cfg(test)]
mod version_tests {
    use super::*;
    use crate::{observation::LevelPhase, tas_support::BmlVersion};

    #[test]
    fn choose_release() {
        assert_eq!(BmlVersion::default().release(), "0.3.14");
        for name in ["0.3.14", "0.3.4"] {
            assert_eq!(name.parse::<BmlVersion>().unwrap().release(), name);
        }
        for name in ["", "0.3.1", "0.4", "newest"] {
            assert!(name.parse::<BmlVersion>().is_err());
        }
    }

    #[test]
    fn independent_clocks_keep_their_arithmetic_and_reset_behavior() {
        let mut old = SrTimer::new(BmlVersion::BmlPlus034);
        let mut new = SrTimer::new(BmlVersion::default());
        let dt = DeltaTime::from_millis(1000.0 / 264.0).unwrap();
        let mut f32_sum = 0.0f32;
        for timer in [&mut old, &mut new] {
            timer.event(TimerEvent::CounterActive);
        }
        for _ in 0..7 {
            old.on_hud_process(dt);
            new.on_hud_process(dt);
            f32_sum += dt.millis();
        }
        assert_eq!(old.api_millis(), f32_sum);
        assert_eq!(new.accumulated_millis(), f64::from(dt.millis()) * 7.0);
        assert_ne!(old.api_millis(), new.api_millis());
        old.event(TimerEvent::LevelStart);
        new.event(TimerEvent::LevelStart);
        assert!(old.is_running());
        assert!(!new.is_running());
        assert_eq!(old.api_millis(), 0.0);
        assert_eq!(new.api_millis(), 0.0);
    }

    #[test]
    fn high_score_api_tracks_the_loader_phase() {
        let old = BmlVersion::BmlPlus034;
        let new = BmlVersion::default();
        for phase in [LevelPhase::Playing, LevelPhase::Paused, LevelPhase::Dead] {
            assert_eq!(new.hs_api_score(Some(phase), 1000, 3), 1600);
        }
        assert_eq!(new.hs_api_score(Some(LevelPhase::Finished), 3002, 7), 0);
        assert_eq!(old.hs_api_score(Some(LevelPhase::Finished), 3002, 7), 4402);
        assert_eq!(new.hs_api_score(Some(LevelPhase::Playing), i32::MAX, 1), 0);
    }
}
