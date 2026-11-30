//! Instantiate the selected map and register its objects for sector setup and unloading.
use crate::runtime::ActionHost;
use crate::{Error, Result, host::Host};
use ballance_host::{
    assets::{parameter::Value, scene::SceneResource},
    scene::{LoadPolicy, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapLoad {
    pub reset_tables: [u32; 4],
    pub selected_level: u32,
    pub catalog: u32,
    pub loaded_groups: u32,
    pub catalog_row: u32,
    pub group: u32,
}

impl MapLoad {
    pub(crate) fn valid(&self, scene: &SceneResource) -> bool {
        [
            self.selected_level,
            self.catalog,
            self.loaded_groups,
            self.catalog_row,
            self.group,
        ]
        .into_iter()
        .all(|id| scene.parameters.entries.contains_key(&id))
            && self
                .reset_tables
                .iter()
                .all(|id| scene.tables.contains_key(id))
    }

    pub(crate) fn load(
        &self,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        {
            let mut scene = game.scene.borrow_mut();
            for local in self.reset_tables {
                let table = scene.resolve(game.key, local)?;
                scene.restore_initial(table)?;
            }
        }
        let table = |slot| {
            p.read_with(slot, Value::object_id)?
                .ok_or_else(|| Error("missing map table".into()))
        };
        let selection = table(self.selected_level)?;
        let catalog = table(self.catalog)?;
        let registry = table(self.loaded_groups)?;
        let (row, file) = {
            let scene = game.scene.borrow();
            let cell = |id, row| {
                scene
                    .tables
                    .get(&id)
                    .ok_or_else(|| Error("invalid map table".into()))?
                    .cell_value(row, 0, game.parameters)
            };
            let Some(level) = cell(selection, 0)? else {
                return Ok(false);
            };
            let row = level.as_int()?.wrapping_sub(1);
            let file = cell(catalog, row)?
                .map(|v| v.string().map(<[u8]>::to_vec))
                .transpose()?;
            (row, file)
        };
        p.write(self.catalog_row, Value::integer(row))?;
        let Some(file) = file else { return Ok(false) };
        let policy = LoadPolicy {
            dynamic: true,
            reuse_meshes: true,
            reuse_materials: true,
        };
        let Some((key, objects)) = game.instantiate_resource(&file, policy, true)? else {
            return Ok(false);
        };
        let mut scene = game.scene.borrow_mut();
        let map = game
            .resources
            .definition(&scene.resources[&key].source)?
            .map
            .as_ref()
            .ok_or_else(|| Error("selected level has no map layout".into()))?;
        game.resources.map = Some(map.instantiate(&scene, &key)?.into());
        let group = scene.create(23, b"All_Level".to_vec(), game.key, true)?;
        let kind = p.read_with(self.group, |v| Ok(v.guid))?;
        let value = Value::object(kind, Some(group));
        p.write(self.group, value.clone())?;
        let count = objects.len() as u64;
        scene.extend_group_members(group, objects)?;
        game.stats.map_objects_loaded += count;
        let values = [value, Value::integer(1)];
        let table = scene
            .tables
            .get(&registry)
            .ok_or_else(|| Error("missing loaded groups table".into()))?;
        if let Ok(key) = usize::try_from(table.key_column)
            && let Some(value) = values.get(key)
            && table
                .find_row(key as i32, 1, value, 0, game.parameters)?
                .is_some()
        {
            return Ok(false);
        }
        let row = scene.insert_table_row(registry, None, game.parameters)? as i32;
        let table = scene.tables.get_mut(&registry).expect("validated table");
        for (i, value) in values.iter().enumerate() {
            table.set_cell(row, i as i32, value, game.parameters)?;
        }
        Ok(true)
    }
}
