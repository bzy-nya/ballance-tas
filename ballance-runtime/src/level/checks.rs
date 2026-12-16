//! Sample one member per tick. The end of a group consumes a tick, even
//! when the group is empty. The next sample reads the live group again.
use crate::{Result, host::Host, runtime::ActionHost};
use ballance_host::scene::SceneContext;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LossDetector {
    pub member_hierarchy: bool,
    pub ball_hierarchy: bool,
}

#[derive(Clone, Default)]
pub(super) struct GroupScan {
    group: Option<u32>,
    next: usize,
}

impl GroupScan {
    pub fn reset(&mut self, group: Option<u32>) {
        self.group = group;
        self.restart();
    }

    pub fn restart(&mut self) {
        self.next = 0;
    }

    fn sample(&mut self, scene: &SceneContext) -> Result<Option<u32>> {
        let Some(group) = self.group else {
            return Ok(None);
        };
        let Some(&id) = scene.object(group)?.group.get(self.next) else {
            self.restart();
            return Ok(None);
        };
        self.next += 1;
        Ok(scene.object(id).is_ok().then_some(id))
    }

    pub fn below_depth(
        &mut self,
        limit: f32,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<Option<u32>> {
        #[cfg(feature = "runtime-profile")]
        let _span = crate::profiling::component(crate::profiling::Component::DepthScan);
        game.stats.depth_scan_polls += 1;
        let scene = game.scene.borrow();
        let Some(id) = self.sample(&scene)? else {
            return Ok(None);
        };
        let hit = scene.world_position(id)?[1] < limit;
        game.stats.depth_scan_hits += u64::from(hit);
        Ok(hit.then_some(id))
    }

    pub fn touches_ball(
        &mut self,
        detector: LossDetector,
        ball: u32,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        #[cfg(feature = "runtime-profile")]
        let _span = crate::profiling::component(crate::profiling::Component::BallScan);
        game.stats.ball_scan_polls += 1;
        let scene = game.scene.borrow();
        let Some(id) = self.sample(&scene)? else {
            return Ok(false);
        };
        let hit =
            scene.boxes_intersect(id, detector.member_hierarchy, ball, detector.ball_hierarchy)?;
        game.stats.ball_scan_hits += u64::from(hit);
        Ok(hit)
    }
}

#[test]
fn scan_preserves_end_tick_and_checkpoint_position() {
    let mut scene = SceneContext::default();
    let group = scene.create(23, vec![], "level", true).unwrap();
    let mut scan = GroupScan::default();
    scan.reset(Some(group));
    assert_eq!(scan.sample(&scene).unwrap(), None);
    let id = scene.create(33, vec![], "level", true).unwrap();
    scene.insert_group_member(group, id).unwrap();
    assert_eq!(scan.sample(&scene).unwrap(), Some(id));
    let mut restored = scan.clone();
    assert_eq!(scan.sample(&scene).unwrap(), None);
    assert_eq!(restored.sample(&scene).unwrap(), None);
    assert_eq!(restored.sample(&scene).unwrap(), Some(id));
}
