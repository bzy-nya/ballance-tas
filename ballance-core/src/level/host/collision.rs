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
#[derive(Default)]
pub(super) struct U32Hasher(u64);

impl std::hash::Hasher for U32Hasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(b)).wrapping_mul(0x517c_c1b7_2722_0a95);
        }
    }
    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = u64::from(i).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
}

pub(super) type ContactAttrMap = std::collections::HashMap<
    u32,
    (Option<u32>, Option<u32>),
    std::hash::BuildHasherDefault<U32Hasher>,
>;

#[inline]
fn sync_contact_attr_rev(cache: &mut (u64, ContactAttrMap), scene: &SceneContext) {
    let rev = scene.activation_layout_revision();
    if cache.0 != rev {
        cache.0 = rev;
        cache.1.clear();
    }
}

#[inline]
fn contact_attr_params_synced(
    cache: &mut ContactAttrMap,
    scene: &SceneContext,
    other: u32,
) -> Result<(Option<u32>, Option<u32>)> {
    if let Some(&entry) = cache.get(&other) {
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
    cache.insert(other, entry);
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
        let mut scene_borrow = None;
        let mut fired: Vec<u32> = Vec::new();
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
                    Receiver::Script(block) => block.local_with(p, 1, Value::boolean)?,
                    Receiver::Sound {
                        filter_material, ..
                    } => *filter_material,
                };
                if filter_material {
                    let scene_ref = scene_borrow.get_or_insert_with(|| {
                        let s = scene.borrow();
                        sync_contact_attr_rev(&mut self.contact_attrs, &s);
                        s
                    });
                    let (coll_param, _) =
                        contact_attr_params_synced(&mut self.contact_attrs.1, scene_ref, other)?;
                    let collision_id = coll_param
                        .map(|id| p.read_with(id, Value::as_int))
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
                fired.push(id);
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
    pub any_group_busy: bool,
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
        let mut scene_borrow = None;
        let now = self.world.progress().time_seconds;
        for (&behavior, listener) in self.continuous.iter_mut() {
            let counts = &mut listener.counts;
            let partners = self.world.contact_partners(listener.target);
            if partners.is_empty() && !listener.any_group_busy {
                continue;
            }
            counts.fill(0);
            if !partners.is_empty() {
                let scene_ref = scene_borrow.get_or_insert_with(|| {
                    let s = scene.borrow();
                    sync_contact_attr_rev(&mut self.contact_attrs, &s);
                    s
                });
                let mut last_partner: Option<(u32, Option<usize>)> = None;
                for &other in partners {
                    let group_idx = if let Some((prev, idx)) = last_partner
                        && prev == other
                    {
                        idx
                    } else {
                        let (_, cont_param) = contact_attr_params_synced(
                            &mut self.contact_attrs.1,
                            scene_ref,
                            other,
                        )?;
                        let index = cont_param
                            .map(|id| p.read_with(id, Value::as_int))
                            .transpose()?
                            .unwrap_or(-1)
                            - 1;
                        let idx = usize::try_from(index).ok().filter(|&i| i < counts.len());
                        last_partner = Some((other, idx));
                        idx
                    };
                    if let Some(i) = group_idx {
                        counts[i] += 1;
                    }
                }
            }
            let mut any_busy = false;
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
                any_busy |= group.count > 0 || group.since.is_some();
            }
            listener.any_group_busy = any_busy;
        }
        Ok(())
    }
}
