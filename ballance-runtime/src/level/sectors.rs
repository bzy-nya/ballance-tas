//! Retire the previous sector, allow its mechanisms to reset, then place
//! and activate the objects belonging to the new sector in level-table order.
use crate::runtime::ActionHost;
use crate::{
    Error, Result,
    host::{Host, RuntimeContext},
};
use ballance_host::{
    assets::{
        parameter::{BOOL, Value},
        scene::SceneResource,
        table::Table,
    },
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
            let (new, old) = {
                let scene = game.scene.borrow();
                let selection = table(&scene, object(p, def.selection)?)?;
                (
                    cell(selection, 0, 1, game.parameters)?.as_int()?,
                    cell(selection, 0, 2, game.parameters)?.as_int()?,
                )
            };
            self.next = new;
            def.set_enabled(false, p, game)?;
            self.remaining = if def.switch(old, false, p, game)? {
                def.transition_frames
            } else {
                0
            };
        } else if self.remaining > 0 {
            self.remaining -= 1;
            if self.remaining == 0 {
                def.set_enabled(true, p, game)?;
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

    fn set_enabled(
        &self,
        on: bool,
        p: &ParameterView<'_>,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let id = object(p, self.level)?;
        game.scene
            .borrow_mut()
            .tables
            .get_mut(&id)
            .ok_or_else(|| Error("missing current level table".into()))?
            .set_cell(0, 4, &Value::word(BOOL, u32::from(on)), game.parameters)?;
        Ok(())
    }

    fn switch(
        &self,
        sector: i32,
        on: bool,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if sector == 0 {
            return Ok(true);
        }
        let layout = object(p, self.placements)?;
        let groups = object(p, self.groups)?;
        let mut from = 0;
        loop {
            let data = {
                let scene = game.scene.borrow();
                let placements = table(&scene, layout)?;
                let Some(index) =
                    placements.find_row(0, 1, &Value::integer(sector), from, game.parameters)?
                else {
                    return Ok(true);
                };
                from = index as i32 + 1;
                let column = |col| cell(placements, index as i32, col, game.parameters);
                let name = column(1)?;
                let kind = match name.string()? {
                    b"PS_Levelstart" | b"PE_Levelende" => 1,
                    _ => {
                        let groups = table(&scene, groups)?;
                        let Some(row) =
                            groups.find_row(groups.key_column, 1, &name, 0, game.parameters)?
                        else {
                            return Ok(false);
                        };
                        cell(groups, row as i32, if on { 2 } else { 3 }, game.parameters)?
                            .as_int()?
                    }
                };
                if on && (!(1..=3).contains(&kind) || column(4)?.as_word()? != 1) {
                    continue;
                }
                let Some(entity) = column(3)?.object_id()? else {
                    continue;
                };
                (
                    entity,
                    kind,
                    name,
                    if on {
                        Some(column(2)?.float_values()?)
                    } else {
                        None
                    },
                )
            };
            let (entity, kind, name, placement) = data;
            if let Some(values) = placement {
                let matrix = values.as_chunks::<4>();
                let matrix = <[[f32; 4]; 4]>::try_from(matrix.0)
                    .ok()
                    .filter(|_| matrix.1.is_empty())
                    .ok_or_else(|| Error("invalid sector placement".into()))?;
                let mut scene = game.scene.borrow_mut();
                scene.set_matrix(entity, matrix, true)?;
                scene.set_visibility(entity, true, true)?;
            }
            if kind == 1 {
                let actor = game.scene.borrow().object(entity)?.scripts.first().copied();
                if let Some(actor) = actor {
                    game.request(actor, true, true, true)?;
                }
            } else if on {
                let sphere = kind == 3;
                let table = object(
                    p,
                    if sphere {
                        self.sphere_bodies
                    } else {
                        self.convex_bodies
                    },
                )?;
                if !Self::install_body(entity, sphere, &name, table, self.convex_mesh, p, game)? {
                    return Ok(false);
                }
            } else {
                if kind == 2 {
                    let r = RuntimeContext {
                        resource: game.key,
                        scene: game.scene,
                        parameters: game.parameters,
                    };
                    game.host.mechanism_body(entity, None, &r)?;
                }
                game.scene
                    .borrow_mut()
                    .set_visibility(entity, false, true)?;
            }
        }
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
