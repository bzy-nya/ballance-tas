//! Frame-clock state for authored wave cues. Presentation can mirror it.

#[derive(Clone, Copy, Debug, Default)]
pub struct WaveTimeline {
    pub position_ms: f32,
    pub playing: bool,
    pub paused: bool,
    pub looping: bool,
    pub fade_out_ms: Option<f32>,
}

impl WaveTimeline {
    pub fn advance(&mut self, dt: f32, duration_ms: f32, pitch: f32) {
        if !self.playing || self.paused {
            return;
        }
        self.position_ms += dt * pitch;
        if let Some(left) = &mut self.fade_out_ms {
            *left -= dt;
            if *left <= 0.0 {
                self.playing = false;
                self.fade_out_ms = None;
            }
        }
        if duration_ms > 0.0 && self.position_ms >= duration_ms {
            if self.looping {
                self.position_ms %= duration_ms;
            } else {
                self.playing = false;
            }
        }
    }
}
