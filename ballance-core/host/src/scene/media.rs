//! Deterministic media transport state. Applications provide the files; pixel
//! decoding and the audio device remain outside the behavior runtime.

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

#[derive(Debug, Clone)]
pub struct SoundInstance {
    pub source: u32,
    pub sound: Sound,
    pub background: bool,
    pub attached: Option<u32>,
    pub position: [f32; 3],
    pub direction: [f32; 3],
    pub age_ms: f32,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Sound {
    pub file: Vec<u8>,
    pub duration_ms: f32,
    pub gain: f32,
    pub pitch: f32,
    pub pan: f32,
    pub looping: bool,
    pub playing: bool,
    pub paused: bool,
    pub position_ms: f32,
    pub fade_out_ms: Option<f32>,
}
impl Default for Sound {
    fn default() -> Self {
        Self {
            file: vec![],
            duration_ms: 0.0,
            gain: 1.0,
            pitch: 1.0,
            pan: 0.0,
            looping: false,
            playing: false,
            paused: false,
            position_ms: 0.0,
            fade_out_ms: None,
        }
    }
}
impl Sound {
    pub fn load_wave(&mut self, file: Vec<u8>, bytes: &[u8]) -> bool {
        if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WAVE") {
            return false;
        }
        let mut at = 12usize;
        let mut rate = None;
        let mut size = None;
        while let Some(header) = bytes.get(at..at + 8) {
            let n = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
            let Some(data) = bytes.get(at + 8..at + 8 + n) else {
                return false;
            };
            if &header[..4] == b"fmt " && data.len() >= 16 {
                rate = Some(u32::from_le_bytes(data[8..12].try_into().unwrap()));
            }
            if &header[..4] == b"data" {
                size = Some(n);
            }
            at += 8 + n + (n & 1);
        }
        let (Some(rate), Some(size)) = (rate.filter(|r| *r > 0), size) else {
            return false;
        };
        self.file = file;
        self.duration_ms = ((size as f64 * 1000.0) / f64::from(rate)).trunc() as f32;
        self.playing = false;
        self.paused = false;
        self.position_ms = 0.0;
        self.fade_out_ms = None;
        true
    }
    pub fn advance(&mut self, dt: f32) {
        if !self.playing || self.paused {
            return;
        }
        let mut timeline = self.timeline();
        timeline.advance(dt, self.duration_ms, self.pitch);
        self.set_timeline(timeline);
    }

    pub fn timeline(&self) -> WaveTimeline {
        WaveTimeline {
            position_ms: self.position_ms,
            playing: self.playing,
            paused: self.paused,
            looping: self.looping,
            fade_out_ms: self.fade_out_ms,
        }
    }

    pub fn set_timeline(&mut self, timeline: WaveTimeline) {
        self.position_ms = timeline.position_ms;
        self.playing = timeline.playing;
        self.paused = timeline.paused;
        self.looping = timeline.looping;
        self.fade_out_ms = timeline.fade_out_ms;
    }
}

impl super::SceneContext {
    /// Play an independent transport without restarting the source sound.
    pub fn play_sound_instance(
        &mut self,
        target: u32,
        background: bool,
        attached: Option<u32>,
        position: [f32; 3],
        direction: [f32; 3],
        delay: f32,
        gain: f32,
    ) {
        let available = !self
            .sound_instances
            .iter()
            .any(|s| s.source == target && s.age_ms < delay);
        if available && let Some(mut sound) = self.sounds.get(&target).cloned() {
            sound.gain = gain;
            sound.position_ms = 0.0;
            sound.playing = sound.duration_ms > 0.0;
            sound.paused = false;
            sound.looping = false;
            sound.fade_out_ms = None;
            self.sound_instances
                .push(crate::scene::media::SoundInstance {
                    source: target,
                    sound,
                    background,
                    attached: if background { None } else { attached },
                    position,
                    direction,
                    age_ms: 0.0,
                });
        }
    }
}
