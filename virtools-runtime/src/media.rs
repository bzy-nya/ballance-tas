//! Deterministic media transport state. Applications provide the files; pixel
//! decoding and the audio device remain outside the behavior runtime.

use crate::{
    Result,
    behavior::{BlockContext, BlockResult},
    host::RuntimeContext,
};
use ballance_runtime::wave::WaveTimeline;

pub const PLAY_MINION: ([u32; 2], u32) = ([0x00283a35, 0x38ef6b48], 0x10000);

/// Execute the PlayMinion primitive. Muting retains parameter reads and the
/// continuation port while avoiding the transient audio transport.
pub fn execute_play_minion(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
    emit_instance: bool,
) -> Result<BlockResult> {
    // PlayMinion creates an overlapping transport; it does not restart
    // the source sound or wait for the instance to finish.
    c.consume_input(0)?;
    c.activate_output(0)?;
    let Some(target) = r.target(c)? else {
        return Ok(BlockResult::Done);
    };
    let background = c.input_value(0)?.boolean()?;
    let attached = c.input_value(1)?.object_id()?;
    let position = c.input_value(2)?.vector()?;
    let direction = c.input_value(3)?.vector()?;
    let delay = c.input_value(4)?.float()?;
    let gain = c.input_value(5)?.float()?;
    if !emit_instance {
        return Ok(BlockResult::Done);
    }
    let mut scene = r.scene.borrow_mut();
    let available = !scene
        .sound_instances
        .iter()
        .any(|s| s.source == target && s.age_ms < delay);
    if available && let Some(mut sound) = scene.sounds.get(&target).cloned() {
        sound.gain = gain;
        sound.position_ms = 0.0;
        sound.playing = sound.duration_ms > 0.0;
        sound.paused = false;
        sound.looping = false;
        sound.fade_out_ms = None;
        scene.sound_instances.push(crate::media::SoundInstance {
            source: target,
            sound,
            background,
            attached: if background { None } else { attached },
            position,
            direction,
            age_ms: 0.0,
        });
    }
    Ok(BlockResult::Done)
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

    pub(crate) fn timeline(&self) -> WaveTimeline {
        WaveTimeline {
            position_ms: self.position_ms,
            playing: self.playing,
            paused: self.paused,
            looping: self.looping,
            fade_out_ms: self.fade_out_ms,
        }
    }

    pub(crate) fn set_timeline(&mut self, timeline: WaveTimeline) {
        self.position_ms = timeline.position_ms;
        self.playing = timeline.playing;
        self.paused = timeline.paused;
        self.looping = timeline.looping;
        self.fade_out_ms = timeline.fade_out_ms;
    }
}
