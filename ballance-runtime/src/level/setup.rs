//! Build the selected level, install its fixtures and issue the loading notifications.
use super::{
    load::MapLoad,
    placement::{MapPlacements, RespawnMarkers},
    terrain::Terrain,
};
use crate::runtime::ActionHost;
use crate::{Error, Result, host::Host};
use ballance_host::{
    assets::{
        lifecycle::Dependencies,
        parameter::{ENTITY_3D, MATRIX, OBJECT, Value},
        scene::SceneResource,
    },
    rigid_body::RigidBody,
    scene::parameters::ParameterView,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LevelSetup {
    pub controller: u32,
    pub map: MapLoad,
    pub terrain: Terrain,
    pub placements: MapPlacements,
    pub respawns: RespawnMarkers,
    pub copy_checkpoint: Dependencies,
    pub copy_fixture: Dependencies,
    pub release_group: Dependencies,
    pub fix_cube: RigidBody,
    pub convex_mesh: u32,
    pub initial_fixture_index: usize,
}
impl LevelSetup {
    pub(crate) fn valid(&self, s: &SceneResource) -> bool {
        self.map.valid(s)
            && self.terrain.valid(s)
            && self.placements.valid(s)
            && s.tables.contains_key(&self.respawns.table)
            && s.parameters.entries.contains_key(&self.convex_mesh)
            && s.owners
                .values()
                .any(|owner| owner.scripts.contains(&self.controller))
    }
}

#[derive(Clone, Default)]
enum Stage {
    #[default]
    LoadMap,
    MusicFiles,
    Music,
    Tutorial,
    FixtureFiles,
    Checkpoints,
    Start,
    Finish,
    Settle(u8),
    Reset(usize),
    Rails {
        rails: Vec<u32>,
        reference: u32,
        index: usize,
    },
    Preload {
        group: u32,
        next: usize,
    },
    Done,
}

#[derive(Clone, Default)]
pub(crate) struct SetupState {
    pub active: bool,
    stage: Stage,
    waiting: Option<u32>,
    sounds: crate::sound::SoundPreload,
}
impl SetupState {
    pub fn activate(&mut self, active: bool, reset: bool) {
        self.active = active;
        if reset {
            self.stage = Stage::LoadMap;
            self.waiting = None;
        }
    }

    pub fn advance(
        &mut self,
        d: &LevelSetup,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        if self.waiting.is_some_and(|actor| game.is_scheduled(actor)) {
            return Ok(true);
        }
        self.waiting = None;
        loop {
            let stage = std::mem::take(&mut self.stage);
            self.stage = match stage {
                Stage::LoadMap => {
                    if !d.map.load(p, game)? {
                        Stage::Done
                    } else {
                        self.waiting =
                            batch(game, b"3D Entities\\", &[b"Musicfiles.nmo".to_vec()])?;
                        progress(d, game)?;
                        Stage::MusicFiles
                    }
                }
                Stage::MusicFiles => {
                    clear_files(game)?;
                    music(d, p, game)?;
                    self.waiting = request(game, b"Music_Init")?;
                    Stage::Music
                }
                Stage::Music => {
                    let settings = game.required_object(b"GameSettings", 52)?;
                    let tutorial = p.read(d.map.catalog_row)?.as_int()? == 0
                        && game.table_cell(settings, 0, 12)?.as_word()? != 0;
                    if tutorial {
                        self.waiting = batch(game, b"3D Entities\\", &[b"Tutorial.nmo".to_vec()])?;
                    }
                    Stage::Tutorial
                }
                Stage::Tutorial => {
                    clear_files(game)?;
                    let current = game.required_object(b"CurrentLevel", 52)?;
                    let row = p.read(d.map.catalog_row)?.as_int()?;
                    let kind = game.table_cell(game.required_object(b"AllLevel", 52)?, row, 1)?;
                    let ball = game.scene.borrow().find_global(kind.string()?, 41);
                    let frame = game.scene.borrow().find_global(b"Ball_Pos_Frame", 33);
                    game.set_table_cell(current, 0, 1, &Value::object(ENTITY_3D, ball))?;
                    game.set_table_cell(current, 0, 2, &Value::object(ENTITY_3D, frame))?;
                    d.placements.install(p, game)?;
                    progress(d, game)?;
                    let mut files = Vec::new();
                    let groups = game.context().global(d.placements.groups)?;
                    for i in 0..row_count(game, groups) {
                        if game.table_cell(groups, i as i32, 1)?.as_int()? > 0 {
                            files.push(
                                [game.table_cell(groups, i as i32, 0)?.string()?, b".nmo"].concat(),
                            );
                        }
                    }
                    self.waiting = batch(game, b"3D Entities\\PH\\", &files)?;
                    Stage::FixtureFiles
                }
                Stage::FixtureFiles => {
                    clear_files(game)?;
                    progress(d, game)?;
                    self.waiting = marker_batch(game, b"PC_Checkpoints")?;
                    Stage::Checkpoints
                }
                Stage::Checkpoints => {
                    clear_files(game)?;
                    d.checkpoints(game)?;
                    progress(d, game)?;
                    d.respawns.install(game)?;
                    self.waiting = marker_batch(game, b"PS_Levelstart")?;
                    Stage::Start
                }
                Stage::Start => {
                    clear_files(game)?;
                    d.endpoint(b"PS_Levelstart", 1, game)?;
                    progress(d, game)?;
                    self.waiting = marker_batch(game, b"PE_Levelende")?;
                    Stage::Finish
                }
                Stage::Finish => {
                    clear_files(game)?;
                    let sector = p.read(d.placements.after_last_sector)?.as_int()? - 1;
                    d.endpoint(b"PE_Levelende", sector, game)?;
                    progress(d, game)?;
                    d.prepare_fixtures(game)?;
                    let cube = game.required_object(b"FixCube", 41)?;
                    game.host
                        .mechanism_body(cube, Some(&d.fix_cube), &game.context())?;
                    game.set_table_cell(
                        game.required_object(b"CurrentLevel", 52)?,
                        0,
                        4,
                        &Value::truth(true),
                    )?;
                    let table = game.context().global(d.placements.table)?;
                    for index in 0..row_count(game, table) {
                        d.switch_fixture(index, true, p, game)?;
                    }
                    self.stage = Stage::Settle(4);
                    return Ok(true);
                }
                Stage::Settle(frames) if frames > 1 => {
                    self.stage = Stage::Settle(frames - 1);
                    return Ok(true);
                }
                Stage::Settle(_) => {
                    game.set_table_cell(
                        game.required_object(b"CurrentLevel", 52)?,
                        0,
                        4,
                        &Value::truth(false),
                    )?;
                    Stage::Reset(0)
                }
                Stage::Reset(mut index) => {
                    let table = game.context().global(d.placements.table)?;
                    let count = row_count(game, table);
                    while index < count {
                        let delayed = d.switch_fixture(index, false, p, game)?;
                        index += 1;
                        if delayed {
                            self.stage = Stage::Reset(index);
                            return Ok(true);
                        }
                    }
                    progress(d, game)?;
                    let rails = game.group_members(b"Phys_FloorRails");
                    let reference = if rails.is_empty() {
                        0
                    } else {
                        game.required_object(b"FixCube", 41)?
                    };
                    Stage::Rails {
                        rails,
                        reference,
                        index: 0,
                    }
                }
                Stage::Rails {
                    rails,
                    reference,
                    index,
                } => {
                    if let Some(&rail) = rails.get(index) {
                        super::terrain::reflect_rail(
                            &mut game.scene.borrow_mut(),
                            rail,
                            reference,
                        )?;
                        self.stage = Stage::Rails {
                            rails,
                            reference,
                            index: index + 1,
                        };
                        return Ok(true);
                    }
                    d.apply_materials(p, game)?;
                    if !d.terrain.install(p, game)? {
                        Stage::Done
                    } else {
                        progress(d, game)?;
                        let mut scene = game.scene.borrow_mut();
                        let group = scene.create(23, b"SoundPreLoad".to_vec(), game.key, true)?;
                        let sounds: Vec<_> = scene
                            .objects()
                            .filter(|o| matches!(o.class, 24 | 25))
                            .map(|o| o.id)
                            .collect();
                        scene.extend_group_members(group, sounds)?;
                        Stage::Preload { group, next: 0 }
                    }
                }
                Stage::Preload { group, next } => {
                    let sound = game.scene.borrow().object(group)?.group.get(next).copied();
                    self.sounds.next(&mut game.scene.borrow_mut(), sound);
                    if sound.is_some() {
                        self.stage = Stage::Preload {
                            group,
                            next: next + 1,
                        };
                        return Ok(true);
                    }
                    game.retire_object(group, &d.release_group)?;
                    let mut scene = game.scene.borrow_mut();
                    let textures: Vec<_> = scene
                        .objects()
                        .filter(|o| o.class == 31)
                        .map(|o| o.id)
                        .collect();
                    for texture in textures {
                        scene
                            .object_mut(texture)?
                            .properties
                            .insert("texture_resident".into(), Value::truth(true));
                    }
                    Stage::Done
                }
                Stage::Done => {
                    self.active = false;
                    return Ok(false);
                }
            };
            if self.waiting.is_some() {
                return Ok(true);
            }
        }
    }
}

fn row_count(game: &ActionHost<'_, impl Host>, table: u32) -> usize {
    game.scene.borrow().tables[&table].rows.len()
}
fn append(game: &mut ActionHost<'_, impl Host>, table: u32, values: &[Value]) -> Result<()> {
    let row = game
        .scene
        .borrow_mut()
        .insert_table_row(table, None, game.parameters)? as i32;
    for (col, v) in values.iter().enumerate() {
        game.set_table_cell(table, row, col as i32, v)?;
    }
    Ok(())
}
fn clear_files(game: &mut ActionHost<'_, impl Host>) -> Result<()> {
    let table = game.required_object(b"Levelinit_Loading", 52)?;
    let rows = {
        let mut s = game.scene.borrow_mut();
        let t = s.tables.get_mut(&table).unwrap();
        t.order = 0;
        std::mem::take(&mut t.rows)
    };
    game.retire_table_cells(table, rows.into_iter().flatten().collect());
    Ok(())
}
pub(super) fn request(game: &mut ActionHost<'_, impl Host>, name: &[u8]) -> Result<Option<u32>> {
    let actor = game.scene.borrow().find_global(name, 8);
    if let Some(actor) = actor {
        game.request(actor, true, true, true)?;
    }
    Ok(actor)
}
fn batch(
    game: &mut ActionHost<'_, impl Host>,
    dir: &[u8],
    files: &[Vec<u8>],
) -> Result<Option<u32>> {
    let catalog = game.required_object(b"Levelinit_Loading", 52)?;
    for file in files {
        append(
            game,
            catalog,
            &[Value::text(dir), Value::text(file), Value::truth(true)],
        )?;
    }
    let params = game.required_object(b"Loading_Parameter", 52)?;
    for (i, v) in [
        Value::object(OBJECT, Some(catalog)),
        Value::integer(0),
        Value::integer(-1),
        Value::integer(1),
    ]
    .iter()
    .enumerate()
    {
        game.set_table_cell(params, 0, i as i32, v)?;
    }
    request(game, b"Loading_Manager")
}
fn marker_batch(game: &mut ActionHost<'_, impl Host>, group: &[u8]) -> Result<Option<u32>> {
    let Some(id) = game.group_members(group).first().copied() else {
        return Ok(None);
    };
    let name = game.scene.borrow().object(id)?.name.clone();
    let stem = name.get(..name.len().saturating_sub(3)).unwrap_or_default();
    batch(game, b"3D Entities\\PH\\", &[[stem, b".nmo"].concat()])
}
fn progress(d: &LevelSetup, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
    let target = game.required_object(b"Level", 21)?;
    let sender = {
        let scene = game.scene.borrow();
        let resource = &scene.resources[game.key];
        let (&owner, _) = resource
            .source
            .owners
            .iter()
            .find(|(_, owner)| owner.scripts.contains(&d.controller))
            .ok_or_else(|| Error("missing level initialization owner".into()))?;
        resource.mapping[owner as usize]
    };
    let _ = sender;
    game.send_to(crate::Signal::PartLoaded, target);
    Ok(())
}

fn entity_name(game: &ActionHost<'_, impl Host>, id: u32) -> Result<Vec<u8>> {
    Ok(game.scene.borrow().object(id)?.name.clone())
}
fn template(game: &ActionHost<'_, impl Host>, name: &[u8]) -> Option<u32> {
    game.scene
        .borrow()
        .find_global(&[name, b"_MF"].concat(), 33)
}
fn matrix(game: &ActionHost<'_, impl Host>, id: u32) -> Result<Value> {
    Ok(Value::floats(
        MATRIX,
        game.scene.borrow().matrix(id)?.into_iter().flatten(),
    ))
}
fn marker_type(name: &[u8]) -> Result<&[u8]> {
    name.rsplitn(2, |&b| b == b'_')
        .nth(1)
        .ok_or_else(|| Error("invalid level marker name".into()))
}

impl LevelSetup {
    fn checkpoints(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let markers = game.group_members(b"PC_Checkpoints");
        let Some(&first) = markers.first() else {
            return Ok(());
        };
        let name = entity_name(game, first)?;
        let original = template(game, marker_type(&name)?)
            .ok_or_else(|| Error("missing checkpoint template".into()))?;
        let copy = game.copy_entities(&[original], &self.copy_checkpoint, true, true)?[&original];
        let table = game.required_object(b"Checkpoints", 52)?;
        for _ in &markers {
            game.scene
                .borrow_mut()
                .insert_table_row(table, None, game.parameters)?;
        }
        for marker in markers {
            let name = entity_name(game, marker)?;
            let row = std::str::from_utf8(name.rsplit(|&b| b == b'_').next().unwrap_or_default())
                .ok()
                .and_then(|s| s.parse::<i32>().ok())
                .ok_or_else(|| Error("invalid checkpoint number".into()))?
                - 1;
            game.set_table_cell(table, row, 0, &matrix(game, marker)?)?;
            game.set_table_cell(
                table,
                row,
                1,
                &Value::object(ENTITY_3D, Some(if row % 2 == 0 { original } else { copy })),
            )?;
            game.retire_object(marker, &self.placements.release_marker)?;
        }
        Ok(())
    }
    fn endpoint(
        &self,
        group: &[u8],
        sector: i32,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let marks = game.group_members(group);
        if let Some(&mark) = marks.first() {
            let name = entity_name(game, mark)?;
            let body = template(game, marker_type(&name)?);
            let table = game.context().global(self.placements.table)?;
            append(
                game,
                table,
                &[
                    Value::integer(sector),
                    Value::text(group),
                    matrix(game, mark)?,
                    Value::object(ENTITY_3D, body),
                    Value::truth(true),
                ],
            )?;
        }
        for mark in marks {
            game.retire_object(mark, &self.placements.release_marker)?;
        }
        Ok(())
    }
    fn prepare_fixtures(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let groups = game.context().global(self.placements.groups)?;
        for row in 0..row_count(game, groups) {
            let v = game.table_cell(groups, row as i32, 0)?;
            let name = v.string()?;
            let count = game.table_cell(groups, row as i32, 1)?.as_int()?;
            let Some(original) = template(game, name) else {
                continue;
            };
            let group = game.scene.borrow().find_global(name, 23);
            if let Some(group) = group {
                game.scene
                    .borrow_mut()
                    .insert_group_member(group, original)?;
            }
            for _ in 1..count {
                let copy =
                    game.copy_entities(&[original], &self.copy_fixture, true, true)?[&original];
                game.scene.borrow_mut().save_initial(copy, true)?;
            }
        }
        let depth = game
            .scene
            .borrow_mut()
            .create(23, b"DepthTest".to_vec(), game.key, true)?;
        let defs = game.required_object(b"DepthTestGroups", 52)?;
        for row in 0..row_count(game, defs) {
            let v = game.table_cell(defs, row as i32, 0)?;
            for entity in game.group_members(v.string()?) {
                game.scene.borrow_mut().insert_group_member(depth, entity)?;
            }
        }
        let layout = game.context().global(self.placements.table)?;
        let layout_names: Vec<Vec<u8>> = {
            let scene = game.scene.borrow();
            let table = &scene.tables[&layout];
            (0..table.rows.len())
                .map(|i| {
                    Ok(table
                        .cell_value(i as i32, 1, game.parameters)?
                        .ok_or_else(|| Error("missing layout fixture name".into()))?
                        .string()?
                        .to_vec())
                })
                .collect::<Result<_>>()?
        };
        // One cursor is shared by all template pools. When the next template is
        // outside the current pool, assignment restarts at its first member.
        let mut previous = self.initial_fixture_index;
        let group_count = row_count(game, groups);
        for row in 0..group_count {
            if game.table_cell(groups, row as i32, 1)?.as_int()? <= 0 {
                continue;
            }
            let name = game.table_cell(groups, row as i32, 0)?;
            let name_bytes = name.string()?;
            let Some(group) = game.scene.borrow().find_global(name_bytes, 23) else {
                continue;
            };
            let entities = game.scene.borrow().object(group)?.group.clone();
            if entities.is_empty() {
                continue;
            }
            for (i, row_name) in layout_names.iter().enumerate() {
                if row_name.as_slice() == name_bytes {
                    previous = if previous + 1 < entities.len() {
                        previous + 1
                    } else {
                        0
                    };
                    game.set_table_cell(
                        layout,
                        i as i32,
                        3,
                        &Value::object(ENTITY_3D, Some(entities[previous])),
                    )?;
                }
            }
            game.retire_object(group, &self.release_group)?;
        }
        Ok(())
    }

    // The initial activation covers every placement in table order. A simple hide
    // ends the current input frame, while a script reset can continue immediately.
    fn switch_fixture(
        &self,
        index: usize,
        on: bool,
        p: &mut ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let table = game.context().global(self.placements.table)?;
        let row = index as i32;
        let name = game.table_cell(table, row, 1)?;
        let kind = match name.string()? {
            b"PS_Levelstart" | b"PE_Levelende" => 1,
            _ => {
                let groups = game.context().global(self.placements.groups)?;
                let g = game.scene.borrow();
                let t = &g.tables[&groups];
                let Some(r) = t.find_row(t.key_column, 1, &name, 0, game.parameters)? else {
                    return Ok(false);
                };
                t.cell_value(r as i32, if on { 2 } else { 3 }, game.parameters)?
                    .ok_or_else(|| Error("invalid fixture type".into()))?
                    .as_int()?
            }
        };
        let Some(id) = game.table_cell(table, row, 3)?.object_id()? else {
            return Ok(false);
        };
        if on {
            if (1..=3).contains(&kind) {
                let v = game.table_cell(table, row, 2)?.float_values()?;
                let basis: [[f32; 4]; 4] = v
                    .as_chunks::<4>()
                    .0
                    .try_into()
                    .map_err(|_| Error("invalid placement matrix".into()))?;
                let mut s = game.scene.borrow_mut();
                s.set_matrix(id, basis, true)?;
                s.set_visibility(id, true, true)?;
            }
            if matches!(kind, 2 | 3) {
                let table = game.required_object(
                    if kind == 3 {
                        b"Physicalize_Balls"
                    } else {
                        b"Physicalize_Convex"
                    },
                    52,
                )?;
                super::sectors::Sectors::install_body(
                    id,
                    kind == 3,
                    &name,
                    table,
                    self.convex_mesh,
                    p,
                    game,
                )?;
            }
        } else if kind != 1 {
            if kind == 2 {
                game.host.mechanism_body(id, None, &game.context())?;
            }
            game.scene.borrow_mut().set_visibility(id, false, true)?;
        }
        if kind == 1 {
            let actor = game.scene.borrow().object(id)?.scripts.first().copied();
            if let Some(actor) = actor {
                game.request(actor, true, true, true)?;
            }
        }
        Ok(!on && kind != 1 && kind != 2)
    }
}

fn music(
    d: &LevelSetup,
    p: &ParameterView<'_>,
    game: &mut ActionHost<'_, impl Host>,
) -> Result<()> {
    let row = p.read(d.map.catalog_row)?.as_int()?;
    let catalog = game.required_object(b"AllLevel", 52)?;
    let theme = game.table_cell(catalog, row, 7)?.as_int()?;
    let mut sounds = Vec::new();
    for track in 1..=3 {
        sounds.push((
            format!("Music_Theme_{track}"),
            format!("Music_Theme_{theme}_{track}.wav"),
        ));
    }
    if row + 1 >= 12 {
        for name in ["Music_thunder", "Music_LastFinal"] {
            sounds.push((name.to_owned(), format!("{name}.wav")));
        }
    }
    let low = game
        .table_cell(game.required_object(b"GameSettings", 52)?, 0, 13)?
        .as_word()?
        != 0;
    let directory: &[u8] = if low {
        b"..\\Sounds_low\\"
    } else {
        b"..\\Sounds\\"
    };
    let mut s = game.scene.borrow_mut();
    let group = s.find_global(b"All_Musicfiles", 23);
    for (name, file) in sounds {
        let id = s.create(25, name.into_bytes(), game.key, true)?;
        let path = [directory, file.as_bytes()].concat();
        if let Some(bytes) = s.system.file(&path)
            && s.sounds
                .get_mut(&id)
                .is_some_and(|v| v.load_wave(path, &bytes))
        {
            s.reset_wave_timeline(id);
            if let Some(group) = group {
                s.insert_group_member(group, id)?;
            }
        }
    }
    Ok(())
}

impl LevelSetup {
    fn apply_materials(
        &self,
        p: &ParameterView<'_>,
        game: &ActionHost<'_, impl Host>,
    ) -> Result<()> {
        let row = p.read(self.map.catalog_row)?.as_int()?;
        let sky = game.table_cell(game.required_object(b"AllLevel", 52)?, row, 3)?;
        let sky = sky.string()?;
        let settings = game.required_object(b"GameSettings", 52)?;
        let low = game.table_cell(settings, 0, 13)?.as_word()? == 1;
        let ext = if game.table_cell(settings, 0, 8)?.as_int()? == 0 {
            b".bmp"
        } else {
            b".jpg"
        };
        let group = p.read(self.map.group)?.object_id()?;
        let mut scene = game.scene.borrow_mut();
        for side in [
            b"_Back".as_slice(),
            b"_Right",
            b"_Front",
            b"_Left",
            b"_Down",
        ] {
            let name = [sky, side].concat();
            let tex = scene.create(31, name.clone(), game.key, true)?;
            let file = [
                b"..\\Textures\\".as_slice(),
                if low { b"sky_low\\" } else { b"sky\\" },
                &name,
                ext,
            ]
            .concat();
            let exists = scene.system.file(&file).is_some();
            let props = &mut scene.object_mut(tex)?.properties;
            if exists {
                props.insert("texture_file:0".into(), Value::text(&file));
            }
            props.insert("desired_video_format".into(), Value::integer(1));
            props.insert("video_format".into(), Value::integer(1));
            if let Some(mat) = scene.find_global(&[b"Sky", side].concat(), 30) {
                let props = &mut scene.object_mut(mat)?.properties;
                props.insert(
                    "texture".into(),
                    Value::object(ballance_host::assets::parameter::TEXTURE, Some(tex)),
                );
                props.insert("perspective_correction".into(), Value::truth(true));
                props.insert("texture_address_mode".into(), Value::integer(3));
            }
            if let Some(group) = group {
                scene.insert_group_member(group, tex)?;
            }
        }
        Ok(())
    }
}
