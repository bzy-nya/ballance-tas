//! Game startup, resource loading and transitions between menus and levels.
pub mod diagnostics;
pub mod extensions;
pub mod flow;
pub mod rules;
pub mod settings;
pub mod startup;
pub mod state;
pub use settings::GameSettings;
pub use state::LevelProgress;

use crate::{
    Error, FrameInput, Result,
    host::{Host, Lifecycle},
    runtime::{ActionHost, Notification},
};
use ballance_host::{
    assets::{
        lifecycle::Dependencies,
        parameter::{COLOR, OBJECT, VECTOR2, Value},
        scene::SceneResource,
        table::{Cell, ColumnType},
    },
    scene::LoadPolicy,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Base {
    pub startup: startup::Startup,
    pub flow: flow::GameFlow,
    pub owner: u32,
    pub load: u32,
    pub unload_all: u32,
    pub unload_group: u32,
    pub unload_batch: u32,
    pub show_progress: u32,
    pub load_request: u32,
    pub unload_request: u32,
    pub registry: u32,
    pub dependencies: Dependencies,
    pub progress_sprite: u32,
    pub progress_material: u32,
    pub progress_parts: f32,
    pub progress_height: f32,
    pub progress_colors: [[f32; 4]; 2],
    pub diagnostics: diagnostics::Diagnostics,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GameController {
    Load,
    UnloadAll,
    UnloadGroup,
    UnloadBatch,
    Progress,
    Diagnostics,
    Startup,
    Flow,
}

impl Base {
    pub(crate) fn bindings(&self) -> [(u32, GameController); 8] {
        use GameController::*;
        [
            (self.load, Load),
            (self.unload_all, UnloadAll),
            (self.unload_group, UnloadGroup),
            (self.unload_batch, UnloadBatch),
            (self.show_progress, Progress),
            (self.diagnostics.controller, Diagnostics),
            (self.startup.controller, Startup),
            (self.startup.events, Flow),
        ]
    }
    pub fn controllers(&self) -> [u32; 8] {
        self.bindings().map(|(slot, _)| slot)
    }
    pub(crate) fn valid(&self, scene: &SceneResource) -> bool {
        let ids = self.controllers();
        scene
            .owners
            .get(&self.owner)
            .is_some_and(|o| ids.iter().all(|id| o.scripts.contains(id)))
            && ids.iter().enumerate().all(|(i, id)| !ids[..i].contains(id))
            && [self.load_request, self.unload_request]
                .iter()
                .all(|id| scene.tables.contains_key(id))
            && scene.tables.get(&self.registry).is_some_and(|t| {
                t.key_column == 0
                    && t.columns.len() == 2
                    && matches!(
                        t.columns[0].kind,
                        ColumnType::Object | ColumnType::Parameter(_)
                    )
                    && t.columns[1].kind == ColumnType::Integer
            })
            && scene
                .objects
                .get(self.progress_sprite as usize)
                .is_some_and(|o| o.class == 27)
            && scene
                .objects
                .get(self.progress_material as usize)
                .is_some_and(|o| o.class == 30)
            && self.progress_parts.is_finite()
            && self.progress_parts > 0.
            && self.progress_height.is_finite()
            && scene.tables.contains_key(&self.diagnostics.settings)
    }
}

#[derive(Default, Clone)]
enum BatchLoad {
    #[default]
    Idle,
    Requested,
    Announce {
        frames: u8,
    },
}
#[derive(Default, Clone)]
enum Unload {
    #[default]
    Idle,
    Requested,
    NextFrame(Selection),
}
#[derive(Clone, Copy)]
enum Selection {
    All,
    Group(Option<u32>),
    Batch(i32),
}
#[derive(Default, Clone)]
pub(crate) struct BaseState {
    load: BatchLoad,
    unload_all: Unload,
    unload_group: Unload,
    unload_batch: Unload,
    progress: f32,
    progress_requested: bool,
    part_loaded: Notification,
    active: [bool; 8],
    flow: flow::FlowState,
    startup: startup::StartupState,
    diagnostics: diagnostics::DebugDisplay,
}
impl BaseState {
    pub(crate) fn notify(
        &mut self,
        d: &Base,
        slot: u32,
        event: Lifecycle,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if slot != d.diagnostics.controller {
            return Ok(false);
        }
        match event {
            Lifecycle::Load => self.diagnostics.load(&d.diagnostics, &game.context())?,
            Lifecycle::Delete => self.diagnostics.release(&mut game.scene.borrow_mut()),
            _ => {}
        }
        Ok(true)
    }

    pub fn active(&self, d: &Base, id: u32) -> Option<bool> {
        d.bindings()
            .into_iter()
            .find(|&(slot, _)| slot == id)
            .map(|(_, controller)| self.active[controller as usize])
    }
    pub fn activate(
        &mut self,
        controller: GameController,
        active: bool,
        reset: bool,
        scene: &mut ballance_host::scene::SceneContext,
    ) {
        use GameController::*;
        self.active[controller as usize] = active;
        match controller {
            Diagnostics => self.diagnostics.activate(active, reset, scene),
            Flow => self.flow.activate(active, reset),
            Startup if reset => self.startup = Default::default(),
            Load if reset => self.load = BatchLoad::Requested,
            UnloadAll if reset => self.unload_all = Unload::Requested,
            UnloadGroup if reset => self.unload_group = Unload::Requested,
            UnloadBatch if reset => self.unload_batch = Unload::Requested,
            Progress if reset => {
                self.progress_requested = true;
                self.part_loaded = Notification::Unarmed;
            }
            _ => {}
        }
    }
    pub fn receive(&mut self, d: &Base, kind: crate::Signal) -> Option<u32> {
        self.startup.receive(kind);
        if kind == crate::Signal::PartLoaded && self.part_loaded.receive() {
            Some(d.show_progress)
        } else {
            self.flow.receive(kind).then_some(d.startup.events)
        }
    }
    pub fn advance(
        &mut self,
        d: &Base,
        controller: GameController,
        input: &dyn FrameInput,
        p: &ballance_host::scene::parameters::ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        use GameController::*;
        let active = match controller {
            Load => self.advance_load(d, game)?,
            UnloadAll => self.unload_all.advance(d, controller, game)?,
            UnloadGroup => self.unload_group.advance(d, controller, game)?,
            UnloadBatch => self.unload_batch.advance(d, controller, game)?,
            Progress => self.advance_progress(d, game)?,
            Startup => self.startup.advance(d, input.delta_millis(), p, game)?,
            Flow => self.flow.advance(d, input, game)?,
            Diagnostics => {
                self.diagnostics
                    .advance(&d.diagnostics, input, &game.context())?;
                true
            }
        };
        self.active[controller as usize] = active;
        Ok(active)
    }

    #[inline]
    pub fn flow_is_dormant(&self) -> bool {
        self.flow.is_dormant()
    }
    fn advance_load(&mut self, d: &Base, game: &mut ActionHost<'_, impl Host>) -> Result<bool> {
        match &mut self.load {
            BatchLoad::Idle => return Ok(false),
            BatchLoad::Requested => {
                if !d.load_resources(game)? {
                    self.load = BatchLoad::Idle;
                    return Ok(false);
                }
                self.load = BatchLoad::Announce { frames: 2 };
            }
            BatchLoad::Announce { frames } => {
                *frames -= 1;
                if *frames == 0 {
                    game.send_to(crate::Signal::Loaded, game.context().global(d.owner)?);
                    self.load = BatchLoad::Idle;
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    fn advance_progress(&mut self, d: &Base, game: &mut ActionHost<'_, impl Host>) -> Result<bool> {
        let r = game.context();
        let sprite = r.global(d.progress_sprite)?;
        let starting = std::mem::take(&mut self.progress_requested);
        let received = self.part_loaded.take();
        if starting {
            self.progress = 0.;
            r.scene.borrow_mut().set_visibility(sprite, true, false)?;
        }
        if starting || received {
            self.progress += 1. / d.progress_parts;
            let mut scene = r.scene.borrow_mut();
            let props = &mut scene.object_mut(sprite)?.properties;
            props.insert(
                "size_2d".into(),
                Value::floats(VECTOR2, [self.progress, d.progress_height]),
            );
            props.insert("homogeneous_coordinates".into(), Value::truth(true));
            let diffuse = std::array::from_fn::<_, 4, _>(|i| {
                d.progress_colors[0][i]
                    + (d.progress_colors[1][i] - d.progress_colors[0][i]) * self.progress
            });
            let material = scene.resolve(game.key, d.progress_material)?;
            scene
                .object_mut(material)?
                .properties
                .insert("diffuse".into(), Value::floats(COLOR, diffuse));
        }
        if self.progress >= 1. {
            self.part_loaded = Notification::Unarmed;
            return Ok(false);
        }
        // Register immediately at startup, then one frame after each part.
        if !received {
            self.part_loaded = Notification::Waiting;
            return Ok(false);
        }
        Ok(true)
    }
}

impl Base {
    fn load_resources(&self, game: &mut ActionHost<'_, impl Host>) -> Result<bool> {
        let r = game.context();
        let request = r.global(self.load_request)?;
        let registry = r.global(self.registry)?;
        let (entries, batch) = if let Some(files) = game.level_files() {
            let entries = files
                .iter()
                .map(|file| {
                    let filename = file.rsplit(|&b| b == b'\\').next().unwrap_or_default();
                    (file.clone(), filename.to_vec(), true)
                })
                .collect::<Vec<_>>();
            (entries, 1)
        } else {
            let (catalog, start, end, batch) = {
                let scene = r.scene.borrow();
                let t = &scene.tables[&request];
                let Some(catalog) = t
                    .cell_value(0, 0, r.parameters)?
                    .map(|v| v.object_id())
                    .transpose()?
                    .flatten()
                else {
                    return Ok(false);
                };
                let index = |col| {
                    t.cell_value(0, col, r.parameters)?
                        .ok_or_else(|| Error("incomplete resource load request".into()))?
                        .as_int()
                };
                (catalog, index(1)?, index(2)?, index(3)?)
            };
            let entries = {
                let scene = r.scene.borrow();
                let t = scene
                    .tables
                    .get(&catalog)
                    .ok_or_else(|| Error("missing resource catalog".into()))?;
                let mut entries = Vec::new();
                let count = t.rows.len() as i32;
                if start >= 0 && start < count {
                    let end = if end == -1 { count - 1 } else { end };
                    if !(0..count).contains(&end) {
                        return Err(Error("invalid resource batch range".into()));
                    }
                    let mut row = start;
                    loop {
                        let text = |column| -> Result<Vec<u8>> {
                            t.cell_value(row, column, r.parameters)?
                                .ok_or_else(|| Error("missing resource filename".into()))?
                                .string()
                                .map(<[u8]>::to_vec)
                        };
                        let mut file = text(0)?;
                        let filename = text(1)?;
                        file.extend_from_slice(&filename);
                        let init = t
                            .cell_value(row, 2, r.parameters)?
                            .is_some_and(|v| v.as_word().is_ok_and(|value| value != 0));
                        entries.push((file, filename, init));
                        if row == end {
                            break;
                        }
                        row = (row + 1) % count;
                    }
                }
                entries
            };
            (entries, batch)
        };
        for (file, filename, init) in entries {
            let stem = &filename[..filename.len().saturating_sub(4)];
            if game.reserve_backdrop(stem, batch)? {
                continue;
            }
            let policy = LoadPolicy {
                dynamic: true,
                reuse_meshes: true,
                reuse_materials: true,
            };
            if game.instantiate_resource(&file, policy, true)?.is_none() {
                return Ok(false);
            }
            let mut scene = r.scene.borrow_mut();
            let group = scene.find_global(&[b"All_", stem].concat(), 23);
            let value = Value::object(OBJECT, group);
            if scene.tables[&registry]
                .find_row(0, 1, &value, 0, r.parameters)?
                .is_some()
            {
                return Ok(false);
            }
            let row = scene.insert_table_row(registry, None, r.parameters)? as i32;
            let t = scene.tables.get_mut(&registry).unwrap();
            t.set_cell(row, 0, &value, r.parameters)?;
            t.set_cell(row, 1, &Value::integer(batch), r.parameters)?;
            let startup = init
                .then(|| scene.find_global(&[stem, b"_Init"].concat(), 8))
                .flatten();
            drop(scene);
            if let Some(startup) = startup {
                game.request(startup, true, true, true)?;
            }
        }
        Ok(true)
    }
}

impl Unload {
    fn advance(
        &mut self,
        d: &Base,
        controller: GameController,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let r = game.context();
        let registry = r.global(d.registry)?;
        let request = r.global(d.unload_request)?;
        let (selected, retiring) = match std::mem::take(self) {
            Self::Idle => return Ok(false),
            Self::NextFrame(selected) => (selected, true),
            Self::Requested if controller == GameController::UnloadAll => (Selection::All, false),
            Self::Requested => {
                let column = i32::from(controller == GameController::UnloadBatch);
                let Some(value) =
                    r.scene.borrow().tables[&request].cell_value(0, column, r.parameters)?
                else {
                    return Ok(false);
                };
                (
                    if controller == GameController::UnloadGroup {
                        Selection::Group(value.object_id()?)
                    } else {
                        Selection::Batch(value.as_int()?)
                    },
                    false,
                )
            }
        };
        let mut groups = Vec::new();
        let mut removed = Vec::new();
        let mut matched = match selected {
            Selection::Batch(batch) => game.unload_backdrop(Some(batch), retiring),
            Selection::All => game.unload_backdrop(None, retiring),
            Selection::Group(_) => false,
        };
        {
            let mut scene = r.scene.borrow_mut();
            let t = scene.tables.get_mut(&registry).unwrap();
            if let Selection::Group(group) = selected {
                if !retiring {
                    let Some(row) =
                        t.find_row(0, 1, &Value::object(OBJECT, group), 0, r.parameters)?
                    else {
                        return Ok(false);
                    };
                    removed.extend(t.rows.remove(row));
                }
                groups.extend(group);
            } else {
                let mut row = 0;
                while row < t.rows.len() {
                    if let Selection::Batch(batch) = selected
                        && !matches!(t.rows[row].get(1), Some(Cell::Integer(n)) if *n == batch)
                    {
                        row += 1;
                        continue;
                    }
                    matched = true;
                    if let Some(value) = t.cell_value(row as i32, 0, r.parameters)? {
                        groups.extend(value.object_id()?);
                    }
                    if retiring {
                        removed.extend(t.rows.remove(row));
                    } else {
                        row += 1;
                    }
                }
                if let Selection::All = selected {
                    groups.reverse();
                }
            }
        }
        game.retire_table_cells(registry, removed);
        if retiring {
            for group in groups {
                game.retire_object(group, &d.dependencies)?;
            }
            let message = match selected {
                Selection::All => crate::Signal::DeletedAll,
                Selection::Group(_) => crate::Signal::Deleted,
                Selection::Batch(_) if matched => crate::Signal::DeletedLoadId,
                Selection::Batch(_) => return Ok(false),
            };
            game.send_to(message, r.global(d.owner)?);
            return Ok(false);
        }
        for group in groups {
            let members = r.scene.borrow().object(group)?.group.clone();
            game.deactivate_object(group)?;
            for member in members {
                game.deactivate_object(member)?;
            }
        }
        *self = Self::NextFrame(selected);
        Ok(true)
    }
}
