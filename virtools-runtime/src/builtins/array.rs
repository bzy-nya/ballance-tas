//! CKBuildingBlocks array primitives backed by the shared parameter context.
use ballance_runtime::effect::Effect;
use crate::behavior::Dispatch;
use crate::{
    Error, Result,
    assets::{
        parameter::*,
        table::{Cell, Column, ColumnType},
    },
    behavior::{BlockContext, BlockResult},
    host::RuntimeContext,
};
fn target(c: &BlockContext<'_>, r: &RuntimeContext<'_>) -> Result<u32> {
    let id = r
        .target(c)?
        .ok_or_else(|| Error("null array target".into()))?;
    if !r.scene.borrow().tables.contains_key(&id) {
        return Err(Error("array target has no table".into()));
    }
    Ok(id)
}
fn output_cell(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
    id: u32,
    row: i32,
    col: i32,
    slot: usize,
) -> Result<()> {
    let (kind, value) = {
        let scene = r.scene.borrow();
        let t = &scene.tables[&id];
        (
            t.columns[col as usize].kind,
            t.cell_value(row, col, r.parameters)?,
        )
    };
    let Some(value) = value else { return Ok(()) };
    let old = c.output_value(slot)?;
    match kind {
        ColumnType::Integer | ColumnType::Float | ColumnType::String if value.guid != old.guid => {}
        ColumnType::Object => {
            if let Some(class) = crate::value::class_for_type(old.guid) {
                let object = value.object_id()?.filter(|id| {
                    r.scene
                        .borrow()
                        .object(*id)
                        .is_ok_and(|o| crate::value::is_child_class(o.class, class))
                });
                c.set_output(slot, Value::object(old.guid, object))?;
            }
        }
        _ => {
            if let Ok(value) = crate::value::convert(&value, old.guid) {
                c.set_output(slot, value)?;
            }
        }
    }
    Ok(())
}
fn output_row(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
    id: u32,
    row: i32,
    first: usize,
) -> Result<()> {
    let columns = r.scene.borrow().tables[&id].columns.len();
    for col in 0..columns {
        if first + col < c.behavior.output_parameters.len() {
            output_cell(c, r, id, row, col as i32, first + col)?;
        }
    }
    Ok(())
}
fn write_row(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
    id: u32,
    row: usize,
    first: usize,
) -> Result<()> {
    let columns = r.scene.borrow().tables[&id].columns.clone();
    for (col, kind) in columns.iter().enumerate() {
        let Some(value) = c.optional_input_value(first + col)? else {
            continue;
        };
        let matches = match kind.kind {
            ColumnType::Integer => value.guid == INT,
            ColumnType::Float => value.guid == FLOAT,
            ColumnType::String => value.guid == STRING,
            ColumnType::Object => crate::value::class_for_type(value.guid).is_some(),
            ColumnType::Parameter(_) => true,
        };
        if matches {
            r.scene.borrow_mut().tables.get_mut(&id).unwrap().set_cell(
                row as i32,
                col as i32,
                &value,
                r.parameters,
            )?;
        }
    }
    Ok(())
}
fn insert_row(r: &RuntimeContext<'_>, id: u32) -> Result<usize> {
    r.scene.borrow_mut().insert_table_row(id, None, r.parameters)
}

fn destroy_owned_cells(
    scene: &crate::context::SceneContext,
    owner: u32,
    cells: impl IntoIterator<Item = Cell>,
    destroy: &mut Vec<u32>,
) {
    // CKDataArray destroys its own parameters with CK_DESTROY_FREEID |
    // CK_DESTROY_NONOTIFY (CK2.dll 0x24026d18, 0x24027fa3, 0x240280f0).
    destroy.extend(cells.into_iter().filter_map(|cell| match cell {
        Cell::Parameter(Some(id))
            if scene.object(id).is_ok_and(|parameter| parameter.parameter_owner == Some(owner)) =>
        {
            Some(id)
        }
        _ => None,
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserting_a_parameter_row_keeps_the_surrounding_rows() {
        let mut scene = crate::context::SceneContext::default();
        let parameters = crate::parameters::ParameterContext::default();
        let id = scene.create(52, b"Array".to_vec(), "array", false).unwrap();
        let table = scene.tables.get_mut(&id).unwrap();
        table.columns = [
            ("First", ColumnType::Parameter(INT)),
            ("Second", ColumnType::Parameter(BOOL)),
        ].map(|(name, kind)| Column { name: name.as_bytes().to_vec(), kind }).to_vec();
        scene.insert_table_row(id, None, &parameters).unwrap();
        scene.insert_table_row(id, None, &parameters).unwrap();
        let before = scene.tables[&id].rows.clone();

        assert_eq!(scene.insert_table_row(id, Some(1), &parameters).unwrap(), 1);
        let rows = &scene.tables[&id].rows;
        for (after, before) in [(&rows[0], &before[0]), (&rows[2], &before[1])] {
            for (after, before) in after.iter().zip(before) {
                assert!(matches!((after, before), (Cell::Parameter(a), Cell::Parameter(b)) if a == b));
            }
        }
        let [Cell::Parameter(Some(first)), Cell::Parameter(Some(second))] = rows[1].as_slice() else {
            panic!("inserted row did not allocate CKParameterOut objects");
        };
        assert_eq!(scene.object(*first).unwrap().parameter_owner, Some(id));
        assert_eq!(scene.object(*second).unwrap().parameter_owner, Some(id));
        assert_eq!(scene.object(*second).unwrap().ck_id, scene.object(*first).unwrap().ck_id + 1);
        assert_eq!(parameters.read(*first).unwrap().as_int().unwrap(), 0);
        assert!(!parameters.read(*second).unwrap().boolean().unwrap());
    }

    #[test]
    fn removing_an_array_row_only_destroys_its_own_parameters() {
        let scene = crate::session::SharedScene::default();
        let parameters = crate::parameters::ParameterContext::default();
        let runtime = RuntimeContext {
            resource: "script",
            scene: &scene,
            parameters: &parameters,
        };
        let owner = {
            let mut scene = scene.borrow_mut();
            let owner = scene.create(52, b"Array".to_vec(), "array", false).unwrap();
            scene.tables.get_mut(&owner).unwrap().columns.push(Column {
                name: b"Value".to_vec(),
                kind: ColumnType::Parameter(INT),
            });
            owner
        };
        let row = insert_row(&runtime, owner).unwrap();
        let mut scene = scene.borrow_mut();
        let removed = scene.tables.get_mut(&owner).unwrap().rows.remove(row);
        let Cell::Parameter(Some(owned)) = removed[0] else {
            panic!("AddRow did not create a parameter");
        };
        let parameter = scene.object(owned).unwrap();
        assert_eq!(parameter.parameter_owner, Some(owner));
        assert_eq!(parameter.resource, "array");
        assert!(!parameter.dynamic);
        let shared = scene.create(3, vec![], "script", true).unwrap();
        let mut destroy = Vec::new();
        destroy_owned_cells(&scene, owner, removed.into_iter().chain([Cell::Parameter(Some(shared))]), &mut destroy);
        assert_eq!(destroy, vec![owned]);
    }
}

pub(super) fn execute(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
    destroy: &mut Vec<u32>,
) -> Result<Option<BlockResult>> {
    if c.behavior.version != Some(0x10000) {
        return Ok(None);
    }
    let guid = c.behavior.prototype.unwrap();
    if !matches!(
        guid,
        [0x05cb7802, 0x04a64a58]
            | [0x3f377888, 0x128a7767]
            | [0x1fa57136, 0x14310857]
            | [0x0f8334ea, 0x279a40cd]
            | [0x57865622, 0x662d2fee]
            | [0x534377de, 0x75fd478a]
            | [0x07253edb, 0x4d1237ed]
            | [0x33b99f51, 0x07d95c45]
            | [0x30ed1c6d, 0x4a3b7067]
            | [0x33b77f41, 0x07b95c45]
            | [0x62e87901, 0x2df007dd]
            | [0x1c7e5dc6, 0x3f6423c2]
            | [0x49064205, 0x10e72f7a]
            | [0x198f0af9, 0x0268249f]
            | [0x35c9352f, 0x7b1a193b]
            | [0x4e6c6da8, 0x636904fc]
            | [0x46f71e13, 0x13d26f61]
            | [0x6bec4be6, 0x12d64c7c]
            | [0x78863443, 0x45af59b6]
            | [0x6f623e68, 0x62bb5a98]
    ) {
        return Ok(None);
    }
    let id = target(c, r)?;
    let mut out = 0;
    match c.dispatch() {
        Dispatch::Native(Effect::SortRows)
        | Dispatch::Legacy([0x6f623e68, 0x62bb5a98], 0x10000) => {
            let column = c.input_value(0)?.as_int()?;
            let ascending = c
                .optional_input_value(1)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true);
            r.scene
                .borrow_mut()
                .tables
                .get_mut(&id)
                .unwrap()
                .sort_rows(column, ascending, r.parameters)?;
        }
        Dispatch::Native(Effect::InsertColumn)
        | Dispatch::Legacy([0x05cb7802, 0x04a64a58], 0x10000) => {
            let at = c.input_value(0)?.as_int()?;
            let name = c.input_value(1)?.string()?.to_vec();
            let kind = match c.input_value(2)?.as_int()? {
                1 => ColumnType::Integer,
                2 => ColumnType::Float,
                3 => ColumnType::String,
                4 => ColumnType::Object,
                5 => {
                    let id = *c
                        .behavior
                        .input_parameters
                        .get(3)
                        .ok_or_else(|| Error("parameter column has no type input".into()))?;
                    let Parameter::Input { mut guid, .. } = c.parameters.definition(id)? else {
                        return Err(Error("column type channel is not an input".into()));
                    };
                    if guid == PARAMETER_TYPE {
                        let StoredValue::Type(ty) = c.input_value(3)?.stored else {
                            return Err(Error("invalid parameter column type".into()));
                        };
                        guid = ty;
                    }
                    ColumnType::Parameter(guid)
                }
                _ => return Err(Error("invalid array column kind".into())),
            };
            let (columns, rows) = {
                let scene = r.scene.borrow();
                let t = &scene.tables[&id];
                (t.columns.len(), t.rows.len())
            };
            if at == -1 || at >= 0 && (at as usize) < columns {
                let at = if at == -1 { columns } else { at as usize };
                let mut cells = Vec::new();
                for _ in 0..rows {
                    cells.push(match kind {
                        ColumnType::Integer => Cell::Integer(0),
                        ColumnType::Float => Cell::Float(0.0),
                        ColumnType::String => Cell::String(vec![]),
                        ColumnType::Object => Cell::Object(None),
                        ColumnType::Parameter(ty) => r.scene.borrow_mut().new_table_parameter(
                            id, Value::zero(ty)?, r.parameters,
                        )?,
                    });
                }
                let mut scene = r.scene.borrow_mut();
                let t = scene.tables.get_mut(&id).unwrap();
                t.columns.insert(at, Column { name, kind });
                for (row, cell) in t.rows.iter_mut().zip(cells) {
                    row.insert(at, cell);
                }
            }
        }
        Dispatch::Native(Effect::RemoveColumn)
        | Dispatch::Legacy([0x3f377888, 0x128a7767], 0x10000) => {
            let col = c.input_value(0)?.as_int()?;
            let mut scene = r.scene.borrow_mut();
            let t = scene.tables.get_mut(&id).unwrap();
            if col >= 0 && (col as usize) < t.columns.len() {
                if t.order != 0 {
                    if t.column_index == col as u32 {
                        t.order = 0;
                    } else if t.column_index > col as u32 {
                        t.column_index -= 1;
                    }
                }
                if t.key_column > col {
                    t.key_column -= 1;
                }
                t.columns.remove(col as usize);
                let removed = t.rows.iter_mut().map(|row| row.remove(col as usize)).collect::<Vec<_>>();
                destroy_owned_cells(&scene, id, removed, destroy);
            }
        }
        Dispatch::Native(Effect::RemoveKeyRow | Effect::RemoveRow)
        | Dispatch::Legacy([0x1fa57136, 0x14310857] | [0x0f8334ea, 0x279a40cd], 0x10000) => {
            let row = if guid[0] == 0x1fa57136 {
                Some(c.input_value(0)?.as_int()?)
            } else {
                let key = r.scene.borrow().tables[&id].key_column;
                if key < 0 {
                    return Err(Error("Remove Row requires a key column".into()));
                }
                r.scene.borrow().tables[&id]
                    .find_row(key, 1, &c.input_value(0)?, 0, r.parameters)?
                    .map(|i| i as i32)
            };
            let mut scene = r.scene.borrow_mut();
            let t = scene.tables.get_mut(&id).unwrap();
            if let Some(row) = row.filter(|&row| row >= 0 && (row as usize) < t.rows.len()) {
                let removed = t.rows.remove(row as usize);
                destroy_owned_cells(&scene, id, removed, destroy);
            } else {
                out = 1;
            }
        }
        Dispatch::Native(Effect::ChangeValueIf | Effect::RemoveRowIf | Effect::ValueCount)
        | Dispatch::Legacy(
            [0x57865622, 0x662d2fee] | [0x534377de, 0x75fd478a] | [0x07253edb, 0x4d1237ed],
            0x10000,
        ) => {
            let column = c.input_value(0)?.as_int()?;
            let op = c.input_value(1)?.as_int()?;
            let key = c.input_value(2)?;
            let replacement = if guid[0] == 0x07253edb {
                c.optional_input_value(3)?
            } else {
                None
            };
            let mut scene = r.scene.borrow_mut();
            let t = scene.tables.get_mut(&id).unwrap();
            let mut count = 0;
            let mut row = 0;
            let mut removed = Vec::new();
            while row < t.rows.len() {
                if t.matches(row as i32, column, op, &key, r.parameters)? {
                    count += 1;
                    if guid[0] == 0x57865622 {
                        removed.extend(t.rows.remove(row));
                        continue;
                    }
                    if let Some(value) = &replacement {
                        t.set_cell(row as i32, column, value, r.parameters)?;
                    }
                }
                row += 1;
            }
            destroy_owned_cells(&scene, id, removed, destroy);
            c.set_output(0, Value::integer(count))?;
            if guid[0] != 0x534377de && count == 0 {
                out = 1;
            }
        }
        Dispatch::Native(Effect::GetCell) | Dispatch::Legacy([0x33b99f51, 0x07d95c45], 0x10000) => {
            let row = c.input_value(0)?.as_int()?;
            let col = c.input_value(1)?.as_int()?;
            let found = {
                let scene = r.scene.borrow();
                row >= 0
                    && col >= 0
                    && scene.tables[&id]
                        .rows
                        .get(row as usize)
                        .is_some_and(|v| v.get(col as usize).is_some())
            };
            if found {
                output_cell(c, r, id, row, col, 0)?;
            } else {
                out = 1;
            }
        }
        Dispatch::Native(Effect::SetCell) | Dispatch::Legacy([0x30ed1c6d, 0x4a3b7067], 0x10000) => {
            let row = c.input_value(0)?.as_int()?;
            let col = c.input_value(1)?.as_int()?;
            let value = c.optional_input_value(2)?;
            out = usize::from(if let Some(value) = value {
                !r.scene.borrow_mut().tables.get_mut(&id).unwrap().set_cell(
                    row,
                    col,
                    &value,
                    r.parameters,
                )?
            } else {
                true
            });
        }
        Dispatch::Native(Effect::GetRow) | Dispatch::Legacy([0x33b77f41, 0x07b95c45], 0x10000) => {
            let row = c.input_value(0)?.as_int()?;
            if row >= 0 && (row as usize) < r.scene.borrow().tables[&id].rows.len() {
                output_row(c, r, id, row, 0)?;
            } else {
                out = 1;
            }
        }
        Dispatch::Native(Effect::ClearArray)
        | Dispatch::Legacy([0x35c9352f, 0x7b1a193b], 0x10000) => {
            let mut scene = r.scene.borrow_mut();
            let t = scene.tables.get_mut(&id).unwrap();
            let removed = std::mem::take(&mut t.rows);
            t.order = 0;
            destroy_owned_cells(&scene, id, removed.into_iter().flatten(), destroy);
        }
        Dispatch::Native(Effect::AddRow | Effect::SetRow)
        | Dispatch::Legacy([0x1c7e5dc6, 0x3f6423c2] | [0x62e87901, 0x2df007dd], 0x10000) => {
            let add = guid[0] == 0x1c7e5dc6;
            let first = usize::from(!add);
            let row = if add { -1 } else { c.input_value(0)?.as_int()? };
            let unique = c.local_value(0)?.boolean()?;
            let key = r.scene.borrow().tables[&id].key_column;
            let mut duplicate = false;
            if unique && key >= 0 {
                let value = c.input_value(first + key as usize)?;
                duplicate = r.scene.borrow().tables[&id]
                    .find_row(key, 1, &value, 0, r.parameters)?
                    .is_some_and(|i| i as i32 != row);
            }
            if duplicate {
                out = 1;
            } else if add {
                let row = insert_row(r, id)?;
                write_row(c, r, id, row, 0)?;
            } else if row >= 0 && (row as usize) < r.scene.borrow().tables[&id].rows.len() {
                write_row(c, r, id, row as usize, 1)?;
            }
        }
        Dispatch::Native(Effect::GetKeyRow)
        | Dispatch::Legacy([0x49064205, 0x10e72f7a], 0x10000) => {
            let col = r.scene.borrow().tables[&id].key_column;
            if col < 0 {
                return Err(Error("Get Key Row requires a key column".into()));
            }
            let key = c.input_value(0)?;
            let row = r.scene.borrow().tables[&id].find_row(col, 1, &key, 0, r.parameters)?;
            if let Some(row) = row {
                output_row(c, r, id, row as i32, 0)?;
            } else {
                out = 1;
            }
        }
        Dispatch::Native(Effect::TestCell)
        | Dispatch::Legacy([0x4e6c6da8, 0x636904fc], 0x10000) => {
            let row = c.input_value(0)?.as_int()?;
            let col = c.input_value(1)?.as_int()?;
            let op = c.input_value(2)?.as_int()?;
            let value = c.input_value(3)?;
            out = usize::from(!r.scene.borrow().tables[&id].matches(
                row,
                col,
                op,
                &value,
                r.parameters,
            )?);
        }
        Dispatch::Native(Effect::RowSearch)
        | Dispatch::Legacy([0x78863443, 0x45af59b6], 0x10000) => {
            let col = c.input_value(0)?.as_int()?;
            let start = c.input_value(1)?.as_int()?;
            let op = c.input_value(2)?.as_int()?;
            let value = c.input_value(3)?;
            let row =
                r.scene.borrow().tables[&id].find_row(col, op, &value, start, r.parameters)?;
            if let Some(row) = row {
                c.set_output(0, Value::integer(row as i32))?;
            } else {
                out = 1;
            }
        }
        Dispatch::Native(Effect::Iterator)
        | Dispatch::Legacy([0x198f0af9, 0x0268249f], 0x10000) => {
            let start = c.input_value(0)?.as_int()?;
            let count = r.scene.borrow().tables[&id].rows.len() as i32;
            if start >= count {
                c.activate_output(0)?;
                return Ok(Some(BlockResult::Done));
            }
            let mut end = c.input_value(1)?.as_int()?;
            if end == -1 {
                end = count - 1;
            }
            let backwards = c.input_value(2)?.boolean()?;
            let first = c.input_active(0)?;
            let mut row = if first {
                if backwards { end } else { start }
            } else {
                c.output_value(0)?
                    .as_int()?
                    .wrapping_add(if backwards { -1 } else { 1 })
            };
            c.consume_input(usize::from(!first))?;
            if !first {
                if row <= -1 {
                    row = count - 1;
                } else if row >= count {
                    row = 0;
                }
            }
            c.set_output(0, Value::integer(row))?;
            let stop = if backwards {
                if start - 1 == -1 {
                    count - 1
                } else {
                    start - 1
                }
            } else if end + 1 >= count {
                0
            } else {
                end + 1
            };
            if (!first || count == 0) && row == stop {
                out = 0;
            } else {
                output_row(c, r, id, row, 1)?;
                out = 1;
            }
        }
        Dispatch::Native(Effect::IteratorIf)
        | Dispatch::Legacy([0x6bec4be6, 0x12d64c7c], 0x10000) => {
            let first = c.input_active(0)?;
            let start = if first {
                0
            } else {
                c.output_value(0)?.as_int()?.wrapping_add(1)
            };
            c.consume_input(usize::from(!first))?;
            let col = c.input_value(0)?.as_int()?;
            let op = c.input_value(1)?.as_int()?;
            let value = c.input_value(2)?;
            let row =
                r.scene.borrow().tables[&id].find_row(col, op, &value, start, r.parameters)?;
            if let Some(row) = row {
                output_row(c, r, id, row as i32, 1)?;
                c.set_output(0, Value::integer(row as i32))?;
                out = 1;
            }
        }
        Dispatch::Native(Effect::GetHighest)
        | Dispatch::Legacy([0x46f71e13, 0x13d26f61], 0x10000) => {
            let col = c.input_value(0)?.as_int()?;
            let mut best = None;
            let count = r.scene.borrow().tables[&id].rows.len();
            for i in 0..count {
                let value = r.scene.borrow().tables[&id].cell_value(i as i32, col, r.parameters)?;
                if let Some(value) = value
                    && (best.is_none()
                        || r.scene.borrow().tables[&id].matches(
                            best.unwrap(),
                            col,
                            3,
                            &value,
                            r.parameters,
                        )?)
                {
                    best = Some(i as i32);
                }
            }
            c.set_output(0, Value::integer(best.unwrap_or(-1)))?;
            if let Some(row) = best {
                output_row(c, r, id, row, 1)?;
            } else {
                out = 1;
            }
        }
        _ => unreachable!(),
    }
    c.consume_input(0)?;
    c.activate_output(out)?;
    Ok(Some(BlockResult::Done))
}
