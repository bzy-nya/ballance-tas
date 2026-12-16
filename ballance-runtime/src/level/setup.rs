//! Build the selected level, install its fixtures and issue the loading notifications.
use super::{
    load::MapLoad,
    placement::{
        BoundFixture, BoundFixtures, DepthSource, Leave, Lifecycle, MapPlacements, Platforms,
        active_map, fixtures,
    },
    terrain::Terrain,
};
use crate::runtime::{ActionHost, MapBatch};
use crate::{Error, Result, host::Host};
use ballance_host::{
    assets::{lifecycle::Dependencies, parameter::Value, scene::SceneResource},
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
    pub copy_checkpoint: Dependencies,
    pub copy_fixture: Dependencies,
    pub fix_cube: RigidBody,
    pub convex_mesh: u32,
}
impl LevelSetup {
    pub(crate) fn valid(&self, s: &SceneResource) -> bool {
        self.map.valid(s)
            && self.terrain.valid(s)
            && self.placements.valid(s)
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
        cues: Vec<u32>,
        slot: u32,
        remaining: usize,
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
                    *game.run = Default::default();
                    if !d.map.load(p, game)? {
                        Stage::Done
                    } else {
                        self.waiting =
                            batch(game, b"3D Entities\\", &[b"Musicfiles.nmo".to_vec()])?;
                        game.notify(crate::runtime::Role::Game, crate::Signal::PartLoaded);
                        Stage::MusicFiles
                    }
                }
                Stage::MusicFiles => {
                    game.clear_level_files();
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
                    game.clear_level_files();
                    let row = p.read(d.map.catalog_row)?.as_int()?;
                    let kind = game.table_cell(game.required_object(b"AllLevel", 52)?, row, 1)?;
                    let ball = game.scene.borrow().find_global(kind.string()?, 41);
                    let frame = game.scene.borrow().find_global(b"Ball_Pos_Frame", 33);
                    game.update_level(|state| {
                        state.active_ball = ball;
                        state.ball_frame = frame;
                    });
                    d.placements.install(p, game)?;
                    game.recycle_map_slots(MapBatch::Placements)?;
                    game.notify(crate::runtime::Role::Game, crate::Signal::PartLoaded);
                    let files: Vec<_> = active_map(game)?
                        .fixtures
                        .iter()
                        .map(|pool| [pool.name.as_bytes(), b".nmo"].concat())
                        .collect();
                    self.waiting = batch(game, b"3D Entities\\PH\\", &files)?;
                    Stage::FixtureFiles
                }
                Stage::FixtureFiles => {
                    game.clear_level_files();
                    game.notify(crate::runtime::Role::Game, crate::Signal::PartLoaded);
                    self.waiting = platform_batch(game, active_map(game)?.checkpoints.as_ref())?;
                    Stage::Checkpoints
                }
                Stage::Checkpoints => {
                    game.clear_level_files();
                    d.checkpoints(game)?;
                    game.notify(crate::runtime::Role::Game, crate::Signal::PartLoaded);
                    let map = active_map(game)?;
                    game.reserve_placement_rows(d.terrain.reset_points, map.respawns.len())?;
                    game.run.respawns = map.respawns.as_slice().into();
                    game.recycle_map_slots(MapBatch::Checkpoints)?;
                    self.waiting = platform_batch(game, active_map(game)?.start.as_ref())?;
                    Stage::Start
                }
                Stage::Start => {
                    game.clear_level_files();
                    if active_map(game)?.start.is_some() {
                        game.reserve_placement_rows(d.placements.table, 1)?;
                    }
                    game.recycle_map_slots(MapBatch::Start)?;
                    game.notify(crate::runtime::Role::Game, crate::Signal::PartLoaded);
                    self.waiting = platform_batch(game, active_map(game)?.finish.as_ref())?;
                    Stage::Finish
                }
                Stage::Finish => {
                    game.clear_level_files();
                    if active_map(game)?.finish.is_some() {
                        game.reserve_placement_rows(d.placements.table, 1)?;
                    }
                    game.notify(crate::runtime::Role::Game, crate::Signal::PartLoaded);
                    d.prepare_fixtures(game)?;
                    game.recycle_map_slots(MapBatch::Finish)?;
                    let cube = game.required_object(b"FixCube", 41)?;
                    game.host
                        .mechanism_body(cube, Some(&d.fix_cube), &game.context())?;
                    game.update_level(|level| level.fixtures_enabled = true);
                    for row in &fixtures(game)?.rows {
                        row.switch(true, None, d.convex_mesh, p, game)?;
                    }
                    self.stage = Stage::Settle(4);
                    return Ok(true);
                }
                Stage::Settle(frames) if frames > 1 => {
                    self.stage = Stage::Settle(frames - 1);
                    return Ok(true);
                }
                Stage::Settle(_) => {
                    game.update_level(|level| level.fixtures_enabled = false);
                    Stage::Reset(0)
                }
                Stage::Reset(mut index) => {
                    let fixtures = fixtures(game)?;
                    while let Some(row) = fixtures.rows.get(index) {
                        row.switch(false, None, d.convex_mesh, p, game)?;
                        let delayed = row.lifecycle.leave == Leave::Hide;
                        index += 1;
                        if delayed {
                            self.stage = Stage::Reset(index);
                            return Ok(true);
                        }
                    }
                    game.notify(crate::runtime::Role::Game, crate::Signal::PartLoaded);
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
                        game.notify(crate::runtime::Role::Game, crate::Signal::PartLoaded);
                        let mut scene = game.scene.borrow_mut();
                        let slot = scene.reserve_identity()?;
                        let (cues, remaining) = crate::runtime::preload_schedule(&scene);
                        Stage::Preload {
                            cues,
                            slot,
                            remaining,
                        }
                    }
                }
                Stage::Preload {
                    cues,
                    slot,
                    remaining,
                } => {
                    if !cues.is_empty() {
                        self.sounds.next(
                            &mut game.scene.borrow_mut(),
                            cues.get(cues.len() - remaining).copied(),
                        );
                    }
                    if remaining > 0 {
                        self.stage = Stage::Preload {
                            cues,
                            slot,
                            remaining: remaining - 1,
                        };
                        return Ok(true);
                    }
                    game.recycle_identity(slot);
                    let mut scene = game.scene.borrow_mut();
                    if scene.headless_presentation() {
                        self.stage = Stage::Done;
                        continue;
                    }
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
                    game.clear_map();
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
    game.prepare_level_files(dir, files)?;
    game.start_controller(crate::runtime::Controller::Load)
}
fn platform_batch(
    game: &mut ActionHost<'_, impl Host>,
    platform: Option<&Platforms>,
) -> Result<Option<u32>> {
    let Some(platform) = platform else {
        return Ok(None);
    };
    batch(
        game,
        b"3D Entities\\PH\\",
        &[[platform.template.as_bytes(), b".nmo"].concat()],
    )
}
fn template(game: &ActionHost<'_, impl Host>, name: &[u8]) -> Option<u32> {
    game.scene
        .borrow()
        .find_global(&[name, b"_MF"].concat(), 33)
}
impl LevelSetup {
    fn checkpoints(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let map = active_map(game)?;
        let Some(platform) = &map.checkpoints else {
            return Ok(());
        };
        let original = template(game, platform.template.as_bytes())
            .ok_or_else(|| Error("missing checkpoint template".into()))?;
        let copy = game.copy_entities(&[original], &self.copy_checkpoint, true, true)?[&original];
        let table = game.required_object(b"Checkpoints", 52)?;
        crate::runtime::reserve_rows(&mut game.scene.borrow_mut(), table, platform.matrices.len())?;
        game.run.checkpoints = platform
            .matrices
            .iter()
            .enumerate()
            .map(|(i, &matrix)| (if i % 2 == 0 { original } else { copy }, matrix))
            .collect();
        Ok(())
    }
    fn prepare_fixtures(&self, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let map = active_map(game)?;
        let mut instances = Vec::with_capacity(map.fixtures.len());
        for pool in &map.fixtures {
            let original = template(game, pool.name.as_bytes())
                .ok_or_else(|| Error(format!("missing fixture template {}", pool.name)))?;
            let mut ids = vec![original];
            for _ in 1..pool.capacity {
                let copy =
                    game.copy_entities(&[original], &self.copy_fixture, true, true)?[&original];
                game.scene.borrow_mut().save_initial(copy, true)?;
                ids.push(copy);
            }
            instances.push(ids);
        }
        let depth = game
            .scene
            .borrow_mut()
            .create(23, b"DepthTest".to_vec(), game.key, true)?;
        let program = map
            .program
            .as_ref()
            .ok_or_else(|| Error("missing compiled fixture program".into()))?;
        let mut members = Vec::new();
        for src in &program.depth {
            match src {
                DepthSource::Pool(i) => members.extend_from_slice(&instances[*i as usize]),
                DepthSource::Group(name) => members.extend(game.group_members(name)),
            }
        }
        game.scene
            .borrow_mut()
            .extend_group_members(depth, members)?;
        let mut pickups = crate::runtime::PickupPlan::default();
        let mut rows = Vec::with_capacity(map.placements.len() + 2);
        let mut bind = |entity: u32, lifecycle: Lifecycle, matrix, name: &[u8]| -> Result<()> {
            let controller = game
                .scene
                .borrow()
                .object(entity)?
                .scripts()
                .first()
                .copied();
            rows.push(BoundFixture {
                entity,
                lifecycle,
                matrix,
                controller,
                name: Value::text(name),
            });
            Ok(())
        };
        for (i, row) in map.placements.iter().enumerate() {
            let pool = row.pool as usize;
            let id = instances[pool][row.instance as usize];
            pickups.bind(id, row.sector as i32, crate::FixtureId(i as u32));
            bind(
                id,
                program.pools[pool],
                row.matrix,
                map.fixtures[pool].name.as_bytes(),
            )?;
        }
        let mut endpoint = |platform: &Option<Platforms>, name: &[u8]| -> Result<Option<u32>> {
            let Some(platform) = platform else {
                return Ok(None);
            };
            let entity = template(game, platform.template.as_bytes())
                .ok_or_else(|| Error("missing endpoint template".into()))?;
            bind(entity, Lifecycle::PLATFORM, platform.matrices[0], name)?;
            Ok(Some(entity))
        };
        endpoint(&map.start, b"PS_Levelstart")?;
        let finish = endpoint(&map.finish, b"PE_Levelende")?;
        game.run.fixtures = Some(std::sync::Arc::new(BoundFixtures {
            finish,
            rows,
            sectors: program.sectors.clone(),
            pickups,
        }));
        Ok(())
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
