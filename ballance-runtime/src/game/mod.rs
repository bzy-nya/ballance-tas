//! Game startup, resource loading and transitions between menus and levels.
pub mod diagnostics;
pub mod flow;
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
    scene::{LoadPolicy},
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
impl Base {
    pub fn controllers(&self) -> [u32; 8] {
        [
            self.load,
            self.unload_all,
            self.unload_group,
            self.unload_batch,
            self.show_progress,
            self.diagnostics.controller,
            self.startup.controller,
            self.startup.events,
        ]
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
        name: Vec<u8>,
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
    unload: [Unload; 3],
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
        d.controllers()
            .iter()
            .position(|c| *c == id)
            .map(|i| self.active[i])
    }
    pub fn activate(
        &mut self,
        d: &Base,
        id: u32,
        active: bool,
        reset: bool,
        scene: &mut ballance_host::scene::SceneContext,
    ) {
        let ids = d.controllers();
        let i = ids
            .iter()
            .position(|c| *c == id)
            .expect("loading controller");
        self.active[i] = active;
        if id == d.diagnostics.controller {
            self.diagnostics.activate(active, reset, scene);
            return;
        }
        if id == d.startup.events {
            self.flow.activate(active, reset);
        }
        if id == d.startup.controller && reset {
            self.startup = Default::default();
        }
        if reset {
            match i {
                0 => self.load = BatchLoad::Requested,
                1..=3 => self.unload[i - 1] = Unload::Requested,
                4 => {
                    self.progress_requested = true;
                    self.part_loaded = Notification::Unarmed;
                }
                _ => {}
            }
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
    pub fn advance_by_index(
        &mut self,
        d: &Base,
        index: usize,
        id: u32,
        input: &dyn FrameInput,
        p: &ballance_host::scene::parameters::ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        self.active[index] = match index {
            0 => self.advance_load(d, game)?,
            1..=3 => self.unload[index - 1].advance(d, id, game)?,
            4 => self.advance_progress(d, game)?,
            6 => self.startup.advance(d, input.delta_millis(), p, game)?,
            7 => self.flow.advance(d, input, game)?,
            _ => {
                self.diagnostics
                    .advance(&d.diagnostics, input, &game.context())?;
                true
            }
        };
        Ok(self.active[index])
    }

    #[inline]
    pub fn flow_is_dormant(&self) -> bool {
        self.active[7] && self.flow.is_dormant()
    }
    fn advance_load(&mut self, d: &Base, game: &mut ActionHost<'_, impl Host>) -> Result<bool> {
        match &mut self.load {
            BatchLoad::Idle => return Ok(false),
            BatchLoad::Requested => {
                let Some(name) = d.load_resources(game)? else {
                    self.load = BatchLoad::Idle;
                    return Ok(false);
                };
                self.load = BatchLoad::Announce { frames: 2, name };
            }
            BatchLoad::Announce { frames, name } => {
                *frames -= 1;
                if *frames == 0 {
                    broadcast(d, b"Loaded", vec![Value::text(name)], game)?;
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

fn broadcast(
    _d: &Base,
    kind: &[u8],
    _values: Vec<Value>,
    game: &mut ActionHost<'_, impl Host>,
) -> Result<()> {
    if let Some(signal) = crate::Signal::from_bytes(kind) {
        game.send_signal(crate::DispatchedSignal {
            kind: signal,
            target: crate::SignalTarget::Broadcast(19),
        });
    }
    Ok(())
}
impl Base {
    fn load_resources(&self, game: &mut ActionHost<'_, impl Host>) -> Result<Option<Vec<u8>>> {
        let r = game.context();
        let request = r.global(self.load_request)?;
        let registry = r.global(self.registry)?;
        let (catalog, start, end, batch) = {
            let scene = r.scene.borrow();
            let t = &scene.tables[&request];
            let Some(catalog) = t
                .cell_value(0, 0, r.parameters)?
                .map(|v| v.object_id())
                .transpose()?
                .flatten()
            else {
                return Ok(None);
            };
            let index = |col| {
                t.cell_value(0, col, r.parameters)?
                    .ok_or_else(|| Error("incomplete resource load request".into()))?
                    .as_int()
            };
            (catalog, index(1)?, index(2)?, index(3)?)
        };
        let (name, entries) = {
            let scene = r.scene.borrow();
            let t = scene
                .tables
                .get(&catalog)
                .ok_or_else(|| Error("missing resource catalog".into()))?;
            let mut name = scene.object(catalog)?.name.clone();
            name.extend_from_slice(b"_Loaded");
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
            (name, entries)
        };
        for (file, filename, init) in entries {
            let policy = LoadPolicy {
                dynamic: true,
                reuse_meshes: true,
                reuse_materials: true,
            };
            if game.instantiate_resource(&file, policy, true)?.is_none() {
                return Ok(None);
            }
            let stem = &filename[..filename.len().saturating_sub(4)];
            let mut scene = r.scene.borrow_mut();
            let group = scene.find_global(&[b"All_", stem].concat(), 23);
            let value = Value::object(OBJECT, group);
            if scene.tables[&registry]
                .find_row(0, 1, &value, 0, r.parameters)?
                .is_some()
            {
                return Ok(None);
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
        Ok(Some(name))
    }
}

impl Unload {
    fn advance(&mut self, d: &Base, id: u32, game: &mut ActionHost<'_, impl Host>) -> Result<bool> {
        let r = game.context();
        let registry = r.global(d.registry)?;
        let request = r.global(d.unload_request)?;
        let (selected, retiring) = match std::mem::take(self) {
            Self::Idle => return Ok(false),
            Self::NextFrame(selected) => (selected, true),
            Self::Requested if id == d.unload_all => (Selection::All, false),
            Self::Requested => {
                let column = i32::from(id == d.unload_batch);
                let Some(value) =
                    r.scene.borrow().tables[&request].cell_value(0, column, r.parameters)?
                else {
                    return Ok(false);
                };
                (
                    if id == d.unload_group {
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
        let mut matched = false;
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
                Selection::All => b"Deleted_All".as_slice(),
                Selection::Group(_) => b"deleted",
                Selection::Batch(_) if matched => b"Deleted_LoadID",
                Selection::Batch(_) => return Ok(false),
            };
            broadcast(d, message, Vec::new(), game)?;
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
