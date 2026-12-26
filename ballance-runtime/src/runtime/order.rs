//! Retail activation order is simulation state. A handle identifies an object,
//! its recyclable CK key determines the pending bucket, and priority determines
//! the final order. None of these can be substituted for either of the others.
use super::{ActionHost, Error, Host, Result};
use ballance_host::{
    activation::PendingActivations,
    scene::{ContextObject, SceneContext, sort_objects},
};
use std::{collections::BTreeSet, sync::Arc};

/// Identities surviving between the menu-load and level-load messages.
#[derive(Debug)]
struct BackdropSlots {
    batch: i32,
    scene: Vec<u32>,
    registry: u32,
    sky: u32,
}

#[derive(Debug)]
struct FileBatch {
    pub files: Vec<Vec<u8>>,
    pub cells: Vec<u32>,
}

/// Count once after mounting the level. Playing the intro can release a
/// shared cue, so the exported skip-intro duration is not universal.
pub(crate) fn preload_schedule(scene: &SceneContext) -> (Vec<u32>, usize) {
    let cues = scene.objects().filter(|o| matches!(o.class, 24 | 25));
    if scene.headless_presentation() {
        return (Vec::new(), cues.count());
    }
    let ids: Vec<_> = cues.map(|o| o.id).collect();
    let frames = ids.len();
    (ids, frames)
}

/// The imported crystal lookup visits one matching placement per tick.
/// Store the ordinal at binding time so a contact never scans a table.
#[derive(Default)]
pub(crate) struct PickupPlan {
    rows: std::collections::BTreeMap<(u32, i32), (crate::FixtureId, u32)>,
    uses: std::collections::BTreeMap<u32, u32>,
}

impl PickupPlan {
    pub fn bind(&mut self, entity: u32, sector: i32, id: crate::FixtureId) {
        let delay = self.uses.entry(entity).or_default();
        self.rows.insert((entity, sector), (id, *delay));
        *delay += 1;
    }

    pub fn lookup(&self, entity: u32, sector: i32) -> Option<(crate::FixtureId, u32)> {
        self.rows.get(&(entity, sector)).copied()
    }
}

#[derive(Clone, Debug, Default)]
pub(super) struct CompatibilityOrder {
    backdrop: Option<Arc<BackdropSlots>>,
    level_files: Option<Arc<FileBatch>>,
    life_slots: Arc<Vec<u32>>,
    life_cells: Vec<u32>,
    cells_per_life: usize,
    pending: PendingActivations,
    owners: Arc<Vec<u32>>,
    // The two batches are returned separately, just like removed objects and
    // owned table parameters. Their order affects subsequent key reuse.
    reserved: Vec<u32>,
    reserved_cells: Vec<u32>,
}

/// These are the four ordered release batches in MapLayout::recycle.
#[repr(usize)]
pub(crate) enum MapBatch {
    Placements,
    Checkpoints,
    Start,
    Finish,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum OwnerChange {
    Unchanged,
    Removed,
    Added,
}

impl CompatibilityOrder {
    pub(super) fn restore_from(&mut self, source: &Self) {
        restore_fields!(self, source;
            backdrop => super::restore_opt_shared,
            level_files => super::restore_opt_shared,
            life_slots => super::restore_shared,
            life_cells => super::restore_vec,
            cells_per_life,
            pending => PendingActivations::restore_from,
            owners => super::restore_shared,
            reserved => super::restore_vec,
            reserved_cells => super::restore_vec,
        );
    }

    pub(super) fn owner_set(&self) -> &Arc<Vec<u32>> {
        &self.owners
    }

    pub fn owners(&self) -> &[u32] {
        &self.owners
    }

    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn change(&mut self, owner: &ContextObject, delta: i32) {
        self.pending.change(owner.ck_id, owner.id, delta);
    }

    /// ManageObjectsActivity visits pending buckets in slot order. Net zero
    /// counts as an insertion. Only additions trigger the unstable priority sort.
    pub fn apply_pending(&mut self) -> OwnerChange {
        let mut change = OwnerChange::Unchanged;
        for (id, delta) in self.pending.drain() {
            if delta < 0 {
                if self.owners.contains(&id) {
                    Arc::make_mut(&mut self.owners).retain(|v| *v != id);
                    if change == OwnerChange::Unchanged {
                        change = OwnerChange::Removed;
                    }
                }
            } else if !self.owners.contains(&id) {
                Arc::make_mut(&mut self.owners).push(id);
                change = OwnerChange::Added;
            }
        }
        change
    }

    /// The original engine applies script resets between scanning the pending
    /// buckets and sorting by priority. A removal alone must preserve every tie.
    pub fn finish_activation(&mut self, changes: OwnerChange, scene: &SceneContext) {
        if changes == OwnerChange::Added {
            sort_objects(Arc::make_mut(&mut self.owners).as_mut_slice(), |a, b| {
                scene
                    .object(*b)
                    .unwrap()
                    .priority
                    .wrapping_sub(scene.object(*a).unwrap().priority)
                    .cmp(&0)
            });
        }
    }

    pub fn remove(&mut self, destroyed: &BTreeSet<u32>) {
        self.pending.remove_deleted(destroyed);
        if self.owners.iter().any(|id| destroyed.contains(id)) {
            Arc::make_mut(&mut self.owners).retain(|id| !destroyed.contains(id));
        }
    }

    pub fn release(&mut self, scene: &mut SceneContext) {
        scene.recycle_identities(&self.reserved);
        scene.recycle_identities(&self.reserved_cells);
        self.reserved.clear();
        self.reserved_cells.clear();
    }
}

/// Original data arrays allocated a CK identity per owned parameter.
/// Only their allocation order is observable after native compilation.
pub(crate) fn reserve_rows(scene: &mut SceneContext, table: u32, rows: usize) -> crate::Result<()> {
    use ballance_host::assets::table::ColumnType;
    let columns = scene
        .tables
        .get(&table)
        .ok_or_else(|| crate::Error("missing compatibility table layout".into()))?
        .columns
        .iter()
        .filter(|c| matches!(c.kind, ColumnType::Parameter(_)))
        .count();
    for _ in 0..rows {
        for _ in 0..columns {
            scene.reserve_identity()?;
        }
    }
    Ok(())
}

impl<R: Host> ActionHost<'_, R> {
    /// Imported game data used one parameter object per parameter column
    /// in each stop-list row. Reserve only the identities: later rigid bodies
    /// depend on allocation order, and these slots live for the whole session.
    pub(crate) fn reserve_controller_slots(&self, rows: usize) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        if let Some(id) = scene.find_global(b"Logic_Scripts", 52) {
            reserve_rows(&mut scene, id, rows)?;
        }
        Ok(())
    }

    pub(crate) fn reserve_placement_rows(&self, slot: u32, rows: usize) -> Result<()> {
        let table = self.context().global(slot)?;
        reserve_rows(&mut self.scene.borrow_mut(), table, rows)
    }

    /// The headless TAS path never displays or interacts with the menu
    /// backdrop. Only its allocation order and the thunder draw escape it.
    pub(crate) fn reserve_backdrop(&mut self, stem: &[u8], batch: i32) -> Result<bool> {
        if !self.scene.borrow().headless_presentation() {
            return Ok(false);
        }
        let key = String::from_utf8_lossy(stem).to_ascii_lowercase();
        let Some(background) = self
            .resources
            .catalog
            .get(&key)
            .and_then(|resource| resource.menu_background.as_ref())
        else {
            return Ok(false);
        };
        let mut scene = self.scene.borrow_mut();
        let slots = background
            .release_order
            .iter()
            .map(|_| scene.reserve_identity())
            .collect::<Result<Vec<_>>>()?;
        let mut order = background
            .release_order
            .iter()
            .map(|&index| {
                slots
                    .get(index as usize)
                    .copied()
                    .ok_or_else(|| Error("invalid menu release order".into()))
            })
            .collect::<Result<Vec<_>>>()?;
        // ParticleManager keeps its first point mesh across the transition.
        crate::particles::create_point_mesh(&mut scene, self.key)?;
        let registry = scene.reserve_identity()?;
        for _ in &background.sky_names {
            order.push(scene.reserve_identity()?);
        }
        scene.reserve_identity()?; // generated sky mesh
        let sky = scene.reserve_identity()?;
        scene.system.random();
        self.schedule.order.backdrop = Some(Arc::new(BackdropSlots {
            batch,
            scene: order,
            registry,
            sky,
        }));
        Ok(true)
    }
    pub(crate) fn unload_backdrop(&mut self, batch: Option<i32>, retiring: bool) -> bool {
        let Some(slots) = &self.schedule.order.backdrop else {
            return false;
        };
        if batch.is_some_and(|id| slots.batch != id) {
            return false;
        }
        if retiring {
            // The sky's delete callback precedes the scene and registry batches.
            self.scene.borrow_mut().recycle_identities(&[slots.sky]);
            self.schedule.order.reserved.extend_from_slice(&slots.scene);
            self.schedule.order.reserved_cells.push(slots.registry);
            self.schedule.order.backdrop = None;
        }
        true
    }
    /// Each imported row owns one boolean parameter, even with no renderer.
    pub(crate) fn prepare_level_files(&mut self, dir: &[u8], files: &[Vec<u8>]) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        let cells = files
            .iter()
            .map(|_| scene.reserve_identity())
            .collect::<Result<_>>()?;
        let files = files
            .iter()
            .map(|file| [dir, file.as_slice()].concat())
            .collect();
        self.schedule.order.level_files = Some(Arc::new(FileBatch { files, cells }));
        Ok(())
    }

    pub(crate) fn level_files(&self) -> Option<&[Vec<u8>]> {
        self.schedule
            .order
            .level_files
            .as_ref()
            .map(|files| files.files.as_slice())
    }

    pub(crate) fn clear_level_files(&mut self) {
        if let Some(files) = self.schedule.order.level_files.take() {
            self.schedule
                .order
                .reserved_cells
                .extend_from_slice(&files.cells);
        }
    }

    pub(crate) fn release_life_slots(&mut self, include_icons: bool) {
        let slots = std::mem::take(&mut self.schedule.order.life_slots);
        let count = if include_icons {
            slots.len()
        } else {
            slots.len().min(1)
        };
        self.schedule
            .order
            .reserved
            .extend_from_slice(&slots[..count]);
    }
    pub(crate) fn reserve_life_group(&mut self, table: u32) -> Result<()> {
        use ballance_host::assets::table::ColumnType;
        let mut scene = self.scene.borrow_mut();
        let order = &mut self.schedule.order;
        order.cells_per_life = scene.tables[&table]
            .columns
            .iter()
            .filter(|col| matches!(col.kind, ColumnType::Parameter(_)))
            .count();
        order.life_cells.clear();
        order.life_slots = Arc::new(vec![scene.reserve_identity()?]);
        Ok(())
    }

    pub(crate) fn reserve_life_icon(
        &mut self,
        original: u32,
        policy: &ballance_host::assets::lifecycle::Dependencies,
    ) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        let order = &mut self.schedule.order;
        Arc::make_mut(&mut order.life_slots).push(scene.reserve_sprite_copy(original, policy)?);
        for _ in 0..order.cells_per_life {
            order.life_cells.push(scene.reserve_identity()?);
        }
        Ok(())
    }

    pub(crate) fn retire_life_icon(&mut self) {
        let order = &mut self.schedule.order;
        let start = order.life_cells.len().saturating_sub(order.cells_per_life);
        order.reserved_cells.extend(order.life_cells.drain(start..));
    }

    pub(crate) fn recycle_identity(&mut self, slot: u32) {
        self.schedule.order.reserved.push(slot);
    }
    pub(crate) fn recycle_map_slots(&mut self, batch: MapBatch) -> Result<()> {
        let map = self
            .resources
            .map
            .as_ref()
            .ok_or_else(|| Error("missing map identities".into()))?;
        for &slot in &map.layout.recycle[batch as usize] {
            self.schedule.order.reserved.push(
                *map.ids
                    .get(slot as usize)
                    .ok_or_else(|| Error("invalid map identity slot".into()))?,
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_order_then_priority_and_only_resort_on_insert() {
        let mut scene = SceneContext::default();
        let mut order = CompatibilityOrder::default();
        let [a, b, c] = [7, 15, 2].map(|key| {
            let id = scene.create(33, vec![], "test", true).unwrap();
            let owner = scene.object_mut(id).unwrap();
            owner.ck_id = key;
            order.change(owner, 1);
            id
        });
        // B collides at slot 7 and wraps to 0. Net zero still schedules A.
        order.change(scene.object(a).unwrap(), -1);
        let mut restored = order.clone();
        let change = order.apply_pending();
        assert_eq!(order.owners(), &[b, c, a]);
        order.finish_activation(change, &scene);
        assert_eq!(order.owners(), &[c, a, b]);
        let change = restored.apply_pending();
        restored.finish_activation(change, &scene);
        assert_eq!(restored.owners(), order.owners());

        order.change(scene.object(c).unwrap(), -1);
        let change = order.apply_pending();
        order.finish_activation(change, &scene);
        assert_eq!(order.owners(), &[a, b]);
        order.change(scene.object(c).unwrap(), 1);
        let change = order.apply_pending();
        scene.object_mut(c).unwrap().priority = 10;
        order.finish_activation(change, &scene);
        assert_eq!(order.owners()[0], c);
    }
}
