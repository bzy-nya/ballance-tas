//! Live CKDataArray cell operations, including parameter-valued cells.
use crate::{
    Error, Result,
    assets::{
        parameter::*,
        table::{Cell, ColumnType, Table},
    },
    context::SceneContext,
    parameters::ParameterContext,
    value,
};
const BEOBJECT: Guid = [0x30ec20ab, 0x6df6517d];

impl SceneContext {
    pub(crate) fn reset_added_table(
        &mut self,
        id: u32,
        parameters: &ParameterContext,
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
            self.object(parameter).ok()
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
        parameters: &ParameterContext,
    ) -> Result<usize> {
        let table = self.tables.get(&id).ok_or_else(|| Error("expected an array".into()))?;
        let index = index.unwrap_or(table.rows.len());
        if index > table.rows.len() {
            return Err(Error("array row index is out of range".into()));
        }
        let columns = table.columns.iter().map(|column| column.kind).collect::<Vec<_>>();
        let defaults = columns.iter().map(|kind| match *kind {
            ColumnType::Parameter(guid) => Value::zero(guid).map(Some),
            _ => Ok(None),
        }).collect::<Result<Vec<_>>>()?;
        let mut row = Vec::with_capacity(columns.len());
        for (kind, default) in columns.into_iter().zip(defaults) {
            row.push(match kind {
                ColumnType::Integer => Cell::Integer(0),
                ColumnType::Float => Cell::Float(0.0),
                ColumnType::String => Cell::String(Vec::new()),
                ColumnType::Object => Cell::Object(None),
                ColumnType::Parameter(_) => self.new_table_parameter(id, default.unwrap(), parameters)?,
            });
        }
        let table = self.tables.get_mut(&id).unwrap();
        table.rows.insert(index, row);
        table.order = 0;
        Ok(index)
    }

    pub(crate) fn new_table_parameter(
        &mut self, owner: u32, value: Value, parameters: &ParameterContext,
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
        parameters: &ParameterContext,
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
        crate::behavior::sort_objects(&mut order, |a, b| {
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
        parameters: &ParameterContext,
    ) -> Result<Option<Value>> {
        let Some(cell) = usize::try_from(row)
            .ok()
            .and_then(|r| self.rows.get(r))
            .and_then(|r| usize::try_from(column).ok().and_then(|c| r.get(c)))
        else {
            return Ok(None);
        };
        Ok(match cell {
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
        parameters: &ParameterContext,
    ) -> Result<bool> {
        let Some(cell) = usize::try_from(row)
            .ok()
            .and_then(|r| self.rows.get_mut(r))
            .and_then(|r| usize::try_from(column).ok().and_then(|c| r.get_mut(c)))
        else {
            return Ok(false);
        };
        match cell {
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
        parameters: &ParameterContext,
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
        parameters: &ParameterContext,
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
