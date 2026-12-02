//! Control of the current player ball from live or recorded frame input.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ControlBindings {
    pub ball: u32,
    pub camera: u32,
    pub strength: u32,
    pub keys: [u32; 5],
    pub drives: [Drive; 5],
    pub wake_handle: u32,
    pub lift_enabled: u32,
    pub lift_strength: u32,
    pub lift_sample: u32,
    pub lift_divisor: f32,
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct Drive {
    pub handle: u32,
    pub direction: [f32; 3],
}

impl ControlBindings {
    pub(crate) fn valid(&self, resource: &ballance_host::assets::scene::SceneResource) -> bool {
        let in_scene = |id: u32| (id as usize) < resource.objects.len();
        [
            self.ball,
            self.camera,
            self.strength,
            self.lift_enabled,
            self.lift_strength,
            self.lift_sample,
        ]
        .into_iter()
        .chain(self.keys)
        .all(|id| resource.parameters.entries.contains_key(&id))
            && in_scene(self.wake_handle)
            && self.drives.iter().all(|drive| {
                in_scene(drive.handle) && drive.direction.iter().all(|value| value.is_finite())
            })
            && self.lift_divisor.is_finite()
            && self.lift_divisor != 0.
    }
}

use crate::{Error, FrameInput, Result, host::Movement};
use crate::{host::Host, runtime::ActionHost};
use ballance_host::{
    assets::parameter::{FLOAT, Value},
    scene::parameters::ParameterView,
};

#[derive(Clone, Copy)]
struct ResolvedDriveHandles {
    drives: [u32; 5],
    ball: u32,
    camera: u32,
    strength: u32,
    lift_sample: u32,
    wake: u32,
}

#[derive(Clone)]
pub(crate) struct PlayerController {
    bindings: std::sync::Arc<ControlBindings>,
    resolved: Option<ResolvedDriveHandles>,
    key_revision: Option<u64>,
    keys: Option<[u8; 5]>,
    enabled: bool,
    lift_enabled: bool,
    held: u8,
}

impl PlayerController {
    pub(crate) fn new(bindings: std::sync::Arc<ControlBindings>) -> Self {
        Self {
            bindings,
            resolved: None,
            key_revision: None,
            keys: None,
            enabled: false,
            lift_enabled: false,
            held: 0,
        }
    }

    fn resolve_handles(
        &mut self,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<ResolvedDriveHandles> {
        if let Some(handles) = self.resolved {
            return Ok(handles);
        }
        let scene = game.scene.borrow();
        let def = &self.bindings;
        let handles = ResolvedDriveHandles {
            drives: [
                scene.resolve(game.key, def.drives[0].handle)?,
                scene.resolve(game.key, def.drives[1].handle)?,
                scene.resolve(game.key, def.drives[2].handle)?,
                scene.resolve(game.key, def.drives[3].handle)?,
                scene.resolve(game.key, def.drives[4].handle)?,
            ],
            ball: scene.resolve(game.key, def.ball)?,
            camera: scene.resolve(game.key, def.camera)?,
            strength: scene.resolve(game.key, def.strength)?,
            lift_sample: scene.resolve(game.key, def.lift_sample)?,
            wake: scene.resolve(game.key, def.wake_handle)?,
        };
        self.resolved = Some(handles);
        Ok(handles)
    }

    fn held_keys(&mut self, input: &dyn FrameInput, params: &ParameterView<'_>) -> Result<u8> {
        let revision = params.key_revision();
        if self.key_revision != Some(revision) {
            self.keys = params.stored_key_codes(&self.bindings.keys);
            self.key_revision = Some(revision);
        }
        let mut held = 0;
        for (index, &binding) in self.bindings.keys.iter().enumerate() {
            let key = match self.keys {
                Some(keys) => keys[index],
                None => u8::try_from(params.read_with(binding, Value::as_word)?)
                    .map_err(|_| Error("player key outside keyboard range".into()))?,
            };
            held |= u8::from(input.key_held(key)) << index;
        }
        Ok(held)
    }

    pub(crate) fn sample(
        &mut self,
        start: bool,
        stop: bool,
        input: &dyn FrameInput,
        params: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let held = if self.enabled || start {
            let count = self.bindings.keys.len() as u64;
            game.stats.key_polls += count;
            game.stats.bound_key_polls += count;
            self.held_keys(input, params)?
        } else {
            0
        };
        if self.enabled {
            let sampled = held & if self.lift_enabled { 31 } else { 15 };
            let mut edges = self.held ^ sampled;
            if edges != 0 {
                let handles = self.resolve_handles(game)?;
                let def = &self.bindings;
                while edges != 0 {
                    let i = edges.trailing_zeros() as usize;
                    edges &= edges - 1;
                    game.drive(def, handles, i, sampled & (1 << i) != 0, params)?;
                }
            }
            self.held = sampled;
        }
        if start {
            self.enabled = true;
            self.lift_enabled = params.read_with(self.bindings.lift_enabled, Value::boolean)?;
            self.held = held & if self.lift_enabled { 31 } else { 15 };
            if self.held != 0 {
                let handles = self.resolve_handles(game)?;
                let def = &self.bindings;
                // Re-enabling with keys already down reinstates their forces.
                for i in [4, 0, 1, 2, 3] {
                    if self.held & (1 << i) != 0 {
                        game.drive(def, handles, i, true, params)?;
                    }
                }
            }
        }
        if stop {
            self.enabled = false;
            self.held = 0;
            let handles = self.resolve_handles(game)?;
            let def = &self.bindings;
            for i in (0..def.drives.len()).rev() {
                game.drive(def, handles, i, false, params)?;
            }
        }
        Ok(self.enabled)
    }
}

impl<H: Host> ActionHost<'_, H> {
    fn drive(
        &mut self,
        def: &ControlBindings,
        handles: ResolvedDriveHandles,
        index: usize,
        on: bool,
        params: &mut ParameterView<'_>,
    ) -> Result<()> {
        let drive = def.drives[index];
        let handle = handles.drives[index];
        let ball = handles.ball;
        let wake = handles.wake;
        let command = if on {
            let strength = if index == 4 {
                let strength =
                    params.read_with(def.lift_strength, Value::float)? / def.lift_divisor;
                params.write(def.lift_sample, Value::real(FLOAT, strength))?;
                handles.lift_sample
            } else {
                handles.strength
            };
            Movement::Push {
                handle,
                ball,
                camera: handles.camera,
                strength,
                direction: drive.direction,
            }
        } else {
            Movement::Release { handle }
        };
        self.host.movement(command, self.scene, self.parameters)?;
        self.host.movement(
            Movement::Wake { handle: wake, ball },
            self.scene,
            self.parameters,
        )
    }
}

/// User key assignments, ball strength and the clock setting used by the tutorial.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InputSettings {
    pub controller: u32,
    pub keyboard: u32,
    pub ball_types: u32,
    pub ball: u32,
    pub options: u32,
    pub game_settings: u32,
    pub current_level: u32,
    pub keys: [u32; 6],
    pub camera_turn: [u32; 2],
    pub force: u32,
    pub freeze: u32,
    pub gravity: [f32; 3],
    pub time_factors: [f32; 2],
}
impl InputSettings {
    pub(crate) fn valid(&self, scene: &ballance_host::assets::scene::SceneResource) -> bool {
        scene.tables.contains_key(&self.current_level)
            && [
                self.keyboard,
                self.ball_types,
                self.ball,
                self.options,
                self.game_settings,
                self.force,
                self.freeze,
            ]
            .into_iter()
            .chain(self.keys)
            .chain(self.camera_turn)
            .all(|id| scene.parameters.entries.contains_key(&id))
            && self
                .gravity
                .iter()
                .chain(&self.time_factors)
                .all(|n| n.is_finite())
            && self.time_factors.iter().all(|n| *n >= 0.)
    }
    pub(crate) fn refresh(
        &self,
        owner: u32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let r = game.context();
        let scene = r.scene.borrow();
        let table = |slot| -> Result<_> {
            Ok(p.read_with(slot, Value::object_id)?
                .and_then(|id| scene.tables.get(&id)))
        };
        let (Some(keys), Some(types), Some(options), Some(settings)) = (
            table(self.keyboard)?,
            table(self.ball_types)?,
            table(self.options)?,
            table(self.game_settings)?,
        ) else {
            return Ok(());
        };
        if keys.rows.is_empty() {
            return Ok(());
        }
        for (col, out) in self.keys.iter().enumerate() {
            if let Some(v) = keys.cell_value(0, col as i32, game.parameters)? {
                p.write(*out, v)?;
            }
        }
        let name = p
            .read_with(self.ball, Value::object_id)?
            .and_then(|id| scene.object(id).ok())
            .map_or(&[][..], |o| o.name.as_slice());
        let Some(row) =
            types.find_row(types.key_column, 1, &Value::text(name), 0, game.parameters)?
        else {
            return Ok(());
        };
        if let Some(strength) = types.cell_value(row as i32, 7, game.parameters)? {
            p.write(self.force, strength)?;
        }
        let Some(reverse) = options.cell_value(0, 8, game.parameters)? else {
            return Ok(());
        };
        let [left, right] = [p.read(self.keys[2])?, p.read(self.keys[3])?];
        let directions = if reverse.as_int()? != 0 {
            [right, left]
        } else {
            [left, right]
        };
        for (destination, value) in self.camera_turn.into_iter().zip(directions) {
            p.write(destination, value)?;
        }
        let level = scene.resolve(game.key, self.current_level)?;
        let Some(quest) = scene.tables[&level].cell_value(0, 0, game.parameters)? else {
            return Ok(());
        };
        let factor = if quest.as_int()? == 1 {
            let Some(tutorial) = settings.cell_value(0, 12, game.parameters)? else {
                return Ok(());
            };
            if tutorial.as_word()? != 0 {
                Some(self.time_factors[usize::from(!p.read_with(self.freeze, Value::boolean)?)])
            } else {
                None
            }
        } else {
            None
        };
        drop(scene);
        if let Some(factor) = factor {
            game.host.set_physics_globals(self.gravity, factor)?;
        }
        game.send_to(crate::Signal::Refresh, owner);
        Ok(())
    }
}
