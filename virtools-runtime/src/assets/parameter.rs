//! Saved parameter channels. File-local references and raw type GUIDs are
//! retained; a four-byte value is never guessed to be a float or an integer.
//! CKParameter / CKParameterIn / CKParameterOut serialization defines layout.

use std::collections::{BTreeMap, BTreeSet};

use super::geometry::reference;
use super::nmo::{Cursor, Document, Object};
use crate::{Error, Result};

pub type Guid = [u32; 2];
pub const BOOL: Guid = [0x1ad52a8e, 0x5e741920];
pub const FLOAT: Guid = [0x47884c3f, 0x432c2c20];
pub const INT: Guid = [0x5a5716fd, 0x44e276d7];
pub const VECTOR: Guid = [0x48824eae, 0x2fe47960];
pub const EULER: Guid = [0x13b01b3c, 0x1942583e];
pub const BOX: Guid = [0x668649c8, 0x283e2ee1];
pub const TIME: Guid = [0x54b4422b, 0x730f0f4f];
pub const ANGLE: Guid = [0x11262cf5, 0x30b0233a];
pub const PERCENTAGE: Guid = [0xf3c84b4e, 0x0ffacc34];
pub const MATRIX: Guid = [0x643f046e, 0x65211b71];
pub const VECTOR2: Guid = [0x4efcb34a, 0x6079e42f];
pub const COLOR: Guid = [0x57d42fee, 0x7cbb3b91];
pub const RECT: Guid = [0x7ab20d20, 0x693044a9];
pub const QUATERNION: Guid = [0x06c439ee, 0x45b50fc2];
pub const ENTITY_3D: Guid = [0x5b8a05d5, 0x31ea28d4];
pub const COMP_OPERATOR: Guid = [0x79b90856, 0x75d070ff];
pub const BINARY_OPERATOR: Guid = [0x2ce46c85, 0x4b791332];
pub const STRING: Guid = [0x6bd010e2, 0x115617ea];
pub const PARAMETER_TYPE: Guid = [0x34517df5, 0x045e4965];
pub const OBJECT_ARRAY: Guid = [0x71df7142, 0xc437133a];
pub(crate) const TEXGEN: Guid = [0x7dbc28f5, 0x3f161e80];
pub(crate) const TEXGEN_REFERENTIAL: Guid = [0x724b7421, 0x07213add];

const FLOOR: Guid = [0x7b447672, 0x5798572a];
const FLOOR_GEOMETRY: Guid = [0x7c1930a1, 0x42361a45];

pub(crate) struct Structure {
    pub guid: Guid,
    pub members: Vec<(&'static [u8], Value, bool)>,
}

impl Structure {
    pub fn decode(object: &Object) -> Result<Option<Self>> {
        if !matches!(object.class_id, 3 | 45 | 46) {
            return Ok(None);
        }
        let Some(chunk) = &object.chunk else {
            return Ok(None);
        };
        let Some(data) = chunk.section(0x40)? else {
            return Ok(None);
        };
        let mut c = Cursor::new(data);
        if data.len() < 8 {
            return Ok(None);
        }
        let guid = [c.word()?, c.word()?];
        let schema: &[(&[u8], Guid)] = match guid {
            TEXGEN_REFERENTIAL => &[(b"TexGen", TEXGEN), (b"Referential", ENTITY_3D)],
            // FloorManager::OnCKInit registers these members in this
            // order in Collisions.dll (0x25316e90–0x25316efa).
            FLOOR => &[
                (b"Floor Geometry", FLOOR_GEOMETRY),
                (b"Moving Floor", BOOL),
                (b"Floor Type", INT),
                (b"Use Hierarchy?", BOOL),
                (b"First Contact?", BOOL),
            ],
            _ => return Ok(None),
        };
        let mut result = Self {
            guid,
            members: schema
                .iter()
                .map(|&(name, kind)| {
                    let value = if kind == ENTITY_3D {
                        Value::object(kind, None)
                    } else {
                        Value::word(kind, 0)
                    };
                    (name, value, false)
                })
                .collect(),
        };
        if c.word()? != 0 {
            return Ok(Some(result));
        }
        // CKStructSaver loads into the member objects created by the type
        // callback (CK2.dll 0x24032d29–0x24032d7b).
        let Some(outer) = super::lifecycle::embedded(&mut c)? else {
            return Ok(Some(result));
        };
        let Some(data) = outer.chunk.section(0x12348765)? else {
            return Ok(Some(result));
        };
        let mut c = Cursor::new(data);
        if c.word()? as usize != result.members.len() {
            return Ok(Some(result));
        }
        for (_, value, file_relative) in &mut result.members {
            let Some(member) = super::lifecycle::embedded(&mut c)? else {
                continue;
            };
            let Some(data) = member.chunk.section(0x40)? else {
                continue;
            };
            let mut member_value = Cursor::new(data);
            let guid = [member_value.word()?, member_value.word()?];
            if guid != value.guid {
                return invalid("unexpected structure member type");
            }
            match (guid, member_value.word()?) {
                (ENTITY_3D, 2) => {
                    let id = member_value.word()?;
                    // Both embedded headers must inherit the file. A
                    // standalone child's null object ID is zero.
                    *file_relative = outer.file_relative && member.file_relative;
                    let reference = if *file_relative {
                        reference(id)
                    } else {
                        (id != 0).then_some(id)
                    };
                    *value = Value::object(guid, reference);
                }
                (guid, 1) if guid != ENTITY_3D => {
                    let bytes = member_value.buffer()?;
                    let word = u32::from_le_bytes(
                        bytes
                            .as_slice()
                            .try_into()
                            .map_err(|_| Error("invalid structure member size".into()))?,
                    );
                    *value = Value::word(guid, word);
                }
                _ => (),
            }
        }
        Ok(Some(result))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum StoredValue {
    Bytes(Vec<u8>),
    Object(Option<u32>),
    Objects(Vec<Option<u32>>),
    Manager {
        guid: Guid,
        index: i32,
    },
    Type(Guid),
    /// An operation's output has no saved value; it must be evaluated.
    Deferred,
    /// Type-specific serialization. It is retained, not silently executed.
    Custom(Vec<u8>),
    Curve(Vec<[u32; 10]>),
    LoadPolicy(super::lifecycle::Dependencies),
    Opaque {
        sha256: [u8; 32],
        copyable: std::result::Result<bool, String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Value {
    pub guid: Guid,
    pub stored: StoredValue,
}

impl Value {
    pub(crate) fn clear_deleted_objects(&mut self, ids: &std::collections::BTreeSet<u32>) {
        let clear = |id: &mut Option<u32>| {
            if id.is_some_and(|id| ids.contains(&id)) {
                *id = None;
            }
        };
        match &mut self.stored {
            StoredValue::Object(id) => clear(id),
            StoredValue::Objects(objects) => objects.iter_mut().for_each(clear),
            _ => (),
        }
    }
    /// Opaque serialized values can be copied by value when every embedded
    /// chunk is free of object and manager references. Referenced custom types
    /// still need their own remapping implementation.
    pub fn copyable(&self) -> Result<bool> {
        fn chunk(c: &super::nmo::StateChunk, depth: usize) -> Result<bool> {
            if depth > 64 {
                return invalid("custom parameter nesting exceeds limit");
            }
            if !c.object_id_locations.is_empty() || !c.manager_locations.is_empty() {
                return Ok(false);
            }
            for &offset in &c.subchunk_locations {
                let offset = (offset as usize)
                    .checked_mul(4)
                    .ok_or_else(|| Error("custom subchunk offset overflow".into()))?;
                let bytes = c
                    .data
                    .get(offset..)
                    .ok_or_else(|| Error("custom subchunk outside data".into()))?;
                if let Some(saved) = super::lifecycle::embedded(&mut Cursor::new(bytes))?
                    && !chunk(&saved.chunk, depth + 1)?
                {
                    return Ok(false);
                }
            }
            Ok(true)
        }
        match &self.stored {
            StoredValue::Deferred => Ok(false),
            StoredValue::Opaque { copyable, .. } => copyable.clone().map_err(Error),
            StoredValue::Custom(bytes) => {
                let mut c = Cursor::new(bytes);
                let saved = super::lifecycle::embedded(&mut c)?;
                c.finish()?;
                saved.map_or(Ok(true), |s| chunk(&s.chunk, 0))
            }
            _ => Ok(true),
        }
    }

    pub fn vector(&self) -> Result<[f32; 3]> {
        if self.guid != VECTOR {
            return invalid("expected a vector type GUID");
        }
        let StoredValue::Bytes(bytes) = &self.stored else {
            return invalid("vector has no stored byte value");
        };
        if bytes.len() != 12 {
            return invalid("invalid vector parameter size");
        }
        let value = std::array::from_fn(|axis| {
            f32::from_le_bytes(bytes[axis * 4..axis * 4 + 4].try_into().unwrap())
        });
        if value.iter().any(|v| !v.is_finite()) {
            return invalid("non-finite vector parameter");
        }
        Ok(value)
    }

    pub fn entity(&self) -> Result<Option<u32>> {
        if self.guid != ENTITY_3D {
            return invalid("expected a 3D entity type GUID");
        }
        let StoredValue::Object(entity) = self.stored else {
            return invalid("entity has no object reference");
        };
        Ok(entity)
    }

    pub fn float(&self) -> Result<f32> {
        if self.guid != FLOAT {
            return invalid("expected a float type GUID");
        }
        let StoredValue::Bytes(bytes) = &self.stored else {
            return invalid("float has no stored byte value");
        };
        let bytes: [u8; 4] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| Error("invalid float parameter size".into()))?;
        let value = f32::from_le_bytes(bytes);
        if !value.is_finite() {
            return invalid("non-finite float parameter");
        }
        Ok(value)
    }

    pub fn boolean(&self) -> Result<bool> {
        if self.guid != BOOL {
            return invalid("expected a boolean type GUID");
        }
        let StoredValue::Bytes(bytes) = &self.stored else {
            return invalid("boolean has no stored byte value");
        };
        let bytes: [u8; 4] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| Error("invalid boolean parameter size".into()))?;
        Ok(u32::from_le_bytes(bytes) != 0)
    }

    pub fn string(&self) -> Result<&[u8]> {
        if self.guid != STRING {
            return invalid("expected a string type GUID");
        }
        let StoredValue::Bytes(bytes) = &self.stored else {
            return invalid("string has no stored byte value");
        };
        if bytes.is_empty() {
            return Ok(bytes);
        }
        bytes
            .iter()
            .position(|&b| b == 0)
            .map(|end| &bytes[..end])
            .ok_or_else(|| Error("string parameter without terminator".into()))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Parameter {
    /// Type and value are bound by CKParameterLocal::SetAsMyselfParameter
    /// after its runtime owner is known; they are absent from the file.
    Owner,
    Input {
        guid: Guid,
        source: Option<u32>,
        shared: bool,
        disabled: bool,
    },
    Data {
        value: Value,
        destinations: Vec<u32>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Parameters {
    pub entries: BTreeMap<u32, Parameter>,
}

impl Parameters {
    pub fn decode(document: &Document) -> Result<Self> {
        let mut entries = BTreeMap::new();
        for (index, object) in document.objects.iter().enumerate() {
            if [2, 3, 45].contains(&object.class_id) {
                entries.insert(index as u32, decode(object)?);
            }
        }
        let result = Self { entries };
        for (&index, parameter) in &result.entries {
            match parameter {
                Parameter::Input {
                    source: Some(source),
                    shared,
                    ..
                } => {
                    let valid = if *shared {
                        matches!(result.entries.get(source), Some(Parameter::Input { .. }))
                    } else {
                        matches!(
                            result.entries.get(source),
                            Some(Parameter::Data { .. } | Parameter::Owner)
                        )
                    };
                    if !valid {
                        return invalid(&format!("input {index} has invalid source {source}"));
                    }
                }
                Parameter::Data {
                    value,
                    destinations,
                } => {
                    if let StoredValue::Object(Some(object)) = value.stored
                        && object as usize >= document.objects.len()
                    {
                        return invalid("object reference outside the file");
                    }
                    for destination in destinations {
                        if !matches!(
                            result.entries.get(destination),
                            Some(Parameter::Data { .. })
                        ) {
                            return invalid("output destination is not a data parameter");
                        }
                    }
                }
                _ => (),
            }
        }
        Ok(result)
    }

    /// Resolve source channels with explicit cycle/unbound checks. This does
    /// not evaluate parameter operations or supply invented default values.
    pub fn value(&self, index: u32) -> Result<&Value> {
        let mut visited = BTreeSet::new();
        let mut index = index;
        loop {
            if !visited.insert(index) {
                return invalid("cyclic input parameter sources");
            }
            match self.entries.get(&index) {
                Some(Parameter::Input {
                    source: Some(source),
                    ..
                }) => index = *source,
                Some(Parameter::Data { value, .. }) => return Ok(value),
                Some(Parameter::Input { source: None, .. }) => {
                    return invalid("unbound input parameter");
                }
                Some(Parameter::Owner) => {
                    return invalid("owner parameter requires runtime owner binding");
                }
                None => return invalid("parameter reference outside the table"),
            }
        }
    }
}

fn decode(object: &Object) -> Result<Parameter> {
    let chunk = object
        .chunk
        .as_ref()
        .ok_or_else(|| Error("missing parameter state chunk".into()))?;
    if chunk.data_version < 5 {
        return invalid("parameter data before v5 is unsupported");
    }
    if object.class_id == 45 && chunk.section(0x200)?.is_some() {
        return Ok(Parameter::Owner);
    }
    if object.class_id == 2 {
        let shared = chunk.section(0x800)?;
        let direct = chunk.section(0x1000)?;
        if shared.is_some() && direct.is_some() {
            return invalid("input has both shared and direct source sections");
        }
        let mut cursor = Cursor::new(
            shared
                .or(direct)
                .ok_or_else(|| Error("unsupported input parameter layout".into()))?,
        );
        let guid = [cursor.word()?, cursor.word()?];
        let source = reference(cursor.word()?);
        cursor.finish()?;
        return Ok(Parameter::Input {
            guid,
            source,
            shared: shared.is_some(),
            disabled: chunk.section(0x2000)?.is_some(),
        });
    }
    let data = chunk
        .section(0x40)?
        .ok_or_else(|| Error("missing parameter value section".into()))?;
    let mut cursor = Cursor::new(data);
    let guid = [cursor.word()?, cursor.word()?];
    let mode = cursor.word()?;
    let stored = match mode {
        0 if guid == OBJECT_ARRAY => {
            let state = super::lifecycle::embedded(&mut cursor)?
                .ok_or_else(|| Error("null object-array serialization".into()))?;
            let data = state
                .chunk
                .section(0x50)?
                .ok_or_else(|| Error("object array has no saved entries".into()))?;
            let mut c = Cursor::new(data);
            let objects = c.list(true)?.into_iter().map(reference).collect();
            c.finish()?;
            StoredValue::Objects(objects)
        }
        0 => StoredValue::Custom(cursor.take(data.len() - 12)?.to_vec()),
        1 if guid == PARAMETER_TYPE => StoredValue::Type([cursor.word()?, cursor.word()?]),
        1 => StoredValue::Bytes(cursor.buffer()?),
        2 => StoredValue::Object(reference(cursor.word()?)),
        3 => StoredValue::Deferred,
        first => StoredValue::Manager {
            guid: [first, cursor.word()?],
            index: cursor.word()? as i32,
        },
    };
    cursor.finish()?;
    let destinations = if let Some(data) = chunk.section(0x20)? {
        let mut cursor = Cursor::new(data);
        let items = cursor.list(true)?;
        cursor.finish()?;
        items
    } else {
        Vec::new()
    };
    Ok(Parameter::Data {
        value: Value { guid, stored },
        destinations,
    })
}

fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("invalid NMO parameter: {why}")))
}

#[cfg(test)]
mod copy_tests {
    use super::*;
    fn state(data: Vec<u32>, objects: &[u32], chunks: &[u32], managers: &[u32]) -> Vec<u32> {
        let mut words = vec![
            (7 + data.len() + objects.len() + chunks.len() + managers.len()) as u32,
            0,
            7,
            data.len() as u32,
            0,
            objects.len() as u32,
            chunks.len() as u32,
            managers.len() as u32,
        ];
        words.extend(data);
        words.extend(objects);
        words.extend(chunks);
        words.extend(managers);
        words
    }
    #[test]
    fn opaque_copy_checks_references_inside_nested_chunks() {
        for (objects, managers, expected) in [
            (&[][..], &[][..], true),
            (&[2][..], &[][..], false),
            (&[][..], &[2][..], false),
        ] {
            let mut data = vec![0x12348765, 0, 1];
            data.extend(state(vec![0x40, 0, 0], objects, &[], managers));
            let words = state(data, &[], &[3], &[]);
            let value = Value {
                guid: [0x123, 0x456],
                stored: StoredValue::Custom(words.into_iter().flat_map(u32::to_le_bytes).collect()),
            };
            assert_eq!(value.copyable().unwrap(), expected);
        }
        assert!(
            !Value {
                guid: INT,
                stored: StoredValue::Deferred
            }
            .copyable()
            .unwrap()
        );
        assert!(
            Value {
                guid: INT,
                stored: StoredValue::Custom(vec![1])
            }
            .copyable()
            .is_err()
        );
    }
}
