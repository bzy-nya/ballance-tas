//! Typed parameter channels and object references in a scene.

use std::collections::{BTreeMap, BTreeSet};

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
pub const OBJECT: Guid = [0x30ec20ab, 0x6df6517d];
pub const TEXTURE: Guid = [0x155b2870, 0x183679f8];
pub const ENTITY_3D: Guid = [0x5b8a05d5, 0x31ea28d4];
pub const COMP_OPERATOR: Guid = [0x79b90856, 0x75d070ff];
pub const BINARY_OPERATOR: Guid = [0x2ce46c85, 0x4b791332];
pub const STRING: Guid = [0x6bd010e2, 0x115617ea];
pub const PARAMETER_TYPE: Guid = [0x34517df5, 0x045e4965];
pub const OBJECT_ARRAY: Guid = [0x71df7142, 0xc437133a];
/// Initial member values for a structured scene parameter, in allocation order.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Structure {
    pub guid: Guid,
    pub members: Vec<(Vec<u8>, Value, bool)>,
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
    Curve(super::curve::Curve),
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
    pub fn into_curve(self) -> Result<super::curve::Curve> {
        match self.stored {
            StoredValue::Curve(curve) => Ok(curve),
            _ => invalid("expected a curve parameter"),
        }
    }

    pub(crate) fn references_any(&self, ids: &std::collections::BTreeSet<u32>) -> bool {
        match &self.stored {
            StoredValue::Object(Some(id)) => ids.contains(id),
            StoredValue::Objects(objects) => objects.iter().flatten().any(|id| ids.contains(id)),
            _ => false,
        }
    }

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
    /// Imported opaque values carry their copyability alongside their digest.
    pub fn copyable(&self) -> Result<bool> {
        match &self.stored {
            StoredValue::Deferred => Ok(false),
            StoredValue::Opaque { copyable, .. } => copyable.clone().map_err(Error),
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

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Parameters {
    pub entries: BTreeMap<u32, Parameter>,
}

impl Parameters {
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

fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("invalid parameter: {why}")))
}
