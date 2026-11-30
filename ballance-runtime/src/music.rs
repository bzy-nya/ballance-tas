//! Ambient playlists, music volume transitions and the finale near the last checkpoint.
use crate::{
    Result,
    host::Host,
    mechanism::proximity::{DistanceRule, Sensor, Trigger},
    runtime::{ActionHost, Notification},
};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    scene::{SceneContext, media::WaveTimeline, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Playlist {
    pub tracks: [u32; 3],
    pub weights: [f32; 3],
    pub interval_ms: [f32; 2],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Music {
    pub owner: u32,
    pub controller: u32,
    pub level: u32,
    pub placements: u32,
    pub options: u32,
    pub group: u32,
    pub ambient: Playlist,
    pub theme: Playlist,
    pub theme_delay_ms: f32,
    pub fade_ms: [f32; 2],
    pub checkpoint_track: u32,
    pub finale_tracks: [u32; 2],
    pub last_level: i32,
    pub sensor: DistanceRule,
    pub respawn_ms: f32,
    pub checkpoint_fade_ms: f32,
    pub leave_fade_ms: f32,
    pub finish_fade_ms: f32,
}
impl Music {
    pub(crate) fn valid(&self, scene: &SceneResource) -> bool {
        scene
            .owners
            .get(&self.owner)
            .is_some_and(|o| o.scripts.contains(&self.controller))
            && [
                self.level,
                self.placements,
                self.options,
                self.group,
                self.checkpoint_track,
            ]
            .iter()
            .chain(&self.finale_tracks)
            .chain(&self.ambient.tracks)
            .chain(&self.theme.tracks)
            .all(|id| scene.parameters.entries.contains_key(id))
            && [&self.ambient, &self.theme].iter().all(|p| {
                p.weights.iter().all(|v| v.is_finite() && *v >= 0.)
                    && p.weights.iter().sum::<f32>() > 0.
                    && p.interval_ms[0] >= 0.
                    && p.interval_ms[1].is_finite()
                    && p.interval_ms[1] >= p.interval_ms[0]
            })
            && self.fade_ms.iter().all(|v| v.is_finite() && *v > 0.)
    }
}

fn object(parameters: &ParameterView<'_>, slot: u32) -> Result<Option<u32>> {
    parameters.read_with(slot, Value::object_id)
}

pub(crate) fn linear_volume(volume: f32) -> f32 {
    if volume > 1. {
        1.
    } else if volume > 0.01 {
        (50.0_f64.powf(f64::from(volume)) * 0.02) as f32
    } else {
        0.
    }
}
pub(crate) fn play(s: &mut SceneContext, track: Option<u32>, looping: bool) -> bool {
    let Some((source, clock, audible)) = track.and_then(|id| s.wave_transport(id)) else {
        return false;
    };
    *clock = WaveTimeline {
        playing: source.duration_ms > 0.,
        looping,
        ..Default::default()
    };
    if audible {
        source.set_timeline(*clock);
    }
    true
}

pub(crate) fn stop(s: &mut SceneContext, track: Option<u32>, fade: f32) {
    if let Some((source, clock, audible)) = track.and_then(|id| s.wave_transport(id)) {
        clock.paused = false;
        if fade == 0. {
            clock.playing = false;
        } else {
            clock.fade_out_ms = Some(fade);
        }
        if audible {
            source.set_timeline(*clock);
        }
    }
}

#[derive(Clone, Copy, Default)]
enum TrackState {
    #[default]
    Silent,
    ChooseDelay,
    Delay {
        elapsed: f32,
        duration: f32,
    },
    ChooseTrack,
    Playing,
}
#[derive(Clone, Default)]
struct Channel {
    state: TrackState,
    enabled: bool,
    selected: Option<u32>,
}
impl Channel {
    fn ready(&mut self, music_on: bool, scene: &mut SceneContext) {
        if self.enabled && music_on {
            stop(scene, self.selected, 0.);
            self.state = TrackState::ChooseTrack;
        } else {
            self.state = TrackState::ChooseDelay;
        }
    }

    fn advance(
        &mut self,
        playlist: &Playlist,
        dt: f32,
        music_on: bool,
        p: &ParameterView<'_>,
        s: &mut SceneContext,
    ) -> Result<()> {
        if matches!(self.state, TrackState::ChooseDelay) {
            let [lo, hi] = playlist.interval_ms;
            self.state = TrackState::Delay {
                elapsed: 0.,
                duration: lo + s.system.random() as f32 * (hi - lo) / 32767.,
            };
        }
        match &mut self.state {
            TrackState::Delay { elapsed, duration } => {
                *elapsed += dt;
                if *elapsed >= *duration {
                    self.ready(music_on, s);
                }
            }
            TrackState::ChooseTrack => {
                let draw = playlist.weights.iter().sum::<f32>() * s.system.random() as f32 / 32767.;
                let mut cumulative = 0.;
                let index = playlist
                    .weights
                    .iter()
                    .position(|&w| {
                        cumulative += w;
                        draw <= cumulative
                    })
                    .unwrap_or(2);
                self.selected = object(p, playlist.tracks[index])?;
                self.state = if play(s, self.selected, false) {
                    TrackState::Playing
                } else {
                    TrackState::Silent
                };
            }
            TrackState::Playing
                if self
                    .selected
                    .and_then(|id| s.wave_transport(id))
                    .is_some_and(|(_, t, _)| !t.playing) =>
            {
                self.state = TrackState::ChooseDelay;
            }
            _ => {}
        }
        Ok(())
    }

    fn disable(&mut self, scene: &mut SceneContext) {
        self.enabled = false;
        if self.selected.is_some() {
            stop(scene, self.selected, 0.);
            self.state = TrackState::ChooseDelay;
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct MusicState {
    pub active: bool,
    initialize: bool,
    cached_owner: Option<u32>,
    ambient: Channel,
    theme: Channel,
    music_on: bool,
    gain: f32,
    fade_in: Option<f32>,
    fade_out: Option<f32>,
    theme_delay: Option<f32>,
    last_checkpoint: Notification,
    ball_off: Notification,
    finish: Notification,
    player: Option<u32>,
    goal: Option<u32>,
    sensor: Sensor,
    monitoring: bool,
    initial_leave: bool,
    fade_after_play: Option<f32>,
    finale_next: Option<u32>,
    resume_after: Option<f32>,
}
impl MusicState {
    pub fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self {
                initialize: true,
                ..Default::default()
            };
        }
        self.active = active;
    }
    pub fn receive(&mut self, kind: crate::Signal) -> bool {
        match kind {
            crate::Signal::LastCheckpointReached => self.last_checkpoint.receive(),
            crate::Signal::LevelFinish => self.finish.receive(),
            crate::Signal::BallOff => self.ball_off.receive(),
            _ => false,
        }
    }

    fn start(
        &mut self,
        d: &Music,
        p: &ParameterView<'_>,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let scene = game.scene.borrow();
        let (Some(current), Some(placements)) = (object(p, d.level)?, object(p, d.placements)?)
        else {
            return Ok(false);
        };
        let Some(ball) = scene.tables[&current].cell_value(0, 2, game.parameters)? else {
            return Ok(false);
        };
        let placement = &scene.tables[&placements];
        let Some(row) =
            placement.find_row(1, 1, &Value::text(b"PE_Levelende"), 0, game.parameters)?
        else {
            return Ok(false);
        };
        self.player = ball.object_id()?;
        self.goal = placement
            .cell_value(row as i32, 3, game.parameters)?
            .map(|v| v.object_id())
            .transpose()?
            .flatten();
        self.theme_delay = Some(0.);
        self.ambient.enabled = true;
        self.ambient.state = TrackState::ChooseDelay;
        self.last_checkpoint = Notification::Waiting;
        Ok(true)
    }

    fn fade(
        &mut self,
        d: &Music,
        incoming: bool,
        dt: f32,
        group: Option<u32>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let elapsed = if incoming {
            &mut self.fade_in
        } else {
            &mut self.fade_out
        };
        let Some(t) = elapsed else { return Ok(()) };
        *t += dt;
        let duration = d.fade_ms[usize::from(!incoming)];
        if *t > duration {
            *elapsed = None;
            if !incoming {
                self.music_on = false;
            }
            return Ok(());
        }
        let (lo, hi) = if incoming {
            (0., self.gain)
        } else {
            (self.gain, 0.)
        };
        let gain = lo + (hi - lo) * (*t / duration);
        let mut s = game.scene.borrow_mut();
        if let Some(id) = group {
            let tracks = s.object(id)?.group.clone();
            game.stats.music_fade_tracks += tracks.len() as u64;
            for id in tracks {
                if let Some(sound) = s.sounds.get_mut(&id) {
                    sound.gain = gain;
                }
            }
        }
        game.stats.music_fade_batches += 1;
        Ok(())
    }

    pub fn advance(
        &mut self,
        d: &Music,
        dt: f32,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if std::mem::take(&mut self.initialize) && !self.start(d, p, game)? {
            self.active = false;
            return Ok(false);
        }
        let r = game.context();
        let owner = match self.cached_owner {
            Some(id) => id,
            None => {
                let id = r.global(d.owner)?;
                self.cached_owner = Some(id);
                id
            }
        };
        let received = game.received(owner);
        let start_music = received.contains(&crate::Signal::StartMusic);
        let end_music = received.contains(&crate::Signal::EndMusic);
        let last = self.last_checkpoint.take();
        let lost = self.ball_off.take();
        let finish = self.finish.take();
        {
            let mut scene = r.scene.borrow_mut();
            self.ambient
                .advance(&d.ambient, dt, self.music_on, p, &mut scene)?;
            self.theme
                .advance(&d.theme, dt, self.music_on, p, &mut scene)?;
        }
        let new_fade_out = end_music && self.fade_out.is_none();
        if start_music
            && let Some(options) = object(p, d.options)?
            && let Some(vol) = r.scene.borrow().tables[&options].cell_value(0, 0, r.parameters)?
        {
            let vol = vol.float()?;
            self.music_on = vol > 0.;
            if self.music_on {
                self.gain = linear_volume(vol);
                self.fade_in = Some(0.);
            }
        }
        if end_music {
            self.fade_out = Some(0.);
        }
        let group = object(p, d.group)?;
        // A newly requested fade runs immediately. A fade already in progress
        // still writes its gain later in this same frame.
        if new_fade_out {
            self.fade(d, false, dt, group, game)?;
        }
        self.fade(d, true, dt, group, game)?;
        if !new_fade_out {
            self.fade(d, false, dt, group, game)?;
        }
        let mut s = r.scene.borrow_mut();
        if let Some(elapsed) = &mut self.theme_delay {
            *elapsed += dt;
            if *elapsed >= d.theme_delay_ms {
                self.theme_delay = None;
                self.theme.enabled = true;
                self.theme.ready(self.music_on, &mut s);
            }
        }
        let track = object(p, d.checkpoint_track)?;
        if let Some(finale) = self.finale_next.take() {
            play(&mut s, Some(finale), false);
        }
        if let Some(fade) = self.fade_after_play.take() {
            stop(&mut s, track, fade);
        }
        let mut restart = false;
        if last {
            self.theme.disable(&mut s);
            self.ball_off = Notification::Waiting;
            self.initial_leave = true;
            self.monitoring = true;
            restart = true;
            play(&mut s, track, true);
            self.fade_after_play = Some(d.checkpoint_fade_ms);
        }
        if lost {
            self.resume_after = Some(0.);
            self.monitoring = false;
            self.finish = Notification::Unarmed;
        } else if self.ball_off == Notification::Unarmed
            && self.last_checkpoint == Notification::Unarmed
        {
            self.ball_off = Notification::Waiting;
        }
        if let Some(t) = &mut self.resume_after {
            *t += dt;
            if *t >= d.respawn_ms {
                self.resume_after = None;
                self.monitoring = true;
                restart = true;
            }
        }
        if self.monitoring
            && let (Some(goal), Some(ball)) = (self.goal, self.player)
        {
            let position = |id| {
                s.matrix(id).map(|m| {
                    let [x, y, z, _] = m[3];
                    [x, y, z]
                })
            };
            match self
                .sensor
                .tick(restart, d.sensor, || Ok((position(goal)?, position(ball)?)))?
            {
                Some(Trigger::Enter) => {
                    self.finish = Notification::Waiting;
                    play(&mut s, track, true);
                }
                Some(Trigger::Leave) => {
                    self.finish = Notification::Unarmed;
                    if !std::mem::take(&mut self.initial_leave) {
                        stop(&mut s, track, d.leave_fade_ms);
                    }
                }
                _ => {}
            }
        }
        if finish {
            play(&mut s, track, true);
            self.fade_after_play = Some(d.finish_fade_ms);
            if let Some(level) = object(p, d.level)?
                && let Some(v) = s.tables[&level].cell_value(0, 0, r.parameters)?
            {
                self.finale_next =
                    object(p, d.finale_tracks[usize::from(v.as_int()? >= d.last_level)])?;
                stop(&mut s, self.finale_next, 0.);
            }
        }
        Ok(true)
    }
}
