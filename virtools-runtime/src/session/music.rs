//! Apply one timed music-fade step to the bound group in a single action.
use super::*;

impl<R: Host> SessionRunner<'_, R> {
    pub(super) fn music_fade(
        &mut self,
        c: &mut BlockContext<'_>,
        gain: u32,
    ) -> Result<BlockResult> {
        let group = c.optional_input_with(0, Value::object_id)?.flatten();
        if let Some(group) = group {
            let members = self.scene.borrow().object(group)?.group.clone();
            if let Some(&last) = members.last() {
                let gain = c
                    .parameters
                    .read_with(gain, |v| v.as_word().map(f32::from_bits))?;
                let mut scene = self.scene.borrow_mut();
                for id in &members {
                    scene
                        .sounds
                        .get_mut(id)
                        .ok_or_else(|| Error("target is not a wave sound".into()))?
                        .gain = gain;
                }
                drop(scene);
                c.set_output(0, Value::object(c.output_value(0)?.guid, Some(last)))?;
                c.set_output(1, Value::integer((members.len() - 1) as i32))?;
            }
            self.resources.mechanism_stats.music_fade_tracks += members.len() as u64;
            c.consume_input(0)?;
        }
        self.resources.mechanism_stats.music_fade_batches += 1;
        c.activate_output(0)?;
        Ok(BlockResult::Done)
    }
}
