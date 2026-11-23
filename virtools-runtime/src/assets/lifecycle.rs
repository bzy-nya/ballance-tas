//! CKLevel's embedded scene, scene descriptors and initial-state chunks.
use super::{
    geometry::reference,
    nmo::{Cursor, Document, StateChunk},
};
use crate::{Error, Result};
use std::collections::BTreeMap;

pub const START_ACTIVATE: u32 = 1;
pub const ACTIVE: u32 = 8;
pub const START_DEACTIVATE: u32 = 0x10;
pub const START_LEAVE: u32 = 0x20;
pub const START_RESET: u32 = 0x40;
pub(crate) const INTERNAL_IC: u32 = 0x80;
#[derive(Debug, Clone)]
pub struct InitialState {
    pub chunk: StateChunk,
    pub file_relative: bool,
}
#[derive(Debug, Clone)]
pub struct Descriptor {
    pub flags: u32,
    pub initial: Option<InitialState>,
}
#[derive(Debug, Clone, Default)]
pub struct SavedScene {
    pub descriptors: BTreeMap<u32, Descriptor>,
    pub settings: Option<[u32; 9]>,
    pub environment: u32,
    pub level: Option<u32>,
}
pub(super) fn embedded(cursor: &mut Cursor<'_>) -> Result<Option<InitialState>> {
    let size = cursor.count(4)?;
    if size == 0 {
        return Ok(None);
    }
    let mut c = Cursor::new(cursor.take(size * 4)?);
    let class = c.word()?;
    let version = c.word()?;
    let count = c.count(4)?;
    let file_relative = c.word()? != 0;
    let ids = c.count(4)?;
    let chunks = c.count(4)?;
    let managers = c.count(4)?;
    let data = c.take(count * 4)?.to_vec();
    let mut words = |count| -> Result<Vec<u32>> { (0..count).map(|_| c.word()).collect() };
    let object_id_locations = words(ids)?;
    let subchunk_locations = words(chunks)?;
    let manager_locations = words(managers)?;
    c.finish()?;
    let chunk = StateChunk {
        class_id: u8::try_from(class).map_err(|_| Error("subchunk class exceeds u8".into()))?,
        data_version: (version & 0xffff) as u8,
        chunk_version: (version >> 16) as u8,
        options: u8::from(file_relative) * 8,
        data,
        object_id_locations,
        subchunk_locations,
        manager_locations,
    };
    chunk.sections()?;
    Ok(Some(InitialState {
        chunk,
        file_relative,
    }))
}
pub fn dependency_mode(value: &super::parameter::Value) -> Result<u32> {
    match Dependencies::decode(value)? {
        Dependencies::None => Ok(0),
        Dependencies::Full => Ok(u32::MAX),
        Dependencies::Custom(_) => Err(Error("custom dependency policy is not implemented".into())),
    }
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Dependencies {
    None,
    Full,
    Custom(BTreeMap<u32, u32>),
}
impl Dependencies {
    pub fn decode(value: &super::parameter::Value) -> Result<Self> {
        if let super::parameter::StoredValue::LoadPolicy(policy) = &value.stored {
            return Ok(policy.clone());
        }
        let super::parameter::StoredValue::Custom(bytes) = &value.stored else {
            return Err(Error("invalid dependencies parameter".into()));
        };
        let saved = embedded(&mut Cursor::new(bytes))?
            .ok_or_else(|| Error("null dependencies chunk".into()))?;
        if saved.chunk.section(0x12248766)?.is_some() {
            return Ok(Self::None);
        }
        if saved.chunk.section(0x12248767)?.is_some() {
            return Ok(Self::Full);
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
        Ok(Self::Custom(entries))
    }
    pub fn mask(&self, class: u32) -> u32 {
        match self {
            Self::None => 0,
            Self::Full => 0xffff,
            Self::Custom(entries) => entries.get(&class).copied().unwrap_or(match class {
                1 | 11 | 19 => 1,
                33 => 6,
                27 | 52 => 2,
                _ => 0,
            }),
        }
    }
}
pub fn decode(document: &Document) -> Result<SavedScene> {
    let mut scene = SavedScene::default();
    for (index, object) in document.objects.iter().enumerate() {
        let Some(chunk) = &object.chunk else { continue };
        if crate::value::is_child_class(object.class_id, 11) {
            let tag = if object.class_id == 8 {
                0x200000
            } else {
                0x400
            };
            if let Some(data) = chunk.section(tag)? {
                let mut c = Cursor::new(data);
                let flags = c.word()?;
                c.finish()?;
                if flags & !0xf9 != 0 {
                    return Err(Error(format!(
                        "unknown saved activity flags on object {index}: {flags:#x}"
                    )));
                }
                scene.descriptors.insert(
                    index as u32,
                    Descriptor {
                        flags,
                        initial: None,
                    },
                );
            }
        }
        if object.class_id == 21 {
            if scene.level.replace(index as u32).is_some() {
                return Err(Error("multiple saved levels in one document".into()));
            }
            let data = chunk
                .section(0x80000000)?
                .ok_or_else(|| Error("saved level has no scene".into()))?;
            let mut c = Cursor::new(data);
            c.word()?;
            c.word()?;
            let saved = embedded(&mut c)?.ok_or_else(|| Error("null saved level scene".into()))?;
            c.finish()?;
            if saved.chunk.class_id != 10 {
                return Err(Error("level scene subchunk is not a scene".into()));
            }
            let section = saved
                .chunk
                .section(0x20000)?
                .ok_or_else(|| Error("missing scene descriptors".into()))?;
            let mut c = Cursor::new(section);
            c.word()?;
            let count = c.count(4)?;
            let ids = c.list(true)?;
            if ids.len() != count || c.word()? as usize != 2 * count {
                return Err(Error("scene descriptor sequence count mismatch".into()));
            }
            let mut initials = Vec::new();
            for _ in 0..count {
                initials.push(embedded(&mut c)?);
                embedded(&mut c)?;
            }
            for (id, initial) in ids.into_iter().zip(initials) {
                let id =
                    reference(id).ok_or_else(|| Error("null scene descriptor object".into()))?;
                if id as usize >= document.objects.len() {
                    return Err(Error("scene descriptor object outside file".into()));
                }
                let flags = c.word()?;
                scene.descriptors.insert(id, Descriptor { flags, initial });
            }
            c.finish()?;
            if let Some(data) = saved.chunk.section(0x80000)? {
                let mut c = Cursor::new(data);
                let mut words = [0; 9];
                for value in &mut words {
                    *value = c.word()?;
                }
                c.finish()?;
                scene.settings = Some(words);
            }
            if let Some(data) = saved.chunk.section(0x40000)? {
                let mut c = Cursor::new(data);
                scene.environment = c.word()?;
                c.finish()?;
            }
        }
    }
    Ok(scene)
}
