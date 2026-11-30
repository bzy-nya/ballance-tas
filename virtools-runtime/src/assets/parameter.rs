use super::{
    geometry::reference,
    nmo::{Cursor, Document, Object},
};
use crate::{Error, Result};
pub use ballance_host::assets::parameter::*;
use std::collections::BTreeMap;
pub fn decode(document: &Document) -> Result<Parameters> {
    let mut entries = BTreeMap::new();
    for (index, object) in document.objects.iter().enumerate() {
        if [2, 3, 45].contains(&object.class_id) {
            entries.insert(index as u32, read_parameter(object)?);
        }
    }
    let result = Parameters { entries };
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
fn read_parameter(object: &Object) -> Result<Parameter> {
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
        0 => custom_value(cursor.take(data.len() - 12)?),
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
                stored: custom_value(
                    &words
                        .into_iter()
                        .flat_map(u32::to_le_bytes)
                        .collect::<Vec<_>>(),
                ),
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
                stored: custom_value(&[1])
            }
            .copyable()
            .is_err()
        );
    }
}

const TEXGEN: Guid = [0x7dbc28f5, 0x3f161e80];
const TEXGEN_REFERENTIAL: Guid = [0x724b7421, 0x07213add];

const FLOOR: Guid = [0x7b447672, 0x5798572a];
const FLOOR_GEOMETRY: Guid = [0x7c1930a1, 0x42361a45];

pub(super) fn structure(object: &Object) -> Result<Option<Structure>> {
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
    let mut result = Structure {
        guid,
        members: schema
            .iter()
            .map(|&(name, kind)| {
                let value = if kind == ENTITY_3D {
                    Value::object(kind, None)
                } else {
                    Value::word(kind, 0)
                };
                (name.to_vec(), value, false)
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

use super::lifecycle::{Dependencies, embedded};
use sha2::{Digest, Sha256};
pub fn custom_value(bytes: &[u8]) -> StoredValue {
    if let Ok(points) = curve(bytes) {
        return StoredValue::Curve(points);
    }
    if let Ok(policy) = load_policy(bytes) {
        return StoredValue::LoadPolicy(policy);
    }
    StoredValue::Opaque {
        sha256: Sha256::digest(bytes).into(),
        copyable: copyable(bytes).map_err(|e| e.0),
    }
}
fn copyable(bytes: &[u8]) -> Result<bool> {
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
    let mut cursor = Cursor::new(bytes);
    let saved = embedded(&mut cursor)?;
    cursor.finish()?;
    saved.map_or(Ok(true), |s| chunk(&s.chunk, 0))
}
fn load_policy(bytes: &[u8]) -> Result<Dependencies> {
    let saved = embedded(&mut Cursor::new(bytes))?
        .ok_or_else(|| Error("null dependencies chunk".into()))?;
    if saved.chunk.section(0x12248766)?.is_some() {
        return Ok(Dependencies::None);
    }
    if saved.chunk.section(0x12248767)?.is_some() {
        return Ok(Dependencies::Full);
    }
    let data = saved
        .chunk
        .section(0x12248768)?
        .ok_or_else(|| Error("invalid dependencies identifier".into()))?;
    let mut c = Cursor::new(data);
    let mut entries = BTreeMap::new();
    while c.position < c.bytes.len() {
        entries.insert(c.word()?, c.word()?);
    }
    Ok(Dependencies::Custom(entries))
}

fn curve(bytes: &[u8]) -> Result<ballance_host::assets::curve::Curve> {
    use ballance_host::assets::curve::{Curve, CurvePoint};
    #[derive(Clone, Debug)]
    struct Point {
        flags: u32,
        pos: [f32; 2],
        t: f32,
        c: f32,
        b: f32,
        incoming: [f32; 2],
        outgoing: [f32; 2],
    }
    let saved =
        embedded(&mut Cursor::new(bytes))?.ok_or_else(|| Error("null curve chunk".into()))?;
    let chunk = if let Some(data) = saved.chunk.section(14)? {
        embedded(&mut Cursor::new(data))?
            .ok_or_else(|| Error("null curve data".into()))?
            .chunk
    } else {
        saved.chunk
    };
    let data = chunk
        .section(0x100)?
        .ok_or_else(|| Error("unsupported legacy curve".into()))?;
    let mut c = Cursor::new(data);
    let count = c.count(48)?;
    c.take(count * 4)?;
    c.word()?; // fitting coefficient affects arc length, not GetY
    let mut points = Vec::with_capacity(count);
    for _ in 0..count {
        let flags = c.word()?;
        if flags & 0x10000000 == 0 {
            return Err(Error("legacy curve point".into()));
        }
        let mut f = || c.word().map(f32::from_bits);
        let pos = [f()?, f()?];
        let (t, continuity, b) = (f()?, f()?, f()?);
        f()?;
        f()?;
        points.push(Point {
            flags,
            pos,
            t,
            c: continuity,
            b,
            incoming: [f()?, f()?],
            outgoing: [f()?, f()?],
        });
    }
    c.finish()?;
    if points.iter().any(|p| {
        p.pos
            .iter()
            .chain(&p.incoming)
            .chain(&p.outgoing)
            .chain([&p.t, &p.c, &p.b])
            .any(|v| !v.is_finite())
    }) {
        return Err(Error("non-finite curve data".into()));
    }
    points.sort_by(|a, b| a.pos[0].total_cmp(&b.pos[0]));
    for i in 0..points.len() {
        if points[i].flags & 1 != 0 {
            continue;
        }
        let p = points[i].clone();
        let prev = &points[i.saturating_sub(1)];
        let next = &points[(i + 1).min(points.len() - 1)];
        let before: [f32; 2] = std::array::from_fn(|k| {
            if i == 0 {
                next.pos[k] - p.pos[k]
            } else {
                p.pos[k] - prev.pos[k]
            }
        });
        let after: [f32; 2] = std::array::from_fn(|k| {
            if i + 1 == points.len() {
                p.pos[k] - prev.pos[k]
            } else {
                next.pos[k] - p.pos[k]
            }
        });
        points[i].incoming = std::array::from_fn(|k| {
            ((1.0 - p.t) * (1.0 - p.c) * (1.0 + p.b) * before[k]
                + (1.0 - p.t) * (1.0 + p.c) * (1.0 - p.b) * after[k])
                * 0.5
        });
        points[i].outgoing = std::array::from_fn(|k| {
            ((1.0 - p.t) * (1.0 + p.c) * (1.0 + p.b) * before[k]
                + (1.0 - p.t) * (1.0 - p.c) * (1.0 - p.b) * after[k])
                * 0.5
        });
    }
    Ok(Curve(
        points
            .into_iter()
            .map(|p| CurvePoint {
                linear: p.flags & 2 != 0,
                position: p.pos.map(f32::to_bits),
                incoming: p.incoming.map(f32::to_bits),
                outgoing: p.outgoing.map(f32::to_bits),
            })
            .collect(),
    ))
}
