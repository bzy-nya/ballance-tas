//! CKDataArray columns and saved cells, preserving object/parameter references.

use super::parameter::Guid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ColumnType {
    Integer,
    Float,
    String,
    Object,
    Parameter(Guid),
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Column {
    pub name: Vec<u8>,
    pub kind: ColumnType,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum Cell {
    Integer(i32),
    Float(f32),
    String(Vec<u8>),
    Object(Option<u32>),
    Parameter(Option<u32>),
    /// Runtime-only projection installed when the native game tables are bound.
    #[serde(skip)]
    Level(crate::scene::progress::LevelField),
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    pub order: i32,
    pub column_index: u32,
    pub key_column: i32,
}
