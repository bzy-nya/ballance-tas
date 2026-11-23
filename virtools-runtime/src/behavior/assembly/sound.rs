use super::{Assembly, Call, Command, SceneResource, SoundPreload};
use ballance_runtime::effect::Effect;

pub(super) fn lower(scene: &SceneResource, assembly: &mut Assembly) {
    if let Some((frame, offset, preload)) = sound_loop(scene, &assembly.frames) {
        assembly.frames.truncate(frame + 1);
        assembly.frames[frame].truncate(offset);
        assembly.sound_preload = Some(preload);
    }
}

fn sound_loop(
    scene: &SceneResource,
    frames: &[Vec<Command>],
) -> Option<(usize, usize, SoundPreload)> {
    // Preload Sound -> Preload iterates a group assembled from the live
    // context. Intro and desktop startup can have different sound counts.
    let preload = scene.find(b"Preload Sound", 8).ok()?;
    let loop_scope = scene.find(b"Preload", 8).ok()?;
    if !scene.graph.behaviors[&preload]
        .children
        .contains(&loop_scope)
    {
        return None;
    }
    let group = |command: &Command| match *command {
        Command::SelectMember {
            selection,
            index,
            present: Some(present),
        } if selection.group
            && scene.graph.behaviors[&loop_scope]
                .children
                .contains(&selection.binding) =>
        {
            Some((selection, index, present))
        }
        _ => None,
    };
    let split = |frame: &[Command]| {
        frame
            .iter()
            .position(|operation| group(operation).is_some())
    };
    let (frame, start_offset) = frames
        .iter()
        .enumerate()
        .find_map(|(i, frame)| Some((i, split(frame)?)))?;
    let first = &frames[frame];
    let (sounds, 0, true) = group(&first[start_offset])? else {
        return None;
    };
    let start = calls(&first[start_offset + 1..])?;
    let stop = frames.get(frame + 1)?;
    let stop_offset = split(stop)?;
    let stop = calls(&stop[..stop_offset])?;
    if !matches!(start.last(), Some(Call(_, Effect::WavePlayer, 1, _)))
        || !matches!(stop.first(), Some(Call(_, Effect::WavePlayer, 2, _)))
    {
        return None;
    }
    let mut tail = frames[frame + 1..].iter().peekable();
    let mut expected_index = 1;
    while let Some(frame_commands) = tail.next() {
        let offset = split(frame_commands)?;
        let (selection, index, present) = group(&frame_commands[offset])?;
        if selection != sounds
            || index != expected_index
            || calls(&frame_commands[..offset])? != stop
        {
            return None;
        }
        let suffix = calls(&frame_commands[offset + 1..])?;
        if !present && tail.peek().is_none() {
            return Some((
                frame,
                start_offset,
                SoundPreload {
                    sounds,
                    start,
                    stop,
                    finish: suffix,
                },
            ));
        }
        if !present || suffix != start {
            return None;
        }
        expected_index += 1;
    }
    None
}

fn calls(operations: &[Command]) -> Option<Vec<Call>> {
    operations
        .iter()
        .map(|operation| match *operation {
            Command::Call(call) => Some(call),
            _ => None,
        })
        .collect()
}
