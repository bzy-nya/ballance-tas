//! Game sound cues, rolling on the three track surfaces and impact feedback.
use crate::{
    Result,
    host::{Host, Lifecycle},
    music::{play, stop},
    runtime::{ActionHost, Notification},
};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    rigid_body::ImpactFilter,
    scene::{SceneContext, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImpactCue {
    pub handle: u32,
    pub filter: ImpactFilter,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GameCues {
    pub life: u32,
    pub life_echo: u32,
    pub life_delay_ms: f32,
    pub ball_off: u32,
    pub checkpoint: u32,
    pub click: u32,
    pub load: u32,
    pub dong: u32,
    pub start: u32,
    pub highscore: u32,
    pub transform: u32,
    pub lightning: u32,
    pub thunder: u32,
}
impl GameCues {
    fn signals(&self) -> [(crate::Signal, u32); 11] {
        use crate::Signal;
        [
            (Signal::LifeUp, self.life),
            (Signal::BallOff, self.ball_off),
            (Signal::CheckpointReached, self.checkpoint),
            (Signal::MenuClick, self.click),
            (Signal::MenuLoad, self.load),
            (Signal::MenuDong, self.dong),
            (Signal::StartLevel, self.start),
            (Signal::MenuHighscore, self.highscore),
            (Signal::Trafo, self.transform),
            (Signal::BallLightning, self.lightning),
            (Signal::Thunder, self.thunder),
        ]
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoundEffects {
    pub owner: u32,
    pub controller: u32,
    pub level: u32,
    pub options: u32,
    pub ball_sounds: u32,
    pub gain_per_speed: f32,
    pub contact_handles: [u32; 2],
    pub contact_delays: [f32; 2],
    pub impacts: [ImpactCue; 4],
    pub flap: ImpactCue,
    pub flap_sound: Option<u32>,
    pub play_hits: bool,
    pub extra_start: Option<u32>,
    pub extra_hit: Option<u32>,
    pub resume_fade_ms: f32,
    pub cues: GameCues,
}
impl SoundEffects {
    pub fn handles(&self) -> impl Iterator<Item = u32> + '_ {
        self.contact_handles
            .into_iter()
            .chain(self.impacts.iter().map(|v| v.handle))
            .chain([self.flap.handle])
    }
    pub(crate) fn valid(&self, s: &SceneResource) -> bool {
        s.owners
            .get(&self.owner)
            .is_some_and(|o| o.scripts.contains(&self.controller))
            && s.tables.contains_key(&self.ball_sounds)
            && self.handles().all(|id| (id as usize) < s.objects.len())
            && [self.level, self.options, self.cues.life_echo]
                .into_iter()
                .chain(self.cues.signals().map(|(_, s)| s))
                .all(|id| s.parameters.entries.contains_key(&id))
            && [self.flap_sound, self.extra_start, self.extra_hit]
                .into_iter()
                .flatten()
                .all(|id| s.objects.get(id as usize).is_some_and(|o| o.class == 25))
    }
    pub(crate) fn notify(
        &self,
        slot: u32,
        event: Lifecycle,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if !self.handles().any(|id| id == slot) {
            return Ok(false);
        }
        if matches!(
            event,
            Lifecycle::Load
                | Lifecycle::Reset
                | Lifecycle::Delete
                | Lifecycle::Attach
                | Lifecycle::Deactivate
        ) {
            let live = game.context().global(slot)?;
            if self.contact_handles.contains(&slot) {
                game.host
                    .listen_roll_contacts(live, None, self.contact_delays)?;
            } else {
                game.host.listen_impacts(live, None)?;
            }
        }
        Ok(true)
    }
}

#[derive(Clone, Default)]
pub(crate) struct SoundState {
    pub active: bool,
    begin: bool,
    cached_owner: Option<u32>,
    start: Notification,
    nav_on: Notification,
    nav_off: Notification,
    monitoring_ball: bool,
    flaps_enabled: bool,
    current_ball: Option<u32>,
    paper: bool,
    rolling: bool,
    roll: [Option<u32>; 3],
    impacts: [Option<u32>; 4],
    last_position: [f32; 3],
    waiting_cues: Vec<u32>,
    life_echo: Option<f32>,
    resume_fade: Option<(f32, f32, u32)>,
}
fn object(p: &ParameterView<'_>, slot: u32) -> Result<Option<u32>> {
    p.read_with(slot, Value::object_id)
}
impl SoundState {
    pub fn receive(&mut self, kind: crate::Signal) -> bool {
        match kind {
            crate::Signal::StartLevel => self.start.receive(),
            crate::Signal::BallNavActivate => self.nav_on.receive(),
            crate::Signal::BallNavDeactivate => self.nav_off.receive(),
            _ => false,
        }
    }
    pub fn activate(
        &mut self,
        d: &SoundEffects,
        active: bool,
        reset: bool,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if reset || !active {
            for id in d.handles() {
                d.notify(id, Lifecycle::Deactivate, game)?;
            }
        }
        if reset {
            *self = Self {
                begin: true,
                ..Default::default()
            };
        }
        self.active = active;
        Ok(())
    }
    fn select_ball(
        &mut self,
        d: &SoundEffects,
        ball: Option<u32>,
        s: &SceneContext,
        key: &str,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.current_ball = ball;
        let Some(ball) = ball else { return Ok(()) };
        let name = &s.object(ball)?.name;
        let table = &s.tables[&s.resolve(key, d.ball_sounds)?];
        let Some(row) = table.find_row(0, 1, &Value::text(name), 0, game.parameters)? else {
            return Ok(());
        };
        let lookup = |col| -> Result<Option<u32>> {
            let Some(v) = table.cell_value(row as i32, col, game.parameters)? else {
                return Ok(None);
            };
            Ok(s.find_global(v.string()?, 25))
        };
        self.roll = [lookup(1)?, lookup(2)?, lookup(3)?];
        self.impacts = [lookup(4)?, lookup(5)?, lookup(6)?, lookup(7)?];
        self.paper = name == b"Ball_Paper";
        self.rolling = true;
        self.nav_on = Notification::Waiting;
        self.nav_off = Notification::Waiting;
        Ok(())
    }
    fn gain(&mut self, d: &SoundEffects, dt: f32, s: &mut SceneContext) -> Result<()> {
        let Some(ball) = self.current_ball.filter(|_| self.rolling) else {
            return Ok(());
        };
        let [x, y, z, _] = s.matrix(ball)?[3];
        let [px, py, pz] = self.last_position;
        let speed = ((x - px).powi(2) + (y - py).powi(2) + (z - pz).powi(2)).sqrt() * 1000.
            / if dt <= 0. { 1. } else { dt };
        self.last_position = [x, y, z];
        let gain = speed * d.gain_per_speed;
        let pitch = 0.5 + speed * 0.01;
        for id in self.roll.into_iter().flatten() {
            if let Some(sound) = s.sounds.get_mut(&id) {
                sound.gain = gain;
                sound.pitch = pitch;
            }
        }
        Ok(())
    }
    fn surface_feedback(
        &self,
        d: &SoundEffects,
        enabled: bool,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let r = game.context();
        let ball = self.current_ball.filter(|_| enabled);
        for cue in &d.impacts {
            game.host
                .listen_impacts(r.global(cue.handle)?, ball.map(|id| (id, cue.filter)))?;
        }
        if enabled {
            let handle = d.contact_handles[usize::from(!self.paper)];
            game.host
                .listen_roll_contacts(r.global(handle)?, ball, d.contact_delays)?;
        } else {
            for handle in d.contact_handles {
                game.host
                    .listen_roll_contacts(r.global(handle)?, None, d.contact_delays)?;
            }
        }
        Ok(())
    }
    fn collisions(&mut self, d: &SoundEffects, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let r = game.context();
        let mut s = r.scene.borrow_mut();
        // A single step can contact several surfaces. The game mixes their
        // impacts in wood, metal, dome and stone order.
        for i in [1, 2, 3, 0] {
            let cue = &d.impacts[i];
            if let Some((_, gain)) = game.host.take_impact(s.resolve(game.key, cue.handle)?)
                && d.play_hits
                && let Some(id) = self.impacts[i]
                && game.host.allow_sound_instance()
            {
                s.play_sound_instance(id, true, None, [0.; 3], [0., 0., 1.], 0., gain);
            }
        }
        if let Some((_, gain)) = game.host.take_impact(s.resolve(game.key, d.flap.handle)?)
            && let Some(cue) = d.flap_sound
            && game.host.allow_sound_instance()
        {
            let id = s.resolve(game.key, cue)?;
            s.play_sound_instance(
                id,
                true,
                None,
                [0.; 3],
                [0., 0., 1.],
                0.,
                crate::music::linear_volume(gain),
            );
        }
        for (i, handle) in d.contact_handles.into_iter().enumerate() {
            let changes = game.host.take_roll_contacts(s.resolve(game.key, handle)?);
            if changes.is_empty() {
                continue;
            }
            // A paper ball uses the same roll loop for stone, wood and metal.
            let mut begin = [false; 3];
            let mut end = [false; 3];
            for (surface, on) in changes {
                let surface = if i == 0 { 0 } else { surface };
                if on {
                    begin[surface] = true
                } else {
                    end[surface] = true
                }
            }
            for k in 0..3 {
                if begin[k] {
                    play(&mut s, self.roll[k], true);
                } else if end[k] {
                    stop(&mut s, self.roll[k], 0.);
                }
            }
        }
        Ok(())
    }
    pub fn advance(
        &mut self,
        d: &SoundEffects,
        dt: f32,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let r = game.context();
        let owner = match self.cached_owner {
            Some(id) => id,
            None => {
                let id = r.global(d.owner)?;
                self.cached_owner = Some(id);
                id
            }
        };
        if std::mem::take(&mut self.begin) {
            self.start = Notification::Waiting;
        }
        let start = self.start.take();
        if !start {
            self.start = Notification::Waiting;
        }
        let on = self.nav_on.take();
        let off = self.nav_off.take();
        let mut s = r.scene.borrow_mut();
        let messages = game.received(owner);
        let received = |kind: crate::Signal| messages.contains(&kind);
        for slot in self.waiting_cues.drain(..) {
            play(&mut s, object(p, slot)?, false);
        }
        for (kind, slot) in d.cues.signals() {
            if received(kind) {
                stop(&mut s, object(p, slot)?, 0.);
                self.waiting_cues.push(slot);
                if kind == crate::Signal::LifeUp {
                    stop(&mut s, object(p, d.cues.life_echo)?, 0.);
                    self.life_echo = Some(0.);
                }
            }
        }
        if let Some(t) = &mut self.life_echo {
            *t += dt;
            if *t >= d.cues.life_delay_ms {
                play(&mut s, object(p, d.cues.life_echo)?, false);
                self.life_echo = None;
            }
        }
        if received(crate::Signal::UnpauseLevel)
            && let Some(options) = object(p, d.options)?
            && let Some(music) = s.find_global(b"Music", 23)
            && let Some(v) = s.tables[&options].cell_value(0, 0, r.parameters)?
        {
            self.resume_fade = Some((0., v.float()?, music));
        }
        if let Some((t, from, group)) = &mut self.resume_fade {
            *t += dt;
            if *t > d.resume_fade_ms {
                self.resume_fade = None;
            } else {
                let gain = *from + (0. - *from) * (*t / d.resume_fade_ms);
                let tracks = s.object(*group)?.group.clone();
                for id in tracks {
                    if let Some(sound) = s.sounds.get_mut(&id) {
                        sound.gain = gain;
                    }
                }
            }
        }
        let hit = received(crate::Signal::ExtrapointPieces);
        let extra = received(crate::Signal::ExtrapointHit);
        let start_music = received(crate::Signal::StartMusic);
        let end_music = received(crate::Signal::EndMusic);
        self.flaps_enabled |= start;
        if self.flaps_enabled {
            let handle = s.resolve(game.key, d.flap.handle)?;
            if start_music
                && let Some(group) = s.find_global(b"Phys_FloorStopper", 23)
                && let Some(&flap) = s.object(group)?.group.first()
            {
                game.host
                    .listen_impacts(handle, Some((flap, d.flap.filter)))?;
            }
            if end_music {
                game.host.listen_impacts(handle, None)?;
            }
        }
        self.monitoring_ball |= start;
        if self.monitoring_ball
            && let Some(level) = object(p, d.level)?
            && let Some(v) = s.tables[&level].cell_value(0, 1, r.parameters)?
        {
            let ball = v.object_id()?;
            if start || ball != self.current_ball {
                self.select_ball(d, ball, &s, game.key, game)?;
            }
        }
        self.gain(d, dt, &mut s)?;
        drop(s);
        self.collisions(d, game)?;
        for cue in [d.extra_hit.filter(|_| hit), d.extra_start.filter(|_| extra)]
            .into_iter()
            .flatten()
        {
            if game.host.allow_sound_instance() {
                let mut scene = r.scene.borrow_mut();
                let id = scene.resolve(game.key, cue)?;
                scene.play_sound_instance(id, true, None, [0.; 3], [0., 0., 1.], 0., 1.);
            }
        }
        if on {
            self.surface_feedback(d, true, game)?;
        }
        if off {
            self.surface_feedback(d, false, game)?;
        }
        if self.rolling {
            if !on {
                self.nav_on = Notification::Waiting;
            }
            if !off {
                self.nav_off = Notification::Waiting;
            }
        }
        Ok(true)
    }
}

/// The loading screen opens one muted wave per frame and restores its mixer controls on the next.
#[derive(Clone, Default)]
pub(crate) struct SoundPreload(Option<(u32, [f32; 3])>);
impl SoundPreload {
    pub(crate) fn next(
        &mut self,
        scene: &mut ballance_host::scene::SceneContext,
        next: Option<u32>,
    ) {
        if let Some((id, [gain, pitch, pan])) = self.0.take() {
            crate::music::stop(scene, Some(id), 0.);
            if let Some(sound) = scene.sounds.get_mut(&id) {
                sound.gain = gain;
                sound.pitch = pitch;
                sound.pan = pan;
            }
        }
        if let Some(id) = next
            && let Some(sound) = scene.sounds.get_mut(&id)
        {
            self.0 = Some((id, [sound.gain, sound.pitch, sound.pan]));
            sound.gain = 0.;
            sound.pitch = 0.;
            sound.pan = 0.;
            crate::music::play(scene, Some(id), false);
        }
    }
}
