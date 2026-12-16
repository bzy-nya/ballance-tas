//! Compiled sector placements. Map markers never become live scene objects.
use crate::runtime::ActionHost;
use crate::{Error, Result, host::Host};
use ballance_host::{
    assets::{
        parameter::Value,
        scene::SceneResource,
        table::{Cell, Table},
    },
    scene::{Matrix, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapLayout {
    /// Live sector members, in attribute allocation order. An empty slot reserves
    /// the identity of a sector parameter that never escapes the source loader.
    pub sectors: Vec<Vec<Option<u32>>>,
    /// Absent in older maps. These are compiled once during attachment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<FixtureProgram>,
    pub respawns: Vec<Matrix>,
    pub fixtures: Vec<FixturePool>,
    /// Final PH rows, including the original ordering of equal sector keys.
    pub placements: Vec<Placement>,
    pub checkpoints: Option<Platforms>,
    pub start: Option<Platforms>,
    pub finish: Option<Platforms>,
    /// Local identity slots returned at placement, checkpoint, start and finish.
    /// Slots after the file end identify anonymous sector parameters.
    pub recycle: [Vec<u32>; 4],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixturePool {
    pub name: String,
    pub capacity: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Placement {
    pub sector: u32,
    pub pool: u32,
    pub instance: u32,
    pub matrix: Matrix,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Platforms {
    pub template: String,
    pub matrices: Vec<Matrix>,
}

/// The lifecycle of a pool is independent of its model and placement.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Enter {
    Controller,
    Convex,
    Sphere,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Leave {
    Hide,
    Controller,
    RemoveBody,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Lifecycle {
    pub enter: Enter,
    pub leave: Leave,
}

impl Lifecycle {
    pub(super) const PLATFORM: Self = Self {
        enter: Enter::Controller,
        leave: Leave::Controller,
    };
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum DepthSource {
    Pool(u32),
    Group(Vec<u8>),
}

/// Sector row order, including start/finish rows *after* normal placements.
/// This makes switching sectors linear in just the participating fixtures.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FixtureProgram {
    pub pools: Vec<Lifecycle>,
    pub sectors: Vec<Vec<u32>>,
    pub depth: Vec<DepthSource>,
}

impl FixtureProgram {
    fn sector_rows(layout: &MapLayout) -> Result<Vec<Vec<u32>>> {
        let mut sectors = vec![vec![]; layout.sectors.len()];
        for (i, placement) in layout.placements.iter().enumerate() {
            let Some(sector) = placement
                .sector
                .checked_sub(1)
                .and_then(|n| sectors.get_mut(n as usize))
            else {
                return Err(Error("invalid placement sector".into()));
            };
            sector.push(i as u32);
        }
        let mut next = layout.placements.len() as u32;
        if layout.start.is_some() {
            sectors
                .first_mut()
                .ok_or_else(|| Error("start has no sector".into()))?
                .push(next);
            next += 1;
        }
        if layout.finish.is_some() {
            sectors
                .last_mut()
                .ok_or_else(|| Error("finish has no sector".into()))?
                .push(next);
        }
        Ok(sectors)
    }

    /// The exporter and the legacy reader use the same lowering rules.
    pub fn compile(layout: &MapLayout, catalog: &Table, depth_groups: &Table) -> Result<Self> {
        let pools = layout
            .fixtures
            .iter()
            .map(|pool| {
                let row = catalog.rows.iter().find(|row|
                matches!(row.first(), Some(Cell::String(name)) if name == pool.name.as_bytes()));
                let Some([_, _, Cell::Integer(enter), Cell::Integer(leave), ..]) =
                    row.map(Vec::as_slice)
                else {
                    return Err(Error(format!(
                        "missing fixture lifecycle for {}",
                        pool.name
                    )));
                };
                let enter = match *enter {
                    1 => Enter::Controller,
                    2 => Enter::Convex,
                    3 => Enter::Sphere,
                    n => {
                        return Err(Error(format!(
                            "unsupported activation {n} for {}",
                            pool.name
                        )));
                    }
                };
                let leave = match *leave {
                    0 => Leave::Hide,
                    1 => Leave::Controller,
                    2 => Leave::RemoveBody,
                    n => return Err(Error(format!("unsupported reset {n} for {}", pool.name))),
                };
                Ok(Lifecycle { enter, leave })
            })
            .collect::<Result<Vec<_>>>()?;
        let depth = depth_groups
            .rows
            .iter()
            .map(|row| {
                let Some(Cell::String(name)) = row.first() else {
                    return Err(Error("invalid depth group".into()));
                };
                Ok(
                    match layout
                        .fixtures
                        .iter()
                        .position(|f| f.name.as_bytes() == name)
                    {
                        Some(index) => DepthSource::Pool(index as u32),
                        None => DepthSource::Group(name.clone()),
                    },
                )
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            pools,
            sectors: Self::sector_rows(layout)?,
            depth,
        })
    }

    fn valid(&self, layout: &MapLayout) -> bool {
        self.pools.len() == layout.fixtures.len()
            && self.depth.iter().all(|d| match d {
                DepthSource::Pool(i) => (*i as usize) < self.pools.len(),
                DepthSource::Group(name) => !name.is_empty(),
            })
            && Self::sector_rows(layout).is_ok_and(|rows| self.sectors == rows)
    }
}

fn finite(m: &Matrix) -> bool {
    m.iter().flatten().all(|v| v.is_finite())
}

impl MapLayout {
    pub(crate) fn valid(&self, map: &SceneResource) -> bool {
        let n = map.objects.len();
        let gaps = self
            .sectors
            .iter()
            .flatten()
            .filter(|v| v.is_none())
            .count();
        let mut ids = std::collections::BTreeSet::new();
        for &slot in self.recycle.iter().flatten() {
            let i = slot as usize;
            if !ids.insert(slot)
                || i >= n + gaps
                || (i < n && (map.objects[i].class != 0 || !map.objects[i].name.is_empty()))
            {
                return false;
            }
        }
        if map.groups.values().flatten().any(|i| ids.contains(i))
            || map
                .entities
                .keys()
                .chain(map.meshes.keys())
                .chain(map.groups.keys())
                .any(|i| ids.contains(i))
            || self.placements.len() != gaps
            || !(n..n + gaps).all(|i| ids.contains(&(i as u32)))
            || self.sectors.is_empty()
            || self.respawns.is_empty()
            || self
                .program
                .as_ref()
                .is_some_and(|program| !program.valid(self))
            || self
                .sectors
                .iter()
                .flatten()
                .flatten()
                .any(|id| !map.entities.contains_key(id))
            || !self.respawns.iter().all(finite)
            || [&self.checkpoints, &self.start, &self.finish]
                .into_iter()
                .flatten()
                .any(|p| {
                    p.template.is_empty() || p.matrices.is_empty() || !p.matrices.iter().all(finite)
                })
            || [&self.start, &self.finish]
                .into_iter()
                .flatten()
                .any(|p| p.matrices.len() != 1)
        {
            return false;
        }
        let mut used = std::collections::BTreeSet::new();
        let mut capacity = vec![0; self.fixtures.len()];
        let mut counts = vec![0; self.fixtures.len()];
        let mut sector = 0;
        for row in &self.placements {
            let i = row.pool as usize;
            let Some(pool) = self.fixtures.get(i) else {
                return false;
            };
            if row.sector == 0
                || row.sector < sector
                || row.sector as usize > self.sectors.len()
                || row.instance >= pool.capacity
                || !finite(&row.matrix)
            {
                return false;
            }
            if row.sector != sector {
                sector = row.sector;
                used.clear();
                counts.fill(0);
            }
            if !used.insert((i, row.instance)) {
                return false;
            }
            counts[i] += 1;
            capacity[i] = capacity[i].max(counts[i]);
        }
        let mut names = std::collections::BTreeSet::new();
        self.fixtures.iter().zip(capacity).all(|(p, count)| {
            !p.name.is_empty() && names.insert(&p.name) && count > 0 && count == p.capacity
        })
    }
}

/// Shared map bindings. One model can serve several placements in different
/// sectors. Keep the ordinal to reproduce the original one-match-per-tick delay.
pub(crate) struct BoundFixtures {
    pub finish: Option<u32>,
    pub rows: Vec<BoundFixture>,
    pub sectors: Vec<Vec<u32>>,
    pub pickups: crate::runtime::PickupPlan,
}

pub(crate) struct BoundFixture {
    pub lifecycle: Lifecycle,
    pub entity: u32,
    pub controller: Option<u32>,
    pub matrix: Matrix,
    pub name: Value,
}

pub(super) fn fixtures(game: &ActionHost<'_, impl Host>) -> Result<Arc<BoundFixtures>> {
    game.run
        .fixtures
        .clone()
        .ok_or_else(|| Error("missing active fixtures".into()))
}

/// Only the scene-local identifiers depend on earlier allocations in this session.
#[derive(Clone)]
pub(crate) struct LoadedMap {
    pub layout: Arc<MapLayout>,
    pub key: String,
    pub ids: Vec<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapPlacements {
    pub sector_attribute: u32,
    pub after_last_sector: u32,
    pub table: u32,
    pub groups: u32,
}

pub(super) fn active_map(game: &ActionHost<'_, impl Host>) -> Result<Arc<MapLayout>> {
    game.loaded_map()
        .map(|m| m.layout.clone())
        .ok_or_else(|| Error("missing loaded map layout".into()))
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
        let map = game.edit_map()?;
        let source = r.scene.borrow().resources[r.resource].source.clone();
        let kind = source.attribute_types[self.sector_attribute as usize]
            .as_ref()
            .expect("validated sector attribute");
        let layout = &map.layout;
        for (index, members) in layout.sectors.iter().enumerate() {
            let sector = Value::integer(index as i32 + 1);
            for &slot in members {
                if let Some(slot) = slot {
                    let entity = r.scene.borrow().resolve(&map.key, slot)?;
                    r.set_attribute(entity, kind, Some(&sector))?;
                } else {
                    map.ids.push(r.scene.borrow_mut().reserve_identity()?);
                }
            }
        }
        p.write(
            self.after_last_sector,
            Value::integer(layout.sectors.len() as i32 + 1),
        )?;
        let table = r.global(self.table)?;
        crate::runtime::reserve_rows(&mut r.scene.borrow_mut(), table, layout.placements.len())?;
        Ok(())
    }
}
