//! Resource namespaces and live object identity for the headless context.
//! Saved parameter/graph indices stay scoped to their resource. Only object
//! values are remapped to context IDs, including each copied module instance.
use super::assets::{
    frozen::Initial,
    parameter::{StoredValue, Structure, Value},
    scene::SceneResource,
    table::{Cell, Table},
};
use super::behavior::Executor;
use crate::{Error, Result};
use std::cell::{Ref, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

pub type Matrix = [[f32; 4]; 4];
mod affine;
mod copy;
mod intersection;
mod object_ids;
mod raycast;
pub use copy::CopyResult;
pub use raycast::RayHit;
#[derive(Debug, Default, Clone, Copy)]
pub struct LoadPolicy {
    pub reuse_meshes: bool,
    pub reuse_materials: bool,
    pub dynamic: bool,
}
pub fn identity() -> Matrix {
    std::array::from_fn(|i| std::array::from_fn(|j| if i == j { 1.0 } else { 0.0 }))
}
pub fn vector(m: Matrix, v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|j| (v[0] * m[0][j] + v[1] * m[1][j]) + v[2] * m[2][j])
}
pub fn point(m: Matrix, v: [f32; 3]) -> [f32; 3] {
    let v = vector(m, v);
    std::array::from_fn(|j| v[j] + m[3][j])
}
pub fn rotation_matrix(axis: [f32; 3], angle: f32) -> Matrix {
    affine::rotation(axis, angle)
}
pub(crate) fn orientation_matrix(
    old: Matrix,
    axes: [[f32; 3]; 3],
    reference: Option<Matrix>,
) -> Matrix {
    affine::orientation(old, axes, reference)
}
pub fn rotate_vector(axis: [f32; 3], angle: f32, value: [f32; 3]) -> [f32; 3] {
    vector(rotation_matrix(axis, angle), value)
}
pub fn multiply(a: Matrix, b: Matrix) -> Matrix {
    affine::multiply(a, b)
}
pub fn inverse(m: Matrix) -> Result<Matrix> {
    affine::inverse(m)
}

#[derive(Debug, Clone)]
pub struct ContextObject {
    pub id: u32,
    /// CK object number used by the original runtime's ordered tables.
    pub ck_id: u32,
    pub resource: String,
    pub local: u32,
    pub name: Vec<u8>,
    /// Creation-time CK class identity; mutation does not convert object type.
    pub class: u32,
    pub parent: Option<u32>,
    pub matrix: Option<Matrix>,
    pub initial: Option<Matrix>,
    pub group: Vec<u32>,
    pub scripts: Vec<u32>,
    pub priority: i32,
    pub current_mesh: Option<u32>,
    pub activity: u32,
    pub initial_state: Option<super::assets::lifecycle::InitialState>,
    pub dynamic: bool,
    /// CK owner of a live parameter, including cells owned by a data array.
    pub(crate) parameter_owner: Option<u32>,
    pub hidden: bool,
    pub attributes: BTreeMap<Vec<u8>, Option<u32>>,
    pub properties: BTreeMap<String, super::assets::parameter::Value>,
}
#[derive(Debug, Clone)]
pub struct LoadedResource {
    pub source: Arc<SceneResource>,
    /// File-local slots mapped to live IDs. Pruned graph slots contain zero.
    pub mapping: Vec<u32>,
    pub message_mapping: Vec<i32>,
}
#[derive(Debug, Clone)]
pub struct Font {
    pub name: Vec<u8>,
    pub texture: u32,
    pub properties: BTreeMap<String, super::assets::parameter::Value>,
}
/// A registered callback for an external renderer. Parameters remain live
/// context channels; text metrics are written by that renderer on Render,
/// never fabricated during Process in a headless session.
#[derive(Debug, Clone)]
pub struct RenderBinding {
    pub target: u32,
    pub inputs: Vec<u32>,
    pub outputs: Vec<u32>,
    pub locals: Vec<u32>,
    pub immediate: bool,
}
#[derive(Debug, Clone)]
struct LiveInitialState {
    object: ContextObject,
    local_matrix: Option<Matrix>,
    table: Option<Table>,
    sound: Option<crate::media::Sound>,
    wave_timeline: Option<ballance_runtime::wave::WaveTimeline>,
    entity_2d: Option<super::assets::entity2d::Entity2d>,
}
#[derive(Debug, Default)]
struct ObjectLookup {
    revision: Option<u64>,
    names: std::collections::HashMap<(Vec<u8>, u32), Option<u32>>,
    scripts: std::collections::HashMap<u32, u32>,
}
#[derive(Debug, Default, Clone)]
struct RuntimeBehaviorParameters {
    inputs: Vec<Option<u32>>,
    locals: Vec<Option<u32>>,
}

#[derive(Debug)]
pub struct SceneContext {
    pub resources: BTreeMap<String, LoadedResource>,
    objects: BTreeMap<u32, ContextObject>,
    children: BTreeMap<u32, Vec<u32>>,
    local_matrices: BTreeMap<u32, Matrix>,
    matrix_inverses: RefCell<BTreeMap<u32, (Matrix, Matrix)>>,
    saved_mesh_bounds: RefCell<BTreeMap<u32, [f32; 6]>>,
    pub tables: BTreeMap<u32, Table>,
    pub generated_meshes: BTreeMap<u32, (super::assets::geometry::Mesh, Vec<u32>)>,
    pub messages: Vec<Vec<u8>>,
    pub system: crate::system::VirtualSystem,
    pub(crate) exit_requested: bool,
    pub database: crate::database::DatabaseManager,
    pub timing: crate::timing::TimeSettings,
    pub toolbox_timer: crate::timing::ToolboxTimer,
    pub sounds: BTreeMap<u32, crate::media::Sound>,
    pub(crate) wave_timelines: BTreeMap<u32, ballance_runtime::wave::WaveTimeline>,
    pub(crate) wave_audio: bool,
    pub sound_instances: Vec<crate::media::SoundInstance>,
    pub emitters: BTreeMap<u32, crate::particles::Emitter>,
    pub(crate) particle_mode: crate::particles::ParticleMode,
    pub(crate) point_emitter_mesh: Option<u32>,
    pub(crate) planar_emitter_mesh: Option<u32>,
    pub(crate) spherical_emitter_mesh: Option<u32>,
    pub(crate) calculators: BTreeMap<u32, (Vec<u8>, Arc<crate::builtins::calculator::Program>)>,
    pub(crate) extras: BTreeMap<u32, crate::session::extra::Extra>,
    pub(crate) extra_reward_mode: crate::session::ExtraRewardMode,
    pub mouse_position: [f32; 2],
    held_keys: [u64; 4],
    pub(crate) pressed_keys: [u64; 4],
    pub(crate) first_buffered_key_press: Option<u8>,
    pub entities_2d: BTreeMap<u32, super::assets::entity2d::Entity2d>,
    pub animations: BTreeMap<u32, Arc<super::assets::animation::Animation>>,
    pub environment: BTreeMap<String, super::assets::parameter::Value>,
    pub diagnostics: Vec<(String, u32, Vec<u8>)>,
    pub fonts: Vec<Font>,
    pub(crate) hud_render_bindings: bool,
    pub render_bindings: BTreeMap<(String, u32), RenderBinding>,
    live_initial: BTreeMap<u32, LiveInitialState>,
    structured_parameters: BTreeMap<u32, Vec<Option<u32>>>,
    behavior_parameters: BTreeMap<u32, RuntimeBehaviorParameters>,
    object_ids: object_ids::ObjectIds,
    data_array_binding_revision: u64,
    object_lookup: RefCell<ObjectLookup>,
    object_lookup_revision: u64,
}
impl Default for SceneContext {
    fn default() -> Self {
        Self {
            live_initial: BTreeMap::new(),
            structured_parameters: BTreeMap::new(),
            behavior_parameters: BTreeMap::new(),
            resources: BTreeMap::new(),
            objects: BTreeMap::new(),
            children: BTreeMap::new(),
            local_matrices: BTreeMap::new(),
            matrix_inverses: RefCell::default(),
            saved_mesh_bounds: RefCell::default(),
            tables: BTreeMap::new(),
            generated_meshes: BTreeMap::new(),
            messages: vec![b"OnClick".to_vec(), b"OnDblClick".to_vec()],
            system: Default::default(),
            exit_requested: false,
            database: Default::default(),
            timing: Default::default(),
            toolbox_timer: Default::default(),
            sounds: BTreeMap::new(),
            wave_timelines: BTreeMap::new(),
            wave_audio: true,
            sound_instances: Vec::new(),
            emitters: BTreeMap::new(),
            particle_mode: Default::default(),
            point_emitter_mesh: None,
            planar_emitter_mesh: None,
            spherical_emitter_mesh: None,
            extras: BTreeMap::new(),
            extra_reward_mode: Default::default(),
            calculators: BTreeMap::new(),
            mouse_position: [0.0; 2],
            held_keys: [0; 4],
            pressed_keys: [0; 4],
            first_buffered_key_press: None,
            entities_2d: BTreeMap::new(),
            animations: BTreeMap::new(),
            environment: BTreeMap::new(),
            diagnostics: Vec::new(),
            fonts: Vec::new(),
            hud_render_bindings: true,
            render_bindings: BTreeMap::new(),
            object_ids: Default::default(),
            data_array_binding_revision: 0,
            object_lookup: RefCell::default(),
            object_lookup_revision: 0,
        }
    }
}
impl SceneContext {
    /// Copy scene data used by desktop presentation without transferring the
    /// session, script parameters, object allocators, or live simulation state.
    pub fn presentation_snapshot(&self) -> Self {
        Self {
            resources: self.resources.clone(),
            objects: self
                .objects
                .iter()
                .filter(|(id, object)| {
                    object.matrix.is_some()
                        || matches!(object.class, 30..=32 | 34..=39)
                        || self.emitters.contains_key(id)
                })
                .map(|(&id, object)| (id, object.clone()))
                .collect(),
            generated_meshes: self.generated_meshes.clone(),
            system: self.system.clone(),
            sounds: self.sounds.clone(),
            emitters: self.emitters.clone(),
            environment: self.environment.clone(),
            data_array_binding_revision: self.data_array_binding_revision,
            ..Self::default()
        }
    }

    /// Register the CK identities of the player renderer's private objects.
    /// Their presentation state is supplied by the host.
    pub fn initialize_player_renderer(&mut self) -> Result<()> {
        self.object_ids.initialize_player_renderer()
    }

    /// Whether an authored behavior has asked the host player to exit.
    pub fn exit_requested(&self) -> bool {
        self.exit_requested
    }

    pub fn load(
        &mut self,
        key: &str,
        resource: Arc<SceneResource>,
        placement: Option<Matrix>,
    ) -> Result<()> {
        self.load_with_policy(key, resource, placement, LoadPolicy::default())
    }
    pub fn load_with_policy(
        &mut self,
        key: &str,
        resource: Arc<SceneResource>,
        placement: Option<Matrix>,
        policy: LoadPolicy,
    ) -> Result<()> {
        if self.resources.contains_key(key) {
            return Err(Error("resource namespace already loaded".into()));
        }
        self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
        self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
        let message_mapping = resource
            .messages
            .iter()
            .map(|name| {
                if name.is_empty() {
                    return -1;
                }
                if let Some(index) = self.messages.iter().position(|message| message == name) {
                    index as i32
                } else {
                    self.messages.push(name.clone());
                    (self.messages.len() - 1) as i32
                }
            })
            .collect();
        // Reused assets are resolved against objects present before this
        // load. Preserve the first matching identity without scanning the
        // entire scene separately for every incoming mesh and material.
        let mut reusable = std::collections::HashMap::new();
        if policy.reuse_meshes || policy.reuse_materials {
            for object in self.objects.values() {
                if (policy.reuse_meshes && object.class == 32)
                    || (policy.reuse_materials && [30, 31].contains(&object.class))
                {
                    reusable
                        .entry((object.class, object.name.as_slice()))
                        .or_insert(object.id);
                }
            }
        }
        let mut mapping = Vec::new();
        let mut ck_ids = Vec::new();
        for (index, object) in resource.document.objects.iter().enumerate() {
            let reuse = (policy.reuse_meshes && object.class_id == 32)
                || (policy.reuse_materials && [30, 31].contains(&object.class_id));
            if let Some(&id) = reuse
                .then(|| reusable.get(&(object.class_id, object.name.as_slice())))
                .flatten()
            {
                mapping.push(id);
                ck_ids.push(self.objects[&id].ck_id);
            } else {
                let (id, ck_id) = self.object_ids.register()?;
                if resource.lifecycle.level == Some(index as u32) {
                    // CKLevel creates the embedded scene before the next
                    // file slot (CK2.dll 0x2402c90e and 0x2402c9cb).
                    self.object_ids.register_ck_id()?;
                }
                // Reserve file-slot identities even for graph objects
                // removed by resource preparation.
                mapping.push(if resource.has_runtime_object(index as u32) {
                    id
                } else {
                    0
                });
                ck_ids.push(ck_id);
            }
        }
        let mut initial_objects = Vec::new();
        for (index, object) in resource.document.objects.iter().enumerate() {
            let local = index as u32;
            let id = mapping[index];
            if id == 0 || self.objects.contains_key(&id) {
                continue;
            }
            let entity = resource.entities.get(&local);
            if let Some(parent) = entity.and_then(|e| e.parent) {
                self.children
                    .entry(mapping[parent as usize])
                    .or_default()
                    .push(id);
            }
            let matrix = entity.map(|e| {
                if let Some(placement) = placement {
                    multiply(e.world_matrix, placement)
                } else {
                    e.world_matrix
                }
            });
            if let Some(sound) = resource.sound(local)? {
                self.sounds.insert(id, sound);
            }
            if let Some(mut entity) = resource.overlay(local)? {
                entity.parent = entity.parent.map(|p| mapping[p as usize]);
                entity.material = entity.material.map(|p| mapping[p as usize]);
                self.entities_2d.insert(id, entity);
            }
            let descriptor = resource.lifecycle.descriptors.get(&local);
            let flags = descriptor.map_or(0x41, |d| d.flags);
            // CKScene::AddObject takes the activity flags from standalone
            // scene objects. INTERNAL_IC saves the just-loaded state before
            // activation (CKScene.cpp, CK2.dll 0x2402dced–0x2402dd05).
            let capture_initial = resource.lifecycle.level.is_none()
                && flags & super::assets::lifecycle::INTERNAL_IC != 0;
            if capture_initial {
                initial_objects.push(id);
            }
            self.objects.insert(
                id,
                ContextObject {
                    id,
                    ck_id: ck_ids[index],
                    resource: key.into(),
                    local,
                    name: object.name.clone(),
                    class: object.class_id,
                    parent: entity.and_then(|e| e.parent).map(|p| mapping[p as usize]),
                    matrix,
                    initial: matrix,
                    group: resource.groups.get(&local).map_or_else(Vec::new, |g| {
                        g.iter().map(|i| mapping[*i as usize]).collect()
                    }),
                    scripts: resource.owners.get(&local).map_or_else(Vec::new, |owner| {
                        owner.scripts.iter().map(|i| mapping[*i as usize]).collect()
                    }),
                    priority: resource
                        .owners
                        .get(&local)
                        .map_or(0, |owner| owner.priority),
                    current_mesh: entity
                        .and_then(|e| e.current_mesh)
                        .map(|i| mapping[i as usize]),
                    activity: flags & !(if capture_initial { 0x88 } else { 0x08 }),
                    initial_state: descriptor.and_then(|d| d.initial.clone()),
                    dynamic: policy.dynamic,
                    parameter_owner: None,
                    hidden: resource.hidden(local),
                    attributes: resource
                        .owners
                        .get(&local)
                        .map_or_else(BTreeMap::new, |owner| {
                            owner
                                .attributes
                                .iter()
                                .map(|attribute| {
                                    (
                                        resource.attribute_types[attribute.kind as usize]
                                            .as_ref()
                                            .unwrap()
                                            .name
                                            .clone(),
                                        attribute.parameter.map(|id| mapping[id as usize]),
                                    )
                                })
                                .collect()
                        }),
                    properties: BTreeMap::new(),
                },
            );
        }
        for (index, table) in &resource.tables {
            let table_id = mapping[*index as usize];
            let mut table = table.clone();
            for row in &mut table.rows {
                for cell in row {
                    if let Cell::Object(Some(id)) | Cell::Parameter(Some(id)) = cell {
                        *id = mapping[*id as usize];
                    }
                    // CKDataArray::PostLoad claims loaded parameters without
                    // an owner so a subsequent reset frees only owned cells.
                    if let Cell::Parameter(Some(id)) = cell
                        && let Some(parameter) = self.objects.get_mut(id)
                    {
                        parameter.parameter_owner.get_or_insert(table_id);
                    }
                }
            }
            self.tables.insert(table_id, table);
        }
        for id in initial_objects {
            self.save_initial(id, false)?;
        }
        self.resources.insert(
            key.into(),
            LoadedResource {
                source: resource,
                mapping,
                message_mapping,
            },
        );
        Ok(())
    }
    pub fn resolve(&self, resource: &str, local: u32) -> Result<u32> {
        self.resources
            .get(resource)
            .and_then(|r| r.mapping.get(local as usize))
            .copied()
            .filter(|&id| id != 0)
            .ok_or_else(|| Error(format!("unresolved object {resource}:{local}")))
    }
    pub(crate) fn bind_structured_parameters(
        &mut self,
        key: &str,
        parameters: &crate::parameters::ParameterContext,
    ) -> Result<()> {
        let instance = &self.resources[key];
        let mut pending = Vec::new();
        for (slot, object) in instance.source.document.objects.iter().enumerate() {
            let id = instance.mapping[slot];
            if id != 0
                && let Some(mut structure) = Structure::decode(object)?
            {
                for (_, value, file_relative) in &mut structure.members {
                    if *file_relative && let StoredValue::Object(referential) = &mut value.stored {
                        *referential = referential
                            .and_then(|id| instance.mapping.get(id as usize).copied())
                            .filter(|&id| id != 0);
                    }
                }
                pending.push((id, structure, self.object(id)?.dynamic));
            }
        }
        // CKFile creates the file slots before loading parameters.
        // CKStructCreator then creates their live CKParameterOut members
        // (CK2.dll 0x24032b74–0x24032bb0).
        for (parent, structure, dynamic) in pending {
            let mut members = Vec::with_capacity(structure.members.len());
            for (name, value, _) in structure.members {
                let member = self.create(3, name.to_vec(), key, dynamic)?;
                parameters.insert(member, value)?;
                members.push(Some(member));
            }
            let value = Value::objects(structure.guid, members.iter().copied());
            if parameters.contains(parent) {
                parameters.write(parent, value)?;
            } else {
                parameters.insert(parent, value)?;
            }
            self.structured_parameters.insert(parent, members);
        }
        Ok(())
    }

    pub(crate) fn include_structured_members(&self, ids: &mut std::collections::BTreeSet<u32>) {
        let children = ids
            .iter()
            .filter_map(|id| self.structured_parameters.get(id))
            .flat_map(|members| members.iter().flatten().copied())
            .collect::<Vec<_>>();
        ids.extend(children);
    }
    pub fn find(&self, resource: &str, name: &[u8], class: u32) -> Result<u32> {
        let resource = self
            .resources
            .get(resource)
            .ok_or_else(|| Error("resource not loaded".into()))?;
        let local = resource.source.find(name, class)?;
        Ok(resource.mapping[local as usize])
    }
    pub fn object(&self, id: u32) -> Result<&ContextObject> {
        self.objects
            .get(&id)
            .ok_or_else(|| Error(format!("unknown runtime object {id}")))
    }
    pub fn object_mut(&mut self, id: u32) -> Result<&mut ContextObject> {
        // Data-array metadata can affect resolved query bindings. Cell and
        // schema edits use `tables` and are validated separately by readers.
        if self.objects.get(&id).is_some_and(|o| o.class == 52) {
            self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
        }
        self.objects
            .get_mut(&id)
            .ok_or_else(|| Error(format!("unknown runtime object {id}")))
    }
    pub fn create(
        &mut self,
        class: u32,
        name: Vec<u8>,
        resource: &str,
        dynamic: bool,
    ) -> Result<u32> {
        self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
        self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
        let (id, ck_id) = self.object_ids.register()?;
        if class == 25 {
            self.sounds.insert(id, Default::default());
        }
        if crate::value::is_child_class(class, 27) {
            self.entities_2d.insert(
                id,
                super::assets::entity2d::Entity2d {
                    flags: 0,
                    rect: [0.0, 0.0, 1.0, 1.0],
                    source: [0.0, 0.0, 1.0, 1.0],
                    z_order: 0,
                    parent: None,
                    material: None,
                },
            );
        }

        let matrix = crate::value::is_child_class(class, 33).then(identity);
        self.objects.insert(
            id,
            ContextObject {
                id,
                ck_id,
                resource: resource.into(),
                local: u32::MAX,
                name,
                class,
                parent: None,
                matrix,
                initial: matrix,
                group: Vec::new(),
                scripts: Vec::new(),
                priority: 0,
                current_mesh: None,
                activity: 0x41,
                initial_state: None,
                dynamic,
                parameter_owner: None,
                hidden: false,
                attributes: BTreeMap::new(),
                properties: BTreeMap::new(),
            },
        );
        if class == 52 {
            self.tables.insert(
                id,
                Table {
                    columns: vec![],
                    rows: vec![],
                    order: 0,
                    column_index: 0,
                    key_column: -1,
                },
            );
        }
        Ok(id)
    }
    pub(crate) fn append_behavior_parameter(
        &mut self,
        owner: u32,
        id: u32,
        input: bool,
    ) -> Result<()> {
        self.object_mut(id)?.parameter_owner = Some(owner);
        let parameters = self.behavior_parameters.entry(owner).or_default();
        if input {
            parameters.inputs.push(Some(id));
        } else {
            parameters.locals.push(Some(id));
        }
        Ok(())
    }

    pub(crate) fn appended_behavior_input(&self, behavior: u32, index: usize) -> Option<u32> {
        self.behavior_parameters
            .get(&behavior)?
            .inputs
            .get(index)
            .copied()
            .flatten()
    }

    fn behavior_dependencies(&self, object: &ContextObject) -> impl Iterator<Item = u32> + '_ {
        let resource = &self.resources[&object.resource];
        let behavior = &resource.source.graph.behaviors[&object.local];
        let added = self.behavior_parameters.get(&object.id);
        behavior.owned_dependencies(
            |local| resource.mapping[local as usize],
            added.map_or(&[], |p| p.inputs.as_slice()),
            added.map_or(&[], |p| p.locals.as_slice()),
        )
    }

    pub fn delete(&mut self, ids: &BTreeSet<u32>) {
        let mut expanded = ids.clone();
        self.include_structured_members(&mut expanded);
        self.release_ck_ids(ids.iter().copied(), false, &mut BTreeSet::new());
        self.remove_deleted_objects(&expanded);
    }

    pub(crate) fn delete_scheduled(
        &mut self,
        destroyed: &BTreeSet<u32>,
        normal: Vec<u32>,
        reusable: Vec<u32>,
        dynamic: Vec<u32>,
    ) {
        let mut released = BTreeSet::new();
        // CKObjectManager::PostProcess (0x2400f435) finishes each flags
        // batch before moving to the next, then handles DeleteAllDynamicObjects.
        self.release_ck_ids(normal.into_iter(), false, &mut released);
        self.release_ck_ids(reusable.into_iter(), true, &mut released);
        self.release_ck_ids(dynamic.into_iter(), false, &mut released);
        self.remove_deleted_objects(destroyed);
    }

    fn release_ck_ids(
        &mut self,
        ids: impl Iterator<Item = u32>,
        force_reuse: bool,
        released: &mut BTreeSet<u32>,
    ) {
        let objects = &self.objects;
        let structured = &self.structured_parameters;
        self.object_ids.release_batch(
            ids.flat_map(|id| {
                std::iter::once(id)
                    .chain(structured.get(&id).into_iter().flatten().flatten().copied())
            })
            .filter(|&id| released.insert(id))
            .filter_map(|id| objects.get(&id))
            .map(|object| (object.ck_id, object.dynamic || force_reuse)),
        );
    }

    fn remove_deleted_objects(&mut self, ids: &BTreeSet<u32>) {
        self.structured_parameters.retain(|id, members| {
            for member in members {
                if member.is_some_and(|id| ids.contains(&id)) {
                    *member = None;
                }
            }
            !ids.contains(id)
        });
        self.behavior_parameters.retain(|owner, parameters| {
            for parameter in parameters.inputs.iter_mut().chain(&mut parameters.locals) {
                if parameter.is_some_and(|id| ids.contains(&id)) {
                    *parameter = None;
                }
            }
            !ids.contains(owner)
        });
        self.matrix_inverses
            .get_mut()
            .retain(|id, _| !ids.contains(id));
        self.local_matrices.retain(|id, _| !ids.contains(id));
        self.saved_mesh_bounds
            .get_mut()
            .retain(|id, _| !ids.contains(id));
        self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
        self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
        self.render_bindings.retain(|(key, node), binding| {
            !ids.contains(&binding.target)
                && self
                    .resources
                    .get(key)
                    .and_then(|r| r.mapping.get(*node as usize))
                    .is_none_or(|id| !ids.contains(id))
        });
        for value in self.environment.values_mut() {
            value.clear_deleted_objects(ids);
        }

        self.calculators.retain(|id, _| !ids.contains(id));
        self.extras.retain(|id, _| !ids.contains(id));
        self.live_initial.retain(|id, _| !ids.contains(id));
        self.animations.retain(|id, _| !ids.contains(id));
        self.entities_2d.retain(|id, _| !ids.contains(id));
        for entity in self.entities_2d.values_mut() {
            if entity.parent.is_some_and(|id| ids.contains(&id)) {
                entity.parent = None;
            }
            if entity.material.is_some_and(|id| ids.contains(&id)) {
                entity.material = None;
            }
        }

        self.emitters
            .retain(|id, e| !ids.contains(id) && !ids.contains(&e.owner));
        if self.point_emitter_mesh.is_some_and(|id| ids.contains(&id)) {
            self.point_emitter_mesh = None;
        }
        if self.planar_emitter_mesh.is_some_and(|id| ids.contains(&id)) {
            self.planar_emitter_mesh = None;
        }
        if self
            .spherical_emitter_mesh
            .is_some_and(|id| ids.contains(&id))
        {
            self.spherical_emitter_mesh = None;
        }
        self.generated_meshes.retain(|id, _| !ids.contains(id));
        self.sounds.retain(|id, _| !ids.contains(id));
        self.wave_timelines.retain(|id, _| !ids.contains(id));
        self.objects.retain(|id, _| !ids.contains(id));
        self.tables.retain(|id, _| !ids.contains(id));
        self.children.retain(|id, _| !ids.contains(id));
        for children in self.children.values_mut() {
            children.retain(|id| !ids.contains(id));
        }
        for object in self.objects.values_mut() {
            for value in object.properties.values_mut() {
                value.clear_deleted_objects(ids);
            }
            if object.parent.is_some_and(|id| ids.contains(&id)) {
                object.parent = None;
            }
            if object.current_mesh.is_some_and(|id| ids.contains(&id)) {
                object.current_mesh = None;
            }
            if object.parameter_owner.is_some_and(|id| ids.contains(&id)) {
                object.parameter_owner = None;
            }
            object.group.retain(|id| !ids.contains(id));
            object.scripts.retain(|id| !ids.contains(id));
            for parameter in object.attributes.values_mut() {
                if parameter.is_some_and(|id| ids.contains(&id)) {
                    *parameter = None;
                }
            }
        }
        for table in self.tables.values_mut() {
            for cell in table.rows.iter_mut().flatten() {
                match cell {
                    Cell::Object(id) | Cell::Parameter(id)
                        if id.is_some_and(|id| ids.contains(&id)) =>
                    {
                        *id = None;
                    }
                    _ => (),
                }
            }
        }
    }
    /// Mandatory ownership dependencies are deleted even with CK_DEPENDENCIES_NONE.
    pub fn deletion_set(&self, target: u32, full: bool) -> Result<std::collections::BTreeSet<u32>> {
        use crate::assets::lifecycle::Dependencies;
        let policy = if full {
            Dependencies::Full
        } else {
            Dependencies::None
        };
        Ok(self.deletion_order(target, &policy)?.into_iter().collect())
    }
    pub(crate) fn deletion_order(
        &self,
        target: u32,
        policy: &crate::assets::lifecycle::Dependencies,
    ) -> Result<Vec<u32>> {
        let mut result = Vec::new();
        let mut visited = BTreeSet::new();
        let mut pending = vec![(target, false)];
        let mut dependencies = Vec::new();
        while let Some((id, parent_dynamic)) = pending.pop() {
            let object = self.object(id)?;
            // CKObject::PrepareDependencies checks the parent before recording the ID.
            if (parent_dynamic && !object.dynamic) || !visited.insert(id) {
                continue;
            }
            result.push(id);
            dependencies.extend(&object.scripts);
            dependencies.extend(object.attributes.values().flatten());
            if let Some(members) = self.structured_parameters.get(&id) {
                dependencies.extend(members.iter().flatten());
            }
            if object.class == 23 && policy.mask(23) & 1 != 0 {
                dependencies.extend(object.group.iter().copied().filter(|member| {
                    self.objects.get(member).is_some_and(|object| {
                        !crate::value::is_child_class(object.class, 10)
                            && !crate::value::is_child_class(object.class, 21)
                    })
                }));
            }
            if crate::value::is_child_class(object.class, 33) && policy.mask(33) & 1 != 0 {
                dependencies.extend(object.current_mesh);
            }
            if crate::value::is_child_class(object.class, 33) && policy.mask(33) & 2 != 0 {
                dependencies.extend(self.children.get(&id).into_iter().flatten());
            }
            let animations = policy.mask(33) & 4 != 0;
            if (object.class == 30 || animations && crate::value::is_child_class(object.class, 33))
                && let Some(resource) = self.resources.get(&object.resource)
            {
                dependencies.extend(
                    resource
                        .source
                        .render_deletion_dependencies(object.local, animations)?
                        .into_iter()
                        .filter_map(|local| resource.mapping.get(local as usize).copied())
                        .filter(|id| self.objects.contains_key(id)),
                );
            }
            if object.class == 8 {
                dependencies.extend(self.behavior_dependencies(object));
            }
            if let Some(table) = self.tables.get(&id) {
                dependencies.extend(table.rows.iter().flatten().filter_map(|c| match c {
                    Cell::Parameter(Some(id)) => Some(*id),
                    Cell::Object(Some(id)) if policy.mask(52) & 1 != 0 => Some(*id),
                    _ => None,
                }));
            }
            pending.extend(dependencies.drain(..).rev().map(|id| (id, object.dynamic)));
        }
        Ok(result)
    }
    pub(crate) fn insert_group_member(&mut self, group: u32, member: u32) -> Result<()> {
        let members = &mut self.object_mut(group)?.group;
        if !members.contains(&member) {
            members.push(member);
        }
        Ok(())
    }

    pub fn children(&self, id: u32) -> Result<&[u32]> {
        self.object(id)?;
        Ok(self.children.get(&id).map(Vec::as_slice).unwrap_or(&[]))
    }
    pub fn descendants(&self, id: u32) -> Result<Vec<u32>> {
        self.object(id)?;
        let mut all = Vec::new();
        let mut pending = vec![id];
        while let Some(parent) = pending.pop() {
            for &child in self.children.get(&parent).into_iter().flatten() {
                if child == id || all.contains(&child) {
                    return Err(Error("cyclic entity hierarchy".into()));
                }
                all.push(child);
                pending.push(child);
            }
        }
        Ok(all)
    }
    pub(crate) fn set_visibility(&mut self, id: u32, visible: bool, hierarchy: bool) -> Result<()> {
        let mut pending = vec![(id, hierarchy)];
        let mut visited = std::collections::BTreeSet::new();
        while let Some((id, hierarchy)) = pending.pop() {
            if !visited.insert((id, hierarchy)) {
                continue;
            }
            let object = self.object_mut(id)?;
            object.hidden = !visible;
            // CKGroup::Show forwards to all members even when the block's
            // Hierarchy parameter is off.
            if object.class == 23 {
                pending.extend(object.group.iter().map(|&member| (member, false)));
            } else if hierarchy {
                if self.entities_2d.contains_key(&id) {
                    pending.extend(
                        self.entities_2d
                            .iter()
                            .filter(|(_, child)| child.parent == Some(id))
                            .map(|(&child, _)| (child, true)),
                    );
                } else {
                    pending.extend(self.children(id)?.iter().map(|&child| (child, true)));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn sample_keyboard(&mut self, held: [u64; 4]) {
        let previous = std::mem::replace(&mut self.held_keys, held);
        self.pressed_keys = std::array::from_fn(|word| held[word] & !previous[word]);
        // The input frames carry bitsets. Use scan-code order when several
        // events arrive in the same frame, including release events.
        self.first_buffered_key_press = previous
            .into_iter()
            .zip(held)
            .enumerate()
            .find(|(_, (before, after))| before != after)
            .and_then(|(word, (before, after))| {
                let bit = (before ^ after).trailing_zeros() as u8;
                (after & (1 << bit) != 0).then_some(word as u8 * 64 + bit)
            });
    }
    pub fn objects(&self) -> impl Iterator<Item = &ContextObject> {
        self.objects.values()
    }
    /// Scene membership and data-array metadata revision for cached lookups.
    /// Matrix, physics and data-array cell updates do not invalidate bindings.
    pub fn data_array_binding_revision(&self) -> u64 {
        self.data_array_binding_revision
    }
    pub fn rect_2d(&self, id: u32) -> Result<[f32; 4]> {
        fn rect(
            scene: &SceneContext,
            id: u32,
            seen: &mut std::collections::BTreeSet<u32>,
        ) -> Result<[f32; 4]> {
            if !seen.insert(id) {
                return Err(Error("cyclic 2D hierarchy".into()));
            }
            let e = scene
                .entities_2d
                .get(&id)
                .ok_or_else(|| Error("target is not 2D entity".into()))?;
            let o = scene.object(id)?;
            let mut bounds = e.rect;
            if let Some(value) = o.properties.get("position_2d") {
                let v = value.float_values()?;
                bounds = [
                    v[0],
                    v[1],
                    v[0] + bounds[2] - bounds[0],
                    v[1] + bounds[3] - bounds[1],
                ];
            }
            if let Some(value) = o.properties.get("size_2d") {
                let v = value.float_values()?;
                bounds[2] = bounds[0] + v[0];
                bounds[3] = bounds[1] + v[1];
            }
            let homogeneous = o
                .properties
                .get("homogeneous_coordinates")
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(e.flags & 0x200 != 0);
            if homogeneous {
                let parent = if let Some(parent) = e.parent {
                    rect(scene, parent, seen)?
                } else {
                    let mode = usize::try_from(scene.system.current_driver)
                        .ok()
                        .and_then(|i| scene.system.drivers.get(i))
                        .and_then(|d| {
                            usize::try_from(scene.system.current_mode)
                                .ok()
                                .and_then(|i| d.modes.get(i))
                        })
                        .ok_or_else(|| Error("no active display mode".into()))?;
                    [0.0, 0.0, mode.width as f32, mode.height as f32]
                };
                for (i, value) in bounds.iter_mut().enumerate() {
                    let k = i % 2;
                    *value = parent[k] + *value * (parent[k + 2] - parent[k]);
                }
            }
            Ok(bounds)
        }
        rect(self, id, &mut Default::default())
    }
    pub fn visible_2d(&self, id: u32) -> Result<bool> {
        let mut current = Some(id);
        let mut seen = std::collections::BTreeSet::new();
        let mut visible = true;
        while let Some(id) = current {
            if !seen.insert(id) {
                return Err(Error("cyclic 2D hierarchy".into()));
            }
            visible &= !self.object(id)?.hidden;
            current = self.entities_2d.get(&id).and_then(|e| e.parent);
        }
        Ok(visible)
    }
    pub fn pick_2d(&self, position: [f32; 2]) -> Result<Option<u32>> {
        let mut candidates = Vec::new();
        for (&id, e) in &self.entities_2d {
            if e.flags & 0x80 != 0 {
                continue;
            }
            if !self.visible_2d(id)? {
                continue;
            }
            let rect = self.rect_2d(id)?;
            if position[0] >= rect[0]
                && position[0] <= rect[2]
                && position[1] >= rect[1]
                && position[1] <= rect[3]
            {
                candidates.push((e.flags & 0x40 == 0, e.z_order, id));
            }
        }
        Ok(candidates.into_iter().max().map(|(_, _, id)| id))
    }
    /// CKContext's name lookup returns the first registered compatible object.
    pub fn find_global(&self, name: &[u8], class: u32) -> Option<u32> {
        let key = (name.to_vec(), class);
        if let Some(result) = self.object_lookup().names.get(&key) {
            return *result;
        }
        let result = self
            .objects
            .values()
            .find(|o| o.name == name && crate::value::is_child_class(o.class, class))
            .map(|o| o.id);
        self.object_lookup.borrow_mut().names.insert(key, result);
        result
    }
    pub(crate) fn activation_layout_revision(&self) -> u64 {
        self.object_lookup_revision
    }

    pub fn script_owner(&self, script: u32) -> Option<u32> {
        self.object_lookup().scripts.get(&script).copied()
    }
    fn object_lookup(&self) -> Ref<'_, ObjectLookup> {
        if self.object_lookup.borrow().revision != Some(self.object_lookup_revision) {
            let mut lookup = self.object_lookup.borrow_mut();
            lookup.names.clear();
            lookup.scripts.clear();
            // BTreeMap identity order preserves CK's first-match behavior.
            // Loads, copies, creates, deletes and SetName invalidate the index;
            // per-frame matrices, visibility and parameter values do not.
            for object in self.objects.values() {
                for &script in &object.scripts {
                    lookup.scripts.entry(script).or_insert(object.id);
                }
            }
            lookup.revision = Some(self.object_lookup_revision);
        }
        self.object_lookup.borrow()
    }
    pub fn behavior_owner(&self, key: &str, node: u32) -> Result<u32> {
        let resource = self
            .resources
            .get(key)
            .ok_or_else(|| Error("resource not loaded".into()))?;
        if let Some(owner) = resource.source.indexed_owner(node) {
            return owner
                .map(|id| resource.mapping[id as usize])
                .ok_or_else(|| Error(format!("behavior {key}:{node} has no owner")));
        }
        let mut root = node;
        while let Some((&parent, _)) = resource
            .source
            .graph
            .behaviors
            .iter()
            .find(|(_, b)| b.children.contains(&root))
        {
            root = parent;
        }
        resource
            .source
            .owners
            .iter()
            .find(|(_, owner)| owner.scripts.contains(&root))
            .map(|(&id, _)| resource.mapping[id as usize])
            .ok_or_else(|| Error(format!("behavior {key}:{node} has no owner")))
    }
    pub fn set_name(&mut self, id: u32, name: Vec<u8>) -> Result<()> {
        self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
        self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
        self.objects
            .get_mut(&id)
            .ok_or_else(|| Error("unknown object".into()))?
            .name = name;
        Ok(())
    }
    pub fn add_to_group(&mut self, group: u32, id: u32) -> Result<()> {
        self.object(id)?;
        let g = self
            .objects
            .get_mut(&group)
            .ok_or_else(|| Error("unknown group".into()))?;
        if g.class != 23 {
            return Err(Error("object is not a group".into()));
        }
        if !g.group.contains(&id) {
            g.group.push(id);
        }
        Ok(())
    }
    pub fn remove_from_group(&mut self, group: u32, id: u32) -> Result<()> {
        let g = self
            .objects
            .get_mut(&group)
            .ok_or_else(|| Error("unknown group".into()))?;
        if g.class != 23 {
            return Err(Error("object is not a group".into()));
        }
        g.group.retain(|i| *i != id);
        Ok(())
    }
    pub fn mesh(&self, id: u32) -> Result<(&super::assets::geometry::Mesh, &[u32])> {
        if let Some((mesh, map)) = self.generated_meshes.get(&id) {
            return Ok((mesh, map));
        }
        let object = self.object(id)?;
        let resource = &self.resources[&object.resource];
        let mesh = resource
            .source
            .meshes
            .get(&object.local)
            .ok_or_else(|| Error("object is not a mesh".into()))?;
        Ok((mesh, &resource.mapping))
    }
    /// Saved vertices transformed by the live world matrix. Empty meshes use
    /// the engine's zero-sized box at the entity origin.
    pub fn bounding_box(&self, id: u32, local: bool) -> Result<[f32; 6]> {
        let object = self.object(id)?;
        let matrix = object
            .matrix
            .ok_or_else(|| Error("object has no entity transform".into()))?;
        self.mesh_bounding_box(object.current_mesh, matrix, local)
    }

    fn mesh_bounding_box(
        &self,
        mesh: Option<u32>,
        matrix: Matrix,
        local: bool,
    ) -> Result<[f32; 6]> {
        // BoxBoxIntersection uses each entity's live pose and its local mesh
        // bounds. Saved vertices are immutable; generated meshes can change
        // in place, including when they replace a saved mesh's geometry.
        let cached = mesh.filter(|id| local && !self.generated_meshes.contains_key(id));
        if let Some(id) = cached
            && let Some(bounds) = self.saved_mesh_bounds.borrow().get(&id)
        {
            return Ok(*bounds);
        }
        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        if let Some(mesh) = mesh {
            for &p in &self.mesh(mesh)?.0.positions {
                let p = if local { p } else { point(matrix, p) };
                for i in 0..3 {
                    min[i] = min[i].min(p[i]);
                    max[i] = max[i].max(p[i]);
                }
            }
        }
        if min[0] == f32::INFINITY {
            min = if local {
                [0.0; 3]
            } else {
                matrix[3][..3].try_into().unwrap()
            };
            max = min;
        }
        let bounds = [max[0], max[1], max[2], min[0], min[1], min[2]];
        if let Some(id) = cached {
            self.saved_mesh_bounds.borrow_mut().insert(id, bounds);
        }
        Ok(bounds)
    }
    pub fn set_parent(&mut self, id: u32, parent: Option<u32>) -> Result<()> {
        self.matrix(id)?;
        if self.object(id)?.parent == parent {
            return Ok(());
        }
        let mut ancestor = parent;
        let mut seen = std::collections::BTreeSet::new();
        while let Some(p) = ancestor {
            if p == id || !seen.insert(p) {
                return Err(Error("cyclic entity hierarchy".into()));
            }
            self.matrix(p)?;
            ancestor = self.object(p)?.parent;
        }
        if let Some(old) = self.object(id)?.parent
            && let Some(children) = self.children.get_mut(&old)
        {
            children.retain(|c| *c != id);
        }
        self.objects.get_mut(&id).unwrap().parent = parent;
        self.local_matrices.remove(&id);
        self.cache_local_matrix(id)?;
        if let Some(parent) = parent {
            let children = self.children.entry(parent).or_default();
            children.push(id);
        }
        Ok(())
    }
    pub fn matrix(&self, id: u32) -> Result<Matrix> {
        self.object(id)?
            .matrix
            .ok_or_else(|| Error("object has no entity transform".into()))
    }
    pub fn camera(&self, id: u32) -> Result<Option<super::assets::appearance::Camera>> {
        let object = self.object(id)?;
        let Some(resource) = self.resources.get(&object.resource) else {
            return Ok(None);
        };
        let Some(mut camera) = resource.source.camera(object.local)? else {
            return Ok(None);
        };
        if let Some(value) = object.properties.get("camera_near") {
            camera.near = value.float()?;
        }
        if let Some(value) = object.properties.get("camera_far") {
            camera.far = value.float()?;
        }
        Ok(Some(camera))
    }

    pub fn camera_target(&self, id: u32) -> Result<Option<u32>> {
        let object = self.object(id)?;
        let Some(resource) = self.resources.get(&object.resource) else {
            return Ok(None);
        };
        Ok(resource
            .source
            .camera_target(object.local)?
            .and_then(|slot| resource.mapping.get(slot as usize).copied())
            .filter(|&target| self.objects.contains_key(&target)))
    }

    pub(crate) fn cached_matrix_inverse(&self, id: u32, matrix: Matrix) -> Result<Matrix> {
        let mut inverses = self.matrix_inverses.borrow_mut();
        if let Some((previous, inverse)) = inverses.get(&id)
            && previous
                .iter()
                .flatten()
                .zip(matrix.iter().flatten())
                .all(|(a, b)| a.to_bits() == b.to_bits())
        {
            return Ok(*inverse);
        }
        let inverted = inverse(matrix)?;
        inverses.insert(id, (matrix, inverted));
        Ok(inverted)
    }
    pub fn local_matrix(&self, id: u32) -> Result<Matrix> {
        if let Some(matrix) = self.local_matrices.get(&id) {
            return Ok(*matrix);
        }
        let matrix = self.matrix(id)?;
        Ok(if let Some(parent) = self.object(id)?.parent {
            multiply(matrix, inverse(self.matrix(parent)?)?)
        } else {
            matrix
        })
    }
    fn cache_local_matrix(&mut self, id: u32) -> Result<Option<Matrix>> {
        if let Some(matrix) = self.local_matrices.get(&id) {
            return Ok(Some(*matrix));
        }
        let Some(matrix) = self.object(id)?.matrix else {
            return Ok(None);
        };
        let local = if let Some(parent) = self.object(id)?.parent {
            multiply(matrix, inverse(self.matrix(parent)?)?)
        } else {
            matrix
        };
        self.local_matrices.insert(id, local);
        Ok(Some(local))
    }
    pub fn set_matrix(&mut self, id: u32, matrix: Matrix, hierarchy: bool) -> Result<()> {
        self.set_matrix_with_parent_frame(id, matrix, hierarchy, None)
    }

    /// Move a point reward in the renderer-free particle mode. The world
    /// position is still live for pickup and observation. Local transforms
    /// are recovered lazily if a caller later uses an authored scene write.
    pub(crate) fn move_reward_satellite(
        &mut self,
        id: u32,
        update: impl FnOnce([f32; 3]) -> [f32; 3],
    ) -> Result<()> {
        let matrix = self
            .object_mut(id)?
            .matrix
            .as_mut()
            .ok_or_else(|| Error("object has no entity transform".into()))?;
        let position = update(matrix[3][..3].try_into().unwrap());
        if position.iter().any(|v| !v.is_finite()) {
            return Err(Error("non-finite entity transform".into()));
        }
        matrix[3][..3].copy_from_slice(&position);
        self.local_matrices.remove(&id);
        Ok(())
    }

    pub(crate) fn cache_reward_children(&mut self, id: u32) -> Result<bool> {
        let descendants = self.descendants(id)?;
        for &child in &descendants {
            let object = self.object(child)?;
            if object.current_mesh.is_some()
                || !object.scripts.iter().all(|&script| {
                    let Ok(script) = self.object(script) else {
                        return false;
                    };
                    let source = &self.resources[&script.resource].source;
                    let Some(graph) = source.graph.behaviors.get(&script.local) else {
                        return false;
                    };
                    let [node] = graph.children.as_slice() else {
                        return false;
                    };
                    source.effect(*node)
                        == Some(ballance_runtime::effect::Effect::TimedependentPointParticlesystem)
                })
            {
                return Ok(false);
            }
        }
        for child in descendants {
            self.cache_local_matrix(child)?;
        }
        Ok(true)
    }

    /// Reuse an inverse from the same live parent frame when moving siblings.
    pub(crate) fn set_matrix_with_parent_frame(
        &mut self,
        id: u32,
        matrix: Matrix,
        hierarchy: bool,
        parent_frame: Option<(u32, &Matrix, &Matrix)>,
    ) -> Result<()> {
        if matrix.iter().flatten().any(|v| !v.is_finite()) {
            return Err(Error("non-finite entity transform".into()));
        }
        let object = self
            .objects
            .get_mut(&id)
            .ok_or_else(|| Error(format!("unknown runtime object {id}")))?;
        if object.matrix.is_none() {
            return Err(Error("object has no entity transform".into()));
        }
        let parent = object.parent;
        let has_children = self
            .children
            .get(&id)
            .is_some_and(|children| !children.is_empty());
        if parent.is_none() && !has_children {
            // A root leaf's local frame is its world frame. A later reparent
            // or child attachment can recover the frame from the live pose.
            object.matrix = Some(matrix);
            self.local_matrices.remove(&id);
            return Ok(());
        }
        if has_children {
            // Take uncached local frames before mutating their parent world frame.
            for child in self.descendants(id)? {
                self.cache_local_matrix(child)?;
            }
        }
        let local = if let Some(parent) = parent {
            let world = self.matrix(parent)?;
            let inverse = match parent_frame {
                Some((bound, saved, inverse))
                    if bound == parent
                        && saved
                            .iter()
                            .flatten()
                            .zip(world.iter().flatten())
                            .all(|(a, b)| a.to_bits() == b.to_bits()) =>
                {
                    *inverse
                }
                _ => self.cached_matrix_inverse(parent, world)?,
            };
            multiply(matrix, inverse)
        } else {
            matrix
        };
        self.local_matrices.insert(id, local);
        self.objects.get_mut(&id).unwrap().matrix = Some(matrix);
        if !has_children {
            return Ok(());
        }
        if hierarchy {
            let mut queue = vec![id];
            while let Some(parent) = queue.pop() {
                let current = self.matrix(parent)?;
                for child in self.children.get(&parent).cloned().unwrap_or_default() {
                    if let Some(local) = self.local_matrices.get(&child).copied() {
                        self.objects.get_mut(&child).unwrap().matrix =
                            Some(multiply(local, current));
                        queue.push(child);
                    }
                }
            }
        } else {
            let children = self.children.get(&id).cloned().unwrap_or_default();
            if !children.is_empty() {
                let current_inverse = inverse(matrix)?;
                for child in children {
                    if let Some(world) = self.object(child)?.matrix {
                        self.local_matrices
                            .insert(child, multiply(world, current_inverse));
                    }
                }
            }
        }
        Ok(())
    }
    pub fn restore(&mut self, id: u32, hierarchy: bool) -> Result<()> {
        let m = self
            .object(id)?
            .initial
            .ok_or_else(|| Error("entity has no initial condition".into()))?;
        self.set_matrix(id, m, hierarchy)
    }
    pub fn save_initial(&mut self, id: u32, hierarchy: bool) -> Result<()> {
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            let object = self.object(id)?.clone();
            if hierarchy && crate::value::is_child_class(object.class, 33) {
                pending.extend(self.children.get(&id).into_iter().flatten());
            }
            let local_matrix = self.cache_local_matrix(id)?;
            self.live_initial.insert(
                id,
                LiveInitialState {
                    local_matrix,
                    object,
                    table: self.tables.get(&id).cloned(),
                    sound: self.sounds.get(&id).cloned(),
                    wave_timeline: self.wave_timelines.get(&id).copied(),
                    entity_2d: self.entities_2d.get(&id).cloned(),
                },
            );
        }
        Ok(())
    }
    pub fn restore_initial(&mut self, id: u32) -> Result<()> {
        if let Some(saved) = self.live_initial.get(&id).cloned() {
            let current = self.object(id)?;
            if current.name != saved.object.name || current.scripts != saved.object.scripts {
                self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
            }
            if self.object(id)?.matrix.is_some() {
                self.set_parent(id, saved.object.parent)?;
            }
            let active = self.object(id)?.activity;
            self.objects.insert(id, saved.object);
            self.local_matrices.remove(&id);
            if let Some(matrix) = saved.local_matrix {
                self.local_matrices.insert(id, matrix);
            }
            self.object_mut(id)?.activity = active;
            if let Some(table) = saved.table {
                self.tables.insert(id, table);
            }
            if let Some(sound) = saved.sound {
                self.sounds.insert(id, sound);
            }
            if let Some(timeline) = saved.wave_timeline {
                self.wave_timelines.insert(id, timeline);
            } else {
                self.wave_timelines.remove(&id);
            }
            if let Some(entity) = saved.entity_2d {
                self.entities_2d.insert(id, entity);
            }
            return Ok(());
        }
        let object = self.object(id)?.clone();
        let resource = &self.resources[&object.resource];
        let Some(initial) = resource
            .source
            .initial(object.local, object.initial_state.as_ref())?
        else {
            return Ok(());
        };
        let remap = |id: u32, relative: bool| -> Result<u32> {
            if relative {
                return resource
                    .mapping
                    .get(id as usize)
                    .copied()
                    .ok_or_else(|| Error("initial reference outside resource".into()));
            }
            Ok(resource
                .source
                .document
                .objects
                .iter()
                .position(|object| object.saved_id == id)
                .map_or(id, |index| resource.mapping[index]))
        };
        match initial {
            Initial::Table(mut table, relative) => {
                for cell in table.rows.iter_mut().flatten() {
                    if let Cell::Object(Some(id)) | Cell::Parameter(Some(id)) = cell {
                        *id = remap(*id, relative)?;
                    }
                }
                self.tables.insert(id, table);
            }
            Initial::Overlay(mut overlay, relative, hidden) => {
                overlay.parent = overlay.parent.map(|id| remap(id, relative)).transpose()?;
                overlay.material = overlay.material.map(|id| remap(id, relative)).transpose()?;
                self.entities_2d.insert(id, overlay);
                let object = self.object_mut(id)?;
                for property in ["position_2d", "size_2d", "homogeneous_coordinates"] {
                    object.properties.remove(property);
                }
                object.hidden = hidden;
            }
            Initial::Matrix(matrix) => self.set_matrix(id, matrix, false)?,
            Initial::Unavailable(error) => return Err(Error(error)),
        }
        Ok(())
    }
    pub fn executor(&self, key: &str) -> Result<Executor<'static>> {
        let r = self
            .resources
            .get(key)
            .ok_or_else(|| Error("resource not loaded".into()))?;
        let mut e = Executor::shared(r.source.clone(), 80_000)?;
        e.parameters_mut()?.remap_objects(&r.mapping)?;
        e.parameters_mut()?
            .remap_manager(super::assets::scene::MESSAGE_MANAGER, &r.message_mapping)?;
        let parents = r.source.execution.is_none().then(|| {
            r.source
                .graph
                .behaviors
                .iter()
                .flat_map(|(&id, b)| b.children.iter().map(move |&child| (child, id)))
                .collect::<BTreeMap<u32, u32>>()
        });
        for (&node, behavior) in &r.source.graph.behaviors {
            let local_owner = r.source.parameter_owner(node).unwrap_or_else(|| {
                let parents = parents.as_ref().expect("source behavior bindings");
                let mut root = node;
                while let Some(&parent) = parents.get(&root) {
                    root = parent;
                }
                r.source
                    .owners
                    .iter()
                    .find(|(_, owner)| owner.scripts.contains(&root))
                    .map(|(&id, _)| id)
            });
            let owner = local_owner.map(|id| r.mapping[id as usize]);
            for &local in &behavior.local_parameters {
                if matches!(
                    r.source.parameters.entries[&local],
                    super::assets::parameter::Parameter::Owner
                ) {
                    let class = owner.map(|id| self.objects[&id].class).unwrap_or(19);
                    let guid =
                        crate::value::type_for_class(class).unwrap_or([0x71d80779, 0x402f42f3]);
                    e.parameters_mut()?
                        .bind_owner(local, super::assets::parameter::Value::object(guid, owner))?;
                }
            }
        }
        Ok(e)
    }
}
