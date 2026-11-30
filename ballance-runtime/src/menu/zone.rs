//! The Twilight Zone portal in the level selector.
use super::Menu;
use crate::{FrameInput, Result, host::Host, runtime::ActionHost};
use ballance_host::{
    assets::{
        curve::Curve,
        parameter::{COLOR, Value},
        scene::SceneResource,
    },
    scene::{SceneContext, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortalFade {
    pub duration_ms: f32,
    pub curve: Curve,
    pub colors: [[f32; 4]; 2],
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Portal {
    pub controller: u32,
    pub curtain: u32,
    pub curtain_material: u32,
    pub fades: [PortalFade; 3],
    pub enter_fog: [Value; 5],
    pub exit_fog: [Value; 5],
    pub emissive: [f32; 4],
    pub light: [f32; 4],
    pub picking: [[f32; 4]; 3],
    pub level: i32,
    pub loading_ms: f32,
}
impl Portal {
    pub(super) fn valid(&self, s: &SceneResource) -> bool {
        s.owners
            .values()
            .any(|o| o.scripts.contains(&self.controller))
            && s.objects
                .get(self.curtain as usize)
                .is_some_and(|o| o.class == 27)
            && s.objects
                .get(self.curtain_material as usize)
                .is_some_and(|o| o.class == 30)
            && self
                .fades
                .iter()
                .all(|f| f.duration_ms.is_finite() && f.duration_ms > 0. && f.curve.0.len() >= 2)
            && self.loading_ms.is_finite()
            && self.loading_ms >= 0.
            && self.level > 0
    }
}
#[derive(Clone, Copy, Default)]
enum Phase {
    #[default]
    Opening,
    Reveal(f32),
    Pick,
    Cover(f32),
    Return(f32),
    Load(u8, f32),
    Closed,
}
#[derive(Clone, Default)]
pub(super) struct PortalState {
    pub active: bool,
    phase: Phase,
    hovered: Option<bool>,
    enter_level: bool,
    escape: bool,
    down: bool,
    group: Option<u32>,
    portal: Option<u32>,
    surface: Option<u32>,
    pick: Option<u32>,
    materials: Option<u32>,
    light: Option<u32>,
    scripts: [Option<u32>; 3],
}
fn color(s: &mut SceneContext, id: Option<u32>, property: &str, color: [f32; 4]) -> Result<()> {
    if let Some(id) = id {
        s.object_mut(id)?
            .properties
            .insert(property.into(), Value::floats(COLOR, color));
    }
    Ok(())
}
impl PortalState {
    pub(super) fn activate(&mut self, active: bool, reset: bool) {
        if reset {
            *self = Self::default();
        }
        self.active = active;
    }
    fn lighting(&self, d: &Portal, enter: bool, s: &mut SceneContext) -> Result<()> {
        if let Some(group) = self.materials {
            for id in s.object(group)?.group.clone() {
                if enter {
                    color(s, Some(id), "emissive", d.emissive)?;
                } else {
                    s.restore_initial(id)?;
                }
            }
        }
        if let Some(id) = self.light {
            if enter {
                color(s, Some(id), "light_color", d.light)?;
            } else {
                s.restore_initial(id)?;
            }
        }
        if let Some(id) = self.portal {
            s.set_visibility(id, enter, true)?;
        }
        let fog = if enter { &d.enter_fog } else { &d.exit_fog };
        for (name, v) in [
            "fog_mode",
            "fog_start",
            "fog_end",
            "fog_density",
            "fog_color",
        ]
        .iter()
        .zip(fog)
        {
            s.environment.insert((*name).into(), v.clone());
        }
        Ok(())
    }
    pub(super) fn advance(
        &mut self,
        menu: &Menu,
        input: &dyn FrameInput,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let d = &menu.zone;
        let ctx = game.context();
        let key = game.key;
        let mut s = ctx.scene.borrow_mut();
        let own = s.resolve(key, d.controller)?;
        let sender = s.script_owner(own);
        let message = |dest: Option<u32>, kind: crate::Signal| {
            dest.map(|to| crate::DispatchedSignal::single(kind, to))
        };
        let sounds = p.read_with(menu.navigation.sounds, Value::object_id)?;
        let curtain = s.resolve(key, d.curtain)?;
        let material = s.resolve(key, d.curtain_material)?;
        let bg = s.resolve(key, menu.navigation.home.background)?;
        let dt = input.delta_millis();
        if matches!(self.phase, Phase::Opening) {
            let track = s.find_global(b"Music_thunder", 24);
            crate::music::play(&mut s, track, false);
            color(&mut s, Some(material), "diffuse", d.fades[0].colors[0])?;
            s.set_visibility(curtain, true, false)?;
            s.set_visibility(bg, false, false)?;
            self.group = s.find_global(b"All_MenuLevel", 23);
            self.materials = s.find_global(b"MaterialEmissiveColor", 23);
            self.light = s.find_global(b"Light_Ingame", 38);
            self.surface = s.find_global(b"I_Zone_SuDu_Aussen", 30);
            self.pick = s.find_global(b"I_Zone_SuDu_Pick", 33);
            self.portal = s.find_global(b"I_Zone_SuDu_Innen", 33);
            let emitters = [
                self.portal,
                s.find_global(b"I_Zone_SuDu_ParticleA", 33),
                s.find_global(b"I_Zone_SuDu_ParticleB", 33),
            ];
            self.scripts =
                emitters.map(|id| id.and_then(|id| s.object(id).ok()?.scripts.first().copied()));
            self.lighting(d, true, &mut s)?;
            drop(s);
            if let Some(m) = message(sounds, crate::Signal::Thunder) {
                game.send_signal(m);
            }
            if let Some(m) = message(self.group, crate::Signal::EnterZone) {
                game.send_signal(m);
            }
            for id in self.scripts.into_iter().flatten() {
                game.request(id, true, true, true)?;
            }
            self.phase = Phase::Reveal(0.);
            s = ctx.scene.borrow_mut();
        }
        if matches!(self.phase, Phase::Pick) {
            let hover = s
                .screen_raycast(s.mouse_position.map(f32::trunc))?
                .is_some_and(|h| Some(h.object) == self.pick);
            if self.hovered != Some(hover) {
                color(
                    &mut s,
                    self.surface,
                    "emissive",
                    d.picking[usize::from(hover)],
                )?;
            }
            let esc = input.key_held(1);
            let down = input.mouse_button(0);
            let leave = esc && !self.escape && self.hovered.is_some();
            let clicked = down && !self.down && hover;
            self.hovered = Some(hover);
            self.escape = esc;
            self.down = down;
            if !leave && !clicked {
                return Ok(true);
            }
            self.enter_level = clicked && !leave;
            color(&mut s, self.surface, "emissive", d.picking[2])?;
            if let Some(m) = message(sounds, crate::Signal::MenuClick) {
                game.send_signal(m);
            }
            s.set_visibility(curtain, true, false)?;
            self.phase = Phase::Cover(0.);
        }
        if let Phase::Load(frames, t) = self.phase {
            if frames > 1 {
                self.phase = Phase::Load(frames - 1, 0.);
                return Ok(true);
            }
            if t + dt < d.loading_ms {
                self.phase = Phase::Load(0, t + dt);
                return Ok(true);
            }
            s.set_visibility(curtain, false, false)?;
            self.phase = Phase::Closed;
        }
        let fade = match self.phase {
            Phase::Reveal(t) => Some((0, t)),
            Phase::Cover(t) => Some((1, t)),
            Phase::Return(t) => Some((2, t)),
            _ => None,
        };
        if let Some((i, t)) = fade {
            let f = &d.fades[i];
            let t = t + dt;
            if t <= f.duration_ms {
                let v = f.curve.y(t / f.duration_ms);
                color(
                    &mut s,
                    Some(material),
                    "diffuse",
                    std::array::from_fn(|i| f.colors[0][i] + (f.colors[1][i] - f.colors[0][i]) * v),
                )?;
                self.phase = [Phase::Reveal(t), Phase::Cover(t), Phase::Return(t)][i];
                return Ok(true);
            }
            match i {
                0 => {
                    s.set_visibility(curtain, false, false)?;
                    self.phase = Phase::Pick;
                }
                1 => {
                    self.lighting(d, false, &mut s)?;
                    if let Some(m) = message(self.group, crate::Signal::ExitZone) {
                        game.send_signal(m);
                    }
                    let home = s.resolve(key, menu.navigation.home.controller)?;
                    if self.enter_level {
                        menu.select_level(d.level, sender, &mut s, p, game)?;
                        self.phase = Phase::Load(3, 0.);
                    } else {
                        s.set_visibility(bg, true, false)?;
                        self.phase = Phase::Return(0.);
                    }
                    drop(s);
                    for id in self.scripts.into_iter().flatten() {
                        game.request(id, false, false, false)?;
                    }
                    if !self.enter_level {
                        game.request(home, true, true, true)?;
                    }
                    return Ok(true);
                }
                _ => {
                    s.set_visibility(curtain, false, false)?;
                    self.phase = Phase::Closed;
                }
            }
        }
        if matches!(self.phase, Phase::Closed) {
            drop(s);
            game.request(own, false, false, false)?;
        }
        Ok(true)
    }
}
