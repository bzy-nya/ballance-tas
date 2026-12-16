//! Retire the previous sector, allow its mechanisms to reset, then place
//! and activate the objects belonging to the new sector in level-table order.
use super::placement::{BoundFixture, Enter, Leave, fixtures};
use crate::runtime::ActionHost;
use crate::{
    Error, Result,
    host::{Host, RuntimeContext},
};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource, table::Table},
    rigid_body::{CollisionShape, RigidBody},
    scene::{
        SceneContext,
        parameters::{ParameterGraph, ParameterView},
    },
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sectors {
    pub controller: u32,
    pub selection: u32,
    pub level: u32,
    pub placements: u32,
    pub groups: u32,
    pub convex_bodies: u32,
    pub sphere_bodies: u32,
    pub convex_mesh: u32,
    pub transition_frames: u16,
}

#[derive(Clone)]
pub(crate) struct SectorState {
    pub active: bool,
    start: bool,
    remaining: u16,
    next: i32,
}

impl Default for SectorState {
    fn default() -> Self {
        Self {
            active: false,
            start: true,
            remaining: 0,
            next: 0,
        }
    }
}

fn table(scene: &SceneContext, id: u32) -> Result<&Table> {
    scene
        .tables
        .get(&id)
        .ok_or_else(|| Error("missing sector table".into()))
}
fn object(p: &ParameterView<'_>, slot: u32) -> Result<u32> {
    p.read_with(slot, Value::object_id)?
        .ok_or_else(|| Error("missing sector table reference".into()))
}
fn cell(table: &Table, row: i32, col: i32, p: &ParameterGraph) -> Result<Value> {
    table
        .cell_value(row, col, p)?
        .ok_or_else(|| Error(format!("missing sector data at row {row}, column {col}")))
}

impl SectorState {
    pub(crate) fn activate(&mut self, active: bool, reset: bool) {
        self.active = active;
        if reset {
            self.start = true;
            self.remaining = 0;
        }
    }

    pub(crate) fn advance(
        &mut self,
        def: &Sectors,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if std::mem::take(&mut self.start) {
            let old = game.level().previous_sector;
            // Capture the destination once. Activation can follow several ticks later.
            self.next = game.level().sector;
            game.update_level(|level| level.fixtures_enabled = false);
            self.remaining = if def.switch(old, false, p, game)? {
                def.transition_frames
            } else {
                0
            };
        } else if self.remaining > 0 {
            self.remaining -= 1;
            if self.remaining == 0 {
                game.update_level(|level| level.fixtures_enabled = true);
                def.switch(self.next, true, p, game)?;
            }
        }
        self.active = self.remaining > 0;
        Ok(self.active)
    }
}

impl Sectors {
    pub(crate) fn valid(&self, scene: &SceneResource) -> bool {
        self.transition_frames > 0
            && scene
                .owners
                .values()
                .any(|o| o.scripts.contains(&self.controller))
            && [
                self.selection,
                self.level,
                self.placements,
                self.groups,
                self.convex_bodies,
                self.sphere_bodies,
                self.convex_mesh,
            ]
            .into_iter()
            .all(|slot| scene.parameters.entries.contains_key(&slot))
    }

    fn switch(
        &self,
        sector: i32,
        on: bool,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if sector <= 0 {
            return Ok(true);
        }
        let fixtures = fixtures(game)?;
        let Some(rows) = fixtures.sectors.get((sector - 1) as usize) else {
            return Ok(true);
        };
        for &index in rows {
            if on && game.run.collected(crate::FixtureId(index)) {
                continue;
            }
            if !fixtures.rows[index as usize].switch(on, Some(self), self.convex_mesh, p, game)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn install_body(
        entity: u32,
        sphere: bool,
        name: &Value,
        material_table: u32,
        convex_mesh: u32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let def = {
            let scene = game.scene.borrow();
            let materials = table(&scene, material_table)?;
            let Some(row) =
                materials.find_row(materials.key_column, 1, name, 0, game.parameters)?
            else {
                return Ok(false);
            };
            let get = |column| cell(materials, row as i32, column, game.parameters);
            let mesh = scene.object(entity)?.current_mesh;
            let surface = mesh
                .map(|id| scene.object(id).map(|o| o.name.clone()))
                .transpose()?
                .unwrap_or_default();
            let collision = get(7)?.as_word()? != 0 && !surface.is_empty();
            let shape = if sphere || surface.is_empty() {
                CollisionShape::Sphere {
                    radius: if sphere { get(11)?.float()? } else { 1. },
                }
            } else {
                let guid = p.read_with(convex_mesh, |v| Ok(v.guid))?;
                p.write(convex_mesh, Value::object(guid, mesh))?;
                CollisionShape::Mesh {
                    surface,
                    convex: vec![convex_mesh],
                    concave: Vec::new(),
                }
            };
            RigidBody {
                fixed: get(1)?.as_word()? != 0,
                friction: get(2)?.float()?,
                elasticity: get(3)?.float()?,
                mass: get(4)?.float()?,
                group: String::from_utf8(get(5)?.string()?.to_vec())
                    .map_err(|_| Error("invalid sector collision group".into()))?,
                frozen: get(6)?.as_word()? != 0,
                collision,
                mass_center: (get(8)?.as_word()? == 0).then_some([0.; 3]),
                linear_damping: get(9)?.float()?,
                angular_damping: get(10)?.float()?,
                shape,
            }
        };
        let r = RuntimeContext {
            resource: game.key,
            scene: game.scene,
            parameters: game.parameters,
        };
        game.host.mechanism_body(entity, Some(&def), &r)?;
        Ok(true)
    }
}

impl BoundFixture {
    /// Setup and subsequent sector changes execute the same bound operations.
    /// Only the material tables are supplied by different scene instances.
    pub(super) fn switch(
        &self,
        on: bool,
        sector: Option<&Sectors>,
        convex_mesh: u32,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if on {
            {
                let mut scene = game.scene.borrow_mut();
                scene.set_matrix(self.entity, self.matrix, true)?;
                scene.set_visibility(self.entity, true, true)?;
            }
            if self.lifecycle.enter != Enter::Controller {
                let sphere = self.lifecycle.enter == Enter::Sphere;
                let table = match sector {
                    Some(d) => object(
                        p,
                        if sphere {
                            d.sphere_bodies
                        } else {
                            d.convex_bodies
                        },
                    )?,
                    None => game.required_object(
                        if sphere {
                            b"Physicalize_Balls"
                        } else {
                            b"Physicalize_Convex"
                        },
                        52,
                    )?,
                };
                return Sectors::install_body(
                    self.entity,
                    sphere,
                    &self.name,
                    table,
                    convex_mesh,
                    p,
                    game,
                );
            }
        } else if self.lifecycle.leave != Leave::Controller {
            if self.lifecycle.leave == Leave::RemoveBody {
                game.host
                    .mechanism_body(self.entity, None, &game.context())?;
            }
            game.scene
                .borrow_mut()
                .set_visibility(self.entity, false, true)?;
            return Ok(true);
        }
        if let Some(actor) = self.controller {
            game.request(actor, true, true, true)?;
        }
        Ok(true)
    }
}
