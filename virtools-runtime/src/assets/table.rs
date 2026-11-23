//! CKDataArray columns and saved cells, preserving object/parameter references.

use super::geometry::reference;
use super::nmo::{Cursor, Object};
use super::parameter::Guid;
use crate::{Error, Result};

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
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Table {
    pub columns: Vec<Column>,
    pub rows: Vec<Vec<Cell>>,
    pub order: i32,
    pub column_index: u32,
    pub key_column: i32,
}

impl Table {
    pub fn decode(object: &Object) -> Result<Self> {
        if object.class_id != 52 {
            return invalid("object is not a data array");
        }
        let chunk = object
            .chunk
            .as_ref()
            .ok_or_else(|| Error("missing table state chunk".into()))?;
        let mut cursor = Cursor::new(
            chunk
                .section(0x1000)?
                .ok_or_else(|| Error("missing table column section".into()))?,
        );
        let count = cursor.count(8)?;
        let mut columns = Vec::new();
        for _ in 0..count {
            let name = cursor.string()?;
            let kind = match cursor.word()? {
                1 => ColumnType::Integer,
                2 => ColumnType::Float,
                3 => ColumnType::String,
                4 => ColumnType::Object,
                5 => ColumnType::Parameter([cursor.word()?, cursor.word()?]),
                _ => return invalid("unsupported column type"),
            };
            columns.push(Column { name, kind });
        }
        cursor.finish()?;
        if columns.is_empty() {
            return invalid("zero-column table is unsupported");
        }
        let mut cursor = Cursor::new(
            chunk
                .section(0x2000)?
                .ok_or_else(|| Error("missing table row section".into()))?,
        );
        let count = cursor.count(columns.len().saturating_mul(4))?;
        let mut rows = Vec::new();
        for _ in 0..count {
            let mut row = Vec::new();
            for column in &columns {
                row.push(match column.kind {
                    ColumnType::Integer => Cell::Integer(cursor.word()? as i32),
                    ColumnType::Float => {
                        let value = f32::from_bits(cursor.word()?);
                        if !value.is_finite() {
                            return invalid("non-finite table cell");
                        }
                        Cell::Float(value)
                    }
                    ColumnType::String => Cell::String(cursor.string()?),
                    ColumnType::Object => Cell::Object(reference(cursor.word()?)),
                    ColumnType::Parameter(_) => Cell::Parameter(reference(cursor.word()?)),
                });
            }
            rows.push(row);
        }
        cursor.finish()?;
        let mut cursor = Cursor::new(
            chunk
                .section(0x4000)?
                .ok_or_else(|| Error("missing table member section".into()))?,
        );
        let order = cursor.word()? as i32;
        let column_index = cursor.word()?;
        let key_column = cursor.word()? as i32;
        cursor.finish()?;
        Ok(Self {
            columns,
            rows,
            order,
            column_index,
            key_column,
        })
    }
}

fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("invalid NMO table: {why}")))
}
