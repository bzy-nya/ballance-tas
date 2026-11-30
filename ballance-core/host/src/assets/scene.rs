//! Scene objects, decoded presentation assets and the native package representation.
use super::{
    animation::Animation,
    appearance::{Camera, Light, Material, Sprite3d, Texture},
    curve3d::{Path, Waypoint},
    entity2d::Entity2d,
    geometry::{Entity, Mesh},
    parameter::{Guid, Parameters},
    table::{Cell, Table},
};
use crate::binding::Effect;
use crate::{
    Error, Result,
    scene::{Matrix, media::Sound},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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

#[derive(Debug, Clone, Default)]
pub struct SceneResource {
    pub objects: Vec<ObjectSlot>,
    pub meshes: BTreeMap<u32, Mesh>,
    pub entities: BTreeMap<u32, Entity>,
    /// CKGroup members in saved order, preserving empty groups.
    pub groups: BTreeMap<u32, Vec<u32>>,
    pub tables: BTreeMap<u32, Table>,
    pub parameters: Parameters,
    pub structures: BTreeMap<u32, super::parameter::Structure>,
    pub bindings: std::sync::Arc<crate::binding::SceneBindings>,
    pub lifecycle: super::lifecycle::SavedScene,
    pub owners: BTreeMap<u32, BehaviorOwner>,
    /// Saved slots can be absent. Their indices must not be compacted.
    pub attribute_types: Vec<Option<AttributeType>>,
    pub messages: Vec<Vec<u8>>,
    pub presentation: Presentation,
}

impl SceneResource {
    /// Names are bytes in the original encoding. A duplicate is an error,
    /// rather than accidentally binding a graph to the first matching object.
    pub fn find(&self, name: &[u8], class_id: u32) -> Result<u32> {
        let mut found = self.objects.iter().enumerate().filter(|(index, object)| {
            object.class == class_id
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

    pub(crate) fn render_deletion_dependencies(&self, local: u32, animations: bool) -> &[u32] {
        let Some(object) = self.objects.get(local as usize) else {
            return &[];
        };
        if object.class == 30 || animations {
            return self
                .presentation
                .deletion_dependencies
                .get(&local)
                .map(Vec::as_slice)
                .unwrap_or_default();
        }
        &[]
    }

    pub(crate) fn has_runtime_object(&self, local: u32) -> bool {
        self.bindings.reserved.contains(&local)
    }

    pub fn validate(&self) -> Result<()> {
        let object = |index: u32| {
            self.objects
                .get(index as usize)
                .ok_or_else(|| Error(format!("scene reference {index} outside the file")))
        };
        for slot in self.structures.keys() {
            if !matches!(object(*slot)?.class, 3 | 45 | 46) {
                return invalid("structure has no parameter slot");
            }
        }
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
                if self.operands(*script).is_none()
                    && !(object(*script)?.class == 8
                        && self.bindings.template_members.contains_key(script))
                {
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
    Err(Error(format!("invalid scene: {why}")))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectSlot {
    pub class: u32,
    pub name: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Initial {
    Table(Table),
    Overlay(Entity2d, bool),
    Matrix(Matrix),
    Unavailable(String),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Presentation {
    pub hidden: BTreeSet<u32>,
    pub sounds: BTreeMap<u32, Sound>,
    pub overlays: BTreeMap<u32, Entity2d>,
    pub materials: BTreeMap<u32, Material>,
    pub textures: BTreeMap<u32, Texture>,
    pub sprites_3d: BTreeMap<u32, Sprite3d>,
    pub cameras: BTreeMap<u32, Camera>,
    /// Scene-local camera targets.
    pub camera_targets: BTreeMap<u32, u32>,
    pub lights: BTreeMap<u32, Light>,
    pub animations: BTreeMap<u32, std::result::Result<Animation, String>>,
    /// Object animations in the order in which a keyed animation applies them.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub animation_groups: BTreeMap<u32, Vec<u32>>,
    pub paths: BTreeMap<u32, Path>,
    pub waypoints: BTreeMap<u32, Waypoint>,
    pub initial: BTreeMap<u32, Initial>,
    /// Local objects released with a material or an animated entity.
    pub deletion_dependencies: BTreeMap<u32, Vec<u32>>,
}

impl SceneResource {
    pub fn effect(&self, node: u32) -> Option<Effect> {
        self.bindings.actions.get(&node)?.effect
    }
    pub fn game_bindings(&self) -> &crate::binding::GameBindings {
        &self.bindings.game
    }
    pub fn has_flow_point(&self, point: crate::binding::FlowPoint) -> bool {
        match point {
            crate::binding::FlowPoint::Link(id) => self.bindings.flow_links.contains(&id),
            crate::binding::FlowPoint::Output { node, slot } => self
                .operands(node)
                .is_some_and(|args| slot < args.output_ports.len()),
        }
    }
    pub(crate) fn expression_operands(&self, slot: u32) -> Option<([Option<u32>; 2], u32)> {
        let expressions = &self.bindings.expressions;
        let (_, op) = &expressions[expressions
            .binary_search_by_key(&slot, |(id, _)| *id)
            .ok()?];
        Some((op.inputs, op.output))
    }
    pub fn operands(&self, slot: u32) -> Option<&crate::binding::Operands> {
        Some(&self.bindings.actions.get(&slot)?.operands)
    }

    /// Iterate compiled action slots, optionally limited to one entry.
    pub fn actions(
        &self,
        effect: Effect,
        entry: Option<u32>,
    ) -> impl Iterator<Item = (u32, &crate::binding::Operands)> + '_ {
        self.bindings.actions.iter().filter_map(move |(id, i)| {
            (i.effect == Some(effect) && entry.is_none_or(|entry| i.ancestors.contains(&entry)))
                .then_some((id, &i.operands))
        })
    }

    pub fn indexed_owner(&self, id: u32) -> Option<u32> {
        self.bindings.actions.get(&id)?.owner
    }
    pub fn ancestors(&self, slot: u32) -> Option<&[u32]> {
        Some(&self.bindings.actions.get(&slot)?.ancestors)
    }

    pub(crate) fn sound(&self, id: u32) -> Option<Sound> {
        self.presentation.sounds.get(&id).cloned()
    }
    pub(crate) fn overlay(&self, id: u32) -> Option<Entity2d> {
        self.presentation.overlays.get(&id).cloned()
    }
    pub fn material(&self, id: u32) -> Option<&Material> {
        self.presentation.materials.get(&id)
    }
    pub fn texture(&self, id: u32) -> Option<&Texture> {
        self.presentation.textures.get(&id)
    }
    pub fn sprite_3d(&self, id: u32) -> Option<Sprite3d> {
        self.presentation.sprites_3d.get(&id).copied()
    }
    pub fn camera(&self, id: u32) -> Option<Camera> {
        self.presentation.cameras.get(&id).cloned()
    }
    pub fn camera_target(&self, id: u32) -> Option<u32> {
        self.presentation.camera_targets.get(&id).copied()
    }
    pub fn light(&self, id: u32) -> Option<Light> {
        self.presentation.lights.get(&id).copied()
    }
    pub(super) fn path(&self, id: u32) -> Option<Path> {
        self.presentation.paths.get(&id).cloned()
    }
    pub(super) fn waypoint(&self, id: u32) -> Option<Waypoint> {
        self.presentation.waypoints.get(&id).cloned()
    }
    pub fn animation(&self, id: u32) -> Result<Option<Animation>> {
        self.presentation
            .animations
            .get(&id)
            .cloned()
            .transpose()
            .map_err(Error)
    }
    pub fn hidden(&self, id: u32) -> bool {
        self.presentation.hidden.contains(&id)
    }
}

#[cfg(test)]
mod tests {
    use super::Presentation;

    #[test]
    fn compiled_presentation_requires_the_light_table() {
        let mut data = serde_json::to_value(Presentation::default()).unwrap();
        assert!(serde_json::from_value::<Presentation>(data.clone()).is_ok());
        data.as_object_mut().unwrap().remove("lights").unwrap();
        let error = serde_json::from_value::<Presentation>(data).unwrap_err();
        assert!(error.to_string().contains("missing field `lights`"));
    }
}
