//! Interpolate live draws without modifying the guest scene, recorded poses,
//! or the canonical matrices used to detect dirty objects.
use super::SceneView;
use bevy::prelude::*;

#[derive(Clone, Copy)]
struct Segment {
    from: Transform,
    to: Transform,
}

impl Segment {
    fn new(from: Transform, to: Transform) -> Self {
        // A respawn or a camera cut must snap, not travel across the map.
        let continuous = from.translation.distance_squared(to.translation) < 16.
            && from.rotation.is_normalized()
            && to.rotation.is_normalized()
            && from.rotation.dot(to.rotation).abs() > 0.5;
        Self {
            from: if continuous { from } else { to },
            to,
        }
    }

    fn at(self, alpha: f32) -> Transform {
        if alpha >= 1. || self.from == self.to {
            return self.to;
        }
        Transform {
            translation: self.from.translation.lerp(self.to.translation, alpha),
            rotation: self.from.rotation.slerp(self.to.rotation, alpha),
            scale: self.from.scale.lerp(self.to.scale, alpha),
        }
    }
}

#[derive(Default)]
pub(super) struct LiveMotion {
    tick: Option<usize>,
    span: usize,
    alpha: f32,
    moving: Vec<(u32, Segment)>,
    camera: Option<(u32, usize, Segment)>,
}

impl LiveMotion {
    pub(super) fn blending(&self) -> bool {
        self.span != 0
    }

    pub(super) fn moving_object(&mut self, id: u32, from: Transform, to: Transform) -> Transform {
        let segment = Segment::new(from, to);
        if segment.from != segment.to {
            self.moving.push((id, segment));
        }
        segment.at(self.alpha)
    }

    fn advance(&mut self, tick: usize, fraction: f32) {
        if self.tick != Some(tick) {
            self.span = self
                .tick
                .and_then(|last| tick.checked_sub(last))
                .unwrap_or(0);
            if self.span == 0 || self.span > 2 {
                self.camera = None;
                self.span = 0;
            }
            self.tick = Some(tick);
        }
        // Sample one simulation step behind real time, including a 90 FPS
        // frame which advanced the 120 Hz simulation by two steps.
        self.alpha = 1. - (1. - fraction) / self.span.max(1) as f32;
    }
}

impl SceneView {
    pub(crate) fn moving_position(&self, id: u32) -> Option<Vec3> {
        self.motion.moving.iter().find_map(|&(object, segment)| {
            (object == id).then(|| segment.at(self.motion.alpha).translation)
        })
    }

    pub(crate) fn begin_motion(&mut self, time: Option<(usize, f32)>, commands: &mut Commands) {
        let motion = &mut self.motion;
        if time.is_none() && motion.tick.is_none() {
            return;
        }
        let advance = motion.tick != time.map(|(tick, _)| tick);
        if let Some((tick, fraction)) = time {
            motion.advance(tick, fraction);
        }
        // Finish the old segment before syncing new poses. Objects which
        // have stopped moving won't appear in the next dirty list.
        for &(id, segment) in &motion.moving {
            if let Some(draw) = self.objects.get(&id) {
                let pose = if advance {
                    segment.to
                } else {
                    segment.at(motion.alpha)
                };
                for &entity in &draw.entities {
                    commands.entity(entity).insert(pose);
                }
            }
        }
        if advance {
            motion.moving.clear();
        }
        if time.is_none() {
            *motion = LiveMotion::default();
        }
    }

    pub(crate) fn camera_pose(&mut self, id: u32, view: Transform) -> Transform {
        let motion = &mut self.motion;
        let Some(tick) = motion.tick else { return view };
        let segment = match motion.camera {
            Some((old, sample, segment)) if id == old && sample == tick => segment,
            Some((old, sample, segment)) if id == old && sample + motion.span == tick => {
                Segment::new(segment.to, view)
            }
            _ => Segment {
                from: view,
                to: view,
            },
        };
        motion.camera = Some((id, tick, segment));
        segment.at(motion.alpha)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::world::CommandQueue;

    #[test]
    fn frames_between_ticks_move_the_mesh_camera_and_shadow_together() {
        let mut world = World::new();
        let mut queue = CommandQueue::default();
        let mut view = SceneView::default();
        let from = Transform::IDENTITY;
        let to = Transform::from_xyz(2., 0., 0.).with_rotation(Quat::from_rotation_y(1.));
        let entity = world.spawn(from).id();
        view.objects.insert(
            5,
            super::super::DrawObject {
                mesh: None,
                entities: vec![entity],
                materials: vec![],
                pose: (to.to_matrix().to_cols_array_2d(), false),
                state: default(),
                frame: 0,
            },
        );
        let mut commands = Commands::new(&mut queue, &world);
        view.begin_motion(Some((10, 0.)), &mut commands);
        assert_eq!(view.camera_pose(1, from), from);
        view.begin_motion(Some((11, 0.)), &mut commands);
        assert_eq!(view.motion.moving_object(5, from, to), from);
        assert_eq!(view.camera_pose(1, to), from);
        view.begin_motion(Some((11, 0.5)), &mut commands);
        queue.apply(&mut world);
        let half = *world.get::<Transform>(entity).unwrap();
        assert_eq!(half.translation, Vec3::X);
        assert!(half.rotation.abs_diff_eq(Quat::from_rotation_y(0.5), 1e-5));
        assert_eq!(view.camera_pose(1, to), half);
        assert_eq!(view.moving_position(5), Some(half.translation));
        assert_eq!(view.objects[&5].pose.0[3][0], 2.);
        // A stopped object receives no more dirty events.
        view.begin_motion(Some((12, 0.)), &mut Commands::new(&mut queue, &world));
        queue.apply(&mut world);
        assert_eq!(*world.get::<Transform>(entity).unwrap(), to);
        assert!(view.motion.moving.is_empty());
    }

    #[test]
    fn fractional_rates_use_the_tick_span_and_reset_at_cuts() {
        let mut view = SceneView::default();
        let world = World::new();
        let mut queue = CommandQueue::default();
        let mut commands = Commands::new(&mut queue, &world);
        let pose = |x| Transform::from_xyz(x, 0., 0.);
        view.begin_motion(Some((10, 0.8)), &mut commands);
        view.camera_pose(1, pose(0.));
        view.begin_motion(Some((12, 0.25)), &mut commands);
        assert_eq!(view.camera_pose(1, pose(2.)), pose(1.25));
        view.begin_motion(Some((13, 0.1)), &mut commands);
        assert_eq!(view.camera_pose(1, pose(60.)), pose(60.));
        assert_eq!(view.camera_pose(2, pose(61.)), pose(61.));
        view.begin_motion(Some((4, 0.1)), &mut commands);
        assert_eq!(view.camera_pose(2, pose(62.)), pose(62.));
        view.begin_motion(None, &mut commands);
        assert_eq!(view.camera_pose(2, pose(64.)), pose(64.));
    }
}
