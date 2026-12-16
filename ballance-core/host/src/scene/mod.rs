//! Resource namespaces and live object identity for the headless context.
//! Saved parameter/graph indices stay scoped to their resource. Only object
//! values are remapped to context IDs, including each copied module instance.
use crate::assets::{
    parameter::{StoredValue, Value},
    scene::{Initial, SceneResource},
    table::{Cell, Table},
};
use crate::{Error, Result};
use std::cell::{Ref, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_LAYOUT_EPOCH: AtomicU64 = AtomicU64::new(1);
static NEXT_RESOURCES_EPOCH: AtomicU64 = AtomicU64::new(1);

fn next_layout_epoch() -> u64 {
    NEXT_LAYOUT_EPOCH.fetch_add(1, Ordering::Relaxed)
}

fn next_resources_epoch() -> u64 {
    NEXT_RESOURCES_EPOCH.fetch_add(1, Ordering::Relaxed)
}
/// Inspection never grants access to the context's mutable borrow.
#[derive(Clone, Copy)]
pub struct WorldView<'a>(&'a RefCell<SceneContext>);

impl<'a> WorldView<'a> {
    pub fn new(scene: &'a RefCell<SceneContext>) -> Self {
        Self(scene)
    }
    pub fn borrow(self) -> Ref<'a, SceneContext> {
        self.0.borrow()
    }
}

/// Only execution hooks and exclusive editors can open a mutable scene.
/// Dropping the guard covers direct field writes by compatibility clients.
#[derive(Clone, Copy)]
pub struct FrameScene<'a>(&'a RefCell<SceneContext>);

impl<'a> FrameScene<'a> {
    pub fn new(scene: &'a RefCell<SceneContext>) -> Self {
        Self(scene)
    }
    pub fn borrow(self) -> Ref<'a, SceneContext> {
        self.0.borrow()
    }
    /// Run a deferred load hook at a frame boundary. As with SceneEdit,
    /// a partial edit can invalidate layout caches even if the hook fails.
    pub fn edit_resource(
        self,
        resource: &str,
        parameters: &parameters::ParameterGraph,
        edit: impl FnOnce(&crate::host::RuntimeContext<'_>) -> Result<()>,
    ) -> Result<()> {
        let result = edit(&crate::host::RuntimeContext {
            resource,
            scene: self.0,
            parameters,
        });
        self.0.borrow_mut().invalidate_layout();
        result
    }
    pub fn borrow_mut(self) -> SceneEdit<'a> {
        SceneEdit(self.0.borrow_mut())
    }
}

pub struct SceneEdit<'a>(std::cell::RefMut<'a, SceneContext>);
impl std::ops::Deref for SceneEdit<'_> {
    type Target = SceneContext;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for SceneEdit<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
impl Drop for SceneEdit<'_> {
    fn drop(&mut self) {
        self.0.invalidate_layout();
    }
}

/// Exclusive frame-boundary edits for the desktop menu and compatibility tools.
/// A change can affect several indices even when the object count stays constant.
pub struct WorldEdit<'a> {
    pub scene: SceneEdit<'a>,
    pub parameters: &'a parameters::ParameterGraph,
}
impl<'a> WorldEdit<'a> {
    pub fn new(
        scene: &'a RefCell<SceneContext>,
        parameters: &'a parameters::ParameterGraph,
    ) -> Self {
        Self {
            scene: FrameScene::new(scene).borrow_mut(),
            parameters,
        }
    }
}

pub type SharedScene = Rc<RefCell<SceneContext>>;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recipient {
    Single(u32),
    Group(u32),
    Broadcast(u32),
}
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    pub kind: Vec<u8>,
    pub sender: Option<u32>,
    pub recipient: Recipient,
    pub values: Vec<Value>,
}

pub mod cow;
pub mod database;
pub mod media;
pub mod operation;
mod order;
pub mod parameters;
pub mod particles;
pub mod progress;
pub(crate) mod slots;
pub mod system;
pub mod table;
pub mod timing;
pub mod value;
pub use cow::{CowMap, CowVec};
pub use order::sort_objects;
use slots::Slots;
pub use table::TableMap;

pub type Matrix = [[f32; 4]; 4];
mod affine;
pub use affine::{
    inverse, multiply, orientation as orientation_matrix, rotation as rotation_matrix,
    rotation_from_unit_axis, sse_rotation, update_inverse_origin,
};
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
    pub(crate) scripts: Vec<u32>,
    pub priority: i32,
    pub current_mesh: Option<u32>,
    pub activity: u32,
    pub dynamic: bool,
    /// CK owner of a live parameter, including cells owned by a data array.
    pub parameter_owner: Option<u32>,
    pub hidden: bool,
    pub attributes: BTreeMap<Vec<u8>, Option<u32>>,
    pub properties: BTreeMap<String, crate::assets::parameter::Value>,
}

impl ContextObject {
    pub fn scripts(&self) -> &[u32] {
        &self.scripts
    }

    /// Restore fields in place without reallocating unchanged Strings, Vecs, or BTrees.
    pub(crate) fn restore_from(&mut self, src: &Self) {
        self.id = src.id;
        self.ck_id = src.ck_id;
        if self.resource != src.resource {
            self.resource.clone_from(&src.resource);
        }
        self.local = src.local;
        if self.name != src.name {
            self.name.clone_from(&src.name);
        }
        self.class = src.class;
        self.parent = src.parent;
        self.matrix = src.matrix;
        self.initial = src.initial;
        if self.group != src.group {
            self.group.clone_from(&src.group);
        }
        if self.scripts != src.scripts {
            self.scripts.clone_from(&src.scripts);
        }
        self.priority = src.priority;
        self.current_mesh = src.current_mesh;
        self.activity = src.activity;
        self.dynamic = src.dynamic;
        self.parameter_owner = src.parameter_owner;
        self.hidden = src.hidden;
        if self.attributes != src.attributes {
            self.attributes.clone_from(&src.attributes);
        }
        if self.properties != src.properties {
            self.properties.clone_from(&src.properties);
        }
    }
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
    pub properties: BTreeMap<String, crate::assets::parameter::Value>,
}
/// A registered callback for an external renderer. Parameters remain live
/// context channels; text metrics are written by that renderer on Render,
/// never fabricated during Process in a headless session.
#[derive(Debug, Clone)]
pub struct RenderBinding {
    pub proportional_text: Option<bool>,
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
    sound: Option<crate::scene::media::Sound>,
    wave_timeline: Option<crate::scene::media::WaveTimeline>,
    entity_2d: Option<crate::assets::entity2d::Entity2d>,
}
#[derive(Clone, Debug, Default)]
struct ObjectLookup {
    revision: Option<u64>,
    by_name: std::collections::HashMap<Vec<u8>, Vec<(u32, u32)>>,
    scripts: std::collections::HashMap<u32, u32>,
}

impl ObjectLookup {
    fn find_exact(&self, name: &[u8], class: u32) -> Option<u32> {
        self.by_name
            .get(name)?
            .iter()
            .find_map(|&(id, kind)| (kind == class).then_some(id))
    }

    fn insert_object(&mut self, id: u32, class: u32, name: &[u8], scripts: &[u32]) {
        if let Some(entries) = self.by_name.get_mut(name) {
            let pos = entries.partition_point(|&(existing, _)| existing < id);
            if entries
                .get(pos)
                .is_some_and(|&(existing, _)| existing == id)
            {
                entries[pos] = (id, class);
            } else {
                entries.insert(pos, (id, class));
            }
        } else {
            self.by_name.insert(name.to_vec(), vec![(id, class)]);
        }
        for &script in scripts {
            self.scripts
                .entry(script)
                .and_modify(|owner| {
                    if id < *owner {
                        *owner = id;
                    }
                })
                .or_insert(id);
        }
    }

    fn remove_object(
        &mut self,
        id: u32,
        name: &[u8],
        scripts: &[u32],
        deleted: &BTreeSet<u32>,
    ) -> bool {
        if let Some(entries) = self.by_name.get_mut(name) {
            if let Ok(pos) = entries.binary_search_by_key(&id, |&(existing, _)| existing) {
                entries.remove(pos);
            }
            if entries.is_empty() {
                self.by_name.remove(name);
            }
        }
        self.scripts.remove(&id);
        for &script in scripts {
            if !deleted.contains(&script) {
                return false;
            }
            self.scripts.remove(&script);
        }
        true
    }

    fn rename_object(&mut self, id: u32, class: u32, old_name: &[u8], new_name: &[u8]) {
        if old_name == new_name {
            return;
        }
        if let Some(entries) = self.by_name.get_mut(old_name) {
            if let Ok(pos) = entries.binary_search_by_key(&id, |&(existing, _)| existing) {
                entries.remove(pos);
            }
            if entries.is_empty() {
                self.by_name.remove(old_name);
            }
        }
        if let Some(entries) = self.by_name.get_mut(new_name) {
            let pos = entries.partition_point(|&(existing, _)| existing < id);
            if entries
                .get(pos)
                .is_some_and(|&(existing, _)| existing == id)
            {
                entries[pos] = (id, class);
            } else {
                entries.insert(pos, (id, class));
            }
        } else {
            self.by_name.insert(new_name.to_vec(), vec![(id, class)]);
        }
    }
}
#[derive(Debug, Default, Clone)]
struct RuntimeBehaviorParameters {
    inputs: Vec<Option<u32>>,
    locals: Vec<Option<u32>>,
}

#[derive(Clone, Debug)]
pub struct SceneContext {
    pub resources: CowMap<String, LoadedResource>,
    objects: Slots<Arc<ContextObject>>,
    children: Slots<Vec<u32>>,
    local_matrices: Slots<Matrix>,
    // A translated inverse may differ from inverting the final matrix afresh.
    // Its per-axis rounding is part of the state, including at a checkpoint.
    translated_inverses: BTreeMap<u32, (Matrix, Matrix)>,
    matrix_inverses: RefCell<BTreeMap<u32, (Matrix, Matrix)>>,
    saved_mesh_bounds: RefCell<Slots<[f32; 6]>>,
    pub tables: TableMap,
    pub generated_meshes: CowMap<u32, (crate::assets::geometry::Mesh, Vec<u32>)>,
    pub messages: CowVec<Vec<u8>>,
    pub system: crate::scene::system::VirtualSystem,
    pub(crate) exit_requested: bool,
    pub database: crate::scene::database::DatabaseManager,
    pub timing: crate::scene::timing::TimeSettings,
    pub toolbox_timer: crate::scene::timing::ToolboxTimer,
    pub sounds: CowMap<u32, crate::scene::media::Sound>,
    pub(crate) wave_timelines: CowMap<u32, crate::scene::media::WaveTimeline>,
    pub(crate) wave_audio: bool,
    pub sound_instances: Vec<crate::scene::media::SoundInstance>,
    pub emitters: CowMap<u32, crate::scene::particles::Emitter>,
    pub(crate) particle_mode: crate::scene::particles::ParticleMode,
    pub point_emitter_mesh: Option<u32>,
    pub planar_emitter_mesh: Option<u32>,
    pub spherical_emitter_mesh: Option<u32>,

    pub mouse_position: [f32; 2],
    held_keys: [u64; 4],
    pub(crate) pressed_keys: [u64; 4],
    pub(crate) first_buffered_key_press: Option<u8>,
    pub entities_2d: CowMap<u32, crate::assets::entity2d::Entity2d>,
    pub animations: CowMap<u32, Arc<crate::assets::animation::Animation>>,
    pub environment: CowMap<String, crate::assets::parameter::Value>,
    pub diagnostics: Vec<(String, u32, Vec<u8>)>,
    pub fonts: CowVec<Font>,
    pub(crate) hud_render_bindings: bool,
    pub(crate) headless_presentation: bool,
    pub render_bindings: CowMap<(String, u32), RenderBinding>,
    live_initial: Arc<BTreeMap<u32, LiveInitialState>>,
    structured_parameters: Arc<BTreeMap<u32, Vec<Option<u32>>>>,
    behavior_parameters: Arc<BTreeMap<u32, RuntimeBehaviorParameters>>,
    object_ids: Arc<object_ids::ObjectIds>,
    data_array_binding_revision: u64,
    object_lookup: RefCell<ObjectLookup>,
    object_lookup_revision: u64,
    object_lookup_epoch: u64,
    resources_epoch: u64,
    visual_instance_id: u64,
    visual_revision: u64,
    visual_full_revision: u64,
    visual_dirty_log: Vec<(u64, u32)>,
}

/// Thread-safe, cache-free snapshot of `SceneContext` state for cross-thread checkpoints.
#[derive(Clone, Debug)]
pub struct SceneSnapshot {
    resources: CowMap<String, LoadedResource>,
    objects: Slots<Arc<ContextObject>>,
    children: Slots<Vec<u32>>,
    local_matrices: Slots<Matrix>,
    translated_inverses: BTreeMap<u32, (Matrix, Matrix)>,
    tables: TableMap,
    generated_meshes: CowMap<u32, (crate::assets::geometry::Mesh, Vec<u32>)>,
    messages: CowVec<Vec<u8>>,
    system: crate::scene::system::VirtualSystem,
    exit_requested: bool,
    database: crate::scene::database::DatabaseManager,
    timing: crate::scene::timing::TimeSettings,
    toolbox_timer: crate::scene::timing::ToolboxTimer,
    sounds: CowMap<u32, crate::scene::media::Sound>,
    wave_timelines: CowMap<u32, crate::scene::media::WaveTimeline>,
    wave_audio: bool,
    sound_instances: Vec<crate::scene::media::SoundInstance>,
    emitters: CowMap<u32, crate::scene::particles::Emitter>,
    particle_mode: crate::scene::particles::ParticleMode,
    point_emitter_mesh: Option<u32>,
    planar_emitter_mesh: Option<u32>,
    spherical_emitter_mesh: Option<u32>,
    mouse_position: [f32; 2],
    held_keys: [u64; 4],
    pressed_keys: [u64; 4],
    first_buffered_key_press: Option<u8>,
    entities_2d: CowMap<u32, crate::assets::entity2d::Entity2d>,
    animations: CowMap<u32, Arc<crate::assets::animation::Animation>>,
    environment: CowMap<String, crate::assets::parameter::Value>,
    diagnostics: Vec<(String, u32, Vec<u8>)>,
    fonts: CowVec<Font>,
    hud_render_bindings: bool,
    headless_presentation: bool,
    render_bindings: CowMap<(String, u32), RenderBinding>,
    live_initial: Arc<BTreeMap<u32, LiveInitialState>>,
    structured_parameters: Arc<BTreeMap<u32, Vec<Option<u32>>>>,
    behavior_parameters: Arc<BTreeMap<u32, RuntimeBehaviorParameters>>,
    object_ids: Arc<object_ids::ObjectIds>,
    data_array_binding_revision: u64,
    object_lookup_revision: u64,
    object_lookup_epoch: u64,
    resources_epoch: u64,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<SceneSnapshot>();
};

impl SceneSnapshot {
    pub fn into_scene(self) -> SceneContext {
        SceneContext {
            resources: self.resources,
            objects: self.objects,
            children: self.children,
            local_matrices: self.local_matrices,
            translated_inverses: self.translated_inverses,
            matrix_inverses: RefCell::default(),
            saved_mesh_bounds: RefCell::new(Slots::indexed()),
            tables: self.tables,
            generated_meshes: self.generated_meshes,
            messages: self.messages,
            system: self.system,
            exit_requested: self.exit_requested,
            database: self.database,
            timing: self.timing,
            toolbox_timer: self.toolbox_timer,
            sounds: self.sounds,
            wave_timelines: self.wave_timelines,
            wave_audio: self.wave_audio,
            sound_instances: self.sound_instances,
            emitters: self.emitters,
            particle_mode: self.particle_mode,
            point_emitter_mesh: self.point_emitter_mesh,
            planar_emitter_mesh: self.planar_emitter_mesh,
            spherical_emitter_mesh: self.spherical_emitter_mesh,
            mouse_position: self.mouse_position,
            held_keys: self.held_keys,
            pressed_keys: self.pressed_keys,
            first_buffered_key_press: self.first_buffered_key_press,
            entities_2d: self.entities_2d,
            animations: self.animations,
            environment: self.environment,
            diagnostics: self.diagnostics,
            fonts: self.fonts,
            hud_render_bindings: self.hud_render_bindings,
            headless_presentation: self.headless_presentation,
            render_bindings: self.render_bindings,
            live_initial: self.live_initial,
            structured_parameters: self.structured_parameters,
            behavior_parameters: self.behavior_parameters,
            object_ids: self.object_ids,
            data_array_binding_revision: self.data_array_binding_revision,
            object_lookup: RefCell::default(),
            object_lookup_revision: self.object_lookup_revision,
            object_lookup_epoch: self.object_lookup_epoch,
            resources_epoch: self.resources_epoch,
            visual_instance_id: next_layout_epoch(),
            visual_revision: 1,
            visual_full_revision: 1,
            visual_dirty_log: Vec::new(),
        }
    }

    pub fn to_scene(&self) -> SceneContext {
        self.clone().into_scene()
    }
}

/// Thread-safe, presentation-only slice of a `SceneContext` for desktop rendering.
/// Excludes simulation tables, object allocators, script parameters, and `RefCell` caches.
#[derive(Clone, Debug, Default)]
pub struct PresentationSnapshot {
    pub resources: CowMap<String, LoadedResource>,
    pub objects: BTreeMap<u32, ContextObject>,
    pub generated_meshes: CowMap<u32, (crate::assets::geometry::Mesh, Vec<u32>)>,
    pub system: crate::scene::system::VirtualSystem,
    pub sounds: CowMap<u32, crate::scene::media::Sound>,
    pub emitters: CowMap<u32, crate::scene::particles::Emitter>,
    pub environment: CowMap<String, crate::assets::parameter::Value>,
    pub data_array_binding_revision: u64,
    visual_instance_id: u64,
    visual_revision: u64,
    visual_full_revision: u64,
    visual_dirty_log: Vec<(u64, u32)>,
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PresentationSnapshot>();
};

impl PresentationSnapshot {
    pub fn object(&self, id: u32) -> Result<&ContextObject> {
        self.objects
            .get(&id)
            .ok_or_else(|| Error(format!("unknown presentation object {id}")))
    }

    pub fn objects(&self) -> impl Iterator<Item = &ContextObject> {
        self.objects.values()
    }

    pub fn resolve(&self, resource: &str, local: u32) -> Result<u32> {
        let loaded = self
            .resources
            .get(resource)
            .ok_or_else(|| Error(format!("unknown presentation resource {resource}")))?;
        loaded
            .mapping
            .get(local as usize)
            .copied()
            .filter(|&id| id != 0)
            .ok_or_else(|| Error(format!("unresolved presentation object {resource}:{local}")))
    }

    /// Materialize this snapshot as a read-only `SceneContext` for render paths
    /// that still inspect `&SceneContext`.
    pub fn into_scene(self) -> SceneContext {
        let mut objects = Slots::indexed();
        for (id, object) in self.objects {
            objects.insert(id, Arc::new(object));
        }
        SceneContext {
            resources: self.resources,
            objects,
            generated_meshes: self.generated_meshes,
            system: self.system,
            sounds: self.sounds,
            emitters: self.emitters,
            environment: self.environment,
            data_array_binding_revision: self.data_array_binding_revision,
            visual_instance_id: if self.visual_instance_id != 0 {
                self.visual_instance_id
            } else {
                next_layout_epoch()
            },
            visual_revision: self.visual_revision.max(1),
            visual_full_revision: self.visual_full_revision.max(1),
            visual_dirty_log: self.visual_dirty_log,
            ..SceneContext::default()
        }
    }
}
impl Default for SceneContext {
    fn default() -> Self {
        Self {
            live_initial: Arc::default(),
            structured_parameters: Arc::default(),
            behavior_parameters: Arc::default(),
            resources: CowMap::new(),
            objects: Slots::indexed(),
            children: Slots::indexed(),
            local_matrices: Slots::indexed(),
            translated_inverses: BTreeMap::new(),
            matrix_inverses: RefCell::default(),
            saved_mesh_bounds: RefCell::new(Slots::indexed()),
            tables: TableMap::new(),
            generated_meshes: CowMap::new(),
            messages: CowVec::from(vec![b"OnClick".to_vec(), b"OnDblClick".to_vec()]),
            system: Default::default(),
            exit_requested: false,
            database: Default::default(),
            timing: Default::default(),
            toolbox_timer: Default::default(),
            sounds: CowMap::new(),
            wave_timelines: CowMap::new(),
            wave_audio: true,
            sound_instances: Vec::new(),
            emitters: CowMap::new(),
            particle_mode: Default::default(),
            point_emitter_mesh: None,
            planar_emitter_mesh: None,
            spherical_emitter_mesh: None,

            mouse_position: [0.0; 2],
            held_keys: [0; 4],
            pressed_keys: [0; 4],
            first_buffered_key_press: None,
            entities_2d: CowMap::new(),
            animations: CowMap::new(),
            environment: CowMap::new(),
            diagnostics: Vec::new(),
            fonts: CowVec::new(),
            hud_render_bindings: true,
            headless_presentation: false,
            render_bindings: CowMap::new(),
            object_ids: Arc::default(),
            data_array_binding_revision: 0,
            object_lookup: RefCell::default(),
            object_lookup_revision: 0,
            object_lookup_epoch: next_layout_epoch(),
            resources_epoch: next_resources_epoch(),
            visual_instance_id: next_layout_epoch(),
            visual_revision: 1,
            visual_full_revision: 1,
            visual_dirty_log: Vec::new(),
        }
    }
}
impl SceneContext {
    #[inline]
    pub fn visual_instance_id(&self) -> u64 {
        self.visual_instance_id
    }

    #[inline]
    pub fn visual_revision(&self) -> u64 {
        self.visual_revision
    }

    #[inline]
    pub fn visual_full_revision(&self) -> u64 {
        self.visual_full_revision
    }

    #[inline]
    pub fn visual_dirty_since(&self, since: u64) -> impl Iterator<Item = u32> + '_ {
        let start = self
            .visual_dirty_log
            .partition_point(|&(rev, _)| rev <= since);
        self.visual_dirty_log[start..].iter().map(|&(_, id)| id)
    }

    #[inline]
    pub fn note_visual_dirty(&mut self, id: u32) {
        self.visual_revision = self.visual_revision.wrapping_add(1).max(1);
        if self.headless_presentation {
            return;
        }
        if let Some(last) = self.visual_dirty_log.last_mut()
            && last.1 == id
        {
            last.0 = self.visual_revision;
            return;
        }
        if self.visual_dirty_log.len() >= 2048 {
            // Compact duplicates keeping only the latest revision per unique id.
            let mut latest = std::collections::HashMap::<u32, u64>::with_capacity(256);
            for &(rev, entry_id) in &self.visual_dirty_log {
                latest.insert(entry_id, rev);
            }
            latest.insert(id, self.visual_revision);
            self.visual_dirty_log.clear();
            if latest.len() > 1024 {
                self.visual_full_revision = self.visual_full_revision.wrapping_add(1).max(1);
            } else {
                self.visual_dirty_log
                    .extend(latest.into_iter().map(|(entry_id, rev)| (rev, entry_id)));
                self.visual_dirty_log.sort_unstable_by_key(|&(rev, _)| rev);
            }
        } else {
            self.visual_dirty_log.push((self.visual_revision, id));
        }
    }

    #[inline]
    pub(crate) fn note_visual_full_dirty(&mut self) {
        self.visual_revision = self.visual_revision.wrapping_add(1).max(1);
        self.visual_full_revision = self.visual_full_revision.wrapping_add(1).max(1);
        self.visual_dirty_log.clear();
    }
    /// Capture a thread-safe snapshot of live scene state without lazy caches.
    pub fn snapshot(&self) -> SceneSnapshot {
        SceneSnapshot {
            resources: self.resources.clone(),
            objects: self.objects.clone(),
            children: self.children.clone(),
            local_matrices: self.local_matrices.clone(),
            translated_inverses: self.translated_inverses.clone(),
            tables: self.tables.clone(),
            generated_meshes: self.generated_meshes.clone(),
            messages: self.messages.clone(),
            system: self.system.clone(),
            exit_requested: self.exit_requested,
            database: self.database.clone(),
            timing: self.timing.clone(),
            toolbox_timer: self.toolbox_timer.clone(),
            sounds: self.sounds.clone(),
            wave_timelines: self.wave_timelines.clone(),
            wave_audio: self.wave_audio,
            sound_instances: self.sound_instances.clone(),
            emitters: self.emitters.clone(),
            particle_mode: self.particle_mode,
            point_emitter_mesh: self.point_emitter_mesh,
            planar_emitter_mesh: self.planar_emitter_mesh,
            spherical_emitter_mesh: self.spherical_emitter_mesh,
            mouse_position: self.mouse_position,
            held_keys: self.held_keys,
            pressed_keys: self.pressed_keys,
            first_buffered_key_press: self.first_buffered_key_press,
            entities_2d: self.entities_2d.clone(),
            animations: self.animations.clone(),
            environment: self.environment.clone(),
            diagnostics: self.diagnostics.clone(),
            fonts: self.fonts.clone(),
            hud_render_bindings: self.hud_render_bindings,
            headless_presentation: self.headless_presentation,
            render_bindings: self.render_bindings.clone(),
            live_initial: self.live_initial.clone(),
            structured_parameters: self.structured_parameters.clone(),
            behavior_parameters: self.behavior_parameters.clone(),
            object_ids: self.object_ids.clone(),
            data_array_binding_revision: self.data_array_binding_revision,
            object_lookup_revision: self.object_lookup_revision,
            object_lookup_epoch: self.object_lookup_epoch,
            resources_epoch: self.resources_epoch,
        }
    }

    /// Replace live state in place from a reusable snapshot, keeping warm caches
    /// when the restored snapshot shares the same object layout epoch.
    pub fn restore_snapshot(&mut self, snapshot: &SceneSnapshot) {
        self.resources.restore_from(&snapshot.resources);
        self.resources_epoch = snapshot.resources_epoch;
        self.objects
            .restore_arc_with(&snapshot.objects, ContextObject::restore_from);
        self.note_visual_full_dirty();
        self.children.restore_from(&snapshot.children);
        self.local_matrices.restore_from(&snapshot.local_matrices);
        self.translated_inverses
            .clone_from(&snapshot.translated_inverses);
        let inverses = self.matrix_inverses.get_mut();
        if !inverses.is_empty() {
            inverses.clear();
        }
        let layout_changed = self.object_lookup_epoch != snapshot.object_lookup_epoch;
        if layout_changed {
            self.saved_mesh_bounds.get_mut().clear();
        }
        self.tables.restore_from(&snapshot.tables);
        self.generated_meshes
            .restore_from(&snapshot.generated_meshes);
        self.messages.restore_from(&snapshot.messages);
        self.system.restore_from(&snapshot.system);
        self.exit_requested = snapshot.exit_requested;
        self.database.restore_from(&snapshot.database);
        self.timing.clone_from(&snapshot.timing);
        self.toolbox_timer.clone_from(&snapshot.toolbox_timer);
        self.sounds.restore_from(&snapshot.sounds);
        self.wave_timelines.restore_from(&snapshot.wave_timelines);
        self.wave_audio = snapshot.wave_audio;
        if !self.sound_instances.is_empty() || !snapshot.sound_instances.is_empty() {
            self.sound_instances.clone_from(&snapshot.sound_instances);
        }
        self.emitters.restore_from(&snapshot.emitters);
        self.particle_mode = snapshot.particle_mode;
        self.point_emitter_mesh = snapshot.point_emitter_mesh;
        self.planar_emitter_mesh = snapshot.planar_emitter_mesh;
        self.spherical_emitter_mesh = snapshot.spherical_emitter_mesh;
        self.mouse_position = snapshot.mouse_position;
        self.held_keys = snapshot.held_keys;
        self.pressed_keys = snapshot.pressed_keys;
        self.first_buffered_key_press = snapshot.first_buffered_key_press;
        self.entities_2d.restore_from(&snapshot.entities_2d);
        self.animations.restore_from(&snapshot.animations);
        self.environment.restore_from(&snapshot.environment);
        if !self.diagnostics.is_empty() || !snapshot.diagnostics.is_empty() {
            self.diagnostics.clone_from(&snapshot.diagnostics);
        }
        self.fonts.restore_from(&snapshot.fonts);
        self.hud_render_bindings = snapshot.hud_render_bindings;
        self.headless_presentation = snapshot.headless_presentation;
        self.render_bindings.restore_from(&snapshot.render_bindings);
        if !Arc::ptr_eq(&self.live_initial, &snapshot.live_initial) {
            self.live_initial = snapshot.live_initial.clone();
        }
        if !Arc::ptr_eq(&self.structured_parameters, &snapshot.structured_parameters) {
            self.structured_parameters = snapshot.structured_parameters.clone();
        }
        if !Arc::ptr_eq(&self.behavior_parameters, &snapshot.behavior_parameters) {
            self.behavior_parameters = snapshot.behavior_parameters.clone();
        }
        if !Arc::ptr_eq(&self.object_ids, &snapshot.object_ids) {
            self.object_ids = snapshot.object_ids.clone();
        }
        self.data_array_binding_revision = snapshot.data_array_binding_revision;
        if layout_changed {
            let lookup = self.object_lookup.get_mut();
            lookup.revision = None;
            lookup.by_name.clear();
            lookup.scripts.clear();
            self.object_lookup_revision = snapshot.object_lookup_revision;
            self.object_lookup_epoch = snapshot.object_lookup_epoch;
        }
    }

    /// Lightweight read-only `SceneContext` containing only presentation and 2D HUD
    /// fields (excluding simulation tables, initial-state snapshots, and script bindings).
    pub fn live_presentation_scene(&self) -> SceneContext {
        let mut objects = Slots::indexed();
        for (id, object) in self.objects.iter() {
            if object.matrix.is_some()
                || matches!(object.class, 27..=32 | 34..=39)
                || self.emitters.contains_key(&id)
                || self.entities_2d.contains_key(&id)
            {
                objects.insert(id, object.clone());
            }
        }
        SceneContext {
            resources: self.resources.clone(),
            objects,
            generated_meshes: self.generated_meshes.clone(),
            system: self.system.clone(),
            sounds: self.sounds.clone(),
            emitters: self.emitters.clone(),
            entities_2d: self.entities_2d.clone(),
            fonts: self.fonts.clone(),
            render_bindings: self.render_bindings.clone(),
            environment: self.environment.clone(),
            data_array_binding_revision: self.data_array_binding_revision,
            visual_instance_id: self.visual_instance_id,
            visual_revision: self.visual_revision,
            visual_full_revision: self.visual_full_revision,
            visual_dirty_log: self.visual_dirty_log.clone(),
            ..SceneContext::default()
        }
    }

    /// Incrementally update an existing presentation `SceneContext` in place,
    /// avoiding per-step `Slots` allocations and cloning of unchanged resources
    /// and objects. Falls back to `live_presentation_scene()` on structural resets.
    pub fn sync_live_presentation_into(&self, dst: &mut SceneContext) {
        let can_incremental = dst.visual_instance_id == self.visual_instance_id
            && dst.visual_full_revision == self.visual_full_revision
            && dst.visual_revision <= self.visual_revision
            && dst.resources.len() == self.resources.len()
            && dst.fonts.len() == self.fonts.len();
        if !can_incremental {
            *dst = self.live_presentation_scene();
            return;
        }
        for id in self.visual_dirty_since(dst.visual_revision) {
            if let Some(object) = self.objects.get(&id) {
                if object.matrix.is_some()
                    || matches!(object.class, 27..=32 | 34..=39)
                    || self.emitters.contains_key(&id)
                    || self.entities_2d.contains_key(&id)
                {
                    dst.objects.insert(id, Arc::clone(object));
                }
            } else {
                dst.objects.remove(&id);
            }
            if let Some(mesh) = self.generated_meshes.get(&id) {
                dst.generated_meshes.insert(id, mesh.clone());
            } else if !dst.generated_meshes.is_empty() {
                dst.generated_meshes.remove(&id);
            }
        }
        if dst.generated_meshes.len() != self.generated_meshes.len() {
            dst.generated_meshes.clone_from(&self.generated_meshes);
        }
        dst.emitters.clone_from(&self.emitters);
        dst.entities_2d.clone_from(&self.entities_2d);
        dst.sounds.clone_from(&self.sounds);
        dst.render_bindings.clone_from(&self.render_bindings);
        dst.environment.clone_from(&self.environment);
        dst.system.current_driver = self.system.current_driver;
        dst.system.current_mode = self.system.current_mode;
        if dst.data_array_binding_revision != self.data_array_binding_revision {
            dst.data_array_binding_revision = self.data_array_binding_revision;
            dst.object_lookup_revision = self.object_lookup_revision;
        }
        dst.visual_revision = self.visual_revision;
        dst.visual_dirty_log.clone_from(&self.visual_dirty_log);
    }

    /// Copy scene data used by desktop presentation without transferring the
    /// session, script parameters, object allocators, or live simulation state.
    pub fn presentation_snapshot(&self) -> PresentationSnapshot {
        PresentationSnapshot {
            resources: self.resources.clone(),
            objects: self
                .objects
                .iter()
                .filter(|(id, object)| {
                    object.matrix.is_some()
                        || matches!(object.class, 30..=32 | 34..=39)
                        || self.emitters.contains_key(id)
                })
                .map(|(id, object)| (id, (**object).clone()))
                .collect(),
            generated_meshes: self.generated_meshes.clone(),
            system: self.system.clone(),
            sounds: self.sounds.clone(),
            emitters: self.emitters.clone(),
            environment: self.environment.clone(),
            data_array_binding_revision: self.data_array_binding_revision,
            visual_instance_id: self.visual_instance_id,
            visual_revision: self.visual_revision,
            visual_full_revision: self.visual_full_revision,
            visual_dirty_log: self.visual_dirty_log.clone(),
        }
    }

    /// Register the CK identities of the player renderer's private objects.
    /// Their presentation state is supplied by the host.
    pub fn initialize_player_renderer(&mut self) -> Result<()> {
        Arc::make_mut(&mut self.object_ids).initialize_player_renderer()
    }

    /// Whether an authored behavior has asked the host player to exit.
    pub fn request_exit(&mut self) {
        self.exit_requested = true;
    }
    pub fn pressed_keys(&self) -> [u64; 4] {
        self.pressed_keys
    }
    pub fn first_buffered_key_press(&self) -> Option<u8> {
        self.first_buffered_key_press
    }
    pub fn particle_mode(&self) -> crate::scene::particles::ParticleMode {
        self.particle_mode
    }
    pub fn hud_render_bindings(&self) -> bool {
        self.hud_render_bindings
    }
    pub fn headless_presentation(&self) -> bool {
        self.headless_presentation
    }
    pub fn set_headless_presentation(&mut self, enabled: bool) -> Result<()> {
        if enabled != self.headless_presentation && !self.resources.is_empty() {
            return Err(Error(
                "headless presentation mode cannot change after loading resources".into(),
            ));
        }
        self.headless_presentation = enabled;
        Ok(())
    }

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
        self.load_with_slot_ids(key, resource, placement, policy)
            .map(drop)
    }
    /// Reserve both the monotonically increasing handle and the recyclable identity
    /// for an allocation eliminated by the native level compiler.
    pub fn reserve_identity(&mut self) -> Result<u32> {
        Ok(Arc::make_mut(&mut self.object_ids).register()?.1)
    }
    /// Return a complete source-order batch of anonymous identities, without
    /// scanning live objects or invoking deletion callbacks.
    pub fn recycle_identities(&mut self, ids: &[u32]) {
        if !ids.is_empty() {
            Arc::make_mut(&mut self.object_ids).release_batch(ids.iter().map(|&id| (id, true)));
        }
    }
    /// Native maps need the original CK identity of vacant file slots as well.
    pub fn load_with_slot_ids(
        &mut self,
        key: &str,
        resource: Arc<SceneResource>,
        placement: Option<Matrix>,
        policy: LoadPolicy,
    ) -> Result<Vec<u32>> {
        if self.resources.contains_key(key) {
            return Err(Error("resource namespace already loaded".into()));
        }
        self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
        self.note_visual_full_dirty();
        self.resources_epoch = next_resources_epoch();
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
        // Mesh and material lookups see already loaded objects. The texture
        // loader also reuses the first named texture in this file, before the
        // rest of the file is published to the global lookup.
        let mut textures = BTreeMap::new();
        let mut mapping = Vec::with_capacity(resource.objects.len());
        let mut ck_ids = Vec::with_capacity(resource.objects.len());
        for (index, object) in resource.objects.iter().enumerate() {
            let reuse = (policy.reuse_meshes && object.class == 32)
                || (policy.reuse_materials && [30, 31].contains(&object.class));
            let texture = policy.reuse_materials && object.class == 31 && !object.name.is_empty();
            if texture && let Some(&(id, ck_id)) = textures.get(&object.name) {
                mapping.push(id);
                ck_ids.push(ck_id);
                continue;
            }
            if reuse && let Some(id) = self.object_lookup().find_exact(&object.name, object.class) {
                mapping.push(id);
                ck_ids.push(self.objects[&id].ck_id);
            } else {
                let (id, ck_id) = Arc::make_mut(&mut self.object_ids).register()?;
                if texture {
                    textures.insert(&object.name, (id, ck_id));
                }
                if resource.lifecycle.level == Some(index as u32) {
                    // CKLevel creates the embedded scene before the next
                    // file slot (CK2.dll 0x2402c90e and 0x2402c9cb).
                    Arc::make_mut(&mut self.object_ids).register_ck_id()?;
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
        let prev_lookup_rev = self.object_lookup_revision;
        self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
        self.object_lookup_epoch = next_layout_epoch();
        let lookup = self.object_lookup.get_mut();
        let indexed = lookup.revision == Some(prev_lookup_rev);
        let mut initial_objects = Vec::new();
        for (index, object) in resource.objects.iter().enumerate() {
            let local = index as u32;
            let id = mapping[index];
            if id == 0 || self.objects.contains_key(&id) {
                continue;
            }
            let entity = resource.entities.get(&local);
            if let Some(parent) = entity.and_then(|e| e.parent) {
                self.children
                    .get_or_insert_default(mapping[parent as usize])
                    .push(id);
            }
            let matrix = entity.map(|e| {
                if let Some(placement) = placement {
                    multiply(e.world_matrix, placement)
                } else {
                    e.world_matrix
                }
            });
            if !self.headless_presentation {
                if let Some(sound) = resource.sound(local) {
                    self.sounds.insert(id, sound);
                }
                if let Some(mut entity) = resource.overlay(local) {
                    entity.parent = entity.parent.map(|p| mapping[p as usize]);
                    entity.material = entity.material.map(|p| mapping[p as usize]);
                    self.entities_2d.insert(id, entity);
                }
            }
            let descriptor = resource.lifecycle.descriptors.get(&local);
            let flags = descriptor.copied().unwrap_or(0x41);
            // CKScene::AddObject takes the activity flags from standalone
            // scene objects. INTERNAL_IC saves the just-loaded state before
            // activation (CKScene.cpp, CK2.dll 0x2402dced–0x2402dd05).
            let capture_initial = resource.lifecycle.level.is_none()
                && flags & crate::assets::lifecycle::INTERNAL_IC != 0;
            if capture_initial {
                initial_objects.push(id);
            }
            self.objects.insert(
                id,
                Arc::new(ContextObject {
                    id,
                    ck_id: ck_ids[index],
                    resource: key.into(),
                    local,
                    name: object.name.clone(),
                    class: object.class,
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
                }),
            );
            if indexed {
                let obj = &self.objects[&id];
                lookup.insert_object(id, obj.class, &obj.name, &obj.scripts);
            }
        }
        if indexed {
            lookup.revision = Some(self.object_lookup_revision);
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
                        Arc::make_mut(parameter)
                            .parameter_owner
                            .get_or_insert(table_id);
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
        Ok(ck_ids)
    }
    pub fn resolve(&self, resource: &str, local: u32) -> Result<u32> {
        self.resources
            .get(resource)
            .and_then(|r| r.mapping.get(local as usize))
            .copied()
            .filter(|&id| id != 0)
            .ok_or_else(|| Error(format!("unresolved object {resource}:{local}")))
    }
    pub fn bind_structured_parameters(
        &mut self,
        key: &str,
        parameters: &crate::scene::parameters::ParameterGraph,
    ) -> Result<()> {
        let instance = &self.resources[key];
        let mut pending = Vec::with_capacity(instance.source.structures.len());
        for (&slot, definition) in &instance.source.structures {
            let id = instance.mapping[slot as usize];
            if id == 0 {
                continue;
            }
            let mut structure = definition.clone();
            for (_, value, file_relative) in &mut structure.members {
                if *file_relative && let StoredValue::Object(reference) = &mut value.stored {
                    *reference = reference
                        .and_then(|local| instance.mapping.get(local as usize).copied())
                        .filter(|&id| id != 0);
                }
            }
            pending.push((id, structure, self.object(id)?.dynamic));
        }
        // CKFile creates the file slots before loading parameters.
        // CKStructCreator then creates their live CKParameterOut members
        // (CK2.dll 0x24032b74–0x24032bb0).
        for (parent, structure, dynamic) in pending {
            let mut members = Vec::with_capacity(structure.members.len());
            for (name, value, _) in structure.members {
                let member = self.create(3, name, key, dynamic)?;
                parameters.insert(member, value)?;
                members.push(Some(member));
            }
            let value = Value::objects(structure.guid, members.iter().copied());
            if parameters.contains(parent) {
                parameters.write(parent, value)?;
            } else {
                parameters.insert(parent, value)?;
            }
            Arc::make_mut(&mut self.structured_parameters).insert(parent, members);
        }
        Ok(())
    }

    pub fn include_structured_members(&self, ids: &mut std::collections::BTreeSet<u32>) {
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
            .map(Arc::as_ref)
            .ok_or_else(|| Error(format!("unknown runtime object {id}")))
    }
    pub fn object_mut(&mut self, id: u32) -> Result<&mut ContextObject> {
        // Data-array metadata can affect resolved query bindings. Cell and
        // schema edits use `tables` and are validated separately by readers.
        if let Some(o) = self.objects.get(&id) {
            if o.class == 52 {
                self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
            }
            if o.matrix.is_some()
                || matches!(o.class, 27..=32 | 34..=39)
                || self.emitters.contains_key(&id)
                || self.entities_2d.contains_key(&id)
            {
                self.note_visual_dirty(id);
            }
        }
        self.objects
            .get_mut(&id)
            .map(Arc::make_mut)
            .ok_or_else(|| Error(format!("unknown runtime object {id}")))
    }
    pub fn create(
        &mut self,
        class: u32,
        name: Vec<u8>,
        resource: &str,
        dynamic: bool,
    ) -> Result<u32> {
        let prev_lookup_rev = self.object_lookup_revision;
        self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
        self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
        self.object_lookup_epoch = next_layout_epoch();
        let (id, ck_id) = Arc::make_mut(&mut self.object_ids).register()?;
        if !self.headless_presentation {
            if class == 25 {
                self.sounds.insert(id, Default::default());
            }
            if crate::scene::value::is_child_class(class, 27) {
                self.entities_2d.insert(
                    id,
                    crate::assets::entity2d::Entity2d {
                        flags: 0,
                        rect: [0.0, 0.0, 1.0, 1.0],
                        source: [0.0, 0.0, 1.0, 1.0],
                        z_order: 0,
                        parent: None,
                        material: None,
                    },
                );
            }
        }

        let matrix = crate::scene::value::is_child_class(class, 33).then(identity);
        let lookup = self.object_lookup.get_mut();
        if lookup.revision == Some(prev_lookup_rev) {
            lookup.insert_object(id, class, &name, &[]);
            lookup.revision = Some(self.object_lookup_revision);
        }
        let is_visual = matrix.is_some() || matches!(class, 27..=32 | 34..=39);
        self.objects.insert(
            id,
            Arc::new(ContextObject {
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
                dynamic,
                parameter_owner: None,
                hidden: false,
                attributes: BTreeMap::new(),
                properties: BTreeMap::new(),
            }),
        );
        if is_visual {
            self.note_visual_dirty(id);
        }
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
        let parameters = Arc::make_mut(&mut self.behavior_parameters)
            .entry(owner)
            .or_default();
        if input {
            parameters.inputs.push(Some(id));
        } else {
            parameters.locals.push(Some(id));
        }
        Ok(())
    }

    pub fn appended_behavior_input(&self, behavior: u32, index: usize) -> Option<u32> {
        self.behavior_parameters
            .get(&behavior)?
            .inputs
            .get(index)
            .copied()
            .flatten()
    }

    pub(crate) fn owns_instruction_data(&self, object: &ContextObject) -> bool {
        object.class == 8
            || (object.class == 0
                && self.resources.get(&object.resource).is_some_and(|r| {
                    r.source.bindings.actions.contains_key(&object.local)
                        || r.source
                            .bindings
                            .template_members
                            .contains_key(&object.local)
                }))
    }

    fn behavior_dependencies(&self, object: &ContextObject) -> impl Iterator<Item = u32> + '_ {
        let resource = &self.resources[&object.resource];
        let map = |local: u32| resource.mapping[local as usize];
        let bindings = &resource.source.bindings;
        let template = bindings.template_members.get(&object.local);
        let instruction = bindings
            .actions
            .get(&object.local)
            .filter(|_| template.is_none());
        let added = self
            .behavior_parameters
            .get(&object.id)
            .filter(|_| template.is_none());
        let inputs = added.map_or(&[][..], |p| p.inputs.as_slice());
        let locals = added.map_or(&[][..], |p| p.locals.as_slice());
        let owned = template.or_else(|| instruction.map(|i| &i.owned));
        owned
            .into_iter()
            .flatten()
            .copied()
            .map(map)
            .chain(inputs.iter().flatten().copied())
            .chain(
                instruction
                    .into_iter()
                    .flat_map(|i| {
                        i.operands
                            .output_parameters
                            .iter()
                            .chain(&i.operands.local_parameters)
                    })
                    .copied()
                    .map(map),
            )
            .chain(locals.iter().flatten().copied())
    }

    pub fn delete(&mut self, ids: &BTreeSet<u32>) {
        let mut expanded = ids.clone();
        self.include_structured_members(&mut expanded);
        self.release_ck_ids(ids.iter().copied(), false, &mut BTreeSet::new());
        self.remove_deleted_objects(&expanded);
    }

    pub fn delete_scheduled(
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
        Arc::make_mut(&mut self.object_ids).release_batch(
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
        if ids.is_empty() {
            return;
        }
        if self.structured_parameters.iter().any(|(id, members)| {
            ids.contains(id) || members.iter().flatten().any(|m| ids.contains(m))
        }) {
            Arc::make_mut(&mut self.structured_parameters).retain(|id, members| {
                for member in members {
                    if member.is_some_and(|id| ids.contains(&id)) {
                        *member = None;
                    }
                }
                !ids.contains(id)
            });
        }
        if self.behavior_parameters.iter().any(|(owner, parameters)| {
            ids.contains(owner)
                || parameters
                    .inputs
                    .iter()
                    .chain(&parameters.locals)
                    .flatten()
                    .any(|p| ids.contains(p))
        }) {
            Arc::make_mut(&mut self.behavior_parameters).retain(|owner, parameters| {
                for parameter in parameters.inputs.iter_mut().chain(&mut parameters.locals) {
                    if parameter.is_some_and(|id| ids.contains(&id)) {
                        *parameter = None;
                    }
                }
                !ids.contains(owner)
            });
        }
        {
            let inverses = self.matrix_inverses.get_mut();
            let bounds = self.saved_mesh_bounds.get_mut();
            for id in ids {
                inverses.remove(id);
                self.translated_inverses.remove(id);
                self.local_matrices.remove(id);
                bounds.remove(id);
            }
        }
        let prev_lookup_rev = self.object_lookup_revision;
        self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
        for &id in ids {
            if self.objects.get(&id).is_some_and(|o| {
                o.matrix.is_some()
                    || matches!(o.class, 27..=32 | 34..=39)
                    || self.emitters.contains_key(&id)
                    || self.entities_2d.contains_key(&id)
            }) {
                self.note_visual_dirty(id);
            }
        }
        self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
        self.object_lookup_epoch = next_layout_epoch();
        let lookup = self.object_lookup.get_mut();
        if lookup.revision == Some(prev_lookup_rev) {
            let mut ok = true;
            for id in ids {
                if let Some(obj) = self.objects.get(id) {
                    if !lookup.remove_object(*id, &obj.name, &obj.scripts, ids) {
                        ok = false;
                        break;
                    }
                }
            }
            if ok {
                lookup.revision = Some(self.object_lookup_revision);
            } else {
                lookup.revision = None;
            }
        }
        if !self.render_bindings.is_empty() {
            self.render_bindings.retain(|(key, node), binding| {
                !ids.contains(&binding.target)
                    && self
                        .resources
                        .get(key)
                        .and_then(|r| r.mapping.get(*node as usize))
                        .is_none_or(|id| !ids.contains(id))
            });
        }
        for value in self.environment.values_mut() {
            value.clear_deleted_objects(ids);
        }

        if ids.iter().any(|id| self.live_initial.contains_key(id)) {
            let live_initial = Arc::make_mut(&mut self.live_initial);
            for id in ids {
                live_initial.remove(id);
            }
        }
        if !self.animations.is_empty() {
            for id in ids {
                self.animations.remove(id);
            }
        }
        if !self.entities_2d.is_empty() {
            for id in ids {
                self.entities_2d.remove(id);
            }
            for entity in self.entities_2d.values_mut() {
                if entity.parent.is_some_and(|id| ids.contains(&id)) {
                    entity.parent = None;
                }
                if entity.material.is_some_and(|id| ids.contains(&id)) {
                    entity.material = None;
                }
            }
        }

        if !self.emitters.is_empty() {
            self.emitters
                .retain(|id, e| !ids.contains(id) && !ids.contains(&e.owner));
        }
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
        if !self.generated_meshes.is_empty() {
            for id in ids {
                self.generated_meshes.remove(id);
            }
        }
        if !self.sounds.is_empty() {
            for id in ids {
                self.sounds.remove(id);
            }
        }
        if !self.wave_timelines.is_empty() {
            for id in ids {
                self.wave_timelines.remove(id);
            }
        }
        self.objects.remove_set(ids);
        for id in ids {
            self.tables.remove(id);
        }
        self.children.remove_set(ids);
        self.children.mutate_matching(
            |_, children| children.iter().any(|id| ids.contains(id)),
            |_, children| children.retain(|id| !ids.contains(id)),
        );
        self.objects.mutate_matching(
            |_, object| {
                object.parent.is_some_and(|id| ids.contains(&id))
                    || object.current_mesh.is_some_and(|id| ids.contains(&id))
                    || object.parameter_owner.is_some_and(|id| ids.contains(&id))
                    || object.group.iter().any(|id| ids.contains(id))
                    || object.scripts.iter().any(|id| ids.contains(id))
                    || object
                        .attributes
                        .values()
                        .flatten()
                        .any(|id| ids.contains(id))
                    || object.properties.values().any(|v| v.references_any(ids))
            },
            |_, slot| {
                let object = Arc::make_mut(slot);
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
            },
        );
        self.tables.mutate_matching(
            |_, table| {
                table.rows.iter().flatten().any(|cell| {
                    matches!(
                        cell,
                        Cell::Object(Some(id)) | Cell::Parameter(Some(id)) if ids.contains(id)
                    )
                })
            },
            |_, table| {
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
            },
        );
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
    pub fn deletion_order(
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
                        !crate::scene::value::is_child_class(object.class, 10)
                            && !crate::scene::value::is_child_class(object.class, 21)
                    })
                }));
            }
            if crate::scene::value::is_child_class(object.class, 33) && policy.mask(33) & 1 != 0 {
                dependencies.extend(object.current_mesh);
            }
            if crate::scene::value::is_child_class(object.class, 33) && policy.mask(33) & 2 != 0 {
                dependencies.extend(self.children.get(&id).into_iter().flatten());
            }
            let animations = policy.mask(33) & 4 != 0;
            if (object.class == 30
                || animations && crate::scene::value::is_child_class(object.class, 33))
                && let Some(resource) = self.resources.get(&object.resource)
            {
                dependencies.extend(
                    resource
                        .source
                        .render_deletion_dependencies(object.local, animations)
                        .iter()
                        .copied()
                        .into_iter()
                        .filter_map(|local| resource.mapping.get(local as usize).copied())
                        .filter(|id| self.objects.contains_key(id)),
                );
            }
            if self.owns_instruction_data(object) {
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
    pub fn insert_group_member(&mut self, group: u32, member: u32) -> Result<()> {
        let members = &mut self.object_mut(group)?.group;
        if !members.contains(&member) {
            members.push(member);
        }
        Ok(())
    }

    pub fn extend_group_members(
        &mut self,
        group: u32,
        additions: impl IntoIterator<Item = u32>,
    ) -> Result<usize> {
        let members = &mut self.object_mut(group)?.group;
        let mut seen: std::collections::HashSet<u32> = members.iter().copied().collect();
        let before = members.len();
        for member in additions {
            if seen.insert(member) {
                members.push(member);
            }
        }
        Ok(members.len() - before)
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
    pub fn set_visibility(&mut self, id: u32, visible: bool, hierarchy: bool) -> Result<()> {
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
        if self.held_keys == held {
            self.pressed_keys = [0; 4];
            self.first_buffered_key_press = None;
            return;
        }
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
        self.objects.values().map(Arc::as_ref)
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
        let lookup = self.object_lookup();
        let entries = lookup.by_name.get(name)?;
        entries
            .iter()
            .find(|&&(_, obj_class)| crate::scene::value::is_child_class(obj_class, class))
            .map(|&(id, _)| id)
    }

    /// Detach the root and retire cached owner and activation information together.
    pub fn detach_script(&mut self, owner: u32, script: u32) -> Result<()> {
        let object = self.object_mut(owner)?;
        if !object.scripts.contains(&script) {
            return Err(Error(format!("script {script} is not attached to {owner}")));
        }
        object.scripts.retain(|&id| id != script);
        self.invalidate_layout();
        Ok(())
    }

    fn invalidate_layout(&mut self) {
        self.object_lookup_epoch = next_layout_epoch();
        self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
        self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
    }

    /// The epoch is unique to a layout, including divergent branches with
    /// the same number of changes. It never participates in gameplay order.
    pub fn activation_layout_epoch(&self) -> u64 {
        self.object_lookup_epoch
    }

    pub fn activation_layout_revision(&self) -> u64 {
        self.object_lookup_revision
    }

    pub fn script_owner(&self, script: u32) -> Option<u32> {
        self.object_lookup().scripts.get(&script).copied()
    }
    fn object_lookup(&self) -> Ref<'_, ObjectLookup> {
        if self.object_lookup.borrow().revision != Some(self.object_lookup_revision) {
            let mut lookup = self.object_lookup.borrow_mut();
            lookup.by_name.clear();
            lookup.scripts.clear();
            // Slots iteration yields objects in ascending ID order, preserving
            // CK's first-match behavior for both name and script-owner lookups.
            for object in self.objects.values() {
                lookup
                    .by_name
                    .entry(object.name.clone())
                    .or_default()
                    .push((object.id, object.class));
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
        resource
            .source
            .indexed_owner(node)
            .map(|id| resource.mapping[id as usize])
            .ok_or_else(|| Error(format!("behavior {key}:{node} has no owner")))
    }
    pub fn set_name(&mut self, id: u32, name: Vec<u8>) -> Result<()> {
        let prev_lookup_rev = self.object_lookup_revision;
        self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
        self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
        self.object_lookup_epoch = next_layout_epoch();
        let object = self
            .objects
            .get_mut(&id)
            .ok_or_else(|| Error("unknown object".into()))?;
        let class = object.class;
        let lookup = self.object_lookup.get_mut();
        if lookup.revision == Some(prev_lookup_rev) {
            lookup.rename_object(id, class, &object.name, &name);
            lookup.revision = Some(self.object_lookup_revision);
        }
        Arc::make_mut(object).name = name;
        Ok(())
    }
    pub fn mesh(&self, id: u32) -> Result<(&crate::assets::geometry::Mesh, &[u32])> {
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

    /// Detach the geometry on its first edit so other instances keep the shared asset.
    pub fn mesh_mut(&mut self, id: u32) -> Result<&mut crate::assets::geometry::Mesh> {
        if !self.generated_meshes.contains_key(&id) {
            let (mesh, mapping) = self.mesh(id)?;
            let copy = (mesh.clone(), mapping.to_vec());
            self.generated_meshes.insert(id, copy);
        }
        self.note_visual_dirty(id);
        Ok(&mut self.generated_meshes.get_mut(&id).unwrap().0)
    }
    pub fn scroll_uvs(&mut self, mesh: u32, offset: [f32; 2]) -> Result<()> {
        let uvs = &mut self.mesh_mut(mesh)?.uvs;
        if let Some(first) = uvs.first() {
            let dx = offset[0] - (first[0] as i32) as f32;
            let dy = offset[1] - (first[1] as i32) as f32;
            for uv in uvs {
                uv[0] += dx;
                uv[1] += dy;
            }
        }
        Ok(())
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
        let cached = mesh.filter(|id| {
            local && (self.generated_meshes.is_empty() || !self.generated_meshes.contains_key(id))
        });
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
        Arc::make_mut(self.objects.get_mut(&id).unwrap()).parent = parent;
        self.note_visual_dirty(id);
        self.local_matrices.remove(&id);
        self.cache_local_matrix(id)?;
        if let Some(parent) = parent {
            let children = self.children.get_or_insert_default(parent);
            children.push(id);
        }
        Ok(())
    }

    /// Read only the translation of a live entity, including hidden instances.
    #[inline]
    pub fn world_position(&self, id: u32) -> Result<[f32; 3]> {
        let [x, y, z, _] = self
            .object(id)?
            .matrix
            .as_ref()
            .ok_or_else(|| Error("object has no entity transform".into()))?[3];
        Ok([x, y, z])
    }

    pub fn matrix(&self, id: u32) -> Result<Matrix> {
        self.object(id)?
            .matrix
            .ok_or_else(|| Error("object has no entity transform".into()))
    }
    pub fn camera(&self, id: u32) -> Result<Option<crate::assets::appearance::Camera>> {
        let object = self.object(id)?;
        let Some(resource) = self.resources.get(&object.resource) else {
            return Ok(None);
        };
        let Some(mut camera) = resource.source.camera(object.local) else {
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
            .camera_target(object.local)
            .and_then(|slot| resource.mapping.get(slot as usize).copied())
            .filter(|&target| self.objects.contains_key(&target)))
    }

    pub fn cached_matrix_inverse(&self, id: u32, matrix: Matrix) -> Result<Matrix> {
        let mut inverses = self.matrix_inverses.borrow_mut();
        if let Some((previous, inverse)) = self
            .translated_inverses
            .get(&id)
            .or_else(|| inverses.get(&id))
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
            multiply(
                matrix,
                self.cached_matrix_inverse(parent, self.matrix(parent)?)?,
            )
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
            multiply(
                matrix,
                self.cached_matrix_inverse(parent, self.matrix(parent)?)?,
            )
        } else {
            matrix
        };
        self.local_matrices.insert(id, local);
        Ok(Some(local))
    }
    /// Move a hierarchy after its parent's inverse has been used in this tick.
    /// The basis stays fixed. Keep the per-axis stores used for a translation.
    pub fn move_hierarchy(&mut self, id: u32, position: [f32; 3]) -> Result<()> {
        let mut world = self.matrix(id)?;
        let mut inverted = self.cached_matrix_inverse(id, world)?;
        world[3][..3].copy_from_slice(&position);
        update_inverse_origin(&mut inverted, world[3]);
        self.set_matrix(id, world, true)?;
        self.translated_inverses.insert(id, (world, inverted));
        Ok(())
    }
    pub fn set_matrix(&mut self, id: u32, matrix: Matrix, hierarchy: bool) -> Result<()> {
        self.set_matrix_with_parent_frame(id, matrix, hierarchy, None)
    }

    /// Move a point reward in the renderer-free particle mode. The world
    /// position is still live for pickup and observation. Local transforms
    /// are recovered lazily if a caller later uses an authored scene write.

    pub fn move_reward_satellite(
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
        self.translated_inverses.remove(&id);
        self.local_matrices.remove(&id);
        Ok(())
    }

    pub fn cache_reward_children(&mut self, id: u32) -> Result<bool> {
        let descendants = self.descendants(id)?;
        for &child in &descendants {
            let object = self.object(child)?;
            if object.current_mesh.is_some()
                || !object.scripts.iter().all(|&script| {
                    let Ok(script) = self.object(script) else {
                        return false;
                    };
                    let source = &self.resources[&script.resource].source;
                    source.bindings.trail_actors.contains(&script.local)
                        || source
                            .bindings
                            .actions
                            .get(&script.local)
                            .is_some_and(|i| i.particle_only)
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

    /// Propagate a small moving hierarchy in one pass. In headless mode the
    /// control axes still need the exact per-parent matrix products, but no
    /// renderer consumes a list of dirty descendants.
    pub fn set_tracking_frame(&mut self, id: u32, matrix: Matrix) -> Result<()> {
        // The stock target has two children and one grandchild. Read the
        // live hierarchy each tick and fall back for larger or uncached rigs.
        if !self.headless_presentation || matrix.iter().flatten().any(|v| !v.is_finite()) {
            return self.set_matrix(id, matrix, true);
        }
        let root = self.object(id)?;
        if root.matrix.is_none() || self.children.get(&id).is_none_or(|v| v.is_empty()) {
            return self.set_matrix(id, matrix, true);
        }
        // Finish the read pass before publishing any pose. An uncached local
        // transform must be inferred from its parent's previous world pose.
        let mut frames = [(id, matrix); 4];
        let mut count = 1;
        let mut next = 0;
        while next < count {
            let (node, world) = frames[next];
            if let Some(children) = self.children.get(&node) {
                if children.len() > frames.len() - count {
                    return self.set_matrix(id, matrix, true);
                }
                for &child in children {
                    let Some(&local) = self.local_matrices.get(&child) else {
                        return self.set_matrix(id, matrix, true);
                    };
                    frames[count] = (child, multiply(local, world));
                    count += 1;
                }
            }
            next += 1;
        }
        let local = match root.parent {
            Some(parent) => multiply(
                matrix,
                self.cached_matrix_inverse(parent, self.matrix(parent)?)?,
            ),
            None => matrix,
        };
        self.local_matrices.insert(id, local);
        let frames = &frames[..count];
        self.objects
            .update_batch(frames, |object, world| {
                Arc::make_mut(object).matrix = Some(*world);
            })
            .map_err(|node| Error(format!("unknown runtime object {node}")))?;
        for &(node, _) in frames {
            self.note_visual_dirty(node);
        }
        Ok(())
    }

    /// Reuse an inverse from the same live parent frame when moving siblings.
    pub fn set_matrix_with_parent_frame(
        &mut self,
        id: u32,
        matrix: Matrix,
        hierarchy: bool,
        parent_frame: Option<(u32, &Matrix, &Matrix)>,
    ) -> Result<()> {
        if matrix.iter().flatten().any(|v| !v.is_finite()) {
            return Err(Error("non-finite entity transform".into()));
        }
        let has_children = self
            .children
            .get(&id)
            .is_some_and(|children| !children.is_empty());
        let parent = {
            let slot = self
                .objects
                .get_mut(&id)
                .ok_or_else(|| Error(format!("unknown runtime object {id}")))?;
            if slot.matrix.is_none() {
                return Err(Error("object has no entity transform".into()));
            }
            if slot.parent.is_none() && !has_children {
                // A root leaf's local frame is its world frame. A later reparent
                // or child attachment can recover the frame from the live pose.
                self.translated_inverses.remove(&id);
                if slot.matrix != Some(matrix) {
                    Arc::make_mut(slot).matrix = Some(matrix);
                    self.local_matrices.remove(&id);
                    self.note_visual_dirty(id);
                } else {
                    self.local_matrices.remove(&id);
                }
                return Ok(());
            }
            slot.parent
        };
        if has_children {
            // Take uncached local frames before mutating their parent world frame.
            let mut stack = [0u32; 32];
            let mut stack_len = 0usize;
            let mut overflow = Vec::new();
            if let Some(children) = self.children.get(&id) {
                for &child in children {
                    if stack_len < stack.len() {
                        stack[stack_len] = child;
                        stack_len += 1;
                    } else {
                        overflow.push(child);
                    }
                }
            }
            while let Some(child) = if !overflow.is_empty() {
                overflow.pop()
            } else if stack_len > 0 {
                stack_len -= 1;
                Some(stack[stack_len])
            } else {
                None
            } {
                if !self.local_matrices.contains_key(&child) {
                    self.cache_local_matrix(child)?;
                }
                if let Some(grandchildren) = self.children.get(&child) {
                    for &grandchild in grandchildren {
                        if stack_len < stack.len() {
                            stack[stack_len] = grandchild;
                            stack_len += 1;
                        } else {
                            overflow.push(grandchild);
                        }
                    }
                }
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
        self.translated_inverses.remove(&id);
        Arc::make_mut(self.objects.get_mut(&id).unwrap()).matrix = Some(matrix);
        self.note_visual_dirty(id);
        if !has_children {
            return Ok(());
        }
        if hierarchy {
            let mut stack = [0u32; 32];
            stack[0] = id;
            let mut stack_len = 1usize;
            let mut overflow = Vec::new();
            let mut dirty_children = Vec::new();
            {
                let children_map = &self.children;
                let local_matrices = &self.local_matrices;
                let objects = &mut self.objects;
                while let Some(parent) = if !overflow.is_empty() {
                    overflow.pop()
                } else if stack_len > 0 {
                    stack_len -= 1;
                    Some(stack[stack_len])
                } else {
                    None
                } {
                    let current = objects
                        .get(&parent)
                        .ok_or_else(|| Error(format!("unknown runtime object {parent}")))?
                        .matrix
                        .ok_or_else(|| Error("object has no entity transform".into()))?;
                    if let Some(children) = children_map.get(&parent) {
                        for &child in children {
                            if let Some(local) = local_matrices.get(&child).copied() {
                                Arc::make_mut(objects.get_mut(&child).unwrap()).matrix =
                                    Some(multiply(local, current));
                                dirty_children.push(child);
                                if stack_len < stack.len() {
                                    stack[stack_len] = child;
                                    stack_len += 1;
                                } else {
                                    overflow.push(child);
                                }
                            }
                        }
                    }
                }
            }
            for child in dirty_children {
                self.translated_inverses.remove(&child);
                self.note_visual_dirty(child);
            }
        } else {
            let children_map = &self.children;
            let objects = &self.objects;
            let local_matrices = &mut self.local_matrices;
            if let Some(children) = children_map.get(&id)
                && !children.is_empty()
            {
                let current_inverse = inverse(matrix)?;
                for &child in children {
                    let obj = objects
                        .get(&child)
                        .ok_or_else(|| Error(format!("unknown runtime object {child}")))?;
                    if let Some(world) = obj.matrix {
                        local_matrices.insert(child, multiply(world, current_inverse));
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
            if hierarchy && crate::scene::value::is_child_class(object.class, 33) {
                pending.extend(self.children.get(&id).into_iter().flatten());
            }
            let local_matrix = self.cache_local_matrix(id)?;
            Arc::make_mut(&mut self.live_initial).insert(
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
    /// Restore saved properties and local transforms in parent-before-child order.
    pub fn restore_initial_hierarchy(&mut self, id: u32, hierarchy: bool) -> Result<()> {
        let children = if hierarchy && value::is_child_class(self.object(id)?.class, 33) {
            self.descendants(id)?
        } else {
            Vec::new()
        };
        self.restore_initial(id)?;
        for child in children {
            self.restore_initial(child)?;
        }
        Ok(())
    }
    pub fn restore_initial(&mut self, id: u32) -> Result<()> {
        if let Some(saved) = self.live_initial.get(&id).cloned() {
            let (lookup_changed, is_table) = {
                let current = self.object(id)?;
                (
                    current.name != saved.object.name || current.scripts != saved.object.scripts,
                    current.class == 52 || saved.object.class == 52,
                )
            };
            if lookup_changed {
                self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
                self.object_lookup_epoch = next_layout_epoch();
            }
            if is_table {
                self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
            }
            if self.object(id)?.matrix.is_some() {
                self.set_parent(id, saved.object.parent)?;
            }
            let active = self.object(id)?.activity;
            let mut restored = saved.object;
            restored.activity = active;
            self.objects.insert(id, Arc::new(restored));
            self.note_visual_dirty(id);
            self.local_matrices.remove(&id);
            if let Some(matrix) = saved.local_matrix {
                self.local_matrices.insert(id, matrix);
            }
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
            .presentation
            .initial
            .get(&object.local)
            .cloned()
        else {
            return Ok(());
        };
        let remap = |slot: u32| {
            resource
                .mapping
                .get(slot as usize)
                .copied()
                .ok_or_else(|| Error("initial reference outside scene".into()))
        };
        match initial {
            Initial::Table(mut table) => {
                for cell in table.rows.iter_mut().flatten() {
                    if let Cell::Object(Some(id)) | Cell::Parameter(Some(id)) = cell {
                        *id = remap(*id)?;
                    }
                }
                self.tables.insert(id, table);
            }
            Initial::Overlay(mut overlay, hidden) => {
                if !self.headless_presentation {
                    overlay.parent = overlay.parent.map(remap).transpose()?;
                    overlay.material = overlay.material.map(remap).transpose()?;
                    self.entities_2d.insert(id, overlay);
                }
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
    pub fn set_particle_mode(&mut self, mode: crate::scene::particles::ParticleMode) -> Result<()> {
        if mode != self.particle_mode && !self.emitters.is_empty() {
            return Err(Error(
                "particle mode cannot change with live emitters".into(),
            ));
        }
        self.particle_mode = mode;
        Ok(())
    }

    /// Configure whether 2D HUD text registers render bindings before loading a self.
    pub fn set_hud_render_bindings(&mut self, enabled: bool) -> Result<()> {
        if enabled != self.hud_render_bindings && !self.resources.is_empty() {
            return Err(Error(
                "HUD render bindings cannot change with loaded scenes".into(),
            ));
        }
        self.hud_render_bindings = enabled;
        Ok(())
    }

    /// Emit native wave cues to presentation as well as the frame clock.
    pub fn reset_wave_timeline(&mut self, id: u32) {
        if let Some(timeline) = self.wave_timelines.get_mut(&id) {
            *timeline = media::WaveTimeline {
                looping: timeline.looping,
                ..Default::default()
            };
        }
    }

    /// The scripted timeline continues to advance when the audio transport is muted.
    pub fn wave_transport(
        &mut self,
        id: u32,
    ) -> Option<(&mut media::Sound, &mut media::WaveTimeline, bool)> {
        let sound = self.sounds.get_mut(&id)?;
        let timeline = self
            .wave_timelines
            .entry(id)
            .or_insert_with(|| sound.timeline());
        Some((sound, timeline, self.wave_audio))
    }

    pub fn set_wave_audio(&mut self, enabled: bool) -> Result<()> {
        if enabled != self.wave_audio && !self.resources.is_empty() {
            return Err(Error("wave audio cannot change with loaded scenes".into()));
        }
        self.wave_audio = enabled;
        Ok(())
    }

    pub fn sample_devices_and_media(&mut self, input: &dyn crate::FrameInput) {
        let delta = input.delta_millis();
        self.mouse_position = input.mouse_absolute().unwrap_or_else(|| {
            let relative = input.mouse_relative();
            std::array::from_fn(|i| self.mouse_position[i] + relative[i])
        });
        self.sample_keyboard(input.held_keys());
        if !self.wave_audio && !self.wave_timelines.is_empty() {
            // Play-finished outputs still use the simulated WavePlayer
            // clock. Idle sounds and paused cues do not advance.
            if self.wave_timelines.iter().any(|(&id, timeline)| {
                timeline.playing && !timeline.paused && self.sounds.contains_key(&id)
            }) {
                let sounds = &self.sounds;
                for (&id, timeline) in self.wave_timelines.iter_mut() {
                    if timeline.playing
                        && !timeline.paused
                        && let Some(sound) = sounds.get(&id)
                    {
                        timeline.advance(delta, sound.duration_ms, sound.pitch);
                    }
                }
            }
            if self.sounds.iter().any(|(&id, sound)| {
                sound.playing && !sound.paused && !self.wave_timelines.contains_key(&id)
            }) {
                let timelines = &self.wave_timelines;
                for (&id, sound) in self.sounds.iter_mut() {
                    if sound.playing && !sound.paused && !timelines.contains_key(&id) {
                        sound.advance(delta);
                    }
                }
            }
        } else if self.wave_timelines.is_empty() {
            if self.sounds.values().any(|s| s.playing && !s.paused) {
                for sound in self.sounds.values_mut() {
                    sound.advance(delta);
                }
            }
        } else {
            let any_active = self.sounds.iter().any(|(&id, sound)| {
                self.wave_timelines
                    .get(&id)
                    .map_or(sound.playing && !sound.paused, |t| t.playing && !t.paused)
            });
            if any_active {
                let wave_audio = self.wave_audio;
                let timelines = self.wave_timelines.make_mut();
                for (&id, sound) in self.sounds.iter_mut() {
                    if let Some(timeline) = timelines.get_mut(&id) {
                        timeline.advance(delta, sound.duration_ms, sound.pitch);
                        if wave_audio {
                            sound.set_timeline(*timeline);
                        }
                    } else {
                        sound.advance(delta);
                    }
                }
            }
        }
        if !self.sound_instances.is_empty() {
            for instance in &mut self.sound_instances {
                instance.age_ms += delta;
                instance.sound.advance(delta);
            }
            self.sound_instances
                .retain(|instance| instance.sound.playing);
        }
    }

    /// Directly bind a loaded resource's parameters into a `ParameterGraph` without
    /// allocating an intermediate `ParameterStore`.
    pub fn bind_native_parameters(
        &self,
        key: &str,
        graph: &crate::scene::parameters::ParameterGraph,
        mapping: Vec<u32>,
    ) -> Result<crate::scene::parameters::NativeParameters> {
        let r = self
            .resources
            .get(key)
            .ok_or_else(|| Error("resource not loaded".into()))?;
        let mut owners = Vec::new();
        for (_, instruction) in r.source.bindings.actions.iter() {
            let local_owner = instruction.parameter_owner;
            let owner = local_owner.map(|id| r.mapping[id as usize]);
            for &local in &instruction.operands.local_parameters {
                if matches!(
                    r.source.parameters.entries.get(&local),
                    Some(crate::assets::parameter::Parameter::Owner)
                ) {
                    let class = owner.map(|id| self.objects[&id].class).unwrap_or(19);
                    let guid = crate::scene::value::type_for_class(class)
                        .unwrap_or([0x71d80779, 0x402f42f3]);
                    owners.push((local, crate::assets::parameter::Value::object(guid, owner)));
                }
            }
        }
        graph.bind_native_resource(
            &r.source.parameters,
            mapping,
            &r.message_mapping,
            owners.into_iter(),
        )
    }

    /// Bind local parameter values to objects and message slots in a loaded instance.
    pub fn bind_instance_parameters(
        &self,
        key: &str,
        parameters: &mut crate::scene::parameters::ParameterStore,
    ) -> Result<()> {
        let r = self
            .resources
            .get(key)
            .ok_or_else(|| Error("resource not loaded".into()))?;
        parameters.remap_objects(&r.mapping)?;
        parameters.remap_manager(crate::assets::scene::MESSAGE_MANAGER, &r.message_mapping)?;
        for (_, instruction) in r.source.bindings.actions.iter() {
            let behavior = &instruction.operands;
            let local_owner = instruction.parameter_owner;
            let owner = local_owner.map(|id| r.mapping[id as usize]);
            for &local in &behavior.local_parameters {
                if matches!(
                    r.source.parameters.entries[&local],
                    crate::assets::parameter::Parameter::Owner
                ) {
                    let class = owner.map(|id| self.objects[&id].class).unwrap_or(19);
                    let guid = crate::scene::value::type_for_class(class)
                        .unwrap_or([0x71d80779, 0x402f42f3]);
                    parameters
                        .bind_owner(local, crate::assets::parameter::Value::object(guid, owner))?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[test]
fn translated_parent_preserves_the_native_offset_at_attachment() {
    let mut scene = SceneContext::default();
    let parent = scene.create(33, b"parent".to_vec(), "scene", true).unwrap();
    let child = scene.create(41, b"child".to_vec(), "scene", true).unwrap();
    let basis = [
        [0.0332873091, 0.0980593488, -0.994561672, 0.],
        [-0.00163744902, 0.995169342, 0.098059684, 0.],
        [0.999382973, -0.00163037982, 0.0332880802, 0.],
        [0., 0., 0., 1.],
    ];
    let pos = [341.796814, -617.498169, -555.981201];
    scene.set_matrix(parent, basis, true).unwrap();
    scene.move_hierarchy(parent, pos).unwrap();
    let snap = scene.snapshot();
    let translated = scene.matrix(parent).unwrap();
    let expected = scene.cached_matrix_inverse(parent, translated).unwrap();
    let child_scene = snap.clone().into_scene();
    assert_eq!(
        child_scene
            .cached_matrix_inverse(parent, translated)
            .unwrap(),
        expected
    );
    scene.set_matrix(parent, basis, true).unwrap();
    scene.restore_snapshot(&snap);
    assert_eq!(
        scene.cached_matrix_inverse(parent, translated).unwrap(),
        expected
    );
    let mut pose = identity();
    pose[3][..3].copy_from_slice(&pos);
    scene.set_matrix(child, pose, true).unwrap();
    scene.set_parent(child, Some(parent)).unwrap();
    assert_eq!(
        scene.local_matrix(child).unwrap()[3],
        [-0.0000343322754, 0., 0., 1.]
    );
}

#[cfg(test)]
#[test]
fn named_texture_reuse_keeps_one_ck_id_per_file() {
    use crate::assets::scene::ObjectSlot;
    let mut source = SceneResource::default();
    source.objects = [31, 31, 30]
        .map(|class| ObjectSlot {
            class,
            name: b"shared".to_vec(),
        })
        .into();
    Arc::get_mut(&mut source.bindings)
        .unwrap()
        .reserved
        .extend(0..3);
    let mut scene = SceneContext::default();
    let policy = LoadPolicy {
        reuse_materials: true,
        ..Default::default()
    };
    scene
        .load_with_policy("textures", Arc::new(source), None, policy)
        .unwrap();
    let tex = scene.resolve("textures", 0).unwrap();
    let material = scene.resolve("textures", 2).unwrap();
    assert_eq!(tex, scene.resolve("textures", 1).unwrap());
    assert_eq!(
        scene.object(tex).unwrap().ck_id + 1,
        scene.object(material).unwrap().ck_id
    );
}

#[cfg(test)]
#[test]
fn resource_reuse_only_sees_existing_objects_of_the_same_class() {
    use crate::assets::scene::ObjectSlot;

    let mut scene = SceneContext::default();
    let name = b"shared";
    let material = scene.create(30, name.to_vec(), "old", true).unwrap();
    let mut source = SceneResource::default();
    source.objects = [32, 32, 30]
        .map(|class| ObjectSlot {
            class,
            name: name.to_vec(),
        })
        .into();
    Arc::get_mut(&mut source.bindings)
        .unwrap()
        .reserved
        .extend(0..3);
    let source = Arc::new(source);
    let policy = LoadPolicy {
        reuse_meshes: true,
        reuse_materials: true,
        dynamic: false,
    };
    scene
        .load_with_policy("first", source.clone(), None, policy)
        .unwrap();
    let first = scene.resolve("first", 0).unwrap();
    let second = scene.resolve("first", 1).unwrap();
    assert_ne!(first, second);
    assert_eq!(scene.resolve("first", 2).unwrap(), material);
    assert_eq!(scene.find_global(name, 32), Some(first));
    scene.set_name(first, b"renamed".to_vec()).unwrap();
    scene
        .load_with_policy("second", source, None, policy)
        .unwrap();
    assert_eq!(scene.resolve("second", 0).unwrap(), second);
    assert_eq!(scene.resolve("second", 1).unwrap(), second);
    assert_eq!(scene.resolve("second", 2).unwrap(), material);
}

#[cfg(test)]
#[test]
fn tracking_frame_matches_generic_propagation_across_reparenting_and_fallbacks() {
    let mut scene = SceneContext::default();
    scene.set_headless_presentation(true).unwrap();
    let [base, target, orient, reference, camera, extra] = std::array::from_fn(|i| {
        let id = scene.create(33, vec![i as u8], "rig", true).unwrap();
        let mut m = identity();
        m[3] = [i as f32 * 0.3, -7.25, 0.5, 1.0];
        scene.set_matrix(id, m, true).unwrap();
        id
    });
    for (child, parent) in [(orient, target), (reference, target), (camera, orient)] {
        scene.set_parent(child, Some(parent)).unwrap();
    }
    for case in 0..5 {
        match case {
            1 => scene.set_parent(target, Some(base)).unwrap(),
            2 => {
                scene.local_matrices.remove(&camera);
            }
            3 => scene.set_parent(extra, Some(reference)).unwrap(),
            4 => scene.set_parent(orient, None).unwrap(),
            _ => {}
        }
        let mut expected = scene.clone();
        let mut next = identity();
        next[0] = [0.8, 0.0, -0.6, 0.0];
        next[2] = [0.6, 0.0, 0.8, 0.0];
        next[3] = [-10.2, 1.0, case as f32 * 0.73, 1.0];
        scene.set_tracking_frame(target, next).unwrap();
        expected.set_matrix(target, next, true).unwrap();
        let bits = |m: Matrix| m.map(|row| row.map(f32::to_bits));
        for id in [target, orient, reference, camera, extra] {
            assert_eq!(
                bits(scene.matrix(id).unwrap()),
                bits(expected.matrix(id).unwrap())
            );
            assert_eq!(
                bits(scene.local_matrix(id).unwrap()),
                bits(expected.local_matrix(id).unwrap())
            );
        }
        assert_eq!(scene.visual_revision(), expected.visual_revision());
    }
}
