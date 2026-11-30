//! Map-local sector groups and numbered respawn markers, in level file order.
use crate::runtime::ActionHost;
use crate::{Error, Result, host::Host};
use ballance_host::{
    assets::{
        lifecycle::Dependencies,
        parameter::{MATRIX, OBJECT, Value},
        scene::SceneResource,
        table::Cell,
    },
    scene::{SceneContext, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapLayout {
    pub sectors: Vec<u32>,
    /// Marker, zero-based respawn index. The group order determines object release order.
    pub respawns: Vec<(u32, u32)>,
    /// Template groups in catalog order. Members retain the source map's group order.
    pub fixtures: Vec<FixturePool>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixturePool {
    pub name: String,
    pub capacity: u32,
    /// Marker and one-based sector.
    pub markers: Vec<(u32, u32)>,
}

impl MapLayout {
    pub(crate) fn valid(&self, map: &SceneResource) -> bool {
        for (index, id) in self.sectors.iter().enumerate() {
            if !map.groups.contains_key(id) || self.sectors[..index].contains(id) {
                return false;
            }
        }
        for pool in &self.fixtures {
            let mut counts = vec![0; self.sectors.len()];
            for &(entity, sector) in &pool.markers {
                let Some(index) = sector.checked_sub(1) else {
                    return false;
                };
                let Some(count) = counts.get_mut(index as usize) else {
                    return false;
                };
                if !map.entities.contains_key(&entity)
                    || !map.groups[&self.sectors[index as usize]].contains(&entity)
                {
                    return false;
                }
                *count += 1;
            }
            if counts.into_iter().max().unwrap_or(0) != pool.capacity {
                return false;
            }
        }
        let mut occupied = vec![false; self.respawns.len()];
        for &(entity, row) in &self.respawns {
            let Some(used) = occupied.get_mut(row as usize) else {
                return false;
            };
            if *used || !map.entities.contains_key(&entity) {
                return false;
            }
            *used = true;
        }
        true
    }

    pub(super) fn instantiate(&self, scene: &SceneContext, key: &str) -> Result<Self> {
        let resolve = |rows: &[(u32, u32)]| {
            rows.iter()
                .map(|&(id, value)| Ok((scene.resolve(key, id)?, value)))
                .collect::<Result<_>>()
        };
        Ok(Self {
            sectors: self
                .sectors
                .iter()
                .map(|&id| scene.resolve(key, id))
                .collect::<Result<_>>()?,
            respawns: resolve(&self.respawns)?,
            fixtures: self
                .fixtures
                .iter()
                .map(|pool| {
                    Ok(FixturePool {
                        name: pool.name.clone(),
                        capacity: pool.capacity,
                        markers: resolve(&pool.markers)?,
                    })
                })
                .collect::<Result<_>>()?,
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapPlacements {
    pub sector_attribute: u32,
    /// Read by the finish platform when it is placed in the last sector.
    pub after_last_sector: u32,
    pub table: u32,
    pub groups: u32,
    pub release_sector: Dependencies,
    pub release_marker: Dependencies,
}

impl MapPlacements {
    pub(crate) fn valid(&self, scene: &SceneResource) -> bool {
        scene
            .attribute_types
            .get(self.sector_attribute as usize)
            .is_some_and(Option::is_some)
            && scene
                .parameters
                .entries
                .contains_key(&self.after_last_sector)
            && [self.table, self.groups]
                .iter()
                .all(|id| scene.tables.contains_key(id))
    }

    pub(crate) fn install(
        &self,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let r = game.context();
        let layout = active_map(game)?;
        let source = r.scene.borrow().resources[r.resource].source.clone();
        let kind = source.attribute_types[self.sector_attribute as usize]
            .as_ref()
            .expect("validated sector attribute");
        for (index, &group) in layout.sectors.iter().enumerate() {
            let members = r.scene.borrow().object(group)?.group.clone();
            let sector = Value::integer(index as i32 + 1);
            for entity in members {
                r.set_attribute(entity, kind, Some(&sector))?;
            }
            game.retire_object(group, &self.release_sector)?;
        }
        p.write(
            self.after_last_sector,
            Value::integer(layout.sectors.len() as i32 + 1),
        )?;

        let table = r.global(self.table)?;
        {
            let mut scene = r.scene.borrow_mut();
            for pool in &layout.fixtures {
                let kind = Value::text(pool.name.as_bytes());
                for &(entity, sector) in &pool.markers {
                    let placement =
                        Value::floats(MATRIX, scene.matrix(entity)?.into_iter().flatten());
                    let row = scene.insert_table_row(table, None, r.parameters)? as i32;
                    let t = scene
                        .tables
                        .get_mut(&table)
                        .expect("validated placement table");
                    for (col, value) in [
                        &Value::integer(sector as i32),
                        &kind,
                        &placement,
                        &Value::object(OBJECT, Some(entity)),
                        &Value::truth(true),
                    ]
                    .into_iter()
                    .enumerate()
                    {
                        t.set_cell(row, col as i32, value, r.parameters)?;
                    }
                }
            }
        }
        for pool in &layout.fixtures {
            for &(entity, _) in &pool.markers {
                game.retire_object(entity, &self.release_marker)?;
            }
        }
        let groups = r.global(self.groups)?;
        let mut scene = r.scene.borrow_mut();
        let groups = scene
            .tables
            .get_mut(&groups)
            .expect("validated fixture catalog");
        for row in &mut groups.rows {
            let [Cell::String(name), Cell::Integer(capacity), ..] = row.as_mut_slice() else {
                return Err(Error("invalid fixture group entry".into()));
            };
            *capacity = layout
                .fixtures
                .iter()
                .find(|pool| pool.name.as_bytes() == name)
                .map_or(0, |pool| pool.capacity as i32);
        }
        scene
            .tables
            .get_mut(&table)
            .expect("validated placement table")
            .sort_rows(0, true, r.parameters)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RespawnMarkers {
    pub table: u32,
    pub release: Dependencies,
}
impl RespawnMarkers {
    pub(crate) fn install(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let r = game.context();
        let table = r.global(self.table)?;
        let layout = active_map(game)?;
        {
            let mut scene = r.scene.borrow_mut();
            for _ in &layout.respawns {
                scene.insert_table_row(table, None, r.parameters)?;
            }
            for &(entity, row) in &layout.respawns {
                let matrix = Value::floats(MATRIX, scene.matrix(entity)?.into_iter().flatten());
                if !scene
                    .tables
                    .get_mut(&table)
                    .expect("validated respawn table")
                    .set_cell(row as i32, 0, &matrix, r.parameters)?
                {
                    return Err(Error("invalid respawn marker row".into()));
                }
            }
        }
        for &(entity, _) in &layout.respawns {
            game.retire_object(entity, &self.release)?;
        }
        Ok(())
    }
}
fn active_map(game: &ActionHost<'_, impl Host>) -> Result<Arc<MapLayout>> {
    game.resources
        .map
        .clone()
        .ok_or_else(|| Error("missing loaded map layout".into()))
}
