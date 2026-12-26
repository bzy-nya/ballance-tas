//! Live CKDataArray cell operations, including parameter-valued cells.
use crate::{
    Error, Result,
    assets::{
        parameter::*,
        table::{Cell, ColumnType, Table},
    },
    scene::{SceneContext, parameters::ParameterGraph, value},
};
pub(super) const BEOBJECT: Guid = [0x30ec20ab, 0x6df6517d];

impl SceneContext {
    pub fn collect_owned_cells(
        &self,
        owner: u32,
        cells: impl IntoIterator<Item = Cell>,
        destroy: &mut Vec<u32>,
    ) {
        // CKDataArray destroys its own parameters with CK_DESTROY_FREEID |
        // CK_DESTROY_NONOTIFY (CK2.dll 0x24026d18, 0x24027fa3, 0x240280f0).
        destroy.extend(cells.into_iter().filter_map(|cell| {
            match cell {
                Cell::Parameter(Some(id))
                    if self
                        .object(id)
                        .is_ok_and(|parameter| parameter.parameter_owner == Some(owner)) =>
                {
                    Some(id)
                }
                _ => None,
            }
        }));
    }

    pub fn reset_added_table(
        &mut self,
        id: u32,
        parameters: &ParameterGraph,
        destroy_reusable: &mut Vec<u32>,
    ) -> Result<()> {
        let Some(mut table) = self.tables.get(&id).cloned() else {
            return Ok(());
        };
        // CKDataArray::Clear queues owned cells in row order. Load then
        // reads the snapshot's inline parameter chunks in row order
        // (CK2.dll 0x24028013, 0x24029f5c).
        destroy_reusable.extend(table.rows.iter().flatten().filter_map(|cell| {
            let Cell::Parameter(Some(parameter)) = *cell else {
                return None;
            };
            self.object(parameter)
                .ok()
                .filter(|object| object.parameter_owner == Some(id))
                .map(|_| parameter)
        }));
        for cell in table.rows.iter_mut().flatten() {
            if let Cell::Parameter(Some(parameter)) = *cell {
                *cell = self.new_table_parameter(id, parameters.read(parameter)?, parameters)?;
            }
        }
        self.tables.insert(id, table);
        self.save_initial(id, false)
    }

    /// Insert a default row. An omitted index appends the row.
    pub fn insert_table_row(
        &mut self,
        id: u32,
        index: Option<usize>,
        parameters: &ParameterGraph,
    ) -> Result<usize> {
        let table = self
            .tables
            .get(&id)
            .ok_or_else(|| Error("expected an array".into()))?;
        let index = index.unwrap_or(table.rows.len());
        if index > table.rows.len() {
            return Err(Error("array row index is out of range".into()));
        }
        let columns = table
            .columns
            .iter()
            .map(|column| column.kind)
            .collect::<Vec<_>>();
        let defaults = columns
            .iter()
            .map(|kind| match *kind {
                ColumnType::Parameter(guid) => Value::zero(guid).map(Some),
                _ => Ok(None),
            })
            .collect::<Result<Vec<_>>>()?;
        let mut row = Vec::with_capacity(columns.len());
        for (kind, default) in columns.into_iter().zip(defaults) {
            row.push(match kind {
                ColumnType::Integer => Cell::Integer(0),
                ColumnType::Float => Cell::Float(0.0),
                ColumnType::String => Cell::String(Vec::new()),
                ColumnType::Object => Cell::Object(None),
                ColumnType::Parameter(_) => {
                    self.new_table_parameter(id, default.unwrap(), parameters)?
                }
            });
        }
        let table = self.tables.get_mut(&id).unwrap();
        table.rows.insert(index, row);
        table.order = 0;
        Ok(index)
    }

    pub fn new_table_parameter(
        &mut self,
        owner: u32,
        value: Value,
        parameters: &ParameterGraph,
    ) -> Result<Cell> {
        let array = self.object(owner)?;
        let (resource, dynamic) = (array.resource.clone(), array.dynamic);
        // CKDataArray passes the dynamic bit and gives the CKParameterOut
        // an owner (CK2.dll AddRow 0x24027de6, InsertRow 0x24027eb8).
        let id = self.create(3, Vec::new(), &resource, dynamic)?;
        self.object_mut(id)?.parameter_owner = Some(owner);
        parameters.insert(id, value)?;
        Ok(Cell::Parameter(Some(id)))
    }
}

impl Table {
    pub fn sort_rows(
        &mut self,
        column: i32,
        ascending: bool,
        parameters: &ParameterGraph,
    ) -> Result<()> {
        let Some(kind) = usize::try_from(column)
            .ok()
            .and_then(|i| self.columns.get(i))
            .map(|c| c.kind)
        else {
            return Ok(());
        };
        if self.order != 0
            && self.column_index == column as u32
            && self.order == i32::from(ascending)
        {
            return Ok(());
        }
        #[derive(Clone)]
        enum Key {
            Word(i32),
            Float(f32),
            Bytes(Vec<u8>),
            Null,
        }
        let mut keys = Vec::new();
        for i in 0..self.rows.len() {
            let value = self.cell_value(i as i32, column, parameters)?;
            let key = if let Some(value) = value {
                match kind {
                    ColumnType::Integer | ColumnType::Object => Key::Word(value.as_word()? as i32),
                    ColumnType::Float => Key::Float(f32::from_bits(value.as_word()?)),
                    ColumnType::String => Key::Bytes(value.string()?.to_vec()),
                    ColumnType::Parameter(_) => Key::Bytes(match value.stored {
                        StoredValue::Bytes(bytes) => bytes,
                        StoredValue::Object(id) => id.unwrap_or(0).to_le_bytes().to_vec(),
                        _ => return Err(Error("unsupported parameter sort data".into())),
                    }),
                }
            } else {
                Key::Null
            };
            keys.push(key);
        }
        let mut order = (0..self.rows.len()).collect::<Vec<_>>();
        crate::scene::sort_objects(&mut order, |a, b| {
            use std::cmp::Ordering::*;
            let order = match (&keys[*a], &keys[*b]) {
                (Key::Word(a), Key::Word(b)) => a.cmp(b),
                (Key::Float(a), Key::Float(b)) => a.partial_cmp(b).unwrap_or(Equal),
                (Key::Bytes(a), Key::Bytes(b)) => {
                    let n = if matches!(kind, ColumnType::Parameter(_)) {
                        a.len().min(b.len())
                    } else {
                        a.len().max(b.len())
                    };
                    a[..a.len().min(n)].cmp(&b[..b.len().min(n)])
                }
                (Key::Null, Key::Null) => return Equal,
                (Key::Null, _) => return Less,
                (_, Key::Null) => return Greater,
                _ => unreachable!(),
            };
            if ascending { order } else { order.reverse() }
        });
        let mut rows = std::mem::take(&mut self.rows)
            .into_iter()
            .map(Some)
            .collect::<Vec<_>>();
        self.rows = order.into_iter().map(|i| rows[i].take().unwrap()).collect();
        self.order = i32::from(ascending);
        self.column_index = column as u32;
        Ok(())
    }
    pub fn cell_value(
        &self,
        row: i32,
        column: i32,
        parameters: &dyn super::parameters::ParameterReader,
    ) -> Result<Option<Value>> {
        let Some(cell) = usize::try_from(row)
            .ok()
            .and_then(|r| self.rows.get(r))
            .and_then(|r| usize::try_from(column).ok().and_then(|c| r.get(c)))
        else {
            return Ok(None);
        };
        Ok(match cell {
            Cell::Level(field) => Some(field.read(parameters.level())),
            Cell::Integer(v) => Some(Value::integer(*v)),
            Cell::Float(v) => Some(Value::real(FLOAT, *v)),
            Cell::String(v) => Some(Value::text(v)),
            Cell::Object(id) => Some(Value::object(BEOBJECT, *id)),
            Cell::Parameter(id) => id.map(|id| parameters.read(id)).transpose()?,
        })
    }
    /// Set Cell uses CKDataArray's raw DWORD copy for scalar/object columns;
    /// parameter columns copy their values while retaining parameter identity.
    pub fn set_cell(
        &mut self,
        row: i32,
        column: i32,
        value: &Value,
        parameters: &ParameterGraph,
    ) -> Result<bool> {
        let Some(cell) = usize::try_from(row)
            .ok()
            .and_then(|r| self.rows.get_mut(r))
            .and_then(|r| usize::try_from(column).ok().and_then(|c| r.get_mut(c)))
        else {
            return Ok(false);
        };
        match cell {
            Cell::Level(field) => {
                parameters.update_level(|state| field.write(state, value))?;
            }
            Cell::Integer(v) => *v = value.as_word()? as i32,
            Cell::Float(v) => *v = f32::from_bits(value.as_word()?),
            Cell::String(v) => *v = value::convert(value, STRING)?.string()?.to_vec(),
            Cell::Object(v) => {
                let id = value.as_word()?;
                *v = (id != 0).then_some(id)
            }
            Cell::Parameter(Some(id)) => {
                let old = parameters.read(*id)?;
                if let Ok(v) = value::convert(value, old.guid) {
                    parameters.write(*id, v)?;
                }
            }
            Cell::Parameter(None) => (),
        }
        if self.column_index == column as u32 {
            self.order = 0;
        }
        Ok(true)
    }
    pub fn matches(
        &self,
        row: i32,
        column: i32,
        op: i32,
        key: &Value,
        parameters: &ParameterGraph,
    ) -> Result<bool> {
        let Some(value) = self.cell_value(row, column, parameters)? else {
            return Ok(false);
        };
        let Some(column) = usize::try_from(column)
            .ok()
            .and_then(|c| self.columns.get(c))
        else {
            return Ok(false);
        };
        let ordering = match column.kind {
            ColumnType::Integer => value.as_int()?.partial_cmp(&key.as_int()?),
            ColumnType::Float => value.float()?.partial_cmp(&key.float()?),
            ColumnType::String => Some(value.string()?.cmp(key.string()?)),
            ColumnType::Object => Some(value.as_word()?.cmp(&key.as_word()?)),
            ColumnType::Parameter(_) => {
                let bytes = |v: &Value| -> Result<Vec<u8>> {
                    match &v.stored {
                        StoredValue::Bytes(b) => Ok(b.clone()),
                        StoredValue::Object(id) => Ok(id.unwrap_or(0).to_le_bytes().to_vec()),
                        _ => Err(Error("table parameter comparison requires raw data".into())),
                    }
                };
                let a = bytes(&value)?;
                let b = bytes(key)?;
                let n = a.len().min(b.len());
                if n == 0 {
                    return Ok(false);
                };
                Some(a[..n].cmp(&b[..n]))
            }
        };
        use std::cmp::Ordering::*;
        Ok(match op {
            1 => ordering == Some(Equal),
            2 => ordering != Some(Equal),
            3 => ordering == Some(Less),
            4 => matches!(ordering, Some(Less | Equal)),
            5 => ordering == Some(Greater),
            6 => matches!(ordering, Some(Greater | Equal)),
            _ => false,
        })
    }
    pub fn find_row(
        &self,
        column: i32,
        op: i32,
        key: &Value,
        start: i32,
        parameters: &ParameterGraph,
    ) -> Result<Option<usize>> {
        if start < 0 {
            return Ok(None);
        }
        for row in start as usize..self.rows.len() {
            if self.matches(row as i32, column, op, key, parameters)? {
                return Ok(Some(row));
            }
        }
        Ok(None)
    }
}

/// Copy-on-Write map of live `Table`s keyed by object ID.
/// Untouched static tables (localization, key catalog, high scores, reset points)
/// share immutable `Arc<Table>` storage across checkpoints and restores.
#[derive(Debug, Clone, Default)]
pub struct TableMap(std::sync::Arc<std::collections::BTreeMap<u32, std::sync::Arc<Table>>>);

impl TableMap {
    pub fn new() -> Self {
        Self(std::sync::Arc::new(std::collections::BTreeMap::new()))
    }

    pub fn get(&self, id: &u32) -> Option<&Table> {
        self.0.get(id).map(|t| &**t)
    }

    pub fn get_mut(&mut self, id: &u32) -> Option<&mut Table> {
        if !self.0.contains_key(id) {
            return None;
        }
        std::sync::Arc::make_mut(&mut self.0)
            .get_mut(id)
            .map(std::sync::Arc::make_mut)
    }

    pub fn insert(&mut self, id: u32, table: Table) -> Option<Table> {
        std::sync::Arc::make_mut(&mut self.0)
            .insert(id, std::sync::Arc::new(table))
            .map(std::sync::Arc::unwrap_or_clone)
    }

    pub fn remove(&mut self, id: &u32) -> Option<Table> {
        if !self.0.contains_key(id) {
            return None;
        }
        std::sync::Arc::make_mut(&mut self.0)
            .remove(id)
            .map(std::sync::Arc::unwrap_or_clone)
    }

    pub fn contains_key(&self, id: &u32) -> bool {
        self.0.contains_key(id)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn keys(&self) -> impl Iterator<Item = &u32> {
        self.0.keys()
    }

    pub fn values(&self) -> impl Iterator<Item = &Table> {
        self.0.values().map(|t| &**t)
    }

    pub fn values_mut(&mut self) -> impl Iterator<Item = &mut Table> {
        std::sync::Arc::make_mut(&mut self.0)
            .values_mut()
            .map(std::sync::Arc::make_mut)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&u32, &Table)> {
        self.0.iter().map(|(id, t)| (id, &**t))
    }

    pub fn retain(&mut self, mut f: impl FnMut(&u32, &Table) -> bool) {
        if self.0.is_empty() {
            return;
        }
        let remove: Vec<u32> = self
            .0
            .iter()
            .filter_map(|(&id, t)| (!f(&id, t)).then_some(id))
            .collect();
        if !remove.is_empty() {
            let map = std::sync::Arc::make_mut(&mut self.0);
            for id in remove {
                map.remove(&id);
            }
        }
    }

    /// Mutate only tables matching a read-only predicate so untouched static tables stay CoW-shared.
    pub fn mutate_matching(
        &mut self,
        mut predicate: impl FnMut(u32, &Table) -> bool,
        mut mutate: impl FnMut(u32, &mut Table),
    ) {
        let matched: Vec<u32> = self
            .0
            .iter()
            .filter_map(|(&id, table)| predicate(id, table).then_some(id))
            .collect();
        if matched.is_empty() {
            return;
        }
        let map = std::sync::Arc::make_mut(&mut self.0);
        for id in matched {
            if let Some(table) = map.get_mut(&id) {
                mutate(id, std::sync::Arc::make_mut(table));
            }
        }
    }

    /// Replace live tables in place from `source`, skipping untouched `Arc` maps via `Arc::ptr_eq`
    /// and reusing uniquely-owned tables via `Arc::get_mut` to avoid cross-thread refcount bouncing.
    pub fn restore_from(&mut self, source: &Self) {
        if std::sync::Arc::ptr_eq(&self.0, &source.0) {
            return;
        }
        if let Some(dst_map) = std::sync::Arc::get_mut(&mut self.0) {
            dst_map.retain(|k, _| source.0.contains_key(k));
            for (&k, src_arc) in source.0.iter() {
                if let Some(dst_arc) = dst_map.get_mut(&k) {
                    if std::sync::Arc::ptr_eq(dst_arc, src_arc) {
                        continue;
                    }
                    if let Some(dst_table) = std::sync::Arc::get_mut(dst_arc) {
                        dst_table.clone_from(src_arc);
                    } else {
                        *dst_arc = std::sync::Arc::clone(src_arc);
                    }
                } else {
                    dst_map.insert(k, std::sync::Arc::clone(src_arc));
                }
            }
        } else {
            self.0 = std::sync::Arc::clone(&source.0);
        }
    }
}

impl std::ops::Index<&u32> for TableMap {
    type Output = Table;
    fn index(&self, id: &u32) -> &Self::Output {
        &self.0[id]
    }
}
