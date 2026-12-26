//! Own the desktop replay simulation and clock on the worker thread.
use ballance_tas::{
    player::{Player, Step},
    replay::startup_inputs,
    tas::Recording,
};
use ballance_client::gui::{
    PlaybackAction,
    replay::{Action, AudioCapture, Channel, Progress, ReplayEvents, Status, UpdateTimings},
};
use ballance_core::Result;
use std::{
    sync::mpsc::RecvTimeoutError,
    time::{Duration, Instant},
};

fn transport(player: &mut Player, action: Action<Recording>) -> Result<()> {
    match action {
        Action::Open { level, movie } => {
            player.stop();
            player.level = level;
            player.movie = movie;
        }
        Action::Edit {
            movie,
            first_change,
            target,
        } => {
            player.edit_movie(movie, first_change, target)?;
        }
        Action::Speed(speed) => player.speed = speed,
        Action::Transport(action) => match action {
            PlaybackAction::Level(level) => {
                player.stop();
                player.level = level;
            }
            PlaybackAction::Start if !player.has_simulation() || player.error.is_some() => {
                player.restart(true)?;
            }
            PlaybackAction::Start if player.ended() => {
                // Rewind via the pinned frame-0 keyframe when available instead of
                // clearing the keyframe cache and re-running startup from scratch.
                player.seek(0)?;
                player.playing = true;
            }
            PlaybackAction::Start => player.playing = true,
            PlaybackAction::Pause => player.pause(),
            PlaybackAction::Step => player.queue_step()?,
            PlaybackAction::Restart => player.restart(false)?,
            PlaybackAction::Seek(target) => player.seek(target)?,
            PlaybackAction::Home => {}
        },
    }
    Ok(())
}

pub(super) fn run(mut player: Player, channel: Channel<Recording>) {
    let commands = &channel.commands;
    let mut audio = AudioCapture::default();
    let mut last_update = Instant::now();
    let mut last_snapshot = last_update;
    let mut epoch = 0;
    let mut movie_epoch = 0;
    let mut startup = startup_inputs();
    loop {
        let command = match player.replay_wait() {
            Some(wait) => match commands.recv_timeout(wait.saturating_sub(last_update.elapsed())) {
                Ok(command) => Some(command),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match commands.recv() {
                Ok(command) => Some(command),
                Err(_) => break,
            },
        };

        let mut publish = false;
        let mut transport_changed = false;
        for command in command.into_iter().chain(commands.try_iter()) {
            publish = true;
            transport_changed |= !matches!(command.action, Action::Speed(_));
            epoch = command.epoch;
            movie_epoch = command.movie_epoch;
            let generation = player.generation;
            if let Err(error) = transport(&mut player, command.action) {
                player.fail(error.to_string());
            }
            if generation != player.generation {
                startup = startup_inputs();
                audio.clear();
            } else if !player.playing {
                audio.mute();
            }
        }

        let now = Instant::now();
        let host_ms = if transport_changed {
            0.
        } else {
            (now - last_update).as_secs_f64() * 1000.
        };
        last_update = now;
        let mut timings = UpdateTimings::default();
        let mut events = Vec::new();
        let was_playing = player.playing;
        let step_budget = if player.starting || player.seek_target.is_some() {
            Duration::from_millis(12)
        } else {
            Duration::from_millis(4)
        };
        player.advance(
            host_ms,
            step_budget,
            || startup.next().map(|input| input.delta),
            Some(|step: Step<'_>| {
                let sim = step.simulation;
                timings.record_step(
                    step.completed_input.map(|cursor| cursor - 1),
                    step.elapsed,
                    sim.hooks().physics_elapsed(),
                );
                if let Some(cursor) = step.completed_input
                    && let Some(o) = sim.observation()
                    && !o.events.is_empty()
                {
                    events.push(ReplayEvents {
                        movie_epoch,
                        cursor,
                        events: o.events.clone(),
                    });
                }
                let audio_started = Instant::now();
                audio.observe_scene(
                    &sim.runtime_state().scene().borrow(),
                    step.delta_ms,
                    step.audible,
                );
                timings.record_audio(audio_started.elapsed());
            }),
        );
        if was_playing && !player.playing {
            audio.mute();
        }
        timings.pending_ms = player.pending_ms();

        // Commands and completed seeks publish immediately. While a seek or
        // startup replay is still in flight, publish progress only so the
        // viewport keeps the previous rendered frame instead of flashing
        // startup/preview or intermediate seek frames.
        let seeking = player.has_simulation()
            && player.error.is_none()
            && (player.starting || player.seek_target.is_some());
        let status = if publish
            || !player.needs_update()
            || last_snapshot.elapsed() >= Duration::from_secs_f64(1. / 120.)
        {
            last_snapshot = Instant::now();
            let progress = Progress {
                playing: player.playing,
                starting: player.starting,
                stepping: player.stepping(),
                cursor: player.cursor,
                seek_target: player.seek_target,
                error: player.error.clone(),
                timings,
            };
            if seeking {
                Some(Status::capture_progress(epoch, progress))
            } else {
                Some(Status::capture(epoch, progress, player.simulation.as_ref()))
            }
        } else {
            None
        };
        channel.publish(epoch, status, events, &mut audio);
    }
}
