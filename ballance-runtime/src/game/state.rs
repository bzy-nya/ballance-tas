//! Bridge the named game tables to the native level state on resource load.

pub use ballance_host::scene::progress::LevelProgress;
use ballance_host::{
    assets::table::{Cell, Table},
    scene::{SceneContext, parameters::ParameterGraph, progress::LevelField},
};

/// All authoritative per-playthrough data. Bindings are a compatibility view.
#[derive(Default)]
pub(crate) struct GameState {
    pub progress: ballance_host::scene::progress::ProgressStore,
    pub mechanisms: Vec<super::extensions::MechanismState>,
    pub run: crate::level::run::LevelRun,
}

#[derive(Clone)]
pub(crate) struct GameSnapshot {
    progress: LevelProgress,
    mechanisms: Vec<super::extensions::MechanismState>,
    run: crate::level::run::LevelRun,
}

impl GameState {
    pub fn snapshot(&self) -> GameSnapshot {
        GameSnapshot {
            mechanisms: self.mechanisms.clone(),
            progress: self.progress.get(),
            run: self.run.clone(),
        }
    }

    pub fn from_snapshot(snapshot: GameSnapshot) -> Self {
        Self {
            progress: ballance_host::scene::progress::ProgressStore::new(snapshot.progress),
            mechanisms: snapshot.mechanisms,
            run: snapshot.run,
        }
    }

    pub fn restore(&mut self, snapshot: &GameSnapshot) {
        self.progress.set(snapshot.progress);
        if !self.mechanisms.is_empty() || !snapshot.mechanisms.is_empty() {
            self.mechanisms.clone_from(&snapshot.mechanisms);
        }
        self.run.restore_from(&snapshot.run);
    }
}

fn bind(
    table: &mut Table,
    name: &[u8],
    field: LevelField,
    state: &mut LevelProgress,
    values: &ParameterGraph,
) -> bool {
    let mut cols = table
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| c.name == name);
    let Some((index, _)) = cols.next() else {
        return false;
    };
    if cols.next().is_some() {
        return false;
    }
    let Some(cell) = table.rows.first_mut().and_then(|row| row.get_mut(index)) else {
        return false;
    };
    use LevelField::*;
    use ballance_host::assets::parameter::{OBJECT, Value};
    let value = match (&*cell, field) {
        (Cell::Level(bound), _) => return *bound == field,
        (Cell::Object(id), ActiveBall | BallFrame | TransformPad) => Value::object(OBJECT, *id),
        (_, ActiveBall | BallFrame | TransformPad) => return false,
        (
            Cell::Parameter(Some(id)),
            Respawn | FixturesEnabled | ScoreInterval | TutorialActive | RollingSound,
        ) => {
            return values.bind_level_parameter(*id, field, state);
        }
        (Cell::Integer(n), _) => Value::integer(*n),
        _ => return false,
    };
    if field.write(state, &value).is_err() {
        return false;
    }
    *cell = Cell::Level(field);
    true
}

pub(crate) fn bind_progress(scene: &mut SceneContext, values: &ParameterGraph) {
    use LevelField::*;
    // Bind once by column name. Partial scenes can expose just the observation fields.
    values.update_level(|level| {
        level.ready = true;
        for (name, columns, optional) in [
            (
                b"CurrentLevel".as_slice(),
                &[
                    (b"Level ID".as_slice(), LevelId),
                    (b"ActiveBall", ActiveBall),
                ][..],
                &[
                    (b"Ball_Pos_Frame".as_slice(), BallFrame),
                    (b"CurrentResetpoint", Respawn),
                    (b"Activation Phase?", FixturesEnabled),
                    (b"Points", PublishedPoints),
                ][..],
            ),
            (
                b"Energy",
                &[(b"Points".as_slice(), Score), (b"Lifes", Lives)][..],
                &[
                    (b"StartPoints".as_slice(), InitialScore),
                    (b"StartLifes", InitialLives),
                    (b"Timefactor", ScoreInterval),
                    (b"LifeBonus", LifeBonus),
                ][..],
            ),
            (
                b"IngameParameter",
                &[(b"Activate Sector".as_slice(), Sector)][..],
                &[
                    (b"Activetrafo".as_slice(), TransformPad),
                    (b"Deactivate Sector", PreviousSector),
                    (b"Tutorial activ?", TutorialActive),
                    (b"RollSound activate?", RollingSound),
                ][..],
            ),
        ] {
            let Some(table) = scene
                .find_global(name, 52)
                .and_then(|id| scene.tables.get_mut(&id))
            else {
                if name == b"CurrentLevel" {
                    level.active_ball = None;
                    level.ball_frame = None;
                }
                level.ready = false;
                continue;
            };
            for &(column, field) in optional {
                bind(table, column, field, level, values);
            }
            for &(column, field) in columns {
                if !bind(table, column, field, level, values) {
                    level.ready = false;
                    if field == ActiveBall {
                        level.active_ball = None;
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ballance_host::assets::{
        parameter::{OBJECT, Value},
        table::{Column, ColumnType},
    };

    fn add(scene: &mut SceneContext, name: &[u8], cells: &[(&[u8], Cell)]) -> u32 {
        let id = scene.create(52, name.to_vec(), "base", false).unwrap();
        let columns = cells
            .iter()
            .map(|(name, cell)| Column {
                name: name.to_vec(),
                kind: if matches!(cell, Cell::Object(_)) {
                    ColumnType::Object
                } else {
                    ColumnType::Integer
                },
            })
            .collect();
        scene.tables.insert(
            id,
            Table {
                columns,
                rows: vec![cells.iter().map(|(_, value)| value.clone()).collect()],
                order: 0,
                column_index: 0,
                key_column: 0,
            },
        );
        id
    }

    #[test]
    fn tables_and_rules_share_one_state_across_rebind_restore_and_fork() {
        let mut scene = SceneContext::default();
        let values = ParameterGraph::indexed();
        let current = add(
            &mut scene,
            b"CurrentLevel",
            &[
                (b"Level ID", Cell::Integer(3)),
                (b"ActiveBall", Cell::Object(None)),
            ],
        );
        let energy = add(
            &mut scene,
            b"Energy",
            &[
                (b"Points", Cell::Integer(991)),
                (b"Lifes", Cell::Integer(2)),
                (b"Initial", Cell::Integer(999)),
            ],
        );
        bind_progress(&mut scene, &values);
        assert!(!values.level().ready);
        values.update_level(|level| level.score += 100);
        let sectors = add(
            &mut scene,
            b"IngameParameter",
            &[
                (b"Unused", Cell::Integer(0)),
                (b"Activate Sector", Cell::Integer(1)),
            ],
        );
        bind_progress(&mut scene, &values);
        assert!(values.level().ready);
        assert_eq!(values.level().level_id, 3);
        assert_eq!(values.level().score, 1091);
        assert_eq!(
            scene.tables[&energy].rows[0][0],
            Cell::Level(LevelField::Score)
        );
        assert_eq!(scene.tables[&energy].rows[0][2], Cell::Integer(999));
        let write = |scene: &mut SceneContext, id, col, v| {
            scene
                .tables
                .get_mut(&id)
                .unwrap()
                .set_cell(0, col, &v, &values)
                .unwrap()
        };
        assert!(write(
            &mut scene,
            current,
            1,
            Value::object(OBJECT, Some(41))
        ));
        assert!(write(&mut scene, energy, 1, Value::integer(-1)));
        assert!(write(&mut scene, sectors, 1, Value::integer(4)));
        assert!(!write(&mut scene, energy, 5, Value::integer(42)));
        assert_eq!(values.level().active_ball, Some(41));
        assert_eq!(values.level().sector, 4);
        assert_eq!(values.level().lives, -1);

        let snapshot = values.snapshot();
        let fork = ParameterGraph::from_snapshot(snapshot.clone());
        let points = |store| {
            scene.tables[&energy]
                .cell_value(0, 0, store)
                .unwrap()
                .unwrap()
                .as_int()
                .unwrap()
        };
        values.update_level(|level| level.score -= 1);
        fork.update_level(|level| level.score += 10);
        assert_eq!(points(&values), 1090);
        assert_eq!(points(&fork), 1101);
        values.restore_snapshot(&snapshot);
        assert_eq!(points(&values), 1091);
        assert_eq!(points(&fork), 1101);
        assert!(write(&mut scene, current, 1, Value::object(OBJECT, None)));
        assert_eq!(values.level().active_ball, None);
        assert_eq!(fork.level().active_ball, Some(41));
    }

    #[test]
    fn parameter_projections_keep_their_ids_across_rebind_copy_and_restore() {
        use ballance_host::assets::parameter::{BOOL, MATRIX};
        let mut scene = SceneContext::default();
        let values = ParameterGraph::indexed();
        let matrix = ballance_host::scene::identity();
        values
            .insert(17, Value::floats(MATRIX, matrix.into_iter().flatten()))
            .unwrap();
        values.insert(18, Value::truth(false)).unwrap();
        let current = add(
            &mut scene,
            b"CurrentLevel",
            &[
                (b"CurrentResetpoint", Cell::Parameter(Some(17))),
                (b"Activation Phase?", Cell::Parameter(Some(18))),
            ],
        );
        bind_progress(&mut scene, &values);
        let snapshot = values.snapshot();
        assert_eq!(values.level().respawn, matrix);
        values.write_word(18, BOOL, 1).unwrap();
        assert!(values.level().fixtures_enabled);
        values.update_level(|state| state.respawn[3][0] = 42.);
        bind_progress(&mut scene, &values);
        assert_eq!(values.read(17).unwrap().float_values().unwrap()[12], 42.);
        assert_eq!(scene.tables[&current].rows[0][0], Cell::Parameter(Some(17)));
        values.copy_channels(&[(17, 19)].into()).unwrap();
        assert_eq!(values.read(19).unwrap(), values.read(17).unwrap());
        values.restore_snapshot(&snapshot);
        assert!(!values.read(18).unwrap().boolean().unwrap());
        assert_eq!(values.level().respawn, matrix);
    }

    #[test]
    fn settings_are_read_from_current_cells_without_write_notifications() {
        let mut scene = SceneContext::default();
        let values = ParameterGraph::indexed();
        let id = add(
            &mut scene,
            b"GameSettings",
            &[(b"Driver", Cell::Integer(1))],
        );
        let before = crate::GameSettings::read(&scene, &values);
        scene
            .tables
            .get_mut(&id)
            .unwrap()
            .set_cell(0, 0, &Value::integer(2), &values)
            .unwrap();
        assert_eq!(before.driver, 1);
        assert_eq!(crate::GameSettings::read(&scene, &values).driver, 2);
    }
}
