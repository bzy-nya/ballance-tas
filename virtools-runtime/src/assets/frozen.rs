//! Deserialize runtime-ready scene data and bind it to the shared scene host.
use super::{
    animation::Animation,
    appearance::{Camera, Light, Material, Sprite3d, Texture},
    behavior::Graph,
    curve3d::{Path, Waypoint},
    effect_contract::contract,
    entity2d::Entity2d,
    geometry::{Entity, Mesh},
    lifecycle::{Descriptor, InitialState, SavedScene},
    nmo::{Document, Object},
    operation::Operation,
    parameter::{Parameter, Parameters, StoredValue},
    scene::{AttributeType, BehaviorOwner, SceneResource},
    table::Table,
};
use crate::{Error, Result, context::Matrix, media::Sound};
use ballance_runtime::{
    effect::Effect,
    machines::{FlowPoint, Image, Machines},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

mod bindings;
mod energy;
mod energy_updates;
mod reward;
mod schedule;
use bindings::Bindings;
pub(crate) use bindings::Reset;
pub use schedule::ScheduleSpec;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectSlot {
    pub original_id: u32,
    pub class: u32,
    pub name: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Initial {
    Table(Table, bool),
    Overlay(Entity2d, bool, bool),
    Matrix(Matrix),
    Unavailable(String),
}

impl Initial {
    pub fn decode(object: &Object, saved: &InitialState) -> Result<Self> {
        let mut object = object.clone();
        object.chunk = Some(saved.chunk.clone());
        if object.class_id == 52 {
            Ok(Self::Table(Table::decode(&object)?, saved.file_relative))
        } else if crate::value::is_child_class(object.class_id, 27) {
            let overlay = Entity2d::decode(&object)?
                .ok_or_else(|| Error("missing 2D initial state".into()))?;
            Ok(Self::Overlay(overlay, saved.file_relative, hidden(&object)))
        } else if crate::value::is_child_class(object.class_id, 33) {
            Ok(Self::Matrix(Entity::decode(&object)?.world_matrix))
        } else {
            Err(Error(format!(
                "initial state restoration for class {} is not implemented",
                object.class_id
            )))
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Presentation {
    pub hidden: BTreeSet<u32>,
    pub sounds: BTreeMap<u32, Sound>,
    pub overlays: BTreeMap<u32, Entity2d>,
    pub materials: BTreeMap<u32, Material>,
    pub textures: BTreeMap<u32, Texture>,
    /// Older archives kept the base entity but omitted the Sprite3D data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprites_3d: Option<BTreeMap<u32, Sprite3d>>,
    pub cameras: BTreeMap<u32, Camera>,
    /// File-local target references. Older v1 archives did not save this field.
    pub camera_targets: Option<BTreeMap<u32, u32>>,
    /// Older v1 archives did not save this field.
    pub lights: Option<BTreeMap<u32, Light>>,
    pub animations: BTreeMap<u32, std::result::Result<Animation, String>>,
    pub paths: BTreeMap<u32, Path>,
    pub waypoints: BTreeMap<u32, Waypoint>,
    pub initial: BTreeMap<u32, Initial>,
}

#[derive(Debug, Clone)]
pub struct Execution {
    pub(crate) plan: Arc<Machines>,
    bindings: Arc<Bindings>,
    pub(crate) assembly: Option<Arc<ballance_runtime::assembly::Assembly>>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    pub graph: Graph,
    pub plan: Image,
}

/// Object IDs and references are local to this scene until Core instantiates it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scene<S = Schedule> {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub slots: Vec<ObjectSlot>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub meshes: BTreeMap<u32, Mesh>,
    pub entities: BTreeMap<u32, Entity>,
    pub groups: BTreeMap<u32, Vec<u32>>,
    pub tables: BTreeMap<u32, Table>,
    pub parameters: Parameters,
    pub schedule: S,
    pub operations: BTreeMap<u32, Operation>,
    pub descriptors: BTreeMap<u32, u32>,
    pub settings: Option<[u32; 9]>,
    pub environment: u32,
    pub level: Option<u32>,
    pub owners: BTreeMap<u32, BehaviorOwner>,
    pub attribute_types: Vec<Option<AttributeType>>,
    pub messages: Vec<Vec<u8>>,
    pub presentation: Presentation,
}

impl<S> Scene<S> {
    pub fn map_schedule<T>(self, schedule: impl FnOnce(S) -> T) -> Scene<T> {
        self.try_map_schedule(|saved| Ok(schedule(saved)))
            .expect("infallible schedule mapping")
    }

    pub fn try_map_schedule<T>(self, schedule: impl FnOnce(S) -> Result<T>) -> Result<Scene<T>> {
        let Scene {
            slots,
            meshes,
            entities,
            groups,
            tables,
            parameters,
            schedule: saved,
            operations,
            descriptors,
            settings,
            environment,
            level,
            owners,
            attribute_types,
            messages,
            presentation,
        } = self;
        Ok(Scene {
            slots,
            meshes,
            entities,
            groups,
            tables,
            parameters,
            schedule: schedule(saved)?,
            operations,
            descriptors,
            settings,
            environment,
            level,
            owners,
            attribute_types,
            messages,
            presentation,
        })
    }
}

impl Scene {
    pub fn load(self) -> Result<SceneResource> {
        if self.parameters.entries.values().any(|parameter| {
            matches!(parameter, Parameter::Data { value, .. } if matches!(value.stored, StoredValue::Custom(_)))
        }) {
            return Err(Error("encoded parameter in native scene".into()));
        }
        let document = Document {
            engine_version: 0,
            product_version: 0,
            product_build: 0,
            objects: self
                .slots
                .into_iter()
                .map(|slot| Object {
                    saved_id: slot.original_id,
                    class_id: slot.class,
                    name: slot.name,
                    file_offset: 0,
                    chunk: None,
                })
                .collect(),
            managers: vec![],
            dependencies: vec![],
            attachments: vec![],
        };
        let mut resource = SceneResource {
            document,
            meshes: self.meshes,
            entities: self.entities,
            groups: self.groups,
            tables: self.tables,
            parameters: self.parameters,
            graph: Graph::default(),
            operations: self.operations,
            lifecycle: SavedScene {
                descriptors: self
                    .descriptors
                    .into_iter()
                    .map(|(id, flags)| {
                        (
                            id,
                            Descriptor {
                                flags,
                                initial: None,
                            },
                        )
                    })
                    .collect(),
                settings: self.settings,
                environment: self.environment,
                level: self.level,
            },
            owners: self.owners,
            attribute_types: self.attribute_types,
            messages: self.messages,
            frozen: Some(self.presentation),
            execution: None,
        };
        self.schedule.apply(&mut resource)?;
        Ok(resource)
    }
}

impl Schedule {
    pub fn apply(self, resource: &mut SceneResource) -> Result<()> {
        let document = &resource.document;
        let slot_count = document.objects.len();
        let mut graph = self.graph;
        for (&id, node) in &graph.behaviors {
            if node.prototype.is_some() || node.version.is_some() {
                return Err(Error(format!("source prototype in portable action {id}")));
            }
        }
        let mut image = self.plan;
        for &(id, action) in &image.actions {
            let node = graph
                .behaviors
                .get_mut(&id)
                .ok_or_else(|| Error(format!("action {id} has no scene slot")))?;
            let (prototype, version) = contract(action.effect());
            node.prototype = Some(prototype);
            node.version = Some(version);
        }
        graph.validate(document)?;
        let ports: BTreeMap<_, _> = graph
            .behaviors
            .iter()
            .flat_map(|(&slot, actor)| {
                actor
                    .input_ports
                    .iter()
                    .map(move |&port| (port, (slot, true)))
                    .chain(
                        actor
                            .output_ports
                            .iter()
                            .map(move |&port| (port, (slot, false))),
                    )
            })
            .collect();
        if !image.matches_scene(
            graph.behaviors.len(),
            |slot| graph.behaviors.contains_key(&slot),
            |signal| {
                graph.links.get(&signal.id).is_some_and(|link| {
                    link.source_port == Some(signal.source)
                        && ports.contains_key(&signal.source)
                        && link.destination_port
                            == signal.destination.map(|destination| destination.port)
                        && link.initial_delay == signal.delay
                        && signal.destination.is_none_or(|destination| {
                            ports.get(&destination.port)
                                == Some(&(destination.owner, destination.input))
                        })
                })
            },
            |slot, channel, port| graph.behaviors[&slot].output_ports.get(channel) == Some(&port),
            |event| match *event {
                FlowPoint::Link(id) => graph.links.contains_key(&id),
                FlowPoint::Output { node, slot } => graph
                    .behaviors
                    .get(&node)
                    .is_some_and(|behavior| slot < behavior.output_ports.len()),
            },
        ) {
            return Err(Error("machine channels do not match the scene".into()));
        }
        let score = energy::bind(resource, &graph, &image);
        let reward = reward::bind(document, &graph, &image);
        energy_updates::bind(resource, &graph, &mut image);
        let mut plan = image
            .bind(slot_count)
            .ok_or_else(|| Error("invalid machine schedule".into()))?;
        if let Some(score) = score {
            plan.bind_energy(score);
        }
        if let Some(reward) = reward {
            plan.bind_reward_frame(reward);
        }
        let plan = Arc::new(plan);
        let bindings = Arc::new(Bindings::compile(slot_count, &graph, &resource.owners)?);
        resource.graph = graph;
        resource.execution = Some(Execution {
            plan,
            bindings,
            assembly: None,
        });
        resource.validate()
    }
}

pub fn hidden(object: &Object) -> bool {
    object.chunk.as_ref().is_some_and(|chunk| {
        chunk.section(4).ok().flatten().is_some() || chunk.section(0x18).ok().flatten().is_some()
    })
}

impl SceneResource {
    pub(crate) fn effect(&self, node: u32) -> Option<Effect> {
        self.execution.as_ref()?.plan.effect(node)
    }

    pub(crate) fn indexed_owner(&self, node: u32) -> Option<Option<u32>> {
        self.execution.as_ref().map(|execution| {
            execution
                .bindings
                .owners
                .get(node as usize)
                .copied()
                .flatten()
        })
    }

    pub(crate) fn parameter_owner(&self, slot: u32) -> Option<Option<u32>> {
        Some(
            *self
                .execution
                .as_ref()?
                .bindings
                .parameter_owners
                .get(slot as usize)?,
        )
    }

    pub(crate) fn ancestors(&self, slot: u32) -> Option<&[u32]> {
        self.execution
            .as_ref()?
            .bindings
            .ancestors
            .get(slot as usize)
            .map(Vec::as_slice)
    }

    pub(crate) fn wake_entries(&self, slot: u32) -> Option<&[u32]> {
        self.execution
            .as_ref()?
            .bindings
            .wakes
            .get(slot as usize)
            .map(Vec::as_slice)
    }

    pub(crate) fn reset_commands(&self, slot: u32) -> Option<&[Reset]> {
        self.execution
            .as_ref()?
            .bindings
            .resets
            .get(slot as usize)
            .filter(|commands| !commands.is_empty())
            .map(Vec::as_slice)
    }

    pub(crate) fn sound(&self, id: u32) -> Result<Option<Sound>> {
        match &self.frozen {
            Some(scene) => Ok(scene.sounds.get(&id).cloned()),
            None => Sound::decode(&self.document.objects[id as usize]),
        }
    }

    pub(crate) fn overlay(&self, id: u32) -> Result<Option<Entity2d>> {
        match &self.frozen {
            Some(scene) => Ok(scene.overlays.get(&id).cloned()),
            None => Entity2d::decode(&self.document.objects[id as usize]),
        }
    }

    pub fn material(&self, id: u32) -> Result<Option<Material>> {
        match &self.frozen {
            Some(scene) => Ok(scene.materials.get(&id).cloned()),
            None => self
                .document
                .objects
                .get(id as usize)
                .map(Material::decode)
                .transpose()
                .map(Option::flatten),
        }
    }

    pub fn texture(&self, id: u32) -> Result<Option<Texture>> {
        match &self.frozen {
            Some(scene) => Ok(scene.textures.get(&id).cloned()),
            None => self
                .document
                .objects
                .get(id as usize)
                .map(Texture::decode)
                .transpose()
                .map(Option::flatten),
        }
    }

    pub fn sprite_3d(&self, id: u32) -> Result<Option<Sprite3d>> {
        match &self.frozen {
            Some(scene) => Ok(scene
                .sprites_3d
                .as_ref()
                .and_then(|sprites| sprites.get(&id))
                .copied()),
            None => self
                .document
                .objects
                .get(id as usize)
                .map(Sprite3d::decode)
                .transpose()
                .map(Option::flatten),
        }
    }

    pub fn camera(&self, id: u32) -> Result<Option<Camera>> {
        match &self.frozen {
            Some(scene) => Ok(scene.cameras.get(&id).cloned()),
            None => self
                .document
                .objects
                .get(id as usize)
                .map(Camera::decode)
                .transpose()
                .map(Option::flatten),
        }
    }

    pub fn camera_target(&self, id: u32) -> Result<Option<u32>> {
        match &self.frozen {
            Some(scene) => Ok(scene
                .camera_targets
                .as_ref()
                .and_then(|targets| targets.get(&id))
                .copied()),
            None => self
                .document
                .objects
                .get(id as usize)
                .map(Camera::decode_target)
                .transpose()
                .map(Option::flatten),
        }
    }

    pub fn light(&self, id: u32) -> Result<Option<Light>> {
        match &self.frozen {
            Some(scene) => Ok(scene
                .lights
                .as_ref()
                .and_then(|lights| lights.get(&id))
                .copied()),
            None => self
                .document
                .objects
                .get(id as usize)
                .map(Light::decode)
                .transpose()
                .map(Option::flatten),
        }
    }

    pub(crate) fn animation(&self, id: u32) -> Result<Option<Animation>> {
        match &self.frozen {
            Some(scene) => scene
                .animations
                .get(&id)
                .cloned()
                .transpose()
                .map_err(Error),
            None => Animation::decode(&self.document.objects[id as usize]),
        }
    }

    pub(super) fn path(&self, id: u32) -> Result<Option<Path>> {
        match &self.frozen {
            Some(scene) => Ok(scene.paths.get(&id).cloned()),
            None => Path::decode(&self.document.objects[id as usize]),
        }
    }

    pub(super) fn waypoint(&self, id: u32) -> Result<Option<Waypoint>> {
        match &self.frozen {
            Some(scene) => Ok(scene.waypoints.get(&id).cloned()),
            None => Waypoint::decode(&self.document.objects[id as usize]),
        }
    }

    pub fn hidden(&self, id: u32) -> bool {
        match &self.frozen {
            Some(scene) => scene.hidden.contains(&id),
            None => hidden(&self.document.objects[id as usize]),
        }
    }

    pub(crate) fn initial(&self, id: u32, saved: Option<&InitialState>) -> Result<Option<Initial>> {
        match &self.frozen {
            Some(scene) => Ok(scene.initial.get(&id).cloned()),
            None => saved
                .map(|saved| Initial::decode(&self.document.objects[id as usize], saved))
                .transpose(),
        }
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
