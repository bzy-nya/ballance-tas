//! Media control state without decoding pixels or producing audio.
use crate::behavior::Dispatch;
use crate::{
    Error, Result,
    assets::parameter::*,
    behavior::{BehaviorError, BlockContext, BlockResult},
    host::RuntimeContext,
};
use ballance_runtime::wave::WaveTimeline;
use ballance_runtime::effect::Effect;

fn movie_frames(bytes: &[u8]) -> Option<i32> {
    if bytes.get(..4)? != b"RIFF" || bytes.get(8..12)? != b"AVI " {
        return None;
    }
    fn chunks(mut bytes: &[u8]) -> Option<i32> {
        while bytes.len() >= 8 {
            let size = u32::from_le_bytes(bytes[4..8].try_into().ok()?) as usize;
            let data = bytes.get(8..8usize.checked_add(size)?)?;
            if &bytes[..4] == b"avih" {
                return i32::try_from(u32::from_le_bytes(data.get(16..20)?.try_into().ok()?))
                    .ok()
                    .filter(|n| *n > 0);
            }
            if &bytes[..4] == b"LIST" && data.get(..4)? == b"hdrl" {
                return chunks(&data[4..]);
            }
            bytes = bytes.get(8usize.checked_add(size)?.checked_add(size & 1)?..)?;
        }
        None
    }
    chunks(bytes.get(12..)?)
}
pub(super) fn execute(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<Option<BlockResult>> {
    match c.dispatch() {
        Dispatch::Native(Effect::PlaySoundInstance)
        | Dispatch::Legacy([0x00283a35, 0x38ef6b48], 0x10000) => {
            return crate::media::execute_play_minion(c, r, true).map(Some);
        }
        Dispatch::Native(Effect::ProximityVolumeControl)
        | Dispatch::Legacy([0x38571b61, 0x64cd2174], 0x10000) => {
            let active = if c.input_active(1)? {
                c.consume_input(1)?;
                false
            } else if c.input_active(0)? {
                c.consume_input(0)?;
                c.activate_output(0)?;
                true
            } else {
                c.local_value(0)?.boolean()?
            };
            c.set_local(0, Value::truth(active))?;
            let a = c
                .input_value(0)?
                .object_id()?
                .ok_or_else(|| Error("null volume reference".into()))?;
            let b = c
                .input_value(1)?
                .object_id()?
                .ok_or_else(|| Error("null volume object".into()))?;
            let near = c.input_value(2)?.float()?.powi(2);
            let far = c.input_value(3)?.float()?.powi(2);
            let Some(sound) = c.input_value(4)?.object_id()? else {
                return Ok(Some(BlockResult::Fault {
                    error: BehaviorError::Parameter,
                    retry: false,
                }));
            };
            let mut scene = r.scene.borrow_mut();
            let position = crate::context::point(
                crate::context::inverse(scene.matrix(a)?)?,
                scene.matrix(b)?[3][..3].try_into().unwrap(),
            );
            let distance = position.iter().map(|v| v * v).sum::<f32>();
            let range = far - near;
            let value = if range > 0.0 {
                if distance < far {
                    if distance > near {
                        1.0 - (distance - near) / range
                    } else {
                        1.0
                    }
                } else {
                    0.0
                }
            } else {
                if distance <= near { 1.0 } else { 0.0 }
            };
            scene
                .sounds
                .get_mut(&sound)
                .ok_or_else(|| Error("volume target is not a sound".into()))?
                .gain = if value > 1.0 {
                1.0
            } else if value >= 0.0 {
                50.0f32.powf(value) * 0.02
            } else {
                0.0
            };
            return Ok(Some(if active {
                BlockResult::ActivateNextFrame
            } else {
                c.activate_output(1)?;
                BlockResult::Done
            }));
        }
        Dispatch::Native(Effect::LinearVolume)
        | Dispatch::Legacy([0x09b335b3, 0x12d17cdc], 0x10000) => {
            let value = f64::from(
                c.optional_input_value(0)?
                    .map(|v| v.float())
                    .transpose()?
                    .unwrap_or(0.0),
            );
            let value = if value > 1.0 {
                1.0
            } else if value > 0.01 {
                50.0f64.powf(value) * 0.02
            } else {
                0.0
            };
            c.consume_input(0)?;
            c.set_output(0, Value::real(FLOAT, value as f32))?;
            c.activate_output(0)?;
        }
        Dispatch::Native(Effect::SoundLoad)
        | Dispatch::Legacy([0x02bc537c, 0x147c22e0], 0x10000) => {
            c.consume_input(0)?;
            let target = r.target(c)?;
            let file = c.input_value(0)?.string()?.to_vec();
            let mut scene = r.scene.borrow_mut();
            let bytes = scene.system.file(&file);
            let loaded = if let (Some(target), Some(bytes)) = (target, bytes) {
                let loaded = scene
                    .sounds
                    .get_mut(&target)
                    .is_some_and(|sound| sound.load_wave(file, &bytes));
                if loaded && let Some(timeline) = scene.wave_timelines.get_mut(&target) {
                    let looping = timeline.looping;
                    *timeline = WaveTimeline {
                        looping,
                        ..Default::default()
                    };
                }
                loaded
            } else {
                false
            };
            c.activate_output(usize::from(!loaded))?;
        }
        Dispatch::Native(Effect::TextureLoad)
        | Dispatch::Legacy([0x00e85ab1, 0x312a731c], 0x10000) => {
            c.consume_input(0)?;
            let target = r.target(c)?;
            let file = c.input_value(0)?.string()?.to_vec();
            let slot = c
                .optional_input_value(1)?
                .map(|v| v.as_int())
                .transpose()?
                .unwrap_or(0);
            let exists = r.scene.borrow().system.file(&file).is_some();
            if let Some(target) = target.filter(|_| exists && slot >= 0) {
                r.scene
                    .borrow_mut()
                    .object_mut(target)?
                    .properties
                    .insert(format!("texture_file:{slot}"), Value::text(&file));
                if !c.behavior.output_parameters.is_empty() {
                    c.set_output(0, Value::object(c.output_value(0)?.guid, Some(target)))?;
                }
                c.activate_output(0)?;
            } else {
                c.activate_output(1)?;
            }
        }
        Dispatch::Legacy([0x5bde0e45, 0x2e2107d5], 0x10000) => {
            return execute_wave(c, r, false).map(Some);
        }
        Dispatch::Native(
            Effect::VolumeControl
            | Effect::PitchControl
            | Effect::PanningControl
            | Effect::GetSoundProperties,
        )
        | Dispatch::Legacy(
            [0x33613f21, 0x776b185b]
            | [0x7b7c731e, 0x175b27a3]
            | [0x6a5f17af, 0x63480864]
            | [0x30fa6a70, 0x3b3f728a],
            0x10000,
        ) => {
            let guid = c.behavior.prototype.unwrap();
            let query = guid[0] == 0x30fa6a70;
            let old = !query
                && c.optional_input_value(0)?
                    .is_some_and(|v| v.guid == [0x4bf74e5e, 0x45f409ef]);
            let target = if old {
                c.input_value(0)?.object_id()?
            } else {
                r.target(c)?
            }
            .ok_or_else(|| Error("null sound target".into()))?;
            let value = if query {
                0.0
            } else {
                c.optional_input_value(usize::from(old))?
                    .map(|v| v.as_word().map(f32::from_bits))
                    .transpose()?
                    .unwrap_or(if guid[0] == 0x6a5f17af { 0.0 } else { 1.0 })
            };
            let mut scene = r.scene.borrow_mut();
            let sound = scene
                .sounds
                .get_mut(&target)
                .ok_or_else(|| Error("target is not a wave sound".into()))?;
            if query {
                for (i, value) in [sound.gain, sound.pitch, sound.pan].into_iter().enumerate() {
                    c.set_output(i, Value::real(FLOAT, value))?;
                }
            } else {
                match guid[0] {
                    0x33613f21 => sound.gain = value,
                    0x7b7c731e => sound.pitch = value,
                    _ => sound.pan = value,
                }
            }
            c.consume_input(0)?;
            c.activate_output(0)?;
        }
        Dispatch::Native(Effect::SetCurrentSlot)
        | Dispatch::Legacy([0xaaaa213a, 0xeaa8d52a], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: BehaviorError::Owner,
                    retry: false,
                }));
            };
            let slot = c.input_value(0)?.as_int()?;
            let mut scene = r.scene.borrow_mut();
            let object = scene.object(target)?;
            let count = if let Some(count) = object.properties.get("slot_count") {
                count.as_int()?
            } else {
                let resource = &scene.resources[&object.resource];
                resource
                    .source
                    .texture(object.local)?
                    .map_or(0, |texture| texture.files.len() as i32)
            };
            // CKBitmapData rejects out-of-range slots without changing the
            // current image. The block still emits Out on that path.
            if (0..count).contains(&slot) {
                scene
                    .object_mut(target)?
                    .properties
                    .insert("current_slot".into(), Value::integer(slot));
            }
        }
        Dispatch::Native(Effect::MovieLoad)
        | Dispatch::Legacy([0x798e26a9, 0x34e4169e], 0x10000) => {
            c.consume_input(0)?;
            let target = r.target(c)?;
            let file = c.input_value(0)?.string()?.to_vec();
            let count = r
                .scene
                .borrow()
                .system
                .file(&file)
                .and_then(|b| movie_frames(&b));
            if let (Some(target), Some(count)) = (target, count) {
                let mut scene = r.scene.borrow_mut();
                let texture = scene.object_mut(target)?;
                texture
                    .properties
                    .insert("slot_count".into(), Value::integer(count));
                texture
                    .properties
                    .insert("current_slot".into(), Value::integer(0));
                texture
                    .properties
                    .insert("movie_file".into(), Value::text(file));
                if !c.behavior.output_parameters.is_empty() {
                    c.set_output(0, Value::object(c.output_value(0)?.guid, Some(target)))?;
                }
                c.activate_output(0)?;
            } else {
                c.activate_output(1)?;
            }
        }
        Dispatch::Native(Effect::MoviePlayer)
        | Dispatch::Legacy([0x778d16d4, 0x1dd60060], 0x10000) => {
            if c.input_active(1)? {
                c.consume_input(1)?;
                return Ok(Some(BlockResult::Done));
            }
            let target = r
                .target(c)?
                .ok_or_else(|| Error("null movie texture".into()))?;
            let duration = c
                .optional_input_value(0)?
                .map(|v| {
                    if v.guid == INT {
                        v.as_int().map(|v| v as f32)
                    } else {
                        v.as_word().map(f32::from_bits)
                    }
                })
                .transpose()?
                .unwrap_or(5000.0);
            let capacity = r
                .scene
                .borrow()
                .object(target)?
                .properties
                .get("slot_count")
                .map(|v| v.as_int())
                .transpose()?
                .unwrap_or(1);
            if duration == 0.0 || capacity == 0 {
                return Ok(Some(BlockResult::Done));
            }
            if duration < 0.0 || !duration.is_finite() {
                return Err(Error("invalid movie duration".into()));
            }
            let slot = |v: Option<Value>| -> Result<i32> {
                let n = v.map(|v| v.as_int()).transpose()?.unwrap_or(0).max(0);
                Ok(if n > capacity - 1 { capacity } else { n })
            };
            let start = slot(c.optional_input_value(2)?)?;
            let end = slot(c.optional_input_value(3)?)?;
            let count = if start == 0 && end == 0 {
                capacity
            } else {
                (end - start).abs()
            };
            let factor = count as f32 / duration;
            let first = c.input_active(0)?;
            let (mut time, old) = if first {
                c.consume_input(0)?;
                (0.0, -1)
            } else {
                let t = c.local_value(0)?.float()?;
                (t + c.input.delta_millis(), (t * factor) as i32)
            };
            if time >= duration {
                c.activate_output(1)?;
                if !c
                    .optional_input_value(1)?
                    .map(|v| v.boolean())
                    .transpose()?
                    .unwrap_or(true)
                {
                    return Ok(Some(BlockResult::Done));
                }
                while time >= duration {
                    time -= duration;
                }
            }
            c.set_local(0, Value::real(FLOAT, time))?;
            let new = (time * factor) as i32;
            if new != old {
                let current = if start <= end {
                    start + new
                } else {
                    start - 1 - new
                };
                r.scene
                    .borrow_mut()
                    .object_mut(target)?
                    .properties
                    .insert("current_slot".into(), Value::integer(current));
                c.set_output(0, Value::integer(current))?;
                c.activate_output(0)?;
            }
            return Ok(Some(BlockResult::ActivateNextFrame));
        }
        _ => return Ok(None),
    }
    Ok(Some(BlockResult::Done))
}

pub(crate) fn execute_wave(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
    native_cue: bool,
) -> Result<BlockResult> {
    let old = c
        .optional_input_value(0)?
        .is_some_and(|v| v.guid == [0x4bf74e5e, 0x45f409ef]);
    let target = if old {
        c.input_value(0)?.object_id()?
    } else {
        r.target(c)?
    };
    let fault = BlockResult::Fault {
        error: BehaviorError::Parameter,
        retry: false,
    };
    let Some(target) = target else {
        return Ok(fault);
    };
    let play = c.input_active(0)?;
    let stop = c.input_active(1)?;
    let pause = !old && c.behavior.input_ports.len() > 2 && c.input_active(2)?;
    let looping = c
        .optional_input_value(if old { 3 } else { 2 })?
        .map(|v| v.boolean())
        .transpose()?
        .unwrap_or(false);
    let fade = c
        .optional_input_value(if old { 2 } else { 1 })?
        .map(|v| v.as_word().map(f32::from_bits))
        .transpose()?
        .unwrap_or(0.0);

    let mut scene = r.scene.borrow_mut();
    let scene = &mut *scene;
    let Some(sound) = scene.sounds.get_mut(&target) else {
        return Ok(fault);
    };
    let duration = sound.duration_ms;
    let visible = !native_cue || scene.wave_audio;
    let mut legacy_timeline;
    let timeline = if native_cue {
        scene
            .wave_timelines
            .entry(target)
            .or_insert_with(|| sound.timeline())
    } else {
        legacy_timeline = sound.timeline();
        &mut legacy_timeline
    };
    let result = if play {
        c.consume_input(0)?;
        *timeline = WaveTimeline {
            playing: duration > 0.0,
            looping,
            ..Default::default()
        };
        // This is a signal from the Play input. Deliver its original route
        // immediately, including gameplay actions that never wait for audio.
        c.activate_output(0)?;
        if old || looping {
            BlockResult::Done
        } else {
            BlockResult::ActivateNextFrame
        }
    } else {
        continue_wave(c, timeline, old, pause, stop, fade)?
    };
    if visible {
        sound.set_timeline(*timeline);
    }
    Ok(result)
}

fn continue_wave(
    c: &mut BlockContext<'_>,
    timeline: &mut WaveTimeline,
    old: bool,
    pause: bool,
    stop: bool,
    fade: f32,
) -> Result<BlockResult> {
    if pause {
        c.consume_input(2)?;
        c.activate_output(2)?;
        if timeline.playing && !timeline.paused {
            timeline.paused = true;
            return Ok(BlockResult::Done);
        }
        if timeline.paused {
            timeline.paused = false;
            timeline.playing = true;
            return Ok(BlockResult::ActivateNextFrame);
        }
    }
    if stop {
        c.consume_input(1)?;
        timeline.paused = false;
        if fade == 0.0 {
            timeline.playing = false;
            c.activate_output(if old { 0 } else { 1 })?;
            return Ok(BlockResult::Done);
        }
        timeline.fade_out_ms = Some(fade);
        if old {
            c.activate_output(0)?;
            return Ok(BlockResult::Done);
        }
        return Ok(BlockResult::ActivateNextFrame);
    }
    if !timeline.playing {
        c.activate_output(1)?;
        return Ok(BlockResult::Done);
    }
    Ok(BlockResult::ActivateNextFrame)
}
