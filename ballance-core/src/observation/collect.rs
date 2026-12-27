//! Reusable frame-end observations with lifecycle-bound data-array queries.
use std::{collections::BTreeMap, fmt::Write};

use super::{
    BallContact, BallImpact, BallState, BodyState, ContactFeature, LevelState, Observation,
    ObservationMode, SamplePhase, WorldState,
};
use crate::{
    Error, Result,
    input::InputFrame,
    physics::world::{ContactRegion, PhysicsWorld},
};
use ballance_host::{
    assets::{
        parameter::Value,
        table::{Column, Table},
    },
    scene::SceneContext,
};

#[derive(Clone, Default)]
struct TableBinding {
    id: Option<u32>,
    schema: Vec<Column>,
    columns: BTreeMap<&'static [u8], usize>,
}
impl TableBinding {
    fn table<'a>(&mut self, scene: &'a SceneContext) -> Result<Option<&'a Table>> {
        let Some(id) = self.id else {
            return Ok(None);
        };
        let table = scene
            .tables
            .get(&id)
            .ok_or_else(|| Error("live data array was not decoded".into()))?;
        // Public table edits can change column names/order without resizing.
        if self.schema != table.columns {
            self.schema.clone_from(&table.columns);
            self.columns.clear();
        }
        Ok(Some(table))
    }

    fn read(
        &mut self,
        table: &Table,
        name: &'static [u8],
        parameters: &dyn ballance_host::scene::parameters::ParameterReader,
    ) -> Result<Value> {
        let column = if let Some(&column) = self.columns.get(name) {
            column
        } else {
            let mut matches = table
                .columns
                .iter()
                .enumerate()
                .filter(|(_, c)| c.name == name);
            let first = matches.next();
            let (Some((column, _)), None) = (first, matches.next()) else {
                return Err(Error(format!(
                    "missing/ambiguous observation column {}",
                    String::from_utf8_lossy(name)
                )));
            };
            self.columns.insert(name, column);
            column
        };
        table
            .cell_value(0, column as i32, parameters)?
            .ok_or_else(|| Error("observation table has no current row".into()))
    }
}

#[derive(Clone, Default)]
pub(crate) struct ObservationCache {
    pub output: super::FrameOutput,
    pub delta: Option<crate::physics::DeltaTime>,
    revision: Option<u64>,
    current: TableBinding,
    energy: TableBinding,
    ingame: TableBinding,
    level_number: Option<i32>,
    level_name: String,
    value: Option<Observation>,
}
impl ObservationCache {
    pub fn restore_from(&mut self, source: &Self) {
        self.output.clone_from(&source.output);
        self.delta = source.delta;
        // Two branches can each edit a different table at the same revision.
        // Native observations do not use table bindings.
        if self.revision.is_some() || source.revision.is_some() {
            self.revision = source.revision;
            self.current.clone_from(&source.current);
            self.energy.clone_from(&source.energy);
            self.ingame.clone_from(&source.ingame);
        }
        self.level_number = source.level_number;
        if self.level_name != source.level_name {
            self.level_name.clone_from(&source.level_name);
        }
        if self.value.is_some() || source.value.is_some() {
            self.value.clone_from(&source.value);
        }
    }

    pub fn get(&self) -> Option<&Observation> {
        self.value.as_ref()
    }
    pub fn publish(&mut self) {
        self.output.project(
            self.value
                .as_mut()
                .expect("observation refreshed before publish"),
        );
    }

    pub fn into_value(self) -> Observation {
        self.value.expect("observation refreshed before sampling")
    }
    pub fn clear(&mut self) {
        self.value = None;
    }
    fn bind(&mut self, scene: &SceneContext) -> Result<()> {
        if self.revision == Some(scene.data_array_binding_revision()) {
            return Ok(());
        }
        let mut ids = [None; 3];
        for object in scene.objects().filter(|o| o.class == 52) {
            let slot = match object.name.as_slice() {
                b"CurrentLevel" => 0,
                b"Energy" => 1,
                b"IngameParameter" => 2,
                _ => continue,
            };
            if ids[slot].replace(object.id).is_some() {
                return Err(Error(format!(
                    "ambiguous observation table {}",
                    String::from_utf8_lossy(&object.name)
                )));
            }
            if !scene.tables.contains_key(&object.id) {
                return Err(Error("live data array was not decoded".into()));
            }
        }
        self.current.id = ids[0];
        self.energy.id = ids[1];
        self.ingame.id = ids[2];
        self.revision = Some(scene.data_array_binding_revision());
        Ok(())
    }
    pub fn refresh_native(
        &mut self,
        progress: &ballance_runtime::LevelProgress,
        scene: &SceneContext,
        physics: &PhysicsWorld,
        frame: u64,
        input: &InputFrame,
        mode: ObservationMode,
    ) -> Result<()> {
        let ball_entity = progress.active_ball;
        let level_values = progress.ready.then_some((
            progress.level_id,
            progress.sector,
            progress.score,
            progress.lives,
        ));
        self.populate(
            scene,
            physics,
            frame,
            input,
            mode,
            ball_entity,
            level_values,
        )
    }

    pub fn refresh(
        &mut self,
        scene: &SceneContext,
        parameters: &dyn ballance_host::scene::parameters::ParameterReader,
        physics: &PhysicsWorld,
        frame: u64,
        input: &InputFrame,
        mode: ObservationMode,
    ) -> Result<()> {
        self.bind(scene)?;
        // Validate and bind each schema once, even if multiple fields use it.
        let current = self.current.table(scene)?;
        let energy = self.energy.table(scene)?;
        let ingame = self.ingame.table(scene)?;
        let ball_entity = if let Some(table) = current {
            self.current
                .read(table, b"ActiveBall", parameters)?
                .object_id()?
        } else {
            None
        };
        let level_values =
            if let (Some(current), Some(energy), Some(ingame)) = (current, energy, ingame) {
                Some((
                    self.current
                        .read(current, b"Level ID", parameters)?
                        .as_int()?,
                    self.ingame
                        .read(ingame, b"Activate Sector", parameters)?
                        .as_int()?,
                    self.energy.read(energy, b"Points", parameters)?.as_int()?,
                    self.energy.read(energy, b"Lifes", parameters)?.as_int()?,
                ))
            } else {
                None
            };
        self.populate(
            scene,
            physics,
            frame,
            input,
            mode,
            ball_entity,
            level_values,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn populate(
        &mut self,
        scene: &SceneContext,
        physics: &PhysicsWorld,
        frame: u64,
        input: &InputFrame,
        mode: ObservationMode,
        ball_entity: Option<u32>,
        level_values: Option<(i32, i32, i32, i32)>,
    ) -> Result<()> {
        let ball = ball_entity
            .and_then(|id| physics.body(id).ok())
            .map(|body| BallState {
                position: body.origin().map(|v| v as f32),
                velocity: body.observed_velocity(),
                angular_velocity: Some(body.angular_velocity),
            });
        if let Some((number, ..)) = level_values
            && self.level_number != Some(number)
        {
            self.level_name.clear();
            write!(&mut self.level_name, "Level_{number:02}").unwrap();
            self.level_number = Some(number);
        }
        let observation = self.value.get_or_insert_with(|| Observation {
            frame,
            phase: SamplePhase::PostLogic,
            delta: input.delta,
            ball: None,
            world: None,
            input: None,
            events: Vec::new(),
        });
        observation.frame = frame;
        observation.phase = SamplePhase::PostLogic;
        observation.delta = input.delta;
        observation.ball = ball;
        observation.events.clear();
        if mode == ObservationMode::Full {
            let sampled = observation.input.get_or_insert_default();
            sampled.keyboard.clone_from(&input.state.keyboard);
            sampled.mouse.clone_from(&input.state.mouse);
            sampled.joysticks.clone_from(&input.state.joysticks);
        } else {
            observation.input = None;
        }
        let world = observation.world.get_or_insert_with(|| WorldState {
            level: None,
            bodies: Vec::new(),
            camera: None,
            ball_contacts: Vec::new(),
            ball_impacts: Vec::new(),
        });
        world.camera = None;
        if let Some((_, sector, score, lives)) = level_values {
            let level = world.level.get_or_insert_with(|| LevelState {
                name: String::new(),
                phase: None,
                sector,
                score,
                lives,
                ball_entity,
                ball_kind: None,
            });
            level.name.clone_from(&self.level_name);
            level.phase = None;
            level.sector = sector;
            level.score = score;
            level.lives = lives;
            level.ball_entity = ball_entity;
            if let Some(id) = ball_entity {
                let name = String::from_utf8_lossy(&scene.object(id)?.name);
                if level.ball_kind.as_deref() != Some(name.as_ref()) {
                    let target = level.ball_kind.get_or_insert_default();
                    target.clear();
                    target.push_str(&name);
                }
            } else {
                level.ball_kind = None;
            }
        } else {
            world.level = None;
        }
        if mode == ObservationMode::Gameplay {
            world.bodies.clear();
            world.ball_contacts.clear();
            world.ball_impacts.clear();
            return Ok(());
        }
        let include_names = mode == ObservationMode::Full;
        let mut contact_count = 0usize;
        let mut impact_count = 0usize;
        if let Some(ball_id) = ball_entity {
            let ball_pos = observation
                .ball
                .as_ref()
                .map(|b| b.position)
                .unwrap_or([0.; 3]);
            let orient_normal = |point: [f32; 3], raw: [f64; 3]| -> [f32; 3] {
                let mut n = [raw[0] as f32, raw[1] as f32, raw[2] as f32];
                let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
                if len > 1e-6 {
                    n[0] /= len;
                    n[1] /= len;
                    n[2] /= len;
                }
                let to_ball = [
                    ball_pos[0] - point[0],
                    ball_pos[1] - point[1],
                    ball_pos[2] - point[2],
                ];
                if n[0] * to_ball[0] + n[1] * to_ball[1] + n[2] * to_ball[2] < 0. {
                    n = [-n[0], -n[1], -n[2]];
                }
                n
            };
            let write_partner_name = |dst: &mut String, id: u32| {
                dst.clear();
                if !include_names {
                    return;
                }
                if let Ok(object) = scene.object(id) {
                    dst.push_str(&String::from_utf8_lossy(&object.name));
                } else {
                    let _ = write!(dst, "#{id}");
                }
            };
            for contact in physics.contacts() {
                let partner = if contact.key.a == ball_id {
                    contact.key.b
                } else if contact.key.b == ball_id {
                    contact.key.a
                } else {
                    continue;
                };
                let point = [
                    contact.point[0] as f32,
                    contact.point[1] as f32,
                    contact.point[2] as f32,
                ];
                let normal = orient_normal(point, contact.normal);
                let feature = match contact.key.region {
                    ContactRegion::Face => ContactFeature::Face,
                    ContactRegion::Edge(_) => ContactFeature::Edge,
                    ContactRegion::Vertex(_) => ContactFeature::Vertex,
                    ContactRegion::Polyhedron { .. } => ContactFeature::Polyhedron,
                };
                let (friction, elasticity) = physics
                    .body(partner)
                    .map(|b| (b.material.friction, b.material.elasticity))
                    .unwrap_or((0., 0.));
                let penetration = contact.penetration as f32;
                let normal_impulse = contact.normal_impulse as f32;
                let friction_impulse = [
                    contact.friction_impulse[0] as f32,
                    contact.friction_impulse[1] as f32,
                    contact.friction_impulse[2] as f32,
                ];
                if let Some(slot) = world.ball_contacts.get_mut(contact_count) {
                    slot.partner = partner;
                    write_partner_name(&mut slot.partner_name, partner);
                    slot.feature = feature;
                    slot.point = point;
                    slot.normal = normal;
                    slot.penetration = penetration;
                    slot.normal_impulse = normal_impulse;
                    slot.friction_impulse = friction_impulse;
                    slot.friction = friction;
                    slot.elasticity = elasticity;
                } else {
                    let mut partner_name = String::new();
                    write_partner_name(&mut partner_name, partner);
                    world.ball_contacts.push(BallContact {
                        partner,
                        partner_name,
                        feature,
                        point,
                        normal,
                        penetration,
                        normal_impulse,
                        friction_impulse,
                        friction,
                        elasticity,
                    });
                }
                contact_count += 1;
            }
            for impact in physics.collisions() {
                let partner = if impact.a == ball_id {
                    impact.b
                } else if impact.b == ball_id {
                    impact.a
                } else {
                    continue;
                };
                let point = [
                    impact.point[0] as f32,
                    impact.point[1] as f32,
                    impact.point[2] as f32,
                ];
                let normal = orient_normal(point, impact.normal);
                let rel = [
                    impact.relative_velocity[0] as f32,
                    impact.relative_velocity[1] as f32,
                    impact.relative_velocity[2] as f32,
                ];
                let normal_speed =
                    (rel[0] * normal[0] + rel[1] * normal[1] + rel[2] * normal[2]).abs();
                if let Some(slot) = world.ball_impacts.get_mut(impact_count) {
                    slot.partner = partner;
                    write_partner_name(&mut slot.partner_name, partner);
                    slot.point = point;
                    slot.normal = normal;
                    slot.relative_velocity = rel;
                    slot.normal_speed = normal_speed;
                } else {
                    let mut partner_name = String::new();
                    write_partner_name(&mut partner_name, partner);
                    world.ball_impacts.push(BallImpact {
                        partner,
                        partner_name,
                        point,
                        normal,
                        relative_velocity: rel,
                        normal_speed,
                    });
                }
                impact_count += 1;
            }
        }
        world.ball_contacts.truncate(contact_count);
        world.ball_impacts.truncate(impact_count);
        if mode == ObservationMode::Telemetry {
            world.bodies.clear();
            return Ok(());
        }
        // Reuse body slots in stable ID order. Sleeping alone is not a dirty
        // flag: scripts and parent transforms can still move those bodies.
        let mut count = 0;
        for body in physics.movable_bodies() {
            let matrix = scene.matrix(body.id)?;
            let state = BodyState {
                id: body.id,
                world_matrix: std::array::from_fn(|i| matrix[i / 4][i % 4]),
                velocity: body.velocity,
                angular_velocity: body.angular_velocity,
                physicalized: true,
                sleeping: body.sleeping,
            };
            if let Some(slot) = world.bodies.get_mut(count) {
                if *slot != state {
                    *slot = state;
                }
            } else {
                world.bodies.push(state);
            }
            count += 1;
        }
        world.bodies.truncate(count);
        Ok(())
    }
}

#[cfg(test)]
#[derive(Default)]
struct TestScene {
    scene: ballance_host::scene::SharedScene,
    parameters: ballance_host::scene::parameters::ParameterContext,
}
#[cfg(test)]
impl TestScene {
    fn scene(&self) -> ballance_host::scene::SharedScene {
        self.scene.clone()
    }
    fn parameters(&self) -> ballance_host::scene::parameters::ParameterContext {
        self.parameters.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::physics_error;
    use ballance_host::assets::table::{Cell, ColumnType};

    fn table(scene: &mut SceneContext, name: &[u8], columns: &[&[u8]], row: Vec<Cell>) -> u32 {
        let id = scene.create(52, name.to_vec(), "test", true).unwrap();
        let table = scene.tables.get_mut(&id).unwrap();
        table.columns = columns
            .iter()
            .map(|name| Column {
                name: name.to_vec(),
                kind: ColumnType::Integer,
            })
            .collect();
        table.rows.push(row);
        id
    }
    fn populated(session: &TestScene) -> (u32, u32) {
        let shared = session.scene();
        let mut scene = shared.borrow_mut();
        let current = table(
            &mut scene,
            b"CurrentLevel",
            &[b"ActiveBall", b"Level ID"],
            vec![Cell::Object(None), Cell::Integer(1)],
        );
        let energy = table(
            &mut scene,
            b"Energy",
            &[b"Points", b"Lifes"],
            vec![Cell::Integer(100), Cell::Integer(3)],
        );
        table(
            &mut scene,
            b"IngameParameter",
            &[b"Activate Sector"],
            vec![Cell::Integer(2)],
        );
        (current, energy)
    }
    fn refresh(cache: &mut ObservationCache, session: &TestScene, frame: u64) -> Result<()> {
        cache.refresh(
            &session.scene().borrow(),
            &session.parameters(),
            &PhysicsWorld::new(Default::default()).map_err(physics_error)?,
            frame,
            &InputFrame {
                delta: crate::physics::DeltaTime::from_millis(0.).map_err(physics_error)?,
                state: Default::default(),
            },
            ObservationMode::Full,
        )
    }
    #[test]
    fn bindings_follow_lifecycle_names_and_same_size_schema_edits() {
        let session = TestScene::default();
        let mut cache = ObservationCache::default();
        refresh(&mut cache, &session, 0).unwrap();
        assert!(cache.get().unwrap().world.as_ref().unwrap().level.is_none());
        let (current, energy) = populated(&session);
        refresh(&mut cache, &session, 1).unwrap();
        let level = cache
            .get()
            .unwrap()
            .world
            .as_ref()
            .unwrap()
            .level
            .as_ref()
            .unwrap();
        assert_eq!(
            (&*level.name, level.score, level.lives, level.sector),
            ("Level_01", 100, 3, 2)
        );
        {
            let shared = session.scene();
            let mut scene = shared.borrow_mut();
            let table = scene.tables.get_mut(&energy).unwrap();
            table.columns.swap(0, 1);
            table.rows[0].swap(0, 1);
            table.rows[0][1] = Cell::Integer(150);
        }
        refresh(&mut cache, &session, 2).unwrap();
        assert_eq!(
            cache
                .get()
                .unwrap()
                .world
                .as_ref()
                .unwrap()
                .level
                .as_ref()
                .unwrap()
                .score,
            150
        );
        session
            .scene()
            .borrow_mut()
            .set_name(energy, b"old Energy".to_vec())
            .unwrap();
        refresh(&mut cache, &session, 3).unwrap();
        assert!(cache.get().unwrap().world.as_ref().unwrap().level.is_none());
        let replacement = table(
            &mut session.scene().borrow_mut(),
            b"Energy",
            &[b"Points", b"Lifes"],
            vec![Cell::Integer(200), Cell::Integer(4)],
        );
        refresh(&mut cache, &session, 4).unwrap();
        assert_eq!(
            cache
                .get()
                .unwrap()
                .world
                .as_ref()
                .unwrap()
                .level
                .as_ref()
                .unwrap()
                .score,
            200
        );
        session.scene().borrow_mut().delete(&[replacement].into());
        session
            .scene()
            .borrow_mut()
            .object_mut(energy)
            .unwrap()
            .name = b"Energy".to_vec();
        refresh(&mut cache, &session, 5).unwrap();
        assert_eq!(
            cache
                .get()
                .unwrap()
                .world
                .as_ref()
                .unwrap()
                .level
                .as_ref()
                .unwrap()
                .score,
            150
        );
        session.scene().borrow_mut().delete(&[current].into());
        refresh(&mut cache, &session, 6).unwrap();
        let observation = cache.get().unwrap();
        assert!(observation.ball.is_none());
        assert!(observation.world.as_ref().unwrap().level.is_none());
    }
    #[test]
    fn parameter_cells_remain_live_and_new_ambiguities_or_missing_tables_fail() {
        let session = TestScene::default();
        let mut cache = ObservationCache::default();
        let (_, energy) = populated(&session);
        let parameter = session
            .scene()
            .borrow_mut()
            .create(3, b"score".to_vec(), "test", true)
            .unwrap();
        session
            .parameters()
            .insert(parameter, Value::integer(10))
            .unwrap();
        session
            .scene()
            .borrow_mut()
            .tables
            .get_mut(&energy)
            .unwrap()
            .rows[0][0] = Cell::Parameter(Some(parameter));
        refresh(&mut cache, &session, 0).unwrap();
        session
            .parameters()
            .write(parameter, Value::integer(20))
            .unwrap();
        refresh(&mut cache, &session, 1).unwrap();
        assert_eq!(
            cache
                .get()
                .unwrap()
                .world
                .as_ref()
                .unwrap()
                .level
                .as_ref()
                .unwrap()
                .score,
            20
        );
        session
            .scene()
            .borrow_mut()
            .tables
            .get_mut(&energy)
            .unwrap()
            .columns[1]
            .name = b"Points".to_vec();
        assert!(
            refresh(&mut cache, &session, 2)
                .unwrap_err()
                .0
                .contains("ambiguous observation column")
        );
        session
            .scene()
            .borrow_mut()
            .tables
            .get_mut(&energy)
            .unwrap()
            .columns[1]
            .name = b"Lifes".to_vec();
        let duplicate = table(
            &mut session.scene().borrow_mut(),
            b"Energy",
            &[b"Points", b"Lifes"],
            vec![Cell::Integer(0), Cell::Integer(0)],
        );
        assert!(
            refresh(&mut cache, &session, 2)
                .unwrap_err()
                .0
                .contains("ambiguous observation table")
        );
        session.scene().borrow_mut().delete(&[duplicate].into());
        refresh(&mut cache, &session, 2).unwrap();
        session.scene().borrow_mut().tables.remove(&energy);
        assert!(
            refresh(&mut cache, &session, 3)
                .unwrap_err()
                .0
                .contains("not decoded")
        );
    }
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::physics::{
        BodyParameters,
        world::{BodyDefinition, Material, Shape},
    };
    use ballance_host::assets::lifecycle::Dependencies;
    use ballance_host::assets::table::{Cell, Column, ColumnType};

    #[test]
    fn loaded_copied_and_restored_tables_invalidate_cached_bindings() {
        let session = TestScene::default();
        let pack = crate::resources::ResourcePack::empty_native(["test"]);
        let mut cache = ObservationCache::default();
        let shared = session.scene();
        cache.bind(&shared.borrow()).unwrap();
        shared
            .borrow_mut()
            .load("test", pack.resource("test").unwrap(), None)
            .unwrap();
        let energy = shared
            .borrow_mut()
            .create(52, b"Energy".to_vec(), "test", true)
            .unwrap();
        cache.bind(&shared.borrow()).unwrap();
        assert_eq!(cache.energy.id, Some(energy));
        shared.borrow_mut().save_initial(energy, false).unwrap();
        shared
            .borrow_mut()
            .set_name(energy, b"old".to_vec())
            .unwrap();
        cache.bind(&shared.borrow()).unwrap();
        assert!(cache.energy.id.is_none());
        shared.borrow_mut().restore_initial(energy).unwrap();
        cache.bind(&shared.borrow()).unwrap();
        assert_eq!(cache.energy.id, Some(energy));
        let copied = shared
            .borrow_mut()
            .copy_objects(&[energy], &Dependencies::None, true)
            .unwrap();
        assert!(
            cache
                .bind(&shared.borrow())
                .unwrap_err()
                .0
                .contains("ambiguous observation table")
        );
        shared
            .borrow_mut()
            .delete(&[copied.mapping[&energy]].into());
        cache.bind(&shared.borrow()).unwrap();
        assert_eq!(cache.energy.id, Some(energy));
    }

    #[test]
    fn changed_scene_transforms_and_removed_bodies_do_not_leave_stale_slots() {
        let session = TestScene::default();
        let shared = session.scene();
        let mut physics = PhysicsWorld::new(Default::default()).unwrap();
        let mut ids = Vec::new();
        for name in [b"a", b"b"] {
            let id = shared
                .borrow_mut()
                .create(41, name.to_vec(), "test", true)
                .unwrap();
            physics
                .insert(BodyDefinition {
                    id,
                    body: BodyParameters::default(),
                    shape: Shape::Sphere(0.5),
                    material: Material {
                        friction: 0.,
                        elasticity: 0.,
                    },
                    fixed: false,
                    frozen: false,
                    collision_enabled: true,
                    group: String::new(),
                })
                .unwrap();
            ids.push(id);
        }
        let current = shared
            .borrow_mut()
            .create(52, b"CurrentLevel".to_vec(), "test", true)
            .unwrap();
        {
            let mut scene = shared.borrow_mut();
            let table = scene.tables.get_mut(&current).unwrap();
            table.columns.push(Column {
                name: b"ActiveBall".to_vec(),
                kind: ColumnType::Object,
            });
            table.rows.push(vec![Cell::Object(Some(ids[0]))]);
        }
        let input = InputFrame {
            delta: crate::physics::DeltaTime::from_millis(0.).unwrap(),
            state: Default::default(),
        };
        let mut cache = ObservationCache::default();
        cache
            .refresh(
                &session.scene().borrow(),
                &session.parameters(),
                &physics,
                0,
                &input,
                ObservationMode::Full,
            )
            .unwrap();
        assert!(cache.get().unwrap().ball.is_some());
        let full = cache.get().unwrap().clone();
        let storage = cache.get().unwrap().world.as_ref().unwrap().bodies.as_ptr();
        cache
            .refresh(
                &session.scene().borrow(),
                &session.parameters(),
                &physics,
                0,
                &input,
                ObservationMode::Gameplay,
            )
            .unwrap();
        let mut gameplay = full.clone();
        gameplay.input = None;
        gameplay.world.as_mut().unwrap().bodies.clear();
        assert_eq!(cache.get(), Some(&gameplay));
        cache
            .refresh(
                &session.scene().borrow(),
                &session.parameters(),
                &physics,
                0,
                &input,
                ObservationMode::Full,
            )
            .unwrap();
        assert_eq!(cache.get(), Some(&full));
        let mut matrix = shared.borrow().matrix(ids[1]).unwrap();
        matrix[3][0] = 12.;
        shared
            .borrow_mut()
            .set_matrix(ids[1], matrix, false)
            .unwrap();
        physics.remove(ids[0]).unwrap();
        cache
            .refresh(
                &session.scene().borrow(),
                &session.parameters(),
                &physics,
                1,
                &input,
                ObservationMode::Full,
            )
            .unwrap();
        let observation = cache.get().unwrap();
        let bodies = &observation.world.as_ref().unwrap().bodies;
        assert!(observation.ball.is_none());
        assert_eq!(bodies.as_ptr(), storage);
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0].id, ids[1]);
        assert_eq!(bodies[0].world_matrix[12], 12.);
        physics.remove(ids[1]).unwrap();
        cache
            .refresh(
                &session.scene().borrow(),
                &session.parameters(),
                &physics,
                2,
                &input,
                ObservationMode::Full,
            )
            .unwrap();
        assert!(
            cache
                .get()
                .unwrap()
                .world
                .as_ref()
                .unwrap()
                .bodies
                .is_empty()
        );
    }

    #[test]
    fn telemetry_mode_matches_full_contacts_and_impacts_without_allocating_names_or_bodies() {
        use crate::physics::world::collision::CollisionMesh;
        use crate::physics::{
            BodyParameters, DeltaTime,
            world::{BodyDefinition, Material, PhysicsWorld, Shape, WorldConfig},
        };
        use std::sync::Arc;

        let session = TestScene::default();
        let shared = session.scene();
        let mut scene = shared.borrow_mut();
        let ball = scene.create(33, b"Ball_Wood".to_vec(), "test", true).unwrap();
        let floor = scene
            .create(33, b"Floor_Stone".to_vec(), "test", false)
            .unwrap();
        let extra = scene
            .create(33, b"Loose_Crate".to_vec(), "test", true)
            .unwrap();
        drop(scene);

        let floor_mesh = Arc::new(
            CollisionMesh::new(
                &[
                    [-10., 0., -10.],
                    [10., 0., -10.],
                    [10., 0., 10.],
                    [-10., 0., 10.],
                ],
                &[[0, 2, 1], [0, 3, 2]],
            )
            .unwrap(),
        );
        let mut physics = PhysicsWorld::new(WorldConfig::default()).unwrap();
        physics
            .insert(BodyDefinition {
                id: floor,
                body: BodyParameters::default(),
                shape: Shape::TriangleMesh(floor_mesh),
                material: Material {
                    friction: 0.5,
                    elasticity: 0.2,
                },
                fixed: true,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        physics
            .insert(BodyDefinition {
                id: ball,
                body: BodyParameters {
                    position: [0., 1.05, 0.],
                    velocity: [0., -3.0, 0.],
                    mass: 1.0,
                    ..Default::default()
                },
                shape: Shape::Sphere(1.0),
                material: Material {
                    friction: 0.5,
                    elasticity: 0.2,
                },
                fixed: false,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();
        physics
            .insert(BodyDefinition {
                id: extra,
                body: BodyParameters {
                    position: [5., 5., 0.],
                    mass: 1.0,
                    ..Default::default()
                },
                shape: Shape::Sphere(0.5),
                material: Material {
                    friction: 0.5,
                    elasticity: 0.0,
                },
                fixed: false,
                frozen: false,
                collision_enabled: true,
                group: String::new(),
            })
            .unwrap();

        let progress = ballance_runtime::LevelProgress {
            ready: true,
            level_id: 1,
            active_ball: Some(ball),
            sector: 2,
            score: 950,
            lives: 3,
            ..Default::default()
        };
        let input = InputFrame {
            delta: DeltaTime::from_millis(20.).unwrap(),
            state: Default::default(),
        };

        // Step until we observe at least one ball impact and persistent contact.
        let mut saw_impact = false;
        let mut saw_contact = false;
        let mut full_cache = ObservationCache::default();
        let mut telemetry_cache = ObservationCache::default();
        for frame in 0..20 {
            physics.advance(input.delta).unwrap();
            let scene = shared.borrow();
            full_cache
                .refresh_native(&progress, &scene, &physics, frame, &input, ObservationMode::Full)
                .unwrap();
            telemetry_cache
                .refresh_native(
                    &progress,
                    &scene,
                    &physics,
                    frame,
                    &input,
                    ObservationMode::Telemetry,
                )
                .unwrap();

            let full = full_cache.get().unwrap();
            let tel = telemetry_cache.get().unwrap();
            assert_eq!(tel.frame, full.frame);
            assert_eq!(tel.ball, full.ball);
            assert!(tel.input.is_none());
            assert!(full.input.is_some());

            let fw = full.world.as_ref().unwrap();
            let tw = tel.world.as_ref().unwrap();
            assert_eq!(tw.level, fw.level);
            assert!(!fw.bodies.is_empty());
            assert!(tw.bodies.is_empty());
            assert_eq!(tw.ball_contacts.len(), fw.ball_contacts.len());
            for (tc, fc) in tw.ball_contacts.iter().zip(&fw.ball_contacts) {
                assert_eq!(tc.partner, fc.partner);
                assert_eq!(fc.partner_name, "Floor_Stone");
                assert!(tc.partner_name.is_empty());
                assert_eq!(tc.partner_name.capacity(), 0);
                assert_eq!(tc.feature, fc.feature);
                assert_eq!(tc.point, fc.point);
                assert_eq!(tc.normal, fc.normal);
                assert_eq!(tc.penetration, fc.penetration);
                assert_eq!(tc.normal_impulse, fc.normal_impulse);
                assert_eq!(tc.friction_impulse, fc.friction_impulse);
                assert_eq!(tc.friction, fc.friction);
                assert_eq!(tc.elasticity, fc.elasticity);
                saw_contact = true;
            }
            assert_eq!(tw.ball_impacts.len(), fw.ball_impacts.len());
            for (ti, fi) in tw.ball_impacts.iter().zip(&fw.ball_impacts) {
                assert_eq!(ti.partner, fi.partner);
                assert_eq!(fi.partner_name, "Floor_Stone");
                assert!(ti.partner_name.is_empty());
                assert_eq!(ti.partner_name.capacity(), 0);
                assert_eq!(ti.point, fi.point);
                assert_eq!(ti.normal, fi.normal);
                assert_eq!(ti.relative_velocity, fi.relative_velocity);
                assert_eq!(ti.normal_speed, fi.normal_speed);
                saw_impact = true;
            }
        }
        assert!(saw_impact, "expected at least one ball impact");
        assert!(saw_contact, "expected at least one persistent ball contact");

        // Switching Full -> Telemetry -> Full on the same cache clears partner names
        // in Telemetry and repopulates them cleanly in Full.
        let scene = shared.borrow();
        full_cache
            .refresh_native(
                &progress,
                &scene,
                &physics,
                99,
                &input,
                ObservationMode::Telemetry,
            )
            .unwrap();
        let tw = full_cache.get().unwrap().world.as_ref().unwrap();
        assert!(tw.bodies.is_empty());
        assert!(!tw.ball_contacts.is_empty());
        assert!(tw.ball_contacts.iter().all(|c| c.partner_name.is_empty()));

        full_cache
            .refresh_native(&progress, &scene, &physics, 100, &input, ObservationMode::Full)
            .unwrap();
        let fw = full_cache.get().unwrap().world.as_ref().unwrap();
        assert!(!fw.bodies.is_empty());
        assert!(
            fw.ball_contacts
                .iter()
                .all(|c| c.partner_name == "Floor_Stone")
        );
    }
}
