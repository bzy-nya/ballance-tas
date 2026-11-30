//! Strongly-typed live gameplay progress owned directly by `Runtime`.
use ballance_host::{
    assets::{parameter::Value, table::Table},
    scene::{SceneContext, parameters::ParameterGraph},
};
use std::collections::BTreeSet;

/// Typed live gameplay progress (level ID, active ball, active sector, score, lives).
/// Eliminates per-frame `CurrentLevel` / `Energy` / `IngameParameter` table queries
/// on native observation and hot gameplay loops.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LevelProgress {
    revision: Option<u64>,
    current_table: Option<u32>,
    energy_table: Option<u32>,
    ingame_table: Option<u32>,
    col_level_id: Option<i32>,
    col_active_ball: Option<i32>,
    col_points: Option<i32>,
    col_lives: Option<i32>,
    col_sector: Option<i32>,
    pub ready: bool,
    pub level_id: i32,
    pub active_ball: Option<u32>,
    pub sector: i32,
    pub score: i32,
    pub lives: i32,
}

fn find_column(table: &Table, name: &[u8]) -> Option<i32> {
    let mut matches = table
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| c.name == name);
    let first = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    Some(first.0 as i32)
}

impl LevelProgress {
    pub(crate) fn energy_table(&self) -> Option<u32> {
        self.energy_table
    }

    pub(crate) fn sync_bindings(&mut self, scene: &SceneContext, parameters: &ParameterGraph) {
        let rev = scene.data_array_binding_revision();
        if self.revision == Some(rev) {
            return;
        }
        self.revision = Some(rev);
        self.current_table = scene.find_global(b"CurrentLevel", 52);
        self.energy_table = scene.find_global(b"Energy", 52);
        self.ingame_table = scene.find_global(b"IngameParameter", 52);

        self.col_level_id = None;
        self.col_active_ball = None;
        self.col_points = None;
        self.col_lives = None;
        self.col_sector = None;

        if let Some(id) = self.current_table
            && let Some(table) = scene.tables.get(&id)
        {
            self.col_level_id = find_column(table, b"Level ID");
            self.col_active_ball = find_column(table, b"ActiveBall");
            if let Some(col) = self.col_level_id
                && let Ok(Some(v)) = table.cell_value(0, col, parameters)
                && let Ok(level) = v.as_int()
            {
                self.level_id = level;
            }
            if let Some(col) = self.col_active_ball
                && let Ok(Some(v)) = table.cell_value(0, col, parameters)
                && let Ok(ball) = v.object_id()
            {
                self.active_ball = ball;
            }
        } else {
            self.active_ball = None;
        }

        if let Some(id) = self.energy_table
            && let Some(table) = scene.tables.get(&id)
        {
            self.col_points = find_column(table, b"Points");
            self.col_lives = find_column(table, b"Lifes");
            if let Some(col) = self.col_points
                && let Ok(Some(v)) = table.cell_value(0, col, parameters)
                && let Ok(points) = v.as_int()
            {
                self.score = points;
            }
            if let Some(col) = self.col_lives
                && let Ok(Some(v)) = table.cell_value(0, col, parameters)
                && let Ok(lives) = v.as_int()
            {
                self.lives = lives;
            }
        }

        if let Some(id) = self.ingame_table
            && let Some(table) = scene.tables.get(&id)
        {
            self.col_sector = find_column(table, b"Activate Sector");
            if let Some(col) = self.col_sector
                && let Ok(Some(v)) = table.cell_value(0, col, parameters)
                && let Ok(sector) = v.as_int()
            {
                self.sector = sector;
            }
        }

        self.ready = self.current_table.is_some()
            && self.energy_table.is_some()
            && self.ingame_table.is_some()
            && self.col_level_id.is_some()
            && self.col_active_ball.is_some()
            && self.col_points.is_some()
            && self.col_lives.is_some()
            && self.col_sector.is_some();
    }

    pub(crate) fn on_table_write(&mut self, table: u32, row: i32, column: i32, value: &Value) {
        if row != 0 {
            return;
        }
        if Some(table) == self.current_table {
            if Some(column) == self.col_level_id
                && let Ok(level) = value.as_int()
            {
                self.level_id = level;
            } else if Some(column) == self.col_active_ball
                && let Ok(ball) = value.object_id()
            {
                self.active_ball = ball;
            }
        } else if Some(table) == self.energy_table {
            if Some(column) == self.col_points
                && let Ok(points) = value.as_int()
            {
                self.score = points;
            } else if Some(column) == self.col_lives
                && let Ok(lives) = value.as_int()
            {
                self.lives = lives;
            }
        } else if Some(table) == self.ingame_table
            && Some(column) == self.col_sector
            && let Ok(sector) = value.as_int()
        {
            self.sector = sector;
        }
    }

    pub(crate) fn refresh_level_id(&mut self, scene: &SceneContext, parameters: &ParameterGraph) {
        if let (Some(id), Some(col)) = (self.current_table, self.col_level_id)
            && let Some(table) = scene.tables.get(&id)
            && let Ok(Some(v)) = table.cell_value(0, col, parameters)
            && let Ok(level) = v.as_int()
        {
            self.level_id = level;
        }
    }

    pub(crate) fn on_destroyed(&mut self, destroyed: &BTreeSet<u32>) {
        if self.active_ball.is_some_and(|id| destroyed.contains(&id)) {
            self.active_ball = None;
        }
        if self.current_table.is_some_and(|id| destroyed.contains(&id))
            || self.energy_table.is_some_and(|id| destroyed.contains(&id))
            || self.ingame_table.is_some_and(|id| destroyed.contains(&id))
        {
            self.revision = None;
            self.ready = false;
        }
    }
}
