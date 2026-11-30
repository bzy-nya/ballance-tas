//! The debug player's F1/F2 displays and optional F12 exit shortcut.
use crate::{FrameInput, Result, host::RuntimeContext};
use ballance_host::{
    assets::parameter::{COLOR, VECTOR2, Value},
    scene::SceneContext,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DebugLabel {
    pub position: [f32; 2],
    pub size: [f32; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Diagnostics {
    pub controller: u32,
    pub settings: u32,
    pub labels: [DebugLabel; 5],
    pub color: [f32; 4],
    pub font_size: i32,
}

#[derive(Clone, Default)]
pub(crate) struct DebugDisplay {
    sprites: Option<[u32; 5]>,
    pressed: [bool; 2],
    visible: [bool; 2],
    enable: bool,
    exit_armed: bool,
    refresh_ms: f32,
}

impl DebugDisplay {
    pub fn load(&mut self, d: &Diagnostics, r: &RuntimeContext<'_>) -> Result<()> {
        let owner = r.global(d.controller)?;
        let mut scene = r.scene.borrow_mut();
        let dynamic = scene.object(owner)?.dynamic;
        let mut sprites = [0; 5];
        for (id, label) in sprites.iter_mut().zip(&d.labels) {
            *id = scene.create(29, b"TextDisplay Sprite".to_vec(), r.resource, dynamic)?;
            let sprite = scene.object_mut(*id)?;
            sprite.hidden = true;
            sprite.properties.extend([
                ("homogeneous_coordinates".into(), Value::truth(false)),
                ("size_2d".into(), Value::floats(VECTOR2, label.size)),
                ("position_2d".into(), Value::floats(VECTOR2, label.position)),
                ("font_size".into(), Value::integer(d.font_size)),
                ("text_color".into(), Value::floats(COLOR, d.color)),
            ]);
        }
        self.sprites = Some(sprites);
        Ok(())
    }

    pub fn release(&mut self, scene: &mut SceneContext) {
        if let Some(sprites) = self.sprites.take() {
            scene.delete(&sprites.into());
        }
    }

    pub fn activate(&mut self, active: bool, reset: bool, scene: &mut SceneContext) {
        if reset || !active {
            self.visible = [false; 2];
            if let Some(ids) = self.sprites {
                for id in ids {
                    if let Ok(sprite) = scene.object_mut(id) {
                        sprite.hidden = true;
                    }
                }
            }
        }
        if reset {
            self.enable = true;
            self.pressed = [false; 2];
        }
    }

    pub fn advance(
        &mut self,
        d: &Diagnostics,
        input: &dyn FrameInput,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        if std::mem::take(&mut self.enable) {
            let settings = r.global(d.settings)?;
            self.exit_armed = r.scene.borrow().tables[&settings]
                .cell_value(0, 7, r.parameters)?
                .is_some_and(|v| v.as_word().is_ok_and(|word| word != 0));
        }
        if self.exit_armed && input.key_held(0x58) {
            r.scene.borrow_mut().request_exit();
            self.exit_armed = false;
        }
        let Some(sprites) = self.sprites else {
            return Ok(());
        };
        for (i, scan) in [0x3b, 0x3c].into_iter().enumerate() {
            let held = input.key_held(scan);
            if held && !self.pressed[i] {
                self.visible[i] = !self.visible[i];
                let group = if i == 0 { &sprites[..3] } else { &sprites[3..] };
                let mut scene = r.scene.borrow_mut();
                for &id in group {
                    scene.object_mut(id)?.hidden = !self.visible[i];
                }
                self.refresh_ms = 0.;
            }
            self.pressed[i] = held;
        }
        if !self.visible.contains(&true) {
            return Ok(());
        }
        self.refresh_ms -= input.delta_millis();
        if self.refresh_ms > 0. {
            return Ok(());
        }
        self.refresh_ms = 250.;
        let mut scene = r.scene.borrow_mut();
        if self.visible[0] {
            let mut objects = 0;
            let mut faces = 0;
            for mesh in scene
                .objects()
                .filter(|o| !o.hidden)
                .filter_map(|o| o.current_mesh)
            {
                if let Ok((mesh, _)) = scene.mesh(mesh) {
                    objects += 1;
                    faces += mesh.triangles.len();
                }
            }
            let dt = input.delta_millis();
            let fps = if dt > 0. { 1000. / dt } else { 0. };
            for (id, text) in sprites[..3].iter().zip([
                format!("Objects: {objects}"),
                format!("Faces: {faces}"),
                format!("FPS: {fps:.0}"),
            ]) {
                scene
                    .object_mut(*id)?
                    .properties
                    .insert("text".into(), Value::text(text));
            }
        }
        if self.visible[1] {
            let textures = scene.objects().filter(|o| o.class == 31).count();
            let memory = &scene.system.memory;
            let memory_text = format!(
                "Memory: {}%   Available: {} MB",
                memory.load_percent,
                memory.available_physical / (1024 * 1024)
            );
            for (id, text) in sprites[3..]
                .iter()
                .zip([format!("Textures: {textures}"), memory_text])
            {
                scene
                    .object_mut(*id)?
                    .properties
                    .insert("text".into(), Value::text(text));
            }
        }
        Ok(())
    }
}
