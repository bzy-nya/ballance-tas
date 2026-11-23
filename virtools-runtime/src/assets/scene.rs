//! Decode the authored scene data needed by a game runtime. This preserves
//! file-local identities; loading several resources does not merge objects
//! with equal names or assume that a visible mesh has a collision body.

use std::collections::BTreeMap;

use super::behavior::Graph;
use super::geometry::{Entity, Mesh, reference};
use super::nmo::{Cursor, Document};
use super::parameter::{Guid, Parameters};
use super::table::{Cell, Table};
use crate::{Error, Result};

pub const ATTRIBUTE_MANAGER: Guid = [0x3d242466, 0];
pub const MESSAGE_MANAGER: Guid = [0x466a0fac, 0];

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AttributeType {
    pub name: Vec<u8>,
    pub parameter_type: Guid,
    pub category: i32,
    pub compatible_class: u32,
    pub flags: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Attribute {
    /// File-local attribute-manager index, not a process-global runtime ID.
    pub kind: u32,
    pub parameter: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BehaviorOwner {
    pub scripts: Vec<u32>,
    pub attributes: Vec<Attribute>,
    pub priority: i32,
    pub scene_flags: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct SceneResource {
    pub document: Document,
    pub meshes: BTreeMap<u32, Mesh>,
    pub entities: BTreeMap<u32, Entity>,
    /// CKGroup members in saved order, preserving empty groups.
    pub groups: BTreeMap<u32, Vec<u32>>,
    pub tables: BTreeMap<u32, Table>,
    pub parameters: Parameters,
    pub graph: Graph,
    pub operations: BTreeMap<u32, super::operation::Operation>,
    pub lifecycle: super::lifecycle::SavedScene,
    pub owners: BTreeMap<u32, BehaviorOwner>,
    /// Saved slots can be absent. Their indices must not be compacted.
    pub attribute_types: Vec<Option<AttributeType>>,
    pub messages: Vec<Vec<u8>>,
    pub frozen: Option<super::frozen::Presentation>,
    pub execution: Option<super::frozen::Execution>,
}

impl SceneResource {
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Self::from_document(Document::decode(bytes)?)
    }

    pub fn from_document(document: Document) -> Result<Self> {
        let graph = Graph::decode(&document)?;
        let operations = super::operation::decode(&document)?;
        let parameters = Parameters::decode(&document)?;
        let lifecycle = super::lifecycle::decode(&document)?;
        let mut meshes = BTreeMap::new();
        let mut entities = BTreeMap::new();
        let mut groups = BTreeMap::new();
        let mut tables = BTreeMap::new();
        let mut owners = BTreeMap::new();
        let mut attribute_types = Vec::new();
        let mut messages = Vec::new();
        for manager in &document.managers {
            let Some(chunk) = &manager.chunk else {
                continue;
            };
            if manager.guid == ATTRIBUTE_MANAGER {
                let Some(data) = chunk.section(0x52)? else {
                    continue;
                };
                let mut cursor = Cursor::new(data);
                let category_count = cursor.count(4)?;
                let attribute_count = cursor.count(4)?;
                for _ in 0..category_count {
                    if cursor.word()? != 0 {
                        cursor.string()?;
                        cursor.word()?;
                    }
                }
                for _ in 0..attribute_count {
                    attribute_types.push(if cursor.word()? == 0 {
                        None
                    } else {
                        Some(AttributeType {
                            name: cursor.string()?,
                            parameter_type: [cursor.word()?, cursor.word()?],
                            category: cursor.word()? as i32,
                            compatible_class: cursor.word()?,
                            flags: cursor.word()?,
                        })
                    });
                }
                cursor.finish()?;
            } else if manager.guid == MESSAGE_MANAGER {
                let Some(data) = chunk.section(0x53)? else {
                    continue;
                };
                let mut cursor = Cursor::new(data);
                let count = cursor.count(4)?;
                for _ in 0..count {
                    messages.push(cursor.string()?);
                }
                cursor.finish()?;
            }
        }
        for (index, object) in document.objects.iter().enumerate() {
            let index = index as u32;
            if object.class_id == 32 {
                meshes.insert(index, Mesh::decode(object)?);
            }
            if crate::value::is_child_class(object.class_id, 33) {
                entities.insert(index, Entity::decode(object)?);
            }
            if object.class_id == 52 {
                tables.insert(index, Table::decode(object)?);
            }
            // These classes derive from CKBeObject. Other classes reuse the
            // same section identifiers for unrelated purposes.
            if !matches!(object.class_id, 19 | 21 | 23 | 25 | 27 | 33..=43 | 52) {
                continue;
            }
            let Some(chunk) = &object.chunk else { continue };
            if object.class_id == 23 {
                let mut members = Vec::new();
                if let Some(data) = chunk.section(0xfffff)? {
                    let mut cursor = Cursor::new(data);
                    members = cursor.list(true)?;
                    cursor.finish()?;
                }
                groups.insert(index, members);
            }
            let scripts = if let Some(data) = chunk.section(0x800)? {
                let mut cursor = Cursor::new(data);
                let scripts = cursor.list(true)?;
                cursor.finish()?;
                scripts
            } else {
                Vec::new()
            };
            let mut attributes = Vec::new();
            if let Some(data) = chunk.section(0x11)? {
                let mut cursor = Cursor::new(data);
                let refs = cursor.list(true)?;
                if cursor.word()? as usize != refs.len()
                    || [cursor.word()?, cursor.word()?] != ATTRIBUTE_MANAGER
                {
                    return invalid("invalid object attribute manager sequence");
                }
                for r in refs {
                    attributes.push(Attribute {
                        kind: cursor.word()?,
                        parameter: reference(r),
                    });
                }
                cursor.finish()?;
            }
            let priority = if let Some(data) = chunk.section(0x40)? {
                let mut cursor = Cursor::new(data);
                let version = cursor.word()?;
                let priority = if version & 0x10000000 != 0 {
                    cursor.word()? as i32
                } else {
                    0
                };
                cursor.finish()?;
                priority
            } else {
                0
            };
            let scene_flags = if let Some(data) = chunk.section(0x400)? {
                let mut cursor = Cursor::new(data);
                let flags = cursor.word()?;
                cursor.finish()?;
                Some(flags)
            } else {
                None
            };
            owners.insert(
                index,
                BehaviorOwner {
                    scripts,
                    attributes,
                    priority,
                    scene_flags,
                },
            );
        }
        let result = Self {
            document,
            meshes,
            entities,
            groups,
            tables,
            parameters,
            graph,
            operations,
            lifecycle,
            owners,
            attribute_types,
            messages,
            frozen: None,
            execution: None,
        };
        result.validate()?;
        Ok(result)
    }

    /// Names are bytes in the original encoding. A duplicate is an error,
    /// rather than accidentally binding a graph to the first matching object.
    pub fn find(&self, name: &[u8], class_id: u32) -> Result<u32> {
        let mut found = self
            .document
            .objects
            .iter()
            .enumerate()
            .filter(|(index, object)| {
                object.class_id == class_id
                    && object.name == name
                    && self.has_runtime_object(*index as u32)
            });
        let index = found
            .next()
            .ok_or_else(|| {
                Error(format!(
                    "missing object {} (class {class_id})",
                    String::from_utf8_lossy(name)
                ))
            })?
            .0;
        if found.next().is_some() {
            return invalid("ambiguous object name");
        }
        Ok(index as u32)
    }

    /// Preparations can remove graph objects while retaining their file slots.
    pub(crate) fn render_deletion_dependencies(
        &self,
        local: u32,
        animations: bool,
    ) -> Result<Vec<u32>> {
        let Some(object) = self.document.objects.get(local as usize) else {
            return Ok(Vec::new());
        };
        let Some(chunk) = &object.chunk else {
            return Ok(Vec::new());
        };
        // RCKMaterial::PrepareDependencies calls the effect parameter's
        // dependency method even when no texture dependency is selected
        // (CK2_3D.dll 0x10065e61–0x10065e85).
        if object.class_id == 30 {
            return chunk.section(0x10000)?.map_or(Ok(Vec::new()), |section| {
                let parameter = Cursor::new(section).word()?;
                Ok(super::geometry::reference(parameter).into_iter().collect())
            });
        }
        // RCK3dEntity::PrepareDependencies visits the saved object animation
        // array under dependency bit 4 (CK2_3D.dll 0x1000b5b2–0x1000b605).
        if animations && crate::value::is_child_class(object.class_id, 33) {
            if let Some(section) = chunk.section(0x2000)? {
                let mut cursor = Cursor::new(section);
                let count = cursor.count(4)?;
                let mut dependencies = Vec::with_capacity(count);
                for _ in 0..count {
                    dependencies.extend(super::geometry::reference(cursor.word()?));
                }
                return Ok(dependencies);
            }
        }
        Ok(Vec::new())
    }

    pub(crate) fn has_runtime_object(&self, local: u32) -> bool {
        match self
            .document
            .objects
            .get(local as usize)
            .map(|o| o.class_id)
        {
            Some(6) => self.graph.links.contains_key(&local),
            Some(8) => self.graph.behaviors.contains_key(&local),
            Some(9) => self.graph.ports.contains_key(&local),
            class => class.is_some(),
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
        let object = |index: u32| {
            self.document
                .objects
                .get(index as usize)
                .ok_or_else(|| Error(format!("scene reference {index} outside the file")))
        };
        for entity in self.entities.values() {
            for mesh in entity.meshes.iter().chain([&entity.current_mesh]).flatten() {
                if !self.meshes.contains_key(mesh) {
                    return invalid("entity references a non-mesh");
                }
            }
            if let Some(parent) = entity.parent {
                object(parent)?;
            }
        }
        for members in self.groups.values() {
            for &member in members {
                object(member)?;
            }
        }
        for owner in self.owners.values() {
            for script in &owner.scripts {
                if !self.graph.behaviors.contains_key(script) {
                    return invalid("script reference is not a behavior");
                }
            }
            for attribute in &owner.attributes {
                if !self
                    .attribute_types
                    .get(attribute.kind as usize)
                    .is_some_and(Option::is_some)
                {
                    return invalid("object references absent attribute type");
                }
                if let Some(parameter) = attribute.parameter
                    && !self.parameters.entries.contains_key(&parameter)
                {
                    return invalid("object attribute references a non-parameter");
                }
            }
        }
        for table in self.tables.values() {
            for cell in table.rows.iter().flatten() {
                match cell {
                    Cell::Object(Some(index)) => {
                        object(*index)?;
                    }
                    Cell::Parameter(Some(index))
                        if !self.parameters.entries.contains_key(index) =>
                    {
                        return invalid("table cell references a non-parameter");
                    }
                    _ => (),
                }
            }
        }
        Ok(())
    }
}

fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("invalid NMO scene: {why}")))
}
