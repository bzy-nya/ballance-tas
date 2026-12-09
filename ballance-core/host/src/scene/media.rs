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
        let duration_ms = if bytes.get(..4) == Some(b"RIFF") && bytes.get(8..12) == Some(b"WAVE") {
            wav_duration_ms(bytes)
        } else if bytes.get(..4) == Some(b"OggS") {
            ogg_vorbis_duration_ms(bytes)
        } else {
            None
        };
        let Some(duration_ms) = duration_ms else {
            return false;
        };
        self.file = file;
        self.duration_ms = duration_ms;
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

fn wav_duration_ms(bytes: &[u8]) -> Option<f32> {
    let mut at = 12usize;
    let mut rate = None;
    let mut size = None;
    while let Some(header) = bytes.get(at..at + 8) {
        let n = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
        let data = bytes.get(at + 8..at + 8 + n)?;
        if &header[..4] == b"fmt " && data.len() >= 16 {
            rate = Some(u32::from_le_bytes(data[8..12].try_into().unwrap()));
        }
        if &header[..4] == b"data" {
            size = Some(n);
        }
        at = at.checked_add(8)?.checked_add(n)?.checked_add(n & 1)?;
    }
    let rate = rate.filter(|&r| r > 0)?;
    let size = size?;
    Some(((size as f64 * 1000.0) / f64::from(rate)).trunc() as f32)
}

fn ogg_vorbis_duration_ms(bytes: &[u8]) -> Option<f32> {
    // Locate the Vorbis identification header ("\x01vorbis") in the initial page.
    let head = bytes.get(..bytes.len().min(8192))?;
    let id = head.windows(7).position(|w| w == b"\x01vorbis")?;
    let sample_rate = u32::from_le_bytes(head.get(id + 12..id + 16)?.try_into().ok()?);
    if sample_rate == 0 {
        return None;
    }
    // Prefer exact original WAV duration if tagged in the Vorbis comment header
    // (avoids 1-2ms Vorbis block-padding drift for parity tests).
    if let Some(tag) = vorbis_comment_duration_ms(head) {
        return Some(tag);
    }
    // Scan backwards for the last OggS page with a valid granule position.
    let mut limit = bytes.len();
    while limit >= 27 {
        let start = bytes[..limit]
            .windows(4)
            .rposition(|w| w == b"OggS")?;
        if let Some(granule_bytes) = bytes.get(start + 6..start + 14) {
            let granule = i64::from_le_bytes(granule_bytes.try_into().ok()?);
            if granule >= 0 {
                return Some(((granule as f64 * 1000.0) / f64::from(sample_rate)).trunc() as f32);
            }
        }
        limit = start;
    }
    None
}

fn vorbis_comment_duration_ms(head: &[u8]) -> Option<f32> {
    const KEY: &[u8] = b"BALLANCE_DURATION_MS=";
    let pos = head
        .windows(KEY.len())
        .position(|w| w.eq_ignore_ascii_case(KEY))?;
    let rest = &head[pos + KEY.len()..];
    let len = rest
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count();
    if len == 0 {
        return None;
    }
    let ms: u32 = std::str::from_utf8(&rest[..len]).ok()?.parse().ok()?;
    Some(ms as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_wave_parses_ogg_vorbis_duration() {
        let mut ogg = Vec::new();
        // Minimal OggS page 0 with Vorbis identification header (44100 Hz).
        ogg.extend_from_slice(b"OggS");
        ogg.push(0); // version
        ogg.push(0x02); // BOS
        ogg.extend_from_slice(&0i64.to_le_bytes()); // granule
        ogg.extend_from_slice(&[0; 13]); // serial, seq, crc, segments
        ogg.extend_from_slice(b"\x01vorbis");
        ogg.extend_from_slice(&0u32.to_le_bytes()); // vorbis version
        ogg.push(2); // channels
        ogg.extend_from_slice(&44_100u32.to_le_bytes()); // sample rate
        // Final OggS page with granule = 44100 * 2 + 22050 (2.5 seconds -> 2500 ms).
        ogg.extend_from_slice(b"OggS");
        ogg.push(0);
        ogg.push(0x04); // EOS
        ogg.extend_from_slice(&110_250i64.to_le_bytes());
        ogg.extend_from_slice(&[0; 13]);

        let mut sound = Sound::default();
        assert!(sound.load_wave(b"test.wav".to_vec(), &ogg));
        assert_eq!(sound.duration_ms, 2500.0);
    }
}
