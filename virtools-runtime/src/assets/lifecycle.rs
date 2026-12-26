use super::{
    geometry::reference,
    nmo::{Cursor, Document, StateChunk},
};
use crate::{Error, Result};
pub use ballance_host::assets::lifecycle::{
    ACTIVE, Dependencies, INTERNAL_IC, START_ACTIVATE, START_DEACTIVATE, START_LEAVE, START_RESET,
};
use std::collections::BTreeMap;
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
pub fn embedded(cursor: &mut Cursor<'_>) -> Result<Option<InitialState>> {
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
            // Custom NMO can embed the scene's saved object IDs instead of file indices.
            let raw_ids = ids
                .iter()
                .any(|&id| id != u32::MAX && id as usize >= document.objects.len());
            let ids = if raw_ids {
                let map: BTreeMap<_, _> = document
                    .objects
                    .iter()
                    .enumerate()
                    .map(|(k, o)| (o.saved_id, k as u32))
                    .collect();
                ids.into_iter()
                    .map(|k| {
                        map.get(&k)
                            .copied()
                            .ok_or_else(|| Error(format!("unknown saved scene object ID {k}")))
                    })
                    .collect::<Result<Vec<_>>>()?
            } else {
                ids
            };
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
