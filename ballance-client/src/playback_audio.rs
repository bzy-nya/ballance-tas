//! Preserve sound starts across several simulation inputs in one display tick.
//! Transport belongs to the runtime; these are application presentation cues.
use std::collections::BTreeMap;
use virtools_runtime::media::{Sound, SoundInstance};

#[derive(Default)]
pub struct AudioCapture {
    previous: BTreeMap<u32, Sound>,
    starts: BTreeMap<u32, Sound>,
    previous_instances: Vec<(u32, Vec<u8>, f32)>,
    instances: Vec<Sound>,
}
impl AudioCapture {
    /// Queue a short frontend cue unless the runtime already started it this frame.
    pub fn play_cue(&mut self, filename: &[u8]) {
        let starts = self
            .starts
            .iter()
            .filter_map(|(id, sound)| audible_start(&self.previous, id, sound).then_some(sound));
        let already_started = starts.chain(&self.instances).any(|sound| {
            sound
                .file
                .rsplit(|&b| b == b'/' || b == b'\\')
                .next()
                .is_some_and(|name| name.eq_ignore_ascii_case(filename))
        });
        if !already_started {
            self.instances.push(Sound {
                file: filename.to_vec(),
                ..Default::default()
            });
        }
    }

    pub fn observe_scene(
        &mut self,
        scene: &virtools_runtime::context::SceneContext,
        delta_ms: f32,
        audible: bool,
    ) {
        self.observe(&scene.sounds, delta_ms, audible);
        self.observe_instances(&scene.sound_instances, delta_ms, audible);
    }
    pub fn receive(&mut self, starts: BTreeMap<u32, Sound>, mut instances: Vec<Sound>) {
        self.starts.extend(starts);
        self.instances.append(&mut instances);
    }
    pub fn clear(&mut self) {
        self.previous.clear();
        self.starts.clear();
        self.previous_instances.clear();
        self.instances.clear();
    }
    pub fn mute(&mut self) {
        self.starts.clear();
        self.instances.clear();
    }
    pub fn take_starts(&mut self) -> BTreeMap<u32, Sound> {
        // Preloading briefly plays at zero gain, then stops and restores gain.
        // Such starts must never be replayed as audible short clips.
        self.starts
            .retain(|id, sound| audible_start(&self.previous, id, sound));
        self.take_confirmed_starts()
    }
    /// Starts received from the worker have already passed preload filtering.
    pub fn take_confirmed_starts(&mut self) -> BTreeMap<u32, Sound> {
        std::mem::take(&mut self.starts)
    }
    pub fn take_instances(&mut self) -> Vec<Sound> {
        std::mem::take(&mut self.instances)
    }
    pub fn observe_instances(&mut self, instances: &[SoundInstance], delta_ms: f32, audible: bool) {
        // The runtime retains live instances in creation order, removing
        // finished ones. Match advancing ages as a multiset, including zero-dt
        // inputs, so overlapping instances of the same source stay distinct.
        let mut matched = vec![false; self.previous_instances.len()];
        for instance in instances {
            let old = self.previous_instances.iter().enumerate().find(|(i, old)| {
                !matched[*i]
                    && old.0 == instance.source
                    && old.1 == instance.sound.file
                    && old.2 + delta_ms == instance.age_ms
            });
            if let Some((i, _)) = old {
                matched[i] = true;
            } else if audible && instance.sound.playing && !instance.sound.paused {
                self.instances.push(instance.sound.clone());
            }
        }
        self.previous_instances = instances
            .iter()
            .map(|i| (i.source, i.sound.file.clone(), i.age_ms))
            .collect();
    }
    pub fn observe(&mut self, sounds: &BTreeMap<u32, Sound>, delta_ms: f32, audible: bool) {
        for (&id, sound) in sounds {
            let restarted = self.previous.get(&id).is_none_or(|old| {
                if !old.playing || old.file != sound.file || old.looping != sound.looping {
                    return true;
                }
                let mut expected = old.position_ms;
                if !old.paused {
                    expected += delta_ms * old.pitch;
                }
                if old.looping && old.duration_ms > 0. {
                    expected %= old.duration_ms;
                }
                // Retriggering a short clip every input can leave its position
                // unchanged. Comparing display-frame positions misses this.
                !sound.paused && sound.position_ms + 0.5 < expected
            });
            if audible && sound.playing && !sound.paused && restarted {
                self.starts.insert(id, sound.clone());
            }
            if sound.playing
                && !sound.paused
                && let Some(start) = self.starts.get_mut(&id).filter(|s| s.file == sound.file)
            {
                // Keep the gain while the clip was playing. Cleanup can
                // restore its source gain after Stop in the same host tick.
                start.gain = sound.gain;
                start.pitch = sound.pitch;
            }
        }
        self.previous = sounds.clone();
    }
}

fn audible_start(previous: &BTreeMap<u32, Sound>, id: &u32, sound: &Sound) -> bool {
    sound.gain > 0. || previous.get(id).is_some_and(|s| s.playing)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_short_collision_clip_survives_a_batch_and_can_retrigger_at_the_same_position() {
        let mut capture = AudioCapture::default();
        let mut sounds = BTreeMap::from([(
            1,
            Sound {
                file: b"Hit_Wood_Stone.wav".to_vec(),
                duration_ms: 8.,
                ..Default::default()
            },
        )]);
        capture.observe(&sounds, 4., true);
        sounds.get_mut(&1).unwrap().playing = true;
        sounds.get_mut(&1).unwrap().gain = 0.7;
        sounds.get_mut(&1).unwrap().position_ms = 4.;
        capture.observe(&sounds, 4., true);
        sounds.get_mut(&1).unwrap().playing = false;
        sounds.get_mut(&1).unwrap().gain = 1.;
        capture.observe(&sounds, 4., true);
        let cues = capture.take_starts();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[&1].gain, 0.7);
        sounds.get_mut(&1).unwrap().playing = true;
        capture.observe(&sounds, 4., true);
        assert_eq!(capture.take_starts().len(), 1);
        capture.observe(&sounds, 4., true);
        assert_eq!(capture.take_starts().len(), 1);
        capture.observe(&sounds, 4., false);
        assert!(capture.take_starts().is_empty());
    }
    #[test]
    fn silent_preload_is_not_replayed_when_cleanup_restores_the_gain() {
        let mut capture = AudioCapture::default();
        let mut sounds = BTreeMap::from([(
            1,
            Sound {
                file: b"Music_EndCheckpoint.wav".to_vec(),
                playing: true,
                gain: 0.,
                ..Default::default()
            },
        )]);
        capture.observe(&sounds, 4., true);
        let sound = sounds.get_mut(&1).unwrap();
        sound.playing = false;
        sound.gain = 1.;
        capture.observe(&sounds, 4., true);
        assert!(capture.take_starts().is_empty());
        // An active muted loop still needs its transport restart signal; it
        // can become audible later without another Play activation.
        let sound = sounds.get_mut(&1).unwrap();
        sound.playing = true;
        sound.looping = true;
        sound.gain = 0.;
        capture.observe(&sounds, 4., true);
        assert!(capture.take_starts().contains_key(&1));
    }
    #[test]
    fn a_natural_loop_wrap_is_not_a_new_start() {
        let mut capture = AudioCapture::default();
        let mut sounds = BTreeMap::from([(
            1,
            Sound {
                file: b"loop.wav".to_vec(),
                duration_ms: 10.,
                playing: true,
                looping: true,
                position_ms: 8.,
                ..Default::default()
            },
        )]);
        capture.observe(&sounds, 4., true);
        capture.take_starts();
        sounds.get_mut(&1).unwrap().position_ms = 2.;
        capture.observe(&sounds, 4., true);
        assert!(capture.take_starts().is_empty());
    }
    #[test]
    fn overlapping_instances_survive_batches_without_replaying_existing_voices() {
        let mut capture = AudioCapture::default();
        let instance = SoundInstance {
            source: 1,
            sound: Sound {
                file: b"Hit_Wood_Stone.wav".to_vec(),
                playing: true,
                gain: 0.4,
                pitch: 1.2,
                ..Default::default()
            },
            background: true,
            attached: None,
            position: [0.; 3],
            direction: [0.; 3],
            age_ms: 0.,
        };
        let mut live = vec![instance.clone()];
        capture.observe_instances(&live, 4., true);
        live.push(instance.clone());
        capture.observe_instances(&live, 0., true);
        for i in &mut live {
            i.age_ms += 4.;
        }
        capture.observe_instances(&live, 4., true);
        capture.observe_instances(&[], 4., true);
        let voices = capture.take_instances();
        assert_eq!(voices.len(), 2);
        assert!(voices.iter().all(|s| s.gain == 0.4 && s.pitch == 1.2));
        capture.observe_instances(&[instance.clone()], 4., false);
        capture.observe_instances(&[instance.clone()], 0., true);
        assert!(
            capture.take_instances().is_empty(),
            "seeking must stay silent"
        );
        capture.observe_instances(&[instance], 0.001, true);
        assert_eq!(
            capture.take_instances().len(),
            1,
            "a replacement at submillisecond dt is a new voice"
        );
    }
}
