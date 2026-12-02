//! PhysicsCollDetection listeners consume resolved impacts, then enqueue the
//! authored Collision output at the manager callback phase.
use super::*;
use ballance_host::{
    assets::parameter::{ENTITY_3D, FLOAT, VECTOR, Value},
    host::Command,
};
#[derive(Clone)]
pub(super) enum Receiver {
    Script(CallbackBinding),
    Sound {
        filter_material: bool,
        hit: Option<(usize, f32)>,
    },
}
#[derive(Clone)]
pub(super) struct Listener {
    pub receiver: Receiver,
    pub target: u32,
    pub min: f32,
    pub max: f32,
    pub sleep: f32,
    pub collision_id: i32,
    pub time: f64,
}
fn contact_attr_params(
    cache: &mut (
        u64,
        std::collections::HashMap<u32, (Option<u32>, Option<u32>)>,
    ),
    scene: &SceneContext,
    other: u32,
) -> Result<(Option<u32>, Option<u32>)> {
    let rev = scene.activation_layout_revision();
    if cache.0 != rev {
        cache.0 = rev;
        cache.1.clear();
    }
    if let Some(&entry) = cache.1.get(&other) {
        return Ok(entry);
    }
    let attrs = &scene.object(other)?.attributes;
    let entry = if attrs.is_empty() {
        (None, None)
    } else {
        (
            attrs
                .get(b"Coll Detection ID".as_slice())
                .and_then(|id| *id),
            attrs
                .get(b"Continuous Contact ID".as_slice())
                .and_then(|id| *id),
        )
    };
    cache.1.insert(other, entry);
    Ok(entry)
}

impl LevelHost {
    pub(super) fn notify_collisions(
        &mut self,
        scene: &RefCell<SceneContext>,
        p: &ParameterGraph,
    ) -> Result<()> {
        if self.listeners.is_empty() || self.world.collisions().is_empty() {
            return Ok(());
        }
        if !self.world.collisions().iter().any(|event| {
            self.listeners
                .values()
                .any(|listener| listener.target == event.a || listener.target == event.b)
        }) {
            return Ok(());
        }
        let scene = scene.borrow();
        let mut fired = std::collections::BTreeSet::new();
        for event in self.world.collisions() {
            for (&id, listener) in self.listeners.iter_mut() {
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
                let filter_material = match &listener.receiver {
                    Receiver::Script(block) => block.local(p, 1)?.boolean()?,
                    Receiver::Sound {
                        filter_material, ..
                    } => *filter_material,
                };
                if filter_material {
                    let (coll_param, _) =
                        contact_attr_params(&mut self.contact_attrs, &scene, other)?;
                    let collision_id = coll_param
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
                listener.time = event.time_seconds;
                let order = fired.len();
                fired.insert(id);
                let block = match &mut listener.receiver {
                    Receiver::Script(block) => block,
                    Receiver::Sound { hit, .. } => {
                        *hit = Some((order, scaled));
                        continue;
                    }
                };
                let values = [
                    Value::object(ENTITY_3D, Some(other)),
                    Value::real(FLOAT, scaled),
                    Value::floats(VECTOR, event.normal.map(|v| (v * sign) as f32)),
                    Value::floats(VECTOR, event.point.map(|v| v as f32)),
                ];
                for (&output, value) in block.outputs.iter().zip(values) {
                    p.write(output, value)?;
                }
                self.commands.push(Command::ActivateOutput {
                    behavior: id,
                    slot: 0,
                });
            }
        }
        Ok(())
    }
}

#[derive(Clone, Default)]
pub(super) struct ContactGroup {
    pub count: usize,
    pub active: bool,
    pub since: Option<f64>,
}
#[derive(Clone)]
pub(super) struct Continuous {
    pub target: u32,
    pub start: f32,
    pub end: f32,
    pub groups: Vec<ContactGroup>,
    pub counts: Vec<usize>,
    pub sound_changes: Option<Vec<(usize, bool)>>,
}
impl LevelHost {
    pub(super) fn notify_continuous(
        &mut self,
        scene: &RefCell<SceneContext>,
        p: &ParameterGraph,
    ) -> Result<()> {
        if self.continuous.is_empty() {
            return Ok(());
        }
        let scene = scene.borrow();
        let now = self.world.progress().time_seconds;
        for (&behavior, listener) in self.continuous.iter_mut() {
            let counts = &mut listener.counts;
            counts.fill(0);
            for &other in self.world.contact_partners(listener.target) {
                let (_, cont_param) = contact_attr_params(&mut self.contact_attrs, &scene, other)?;
                let index = cont_param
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
                        if let Some(changes) = &mut listener.sound_changes {
                            changes.push((index, group.active));
                        } else {
                            self.commands
                                .push(Command::ActivateOutput { behavior, slot });
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
