//! CKTimeManager settings, independent of host clocks or playback pacing.
pub use Clock as ToolboxTimer;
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

impl Clock {
    pub fn sample(&mut self, delta_ms: f32) -> f32 {
        let sample = self.elapsed_ms + delta_ms;
        if self.running {
            self.elapsed_ms = sample;
        }
        sample
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameRate {
    Synchronized,
    Free,
    Limited,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BehaviorRate {
    Synchronized,
    Limited,
}
#[derive(Debug, Clone, PartialEq)]
pub struct TimeSettings {
    pub frame_rate: FrameRate,
    pub frame_limit: f32,
    pub behavior_rate: BehaviorRate,
    pub behavior_limit: f32,
    pub scale: f32,
    pub minimum_ms: f32,
    pub maximum_ms: f32,
}
impl Default for TimeSettings {
    fn default() -> Self {
        Self {
            frame_rate: FrameRate::Synchronized,
            frame_limit: 60.0,
            behavior_rate: BehaviorRate::Synchronized,
            behavior_limit: 60.0,
            scale: 1.0,
            minimum_ms: 1.0,
            maximum_ms: 200.0,
        }
    }
}
impl TimeSettings {
    /// Native elapsed-clock preprocessing, for callers preparing interactive
    /// input. The submitted FrameInput is already the process delta, so
    /// it is never silently clamped/scaled a second time during step.
    pub fn delta_from_elapsed(&self, mut milliseconds: f32) -> f32 {
        if milliseconds < self.minimum_ms {
            milliseconds = self.minimum_ms;
        }
        if milliseconds > self.maximum_ms {
            milliseconds = self.maximum_ms;
        }
        milliseconds * self.scale
    }
}
