//! The projected shadow follows the current ball until the level or ball is released.
use crate::{Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{
        parameter::{COLOR, Value},
        scene::SceneResource,
    },
    scene::{RenderBinding, SceneContext, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Shadow {
    pub controller: u32,
    pub owner: u32,
    pub material_handle: u32,
    pub level: u32,
    pub texture: u32,
    pub size_scale: u32,
    pub maximum_height: u32,
}
impl Shadow {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        [self.owner, self.material_handle]
            .into_iter()
            .all(|id| (id as usize) < s.objects.len())
            && [
                self.level,
                self.texture,
                self.size_scale,
                self.maximum_height,
            ]
            .into_iter()
            .all(|id| s.parameters.entries.contains_key(&id))
    }
}

#[derive(Clone, Default)]
pub(super) struct ShadowState {
    pub active: bool,
    check_ball: bool,
    start: bool,
    requested: bool,
    cached_owner: Option<u32>,
    ball: Option<u32>,
    material: Option<u32>,
}
impl ShadowState {
    pub(super) fn clear(&mut self, d: &Shadow, s: &mut SceneContext, key: &str) -> Result<()> {
        s.render_bindings.remove(&(key.into(), d.material_handle));
        s.environment.remove(&format!(
            "simple_shadow:{}",
            s.resolve(key, d.material_handle)?
        ));
        if let Some(material) = self.material.take() {
            s.delete(&[material].into());
        }
        Ok(())
    }
    pub(super) fn activate(
        &mut self,
        d: &Shadow,
        active: bool,
        reset: bool,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<()> {
        self.active = active;
        if reset || !active {
            self.clear(d, &mut game.scene.borrow_mut(), game.key)?;
        }
        if reset {
            self.check_ball = true;
            self.requested = true;
            self.start = false;
            self.cached_owner = None;
            self.ball = None;
        }
        Ok(())
    }
    pub(super) fn advance(
        &mut self,
        d: &Shadow,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let first = std::mem::take(&mut self.requested);
        let owner = match self.cached_owner {
            Some(id) => id,
            None => {
                let id = game.context().global(d.owner)?;
                self.cached_owner = Some(id);
                id
            }
        };
        let mut stop = game
            .received(owner)
            .iter()
            .any(|s| matches!(s, crate::Signal::ResetLevel | crate::Signal::ExitLevel));
        if !first && !self.start && !stop && self.check_ball && game.progress.ready {
            self.ball = game.progress.active_ball;
            if self.ball.is_some() {
                return Ok(self.active);
            }
            self.check_ball = false;
            stop = true;
        }
        let key = game.key;
        let mut scene = game.scene.borrow_mut();
        if self.check_ball {
            if game.progress.ready {
                self.ball = game.progress.active_ball;
                if self.ball.is_none() {
                    self.check_ball = false;
                    stop = true;
                }
            } else {
                let table = p
                    .read_with(d.level, Value::object_id)?
                    .and_then(|id| scene.tables.get(&id));
                if let Some(table) = table
                    && let Some(value) = table.cell_value(0, 1, game.parameters)?
                {
                    self.ball = value.object_id()?;
                    if self.ball.is_none() {
                        self.check_ball = false;
                        stop = true;
                    }
                } else {
                    self.check_ball = false;
                }
            }
        }
        if !first && self.start {
            self.start = false;
            if let Some(ball) = self.ball
                && !stop
            {
                self.clear(d, &mut scene, key)?;
                let handle = scene.resolve(key, d.material_handle)?;
                let dynamic = scene.object(handle)?.dynamic;
                let material =
                    scene.create(30, b"TT_SimpleShadow Material".to_vec(), key, dynamic)?;
                let properties = &mut scene.object_mut(material)?.properties;
                for (property, color) in [
                    ("diffuse", [1.; 4]),
                    ("emissive", [1.; 4]),
                    ("specular", [0.; 4]),
                    ("ambient", [0.; 4]),
                ] {
                    properties.insert(property.into(), Value::floats(COLOR, color));
                }
                properties.insert("texture_address".into(), Value::integer(3));
                properties.insert("texture_blend".into(), Value::integer(2));
                self.material = Some(material);
                scene.environment.insert(
                    format!("simple_shadow:{handle}"),
                    Value::object([0x55ab12cd, 0x22ae6a8b], Some(material)),
                );
                if !scene.headless_presentation() {
                    let inputs = [d.texture, d.size_scale, d.maximum_height]
                        .into_iter()
                        .map(|c| scene.resolve(key, c))
                        .collect::<Result<_>>()?;
                    scene.render_bindings.insert(
                        (key.into(), d.material_handle),
                        RenderBinding {
                            target: ball,
                            proportional_text: None,
                            inputs,
                            outputs: vec![],
                            locals: vec![],
                            immediate: true,
                        },
                    );
                }
            }
        }
        if stop && self.material.is_some() {
            self.clear(d, &mut scene, key)?;
        }
        if first {
            self.start = true;
        }
        Ok(self.active)
    }
}
