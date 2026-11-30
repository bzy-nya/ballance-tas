//! The follow camera moves in two stages. The orientation frame also sets the axes for ball input.
use crate::{FrameInput, Result};
use ballance_host::{
    assets::parameter::Value,
    scene::{self, Matrix, SceneContext, parameters::ParameterView},
};

#[derive(Default, Clone)]
pub(super) struct Camera {
    old_target: Option<[f32; 3]>,
    old_camera: Option<[f32; 3]>,
    turn: Option<(f32, f32)>,
    finish_turn: bool,
    pub enabled: bool,
    modifier: bool,
    up: bool,
    arrows: [bool; 2],
    arrows_armed: bool,
    cached_handles: Option<CameraHandles>,
    key_revision: Option<u64>,
    cached_keys: Option<[u8; 4]>,
}

#[derive(Clone, Copy)]
struct CameraHandles {
    camera: Option<u32>,
    position: Option<u32>,
    target: Option<u32>,
    orient: Option<u32>,
    reference: Option<u32>,
}

pub(super) fn follow(
    scene: &mut SceneContext,
    entity: u32,
    target: u32,
    old: &mut Option<[f32; 3]>,
    frame: Option<u32>,
    force: [f32; 3],
    damping: [f32; 3],
    offset: [f32; 3],
    dt: f32,
) -> Result<()> {
    let reference = frame
        .map(|id| scene.matrix(id).map(|m| (id, m)))
        .transpose()?;
    let inverse = reference
        .map(|(id, m)| scene.cached_matrix_inverse(id, m))
        .transpose()?;
    let pos = |m: Matrix| {
        let p = [m[3][0], m[3][1], m[3][2]];
        inverse.map_or(p, |m| scene::point(m, p))
    };
    let mut m = scene.matrix(entity)?;
    let current = pos(m);
    let Some(previous) = old.replace(current) else {
        return Ok(());
    };
    let destination = pos(scene.matrix(target)?);
    let factor = f64::from(dt) * f64::from(0.001f32);
    let next = std::array::from_fn(|i| {
        let gain = (factor * f64::from(force[i])) as f32;
        ((f64::from(destination[i] - current[i]) - f64::from(offset[i])) * f64::from(gain)
            + f64::from(current[i] - previous[i]) * f64::from(damping[i])
            + f64::from(current[i])) as f32
    });
    let next = reference.map_or(next, |(_, m)| scene::point(m, next));
    m[3][..3].copy_from_slice(&next);
    scene.set_matrix(entity, m, true)
}
impl Camera {
    pub fn reset_follow(&mut self) {
        self.old_target = None;
        self.old_camera = None;
    }
    pub fn update(
        &mut self,
        scene: &mut SceneContext,
        input: &dyn FrameInput,
        p: &ParameterView<'_>,
        d: &super::LevelGameplay,
        ball_frame: u32,
    ) -> Result<(bool, bool, bool)> {
        let handles = match self.cached_handles {
            Some(h) => h,
            None => {
                let h = CameraHandles {
                    camera: p.read_with(d.events.camera, Value::object_id)?,
                    position: p.read_with(d.events.camera_frame, Value::object_id)?,
                    target: scene.find_global(b"Cam_Target", 33),
                    orient: scene.find_global(b"Cam_Orient", 33),
                    reference: scene.find_global(b"Cam_OrientRef", 33),
                };
                self.cached_handles = Some(h);
                h
            }
        };
        let camera = handles.camera;
        let position = handles.position;
        let target = handles.target;
        let key_ids = [
            d.controls.keys[4],
            d.controls.keys[5],
            d.controls.camera_turn[0],
            d.controls.camera_turn[1],
        ];
        let revision = p.key_revision();
        if self.key_revision != Some(revision) {
            self.cached_keys = p.stored_key_codes(&key_ids);
            self.key_revision = Some(revision);
        }
        let key = |slot: usize| -> Result<bool> {
            let code = match self.cached_keys {
                Some(keys) => keys[slot],
                None => p.read_with(key_ids[slot], Value::as_word)? as u8,
            };
            Ok(input.key_held(code))
        };
        let modifier = self.enabled && key(0)?;
        self.up = self.enabled && key(1)?;
        let arrows = [key(2)?, key(3)?];
        let changed = modifier != self.modifier;
        let orient = handles.orient;
        let reference = handles.reference;
        let mut turned = false;
        if let (Some(orient), Some(reference)) = (orient, reference) {
            if std::mem::take(&mut self.finish_turn) {
                apply_yaw(scene, reference, orient, 0., false)?;
                turned = true;
            }
            if changed || turned {
                self.arrows_armed = modifier;
            }
            if modifier && self.arrows_armed {
                // Holding both arrows when entering camera mode selects right. Once
                // the mode is active, simultaneous arrow presses select left.
                let priority = if changed { [1, 0] } else { [0, 1] };
                if let Some(i) = priority
                    .into_iter()
                    .find(|&i| arrows[i] && (!self.arrows[i] || changed))
                {
                    self.arrows_armed = false;
                    self.turn = Some((
                        0.,
                        if i == 0 {
                            std::f32::consts::FRAC_PI_2
                        } else {
                            -std::f32::consts::FRAC_PI_2
                        },
                    ));
                }
            }
            if let Some((time, ang)) = &mut self.turn {
                *time += input.delta_millis();
                let fraction = (*time / 250.).min(1.);
                apply_yaw(
                    scene,
                    orient,
                    reference,
                    *ang * d.ingame.turn_curve.y(fraction),
                    true,
                )?;
                if fraction >= 1. {
                    self.turn = None;
                    self.finish_turn = true;
                }
            }
        }
        self.arrows = arrows;
        self.modifier = modifier;
        if let (Some(target), Some(position), Some(camera)) = (target, position, camera) {
            let (height, force) = if self.up { (-50., 2.) } else { (0., 0.8) };
            // The camera samples the previous target position before the target follows the ball.
            follow(
                scene,
                camera,
                position,
                &mut self.old_camera,
                None,
                [5., force, 5.],
                [0.5, 0.3, 0.5],
                [0., height, 0.],
                input.delta_millis(),
            )?;
            follow(
                scene,
                target,
                ball_frame,
                &mut self.old_target,
                None,
                [10.; 3],
                [0.; 3],
                [0.; 3],
                input.delta_millis(),
            )?;
        }
        Ok((modifier, changed, turned))
    }
}

fn apply_yaw(
    scene: &mut SceneContext,
    target: u32,
    reference: u32,
    angle: f32,
    hierarchy: bool,
) -> Result<()> {
    let (c, s) = (f64::from(angle).cos() as f32, f64::from(angle).sin() as f32);
    let axes = [[c, 0., -s], [0., 1., 0.], [s, 0., c]];
    let matrix =
        scene::orientation_matrix(scene.matrix(target)?, axes, Some(scene.matrix(reference)?));
    scene.set_matrix(target, matrix, hierarchy)
}
