//! TT database storage, adapted from CKBuildingBlocks 6876da73's
//! TT_DatabaseManager_RT/DatabaseManager.cpp (Apache-2.0). Guest files are
//! explicit in-memory snapshots; no host file is opened or overwritten.
use crate::{
    Error, Result,
    assets::table::{Cell, Column, ColumnType, Table},
};
use std::sync::Arc;

impl super::SceneContext {
    pub fn load_database_array(
        &mut self,
        resource: &str,
        origin: u32,
        name: &[u8],
        register: bool,
    ) -> Result<bool> {
        if let Some(tables) = &self.system.database_tables {
            if let Some(table) = tables.get(name).cloned() {
                let id = match self.find_global(name, 52) {
                    Some(id) => id,
                    None => self.create(52, name.to_vec(), resource, true)?,
                };
                self.tables.insert(id, table);
                if register {
                    self.database.register(name);
                }
                return Ok(true);
            }
            self.diagnostics.push((
                resource.into(),
                origin,
                b"TT_LoadDatabase: requested array does not exist".to_vec(),
            ));
            return Ok(false);
        }
        let file = self
            .database
            .filename
            .as_ref()
            .and_then(|f| self.system.files.get(f));
        let error = match file.map(|f| decode_array(&f, self.database.crypted, name)) {
            Some(Ok(Some(table))) => {
                let id = match self.find_global(name, 52) {
                    Some(id) => id,
                    None => self.create(52, name.to_vec(), resource, true)?,
                };
                self.tables.insert(id, table);
                if register {
                    self.database.register(name);
                }
                return Ok(true);
            }
            Some(Ok(None)) => b"TT_LoadDatabase: requested array does not exist".to_vec(),
            Some(Err(error)) => error.0.into_bytes(),
            None => b"TT_LoadDatabase: Error when opening file".to_vec(),
        };
        self.diagnostics.push((resource.into(), origin, error));
        Ok(false)
    }

    pub fn save_database(&mut self, resource: &str, origin: u32) -> bool {
        if self.system.database_tables.is_some() {
            let arrays: Option<Vec<_>> = self
                .database
                .registered
                .iter()
                .map(|name| {
                    self.find_global(name, 52)
                        .and_then(|id| self.tables.get(&id))
                        .map(|t| (name.clone(), t.clone()))
                })
                .collect();
            if let Some(arrays) = arrays.filter(|v| !v.is_empty()) {
                let mut next = self
                    .system
                    .database_tables
                    .as_deref()
                    .cloned()
                    .unwrap_or_default();
                for (name, table) in arrays {
                    next.insert(name, table);
                }
                self.system.database_tables = Some(Arc::new(next));
                return true;
            }
            self.diagnostics.push((
                resource.into(),
                origin,
                b"TT_SaveDatabase: missing registered array".to_vec(),
            ));
            return false;
        }
        let arrays: Option<Vec<_>> = self
            .database
            .registered
            .iter()
            .map(|name| {
                self.find_global(name, 52)
                    .and_then(|id| self.tables.get(&id))
                    .map(|t| (name.as_slice(), t))
            })
            .collect();
        let encoded = arrays
            .filter(|v| !v.is_empty())
            .and_then(|arrays| encode_arrays(arrays, self.database.crypted).ok());
        if let (Some(file), Some(data)) = (
            self.database.filename.as_ref().filter(|f| !f.is_empty()),
            encoded,
        ) {
            self.system.files.insert(file, data);
            true
        } else {
            self.diagnostics.push((
                resource.into(),
                origin,
                b"TT_SaveDatabase: missing filename/registered array or invalid content".to_vec(),
            ));
            false
        }
    }
}

#[derive(Debug, Clone)]
pub struct DatabaseManager {
    pub filename: Option<Vec<u8>>,
    pub crypted: bool,
    pub registered: Vec<Vec<u8>>,
}
impl Default for DatabaseManager {
    fn default() -> Self {
        Self {
            filename: None,
            crypted: true,
            registered: vec![],
        }
    }
}
impl DatabaseManager {
    pub fn restore_from(&mut self, source: &Self) {
        if self.filename != source.filename {
            self.filename.clone_from(&source.filename);
        }
        self.crypted = source.crypted;
        if self.registered != source.registered {
            self.registered.clone_from(&source.registered);
        }
    }
    pub fn set_properties(&mut self, filename: &[u8], crypted: bool) {
        // Native SetProperty ignores an empty filename without clearing the
        // previous property; the calling block still takes its success output.
        if !filename.is_empty() {
            self.filename = Some(filename.to_vec());
            self.crypted = crypted;
        }
    }
    pub fn register(&mut self, name: &[u8]) -> bool {
        if self.registered.iter().any(|n| n == name) {
            return false;
        }
        self.registered.push(name.to_vec());
        true
    }
    pub fn clear(&mut self) {
        self.registered.clear();
        self.filename = None;
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}
impl<'a> Cursor<'a> {
    fn take(&mut self, size: usize) -> Result<&'a [u8]> {
        let end = self
            .offset
            .checked_add(size)
            .ok_or_else(|| Error("database size overflow".into()))?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| Error("truncated database".into()))?;
        self.offset = end;
        Ok(value)
    }
    fn integer(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn string(&mut self) -> Result<Vec<u8>> {
        let rest = &self.bytes[self.offset..];
        let size = rest
            .iter()
            .position(|&b| b == 0)
            .ok_or_else(|| Error("unterminated database string".into()))?;
        let value = self.take(size + 1)?;
        Ok(value[..size].to_vec())
    }
}

fn decrypt(bytes: &[u8], crypted: bool) -> Vec<u8> {
    if crypted {
        bytes
            .iter()
            .map(|&b| (b.rotate_left(3) ^ 0xaf).wrapping_neg())
            .collect()
    } else {
        bytes.to_vec()
    }
}

/// Locate one named array, as the native manager does. Unselected table payloads
/// are skipped using their recorded sizes; malformed selected data is an error.
pub fn decode_array(bytes: &[u8], crypted: bool, name: &[u8]) -> Result<Option<Table>> {
    let bytes = decrypt(bytes, crypted);
    let mut file = Cursor {
        bytes: &bytes,
        offset: 0,
    };
    while file.offset < file.bytes.len() {
        let candidate = file.string()?;
        let size = usize::try_from(file.integer()?)
            .map_err(|_| Error("negative database chunk size".into()))?;
        let data = file.take(size)?;
        if candidate == name {
            return decode_table(data).map(Some);
        }
    }
    Ok(None)
}
fn decode_table(data: &[u8]) -> Result<Table> {
    let mut c = Cursor {
        bytes: data,
        offset: 0,
    };
    let columns =
        usize::try_from(c.integer()?).map_err(|_| Error("negative database columns".into()))?;
    let rows = usize::try_from(c.integer()?).map_err(|_| Error("negative database rows".into()))?;
    let key_column = c.integer()?;
    if key_column < -1 || (key_column >= 0 && key_column as usize >= columns) {
        return Err(Error("invalid database key column".into()));
    }
    // Every column needs at least a terminator/type; every cell needs at least
    // one byte. Bound allocations by the actual supplied chunk, not its counts.
    if columns > data.len() / 5
        || rows.checked_mul(columns).is_none_or(|n| n > data.len())
        || (columns == 0 && rows > 0)
    {
        return Err(Error("database counts exceed supplied data".into()));
    }
    let mut definitions = Vec::with_capacity(columns);
    for _ in 0..columns {
        let name = c.string()?;
        let kind = match c.integer()? {
            1 => ColumnType::Integer,
            2 => ColumnType::Float,
            3 => ColumnType::String,
            _ => return Err(Error("unsupported database column type".into())),
        };
        definitions.push(Column { name, kind });
    }
    let mut table_rows = vec![Vec::with_capacity(columns); rows];
    // Database cells are column-major, unlike the runtime's row-major table.
    for column in &definitions {
        for row in &mut table_rows {
            row.push(match column.kind {
                ColumnType::Integer => Cell::Integer(c.integer()?),
                ColumnType::Float => Cell::Float(f32::from_bits(c.integer()? as u32)),
                ColumnType::String => Cell::String(c.string()?),
                _ => unreachable!(),
            });
        }
    }
    // Native Load allows unused bytes at the end of an individual array.
    Ok(Table {
        columns: definitions,
        rows: table_rows,
        order: 0,
        column_index: 0,
        key_column,
    })
}
fn integer(out: &mut Vec<u8>, n: usize) -> Result<()> {
    let n = i32::try_from(n).map_err(|_| Error("database exceeds signed 32-bit size".into()))?;
    out.extend_from_slice(&n.to_le_bytes());
    Ok(())
}
fn string(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(value.split(|&b| b == 0).next().unwrap_or_default());
    out.push(0);
}
/// Encode registered tables in registration order. Unsupported object/parameter
/// columns are rejected; native Save does not serialize their cell payloads.
pub fn encode_arrays<'a>(
    arrays: impl IntoIterator<Item = (&'a [u8], &'a Table)>,
    crypted: bool,
) -> Result<Vec<u8>> {
    let mut file = vec![];
    for (name, table) in arrays {
        let mut data = vec![];
        integer(&mut data, table.columns.len())?;
        integer(&mut data, table.rows.len())?;
        data.extend_from_slice(&table.key_column.to_le_bytes());
        for column in &table.columns {
            string(&mut data, &column.name);
            let kind: i32 = match column.kind {
                ColumnType::Integer => 1,
                ColumnType::Float => 2,
                ColumnType::String => 3,
                _ => {
                    return Err(Error(
                        "database cannot store object/parameter columns".into(),
                    ));
                }
            };
            data.extend_from_slice(&kind.to_le_bytes());
        }
        for (col, definition) in table.columns.iter().enumerate() {
            for row in &table.rows {
                match (definition.kind, row.get(col)) {
                    (ColumnType::Integer, Some(Cell::Integer(n))) => {
                        data.extend_from_slice(&n.to_le_bytes())
                    }
                    (ColumnType::Float, Some(Cell::Float(n))) => {
                        data.extend_from_slice(&n.to_bits().to_le_bytes())
                    }
                    (ColumnType::String, Some(Cell::String(s))) => string(&mut data, s),
                    _ => return Err(Error("database cell does not match column type".into())),
                }
            }
        }
        string(&mut file, name);
        integer(&mut file, data.len())?;
        file.extend_from_slice(&data);
    }
    if crypted {
        for b in &mut file {
            *b = (b.wrapping_neg() ^ 0xaf).rotate_right(3);
        }
    }
    Ok(file)
}
