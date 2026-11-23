//! Level setup data read from the original Levelinit and Balls tables. These
//! are authored definitions, not a physicalized world or a running level.

use serde::Serialize;

use crate::{Error, Result};
use virtools_runtime::assets::geometry::Entity;
use virtools_runtime::assets::scene::SceneResource;
use virtools_runtime::assets::table::{Cell, Table};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlayerBall {
    pub name: String,
    /// File-local entity index in Balls.nmo.
    pub entity: u32,
    pub friction: f32,
    pub elasticity: f32,
    pub mass: f32,
    pub collision_group: String,
    pub linear_damping: f32,
    pub angular_damping: f32,
    pub force: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FloorGroup {
    pub name: String,
    /// File-local entities in the level NMO, in saved group order.
    pub entities: Vec<u32>,
    pub friction: f32,
    pub elasticity: f32,
    pub mass: f32,
    pub collision_group: String,
    pub collision_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PhysicalGroup {
    pub name: String,
    pub entities: Vec<u32>,
    pub fixed: bool,
    pub friction: f32,
    pub elasticity: f32,
    pub mass: f32,
    pub collision_group: String,
    pub frozen: bool,
    pub collision_enabled: bool,
    pub automatic_mass_center: bool,
    pub linear_damping: f32,
    pub angular_damping: f32,
    /// Some authored groups use a convex mesh rather than a sphere.
    pub radius: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PlacedObject {
    pub entity: u32,
    pub name: String,
    pub world_matrix: [[f32; 4]; 4],
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LevelData {
    pub file: String,
    pub starting_ball: String,
    pub starting_resetpoint: usize,
    pub players: Vec<PlayerBall>,
    pub floors: Vec<FloorGroup>,
    pub physical_groups: Vec<PhysicalGroup>,
    pub reset_points: Vec<PlacedObject>,
    pub checkpoints: Vec<PlacedObject>,
    pub starts: Vec<PlacedObject>,
    pub endings: Vec<PlacedObject>,
    /// No bodies or scripts have been activated by reading this data.
    pub sectors: Vec<(String, Vec<u32>)>,
}

impl LevelData {
    pub fn read(
        level: &SceneResource,
        levelinit: &SceneResource,
        balls: &SceneResource,
        file: &str,
    ) -> Result<Self> {
        let all = table(levelinit, b"AllLevel")?;
        let file_column = column(all, b"Levelfile")?;
        let start_column = column(all, b"StartBall")?;
        let point_column = column(all, b"StartResetpoint")?;
        let mut settings = all.rows.iter().filter(|r|
            matches!(&r[file_column], Cell::String(name) if name.eq_ignore_ascii_case(file.as_bytes())));
        let settings_row = settings
            .next()
            .ok_or_else(|| Error("level absent from AllLevel".into()))?;
        if settings.next().is_some() {
            return invalid("duplicate AllLevel entry");
        }
        let starting_ball = text(&settings_row[start_column])?;
        let Cell::Integer(reset_index) = settings_row[point_column] else {
            return invalid("reset index is not an integer");
        };
        let starting_resetpoint =
            usize::try_from(reset_index).map_err(|_| Error("negative reset index".into()))?;

        let player_table = table(balls, b"Physicalize_GameBall")?;
        let mut players = Vec::new();
        for row in &player_table.rows {
            let name = table_text(player_table, row, b"Ballname")?;
            let entity = balls.find(name.as_bytes(), 41)?;
            players.push(PlayerBall {
                name,
                entity,
                friction: table_float(player_table, row, b"Friction")?,
                elasticity: table_float(player_table, row, b"Elasticity")?,
                mass: table_float(player_table, row, b"Mass")?,
                collision_group: table_text(player_table, row, b"CollGroup")?,
                linear_damping: table_float(player_table, row, b"Linear Damp")?,
                angular_damping: table_float(player_table, row, b"Rot Damp")?,
                force: table_float(player_table, row, b"Force")?,
            });
        }
        if !players.iter().any(|p| p.name == starting_ball) {
            return invalid("unknown starting ball");
        }
        let floor_table = table(levelinit, b"Physicalize_Floors")?;
        let mut floors = Vec::new();
        for row in &floor_table.rows {
            let name = table_text(floor_table, row, b"Group_Name")?;
            let entities = group(level, name.as_bytes(), false)?;
            floors.push(FloorGroup {
                name,
                entities,
                friction: table_float(floor_table, row, b"Friction")?,
                elasticity: table_float(floor_table, row, b"Elasticity")?,
                mass: table_float(floor_table, row, b"Mass")?,
                collision_group: table_text(floor_table, row, b"Col Group")?,
                collision_enabled: table_bool(levelinit, floor_table, row, b"Enable Col?")?,
            });
        }
        let mut physical_groups = Vec::new();
        for (table_name, sphere) in [
            (b"Physicalize_Convex".as_slice(), false),
            (b"Physicalize_Balls".as_slice(), true),
        ] {
            let source = table(levelinit, table_name)?;
            for row in &source.rows {
                let name = table_text(source, row, b"Group Name")?;
                let entities = group(level, name.as_bytes(), false)?;
                physical_groups.push(PhysicalGroup {
                    name,
                    entities,
                    fixed: table_bool(levelinit, source, row, b"Fixed?")?,
                    friction: table_float(source, row, b"Friction")?,
                    elasticity: table_float(source, row, b"Elasticity")?,
                    mass: table_float(source, row, b"Mass")?,
                    collision_group: table_text(source, row, b"Col Group")?,
                    frozen: table_bool(levelinit, source, row, b"Frozen?")?,
                    collision_enabled: table_bool(levelinit, source, row, b"Enable Col?")?,
                    automatic_mass_center: table_bool(
                        levelinit,
                        source,
                        row,
                        b"autm. Mass Center?",
                    )?,
                    linear_damping: table_float(source, row, b"Linear Damp")?,
                    angular_damping: table_float(source, row, b"Rot Damp")?,
                    radius: if sphere {
                        Some(table_float(source, row, b"Radius")?)
                    } else {
                        None
                    },
                });
            }
        }
        let reset_points = placed(level, b"PR_Resetpoints")?;
        if starting_resetpoint >= reset_points.len() {
            return invalid("reset index outside resetpoint group");
        }
        let checkpoints = placed(level, b"PC_Checkpoints")?;
        let starts = placed(level, b"PS_Levelstart")?;
        let endings = placed(level, b"PE_Levelende")?;
        let mut sectors = Vec::new();
        for (&index, members) in &level.groups {
            let name = &level.document.objects[index as usize].name;
            if name.starts_with(b"Sector_") {
                sectors.push((ascii(name)?, members.clone()));
            }
        }
        Ok(Self {
            file: file.into(),
            starting_ball,
            starting_resetpoint,
            players,
            floors,
            physical_groups,
            reset_points,
            checkpoints,
            starts,
            endings,
            sectors,
        })
    }
}

fn table<'a>(resource: &'a SceneResource, name: &[u8]) -> Result<&'a Table> {
    resource
        .tables
        .get(&resource.find(name, 52)?)
        .ok_or_else(|| Error("missing decoded table".into()))
}

fn column(table: &Table, name: &[u8]) -> Result<usize> {
    let mut matches = table
        .columns
        .iter()
        .enumerate()
        .filter(|(_, c)| c.name == name);
    let index = matches
        .next()
        .ok_or_else(|| Error(format!("missing column {}", String::from_utf8_lossy(name))))?
        .0;
    if matches.next().is_some() {
        return invalid("duplicate table column");
    }
    Ok(index)
}

fn table_text(table: &Table, row: &[Cell], name: &[u8]) -> Result<String> {
    text(&row[column(table, name)?])
}
fn text(cell: &Cell) -> Result<String> {
    let Cell::String(bytes) = cell else {
        return invalid("expected string cell");
    };
    ascii(bytes)
}
fn ascii(bytes: &[u8]) -> Result<String> {
    if !bytes.is_ascii() {
        return invalid("expected ASCII game identifier");
    }
    Ok(String::from_utf8(bytes.to_vec()).expect("ASCII"))
}
fn table_float(table: &Table, row: &[Cell], name: &[u8]) -> Result<f32> {
    let Cell::Float(value) = row[column(table, name)?] else {
        return invalid("expected float cell");
    };
    Ok(value)
}
fn table_bool(resource: &SceneResource, table: &Table, row: &[Cell], name: &[u8]) -> Result<bool> {
    let Cell::Parameter(Some(index)) = row[column(table, name)?] else {
        return invalid("expected parameter cell");
    };
    resource.parameters.value(index)?.boolean()
}
fn group(resource: &SceneResource, name: &[u8], required: bool) -> Result<Vec<u32>> {
    let matches = resource
        .document
        .objects
        .iter()
        .enumerate()
        .filter(|(_, object)| object.class_id == 23 && object.name == name)
        .map(|(i, _)| i as u32)
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [index] => {
            let members = &resource.groups[index];
            if members.iter().any(|id| !resource.entities.contains_key(id)) {
                return invalid("physical/marker group contains a non-entity");
            }
            Ok(members.clone())
        }
        [] if !required => Ok(Vec::new()),
        [] => invalid(&format!("missing group {}", String::from_utf8_lossy(name))),
        _ => invalid("duplicate group name"),
    }
}
fn placed(resource: &SceneResource, name: &[u8]) -> Result<Vec<PlacedObject>> {
    let mut placed: Vec<PlacedObject> = group(resource, name, true)?
        .into_iter()
        .map(|index| {
            let Entity { world_matrix, .. } = resource
                .entities
                .get(&index)
                .ok_or_else(|| Error("level marker is not a decoded entity".into()))?;
            Ok(PlacedObject {
                entity: index,
                name: ascii(&resource.document.objects[index as usize].name)?,
                world_matrix: *world_matrix,
            })
        })
        .collect::<Result<_>>()?;
    // Levelinit fills Resetpoints/Checkpoints by Scan String on the numeric
    // name suffix and Set Row(index - 1), not by Group Iterator order.
    let index = |p: &PlacedObject| -> Result<usize> {
        p.name
            .rsplit('_')
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| Error("marker has no numeric row suffix".into()))
    };
    let mut ordered = Vec::new();
    for p in placed.drain(..) {
        ordered.push((index(&p)?, p));
    }
    ordered.sort_by_key(|p| p.0);
    for (i, (number, _)) in ordered.iter().enumerate() {
        if *number != i + 1 {
            return invalid("marker rows are missing or duplicated");
        }
    }
    Ok(ordered.into_iter().map(|(_, p)| p).collect())
}
fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("invalid Ballance level data: {why}")))
}
