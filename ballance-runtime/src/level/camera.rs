//! The follow camera moves in two stages. The orientation frame also sets the axes for ball input.
use crate::{FrameInput, Result};
use ballance_host::{
    assets::parameter::Value,
    scene::{self, Matrix, SceneContext, parameters::ParameterView, update_inverse_origin},
};

const TURN_MS: f32 = 250.;

#[derive(Default, Clone)]
pub(super) struct Camera {
    pub lossless_turns_264: bool,
    follow: CameraFollow,
    turn: Option<(f32, f32)>,
    finish_turn: bool,
    turn_axes: Option<Matrix>,
    snapped: bool,
    pub finished: bool,
    pub enabled: bool,
    modifier: bool,
    lift_waiting_for_press: bool,
    arrows: [bool; 2],
    arrows_armed: bool,
    cached_handles: Option<CameraHandles>,
    key_revision: Option<u64>,
    cached_keys: Option<[u8; 4]>,
}

#[derive(Default, Clone)]
struct CameraFollow {
    old_target: Option<[f32; 3]>,
    old_camera: Option<[f32; 3]>,
    target_inverse_cached: bool,
}

#[derive(Clone, Copy)]
struct CameraHandles {
    camera: Option<u32>,
    position: Option<u32>,
    target: Option<u32>,
    orient: Option<u32>,
    reference: Option<u32>,
}

#[inline]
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
    let pos = |p| inverse.map_or(p, |m| scene::point(m, p));
    let mut m = scene.matrix(entity)?;
    let current = pos([m[3][0], m[3][1], m[3][2]]);
    let Some(previous) = old.replace(current) else {
        return Ok(());
    };
    let destination = pos(scene.world_position(target)?);
    let factor = f64::from(dt) * f64::from(0.001f32);
    let next = std::array::from_fn(|i| {
        let gain = (factor * f64::from(force[i])) as f32;
        ((f64::from(destination[i] - current[i]) - f64::from(offset[i])) * f64::from(gain)
            + f64::from(current[i] - previous[i]) * f64::from(damping[i])
            + f64::from(current[i])) as f32
    });
    let next = reference.map_or(next, |(_, m)| scene::point(m, next));
    m[3][..3].copy_from_slice(&next);
    if frame.is_none() {
        scene.set_tracking_frame(entity, m)
    } else {
        scene.set_matrix(entity, m, true)
    }
}
impl Camera {
    pub fn set_navigation(&mut self, enabled: bool) {
        if enabled && !self.enabled {
            self.modifier = false;
        }
        if !enabled {
            self.arrows_armed = false;
        }
        self.enabled = enabled;
    }
    pub fn reset_follow(&mut self, scene: &SceneContext) -> Result<()> {
        // The first follow sample uses the newly restored hierarchy.
        let origin = |id| -> Result<_> {
            let [x, y, z, _] = scene.matrix(id)?[3];
            Ok([x, y, z])
        };
        self.follow.old_target = self
            .cached_handles
            .and_then(|h| h.target)
            .map(origin)
            .transpose()?;
        self.follow.old_camera = self
            .cached_handles
            .and_then(|h| h.camera)
            .map(origin)
            .transpose()?;
        self.follow.target_inverse_cached = false;
        self.snapped = false;
        self.turn_axes = None;
        Ok(())
    }
    /// BallanceTurnFix samples the basis once per frame. A restored Cam_MF
    /// starts a fresh sequence, even when its new heading is a quarter turn.
    pub fn snap_axes(&mut self, scene: &mut SceneContext) -> Result<()> {
        if self.finished || !self.lossless_turns_264 {
            return Ok(());
        }
        let Some(handles) = self.cached_handles else {
            return Ok(());
        };
        let Some(reference) = handles.reference else {
            return Ok(());
        };
        let mut m = scene.matrix(reference)?;
        if let Some(prev) = self.turn_axes {
            let cross = m[2][0] * prev[0][0] + m[2][2] * prev[0][2];
            if (cross.abs() - 1.).abs() < 0.001 {
                let sign = cross.signum();
                for j in 0..3 {
                    m[0][j] = -sign * prev[2][j];
                    m[1][j] = prev[1][j];
                    m[2][j] = sign * prev[0][j];
                }
                self.snapped = true;
            } else if self.snapped {
                let dot = m[2][0] * prev[2][0] + m[2][2] * prev[2][2];
                if (dot - 1.).abs() < 0.001 {
                    for j in 0..3 {
                        m[j][..3].copy_from_slice(&prev[j][..3]);
                    }
                } else {
                    self.snapped = false;
                }
            }
            if self.snapped {
                if let Some(parent) = handles.target.filter(|_| self.follow.target_inverse_cached) {
                    let world = scene.matrix(parent)?;
                    let mut inverse = scene.cached_matrix_inverse(parent, world)?;
                    update_inverse_origin(&mut inverse, world[3]);
                    scene.set_matrix_with_parent_frame(
                        reference,
                        m,
                        false,
                        Some((parent, &world, &inverse)),
                    )?;
                } else {
                    scene.set_matrix(reference, m, false)?;
                }
            }
        }
        self.turn_axes = Some(m);
        Ok(())
    }

    fn arrow_edge(&mut self, modifier: bool, arrows: [bool; 2], turned: bool) -> Option<usize> {
        let changed = modifier != self.modifier;
        if changed {
            self.arrows_armed = modifier;
        }
        // Re-entering the modifier branch can deliver a press immediately.
        // When a held modifier is rearmed by a completed turn, its key
        // listener only sees rising edges beginning with the next frame.
        let was_armed = self.arrows_armed;
        let edge = if was_armed {
            let priority = if changed { [1, 0] } else { [0, 1] };
            priority
                .into_iter()
                .find(|&i| arrows[i] && (!self.arrows[i] || changed))
        } else {
            None
        };
        self.arrows_armed = edge.is_none() && (was_armed || (modifier && turned));
        self.arrows = arrows;
        self.modifier = modifier;
        edge
    }
    fn advance_turn(
        &mut self,
        scene: &mut SceneContext,
        d: &super::LevelGameplay,
        frame: (u32, u32, Option<u32>),
        (time, angle): (f32, f32),
        dt: f32,
    ) -> Result<()> {
        let (orient, reference, moved_parent) = frame;
        let elapsed = time + dt;
        let duration = if self.lossless_turns_264 { 249. } else { TURN_MS };
        let fraction = (elapsed / duration).min(1.);
        apply_yaw(
            scene,
            orient,
            reference,
            angle * d.ingame.turn_curve.y(fraction),
            true,
            moved_parent,
        )?;
        self.follow.target_inverse_cached = true;
        self.turn = (fraction < 1.).then_some((elapsed, angle));
        self.finish_turn |= fraction >= 1.;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update(
        &mut self,
        scene: &mut SceneContext,
        input: &dyn FrameInput,
        p: &ParameterView<'_>,
        d: &super::LevelGameplay,
        ball_frame: u32,
        render: bool,
        before_respawn: bool,
        tutorial_closing: bool,
        navigation_changed: bool,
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
        // CamNav disables the Shift listener. A turn that was already in
        // progress can still re-arm the arrow listeners while the ball falls.
        let modifier = if self.enabled { key(0)? } else { self.modifier };
        let lift = render && self.enabled && key(1)?;
        if lift || !self.enabled {
            self.lift_waiting_for_press = false;
        }
        let up = lift || self.lift_waiting_for_press;
        let dt = input.delta_millis();
        let target = handles.target;
        // Entering camera mode treats held arrows as new presses. Outside
        // it, only dynamic bindings need evaluation (including errors).
        let arrows = if modifier || self.cached_keys.is_none() {
            [key(2)?, key(3)?]
        } else {
            [false; 2]
        };
        let changed = modifier != self.modifier;
        let orient = handles.orient;
        let reference = handles.reference;
        let mut turned = false;
        if let (Some(orient), Some(reference)) = (orient, reference) {
            // GetInverseWorldMatrix computes a complete inverse on the first
            // child rotation after a scene restore. Later translations update
            // the already materialized inverse of Cam_Target.
            let moved_parent = self
                .follow
                .old_target
                .and(target)
                .filter(|_| self.follow.target_inverse_cached);
            if std::mem::take(&mut self.finish_turn) {
                apply_yaw(scene, reference, orient, 0., false, moved_parent)?;
                self.follow.target_inverse_cached = true;
                turned = true;
            }
            let next = self.arrow_edge(modifier, arrows, turned).map(|i| {
                let angle = std::f32::consts::FRAC_PI_2;
                (0., if i == 0 { angle } else { -angle })
            });
            // A turn already running advances before an arrow starts a new
            // curve. Both writes preserve the length of each current basis
            // vector, and the first curve can still queue a completion.
            for turn in self.turn.take().into_iter().chain(next) {
                self.advance_turn(scene, d, (orient, reference, moved_parent), turn, dt)?;
            }
        } else {
            self.arrows = arrows;
            self.modifier = modifier;
        }
        self.follow.advance(
            scene,
            handles,
            ball_frame,
            render.then_some(up),
            dt,
            before_respawn,
        )?;
        // Both the end of the tutorial and CamNav transitions revisit a
        // running turn after the follow callbacks. The keys and the follow
        // controller are sampled only once.
        if tutorial_closing || navigation_changed {
            if let (Some(orient), Some(reference), Some(turn)) = (orient, reference, self.turn) {
                self.advance_turn(scene, d, (orient, reference, target), turn, dt)?;
            }
        }
        if tutorial_closing {
            // Reactivation arms the key-down listeners for the next tick,
            // leaving both the turn in progress and the active lift intact.
            self.modifier = false;
            self.arrows_armed = false;
            self.lift_waiting_for_press = up;
        }
        Ok((modifier, changed, turned))
    }
}

impl CameraFollow {
    fn advance(
        &mut self,
        scene: &mut SceneContext,
        handles: CameraHandles,
        ball_frame: u32,
        up: Option<bool>,
        dt: f32,
        before_respawn: bool,
    ) -> Result<()> {
        if let (Some(target), Some(position), Some(camera)) =
            (handles.target, handles.position, handles.camera)
        {
            let mut follow_camera = |scene: &mut SceneContext| -> Result<()> {
                let Some(up) = up else { return Ok(()) };
                let (height, force) = if up { (-50., 2.) } else { (0., 0.8) };
                follow(
                    scene,
                    camera,
                    position,
                    &mut self.old_camera,
                    None,
                    [5., force, 5.],
                    [0.5, 0.3, 0.5],
                    [0., height, 0.],
                    dt,
                )
            };
            // The camera samples the previous target before the target follows the ball.
            follow_camera(scene)?;
            // Cam_Target also owns the control frame. Updating its descendants
            // reproduces the exact basis sampled when a force is installed.
            follow(
                scene,
                target,
                ball_frame,
                &mut self.old_target,
                None,
                [10.; 3],
                [0.; 3],
                [0.; 3],
                dt,
            )?;
            if before_respawn {
                // A last follow callback sees the moved target before the hierarchy resets.
                follow_camera(scene)?;
            }
        }
        Ok(())
    }
}

fn apply_yaw(
    scene: &mut SceneContext,
    target: u32,
    reference: u32,
    angle: f32,
    hierarchy: bool,
    moved_parent: Option<u32>,
) -> Result<()> {
    let (c, s) = (f64::from(angle).cos() as f32, f64::from(angle).sin() as f32);
    let axes = [[c, 0., -s], [0., 1., 0.], [s, 0., c]];
    let matrix =
        scene::orientation_matrix(scene.matrix(target)?, axes, Some(scene.matrix(reference)?));
    if let Some(parent) = moved_parent
        && scene.object(target)?.parent == Some(parent)
    {
        let world = scene.matrix(parent)?;
        let mut inverse = scene.cached_matrix_inverse(parent, world)?;
        update_inverse_origin(&mut inverse, world[3]);
        return scene.set_matrix_with_parent_frame(
            target,
            matrix,
            hierarchy,
            Some((parent, &world, &inverse)),
        );
    }
    scene.set_matrix(target, matrix, hierarchy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_shift_rearms_after_processing_the_completion_frame() {
        let mut camera = Camera::default();
        assert_eq!(camera.arrow_edge(true, [false, true], false), Some(1));
        assert_eq!(camera.arrow_edge(true, [false, false], false), None);
        assert_eq!(camera.arrow_edge(true, [true, false], true), None);
        assert_eq!(camera.arrow_edge(true, [true, false], false), None);
        assert_eq!(camera.arrow_edge(true, [false, false], false), None);
        assert_eq!(camera.arrow_edge(true, [true, false], false), Some(0));
    }

    #[test]
    fn pressing_shift_again_on_completion_accepts_the_held_arrow() {
        let mut camera = Camera::default();
        assert_eq!(camera.arrow_edge(true, [false, true], false), Some(1));
        assert_eq!(camera.arrow_edge(false, [false, true], false), None);
        assert_eq!(camera.arrow_edge(true, [false, true], true), Some(1));
    }

    #[test]
    fn falling_disarms_the_arrow_listener_until_a_new_shift_press() {
        let mut camera = Camera::default();
        camera.set_navigation(true);
        assert_eq!(camera.arrow_edge(true, [false; 2], false), None);
        camera.set_navigation(false);
        assert_eq!(camera.arrow_edge(true, [true, false], false), None);
        camera.set_navigation(true);
        assert_eq!(camera.arrow_edge(false, [false, true], false), None);
        assert_eq!(camera.arrow_edge(true, [false, true], false), Some(1));
    }

    #[test]
    fn finishing_a_turn_during_a_fall_rearms_one_arrow_after_rebirth() {
        let mut camera = Camera::default();
        camera.set_navigation(true);
        assert_eq!(camera.arrow_edge(true, [true, false], false), Some(0));
        camera.set_navigation(false);
        // The disabled Shift listener retains the previous press.
        assert_eq!(camera.arrow_edge(true, [false; 2], true), None);
        camera.set_navigation(true);
        assert_eq!(camera.arrow_edge(false, [false; 2], false), None);
        assert_eq!(camera.arrow_edge(false, [false, true], false), Some(1));
        assert_eq!(camera.arrow_edge(false, [true, false], false), None);
    }

    #[test]
    fn translating_the_target_rounds_the_inverse_offset_after_each_axis() {
        let mut inverse = scene::identity();
        inverse[0][2] = f32::from_bits(0x3f7fff22);
        inverse[1][2] = f32::from_bits(0xa9cbd280);
        inverse[2][2] = f32::from_bits(0x3597d0f6);
        let position = [
            f32::from_bits(0xc24a6053),
            f32::from_bits(0x41683290),
            f32::from_bits(0x4281da4a),
            1.,
        ];
        update_inverse_origin(&mut inverse, position);
        assert_eq!(inverse[3][2].to_bits(), 0x424a5f91);
    }
}
