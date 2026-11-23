//! PhysicsCollDetection listeners consume resolved impacts, then enqueue the
//! authored Collision output at the manager callback phase.
use super::*;
use virtools_runtime::{
    assets::parameter::{ENTITY_3D, FLOAT, VECTOR, Value},
    host::Command,
};
pub(super) struct Listener {
    pub block: LiveBlock,
    pub target: u32,
    pub min: f32,
    pub max: f32,
    pub sleep: f32,
    pub collision_id: i32,
    pub time: f64,
}
impl LevelHost {
    pub(super) fn notify_collisions(
        &mut self,
        scene: &SharedScene,
        p: &ParameterContext,
    ) -> Result<()> {
        if self.listeners.is_empty() || self.world.collisions().is_empty() {
            return Ok(());
        }
        let scene = scene.borrow();
        let mut fired = std::collections::BTreeSet::new();
        for event in self.world.collisions() {
            for (&id, listener) in &mut self.listeners {
                let (other, sign) = if listener.target == event.a {
                    (event.b, 1.0)
                } else if listener.target == event.b {
                    (event.a, -1.0)
                } else {
                    continue;
                };
                if fired.contains(&id)
                    || event.time_seconds - listener.time < f64::from(listener.sleep)
                {
                    continue;
                }
                if listener.block.local(p, 1)?.boolean()? {
                    let collision_id = scene
                        .object(other)?
                        .attributes
                        .get(b"Coll Detection ID".as_slice())
                        .and_then(|id| *id)
                        .map(|id| p.read(id)?.as_int())
                        .transpose()?
                        .unwrap_or(-1);
                    if listener.collision_id != collision_id {
                        continue;
                    }
                }
                let speed = length(event.relative_velocity);
                if speed <= f64::from(listener.min) {
                    continue;
                }
                let scaled = if speed < 0.0001 {
                    0.0001
                } else if listener.max < 0.0001 {
                    1.0
                } else {
                    (speed as f32 / listener.max).min(1.0)
                };
                let values = [
                    Value::object(ENTITY_3D, Some(other)),
                    Value::real(FLOAT, scaled),
                    Value::floats(VECTOR, event.normal.map(|v| (v * sign) as f32)),
                    Value::floats(VECTOR, event.point.map(|v| v as f32)),
                ];
                for (&output, value) in listener.block.outputs.iter().zip(values) {
                    p.write(output, value)?;
                }
                listener.time = event.time_seconds;
                fired.insert(id);
                self.commands.push(Command::ActivateOutput {
                    behavior: id,
                    slot: 0,
                });
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(super) struct ContactGroup {
    pub count: usize,
    pub active: bool,
    pub since: Option<f64>,
}
pub(super) struct Continuous {
    pub target: u32,
    pub start: f32,
    pub end: f32,
    pub groups: Vec<ContactGroup>,
    pub counts: Vec<usize>,
}
impl LevelHost {
    pub(super) fn notify_continuous(
        &mut self,
        scene: &SharedScene,
        p: &ParameterContext,
    ) -> Result<()> {
        if self.continuous.is_empty() {
            return Ok(());
        }
        let scene = scene.borrow();
        let now = self.world.progress().time_seconds;
        for (&behavior, listener) in &mut self.continuous {
            let counts = &mut listener.counts;
            counts.fill(0);
            for &other in self.world.contact_partners(listener.target) {
                let index = scene
                    .object(other)?
                    .attributes
                    .get(b"Continuous Contact ID".as_slice())
                    .and_then(|id| *id)
                    .map(|id| p.read(id)?.as_int())
                    .transpose()?
                    .unwrap_or(-1)
                    - 1;
                if let Some(count) = usize::try_from(index).ok().and_then(|i| counts.get_mut(i)) {
                    *count += 1;
                }
            }
            for (index, (group, count)) in listener
                .groups
                .iter_mut()
                .zip(counts.iter().copied())
                .enumerate()
            {
                if group.count == 0 && count > 0 {
                    if group.active {
                        group.since = None;
                    } else {
                        group.since.get_or_insert(now);
                    }
                } else if group.count > 0 && count == 0 && group.active {
                    group.since = Some(now);
                }
                group.count = count;
                if let Some(since) = group.since {
                    let delay = now - since;
                    let output = if group.active {
                        if count > 0 {
                            group.since = None;
                            None
                        } else if delay > f64::from(listener.end) {
                            group.active = false;
                            Some(index * 2 + 1)
                        } else {
                            None
                        }
                    } else if count == 0 {
                        if delay * 0.5 > f64::from(listener.start) {
                            group.since = None;
                        }
                        None
                    } else if delay > f64::from(listener.start) {
                        group.active = true;
                        Some(index * 2)
                    } else {
                        None
                    };
                    if let Some(slot) = output {
                        group.since = None;
                        self.commands
                            .push(Command::ActivateOutput { behavior, slot });
                    }
                }
            }
        }
        Ok(())
    }
}
