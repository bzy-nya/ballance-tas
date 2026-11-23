//! Context-wide behavior scheduling and frame-end message delivery.
//!
//! Parameters and object IDs are shared across loaded resources. A session
//! owns the lifecycle; hosts implement physical/device operations through
//! `BlockRunner`. Unknown operations remain errors.
//! Adapted from the fixed CK2 and CKBuildingBlocks manager/script/message
//! sources; versions and upstream license links are in third-party/README.md.
use crate::assets::{
    parameter::*,
    scene::{MESSAGE_MANAGER, SceneResource},
};
use crate::behavior::Dispatch;
use crate::behavior::{BasicBlocks, BlockContext, BlockResult, BlockRunner, Executor};
use crate::context::{Matrix, SceneContext};
use crate::{Error, FrameInput, Result};
use ballance_runtime::{assembly::Assembly, effect::Effect, level::Phase};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

mod activity;
mod energy;
pub(crate) mod extra;
mod level_assembly;
mod music;
mod scan;
pub use extra::ExtraRewardMode;

macro_rules! profile_phase {
    ($phase:expr, $operation:expr) => {{
        #[cfg(feature = "runtime-profile")]
        let _span = crate::profiling::phase($phase);
        $operation
    }};
}

pub type SharedScene = Rc<RefCell<SceneContext>>;
use crate::host::{GameplayRuntimeStats, Host, Lifecycle, RuntimeContext, execute_mechanism};
use crate::parameters::ParameterContext;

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
#[derive(Debug, Clone)]
struct Wait {
    resource: String,
    node: u32,
    slot: usize,
    target: u32,
    kind: Vec<u8>,
}
#[derive(Debug, Clone, Copy)]
struct Activation {
    active: bool,
    reset: bool,
}
#[derive(Debug, Default)]
struct Schedule {
    scripts: BTreeMap<u32, Activation>,
    active: BTreeSet<u32>,
    suppressed: BTreeSet<u32>,
    skipped_bodies: BTreeSet<u32>,
    objects: activity::Activity,
    waits: Vec<Wait>,
    message_watchers: BTreeMap<u32, BTreeSet<(String, u32)>>,
    outgoing: Vec<Message>,
    received: BTreeMap<u32, Vec<Message>>,
    destroy: Vec<u32>,
    destroy_reusable: Vec<u32>,
    destroy_dynamic: Vec<u32>,
}

impl Schedule {
    fn request_script(
        &mut self,
        scene: &mut SceneContext,
        script: u32,
        owner: u32,
        active: bool,
        reset: bool,
        awake: bool,
    ) -> Result<()> {
        if active {
            scene.object_mut(script)?.activity |= 8;
            let owner_object = scene.object_mut(owner)?;
            if awake {
                owner_object.activity |= 8;
            }
            // CKScene::ActivateScript queues the owner at the point of
            // activation (0x2402ef27), separately from the script flags.
            if owner_object.activity & 8 != 0 || owner_object.class == 21 {
                self.objects.change(owner_object.ck_id, owner, 1);
            }
        } else {
            scene.object_mut(script)?.activity &= !8;
        }
        let pending = self.scripts.entry(script).or_insert(Activation {
            active,
            reset: false,
        });
        pending.active = active;
        pending.reset = active && (pending.reset || reset);
        Ok(())
    }

    fn change_owner(&mut self, scene: &SceneContext, owner: u32, delta: i32) -> Result<()> {
        self.objects
            .change(scene.object(owner)?.ck_id, owner, delta);
        Ok(())
    }
}
#[derive(Default)]
struct Executors {
    indices: BTreeMap<String, usize>,
    slots: Vec<Option<Box<Executor<'static>>>>,
}

impl Executors {
    fn index(&self, key: &str) -> Option<usize> {
        self.indices.get(key).copied()
    }

    fn insert(&mut self, key: String, executor: Executor<'static>) {
        let index = *self.indices.entry(key).or_insert_with(|| {
            let index = self.slots.len();
            self.slots.push(None);
            index
        });
        self.slots[index] = Some(Box::new(executor));
    }

    fn get(&self, key: &str) -> Option<&Executor<'static>> {
        self.slots[self.index(key)?].as_deref()
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut Executor<'static>> {
        let index = self.index(key)?;
        self.slots[index].as_deref_mut()
    }

    fn take(&mut self, key: &str) -> Option<(usize, Box<Executor<'static>>)> {
        let index = self.index(key)?;
        Some((index, self.slots[index].take()?))
    }
}

enum ScriptExclusion {
    Remove,
    KeepScheduled,
}

#[derive(Default)]
struct Resources {
    executors: Executors,
    catalog: BTreeMap<String, Arc<SceneResource>>,
    script_exclusions: Vec<(Arc<SceneResource>, u32, ScriptExclusion)>,
    initialize: Vec<String>,
    serial: u64,
    mechanism_stats: GameplayRuntimeStats,
}

impl Resources {
    fn suppress_loaded_scripts(
        &self,
        scene: &mut SceneContext,
        key: &str,
        schedule: &mut Schedule,
    ) -> Result<()> {
        for (source, script, exclusion) in &self.script_exclusions {
            let loaded = &scene.resources[key];
            if Arc::ptr_eq(source, &loaded.source) {
                let live = loaded.mapping[*script as usize];
                if live != 0 {
                    match exclusion {
                        ScriptExclusion::Remove => {
                            scene.object_mut(live)?.activity &= !(1 | 8);
                            schedule.suppressed.insert(live);
                        }
                        ScriptExclusion::KeepScheduled => {
                            schedule.skipped_bodies.insert(live);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// The live context used by both lazy parameter operations and forced `Op`
/// building blocks. Object/table queries never use a saved snapshot.
#[derive(Debug, Clone)]
pub struct ContextEnvironment {
    pub scene: SharedScene,
}
impl crate::operation::Environment for ContextEnvironment {
    fn operation(&self, guid: Guid, a: &Value, b: &Value, target: Guid) -> Result<Option<Value>> {
        let scene = self.scene.borrow();
        let object = || {
            a.object_id()
                .map(|id| id.filter(|id| scene.object(*id).is_ok()))
        };
        let result = match guid {
            [0x35aa0ddb, 0x7a5e3335] => {
                let Some(id) = object()? else { return Ok(None) };
                Value::word(target, scene.object(id)?.class)
            }
            [0x599203f6, 0x23b06096] => {
                let class = crate::value::class_for_type(target)
                    .ok_or_else(|| Error("name lookup result is not an object type".into()))?;
                Value::object(target, scene.find_global(a.string()?, class))
            }
            [0xfb556b23, 0x69b22a75] => Value::integer(
                object()?
                    .and_then(|id| scene.tables.get(&id))
                    .map_or(0, |table| table.rows.len() as i32),
            ),
            [0x551c20ba, 0x20da6d50] => Value::integer(
                object()?.map_or(0, |id| scene.object(id).unwrap().scripts.len() as i32),
            ),
            [0x250020d4, 0x10d51b91] => {
                let id = if let Some(id) = object()? {
                    let scripts = &scene.object(id)?.scripts;
                    if b.guid == STRING {
                        let name = b.string()?;
                        scripts
                            .iter()
                            .find(|&&id| {
                                scene.object(id).is_ok_and(|o| {
                                    name.is_empty() || o.name.windows(name.len()).any(|s| s == name)
                                })
                            })
                            .copied()
                    } else {
                        usize::try_from(b.as_int()?)
                            .ok()
                            .and_then(|i| scripts.get(i))
                            .copied()
                    }
                } else {
                    None
                };
                Value::object(target, id)
            }
            [0x5939156e, 0x62ab3472] => {
                let Some(id) = object()? else { return Ok(None) };
                Value::text(&scene.object(id)?.name)
            }
            [0x44df6f61, 0x5f8f55c8] if a.guid == OBJECT_ARRAY => {
                Value::integer(a.object_array()?.len() as i32)
            }
            [0x44df6f61, 0x5f8f55c8] => Value::integer(
                object()?.map_or(0, |id| scene.object(id).unwrap().group.len() as i32),
            ),
            [0x660f5c52, 0x0adf7be9] if a.guid == OBJECT_ARRAY => Value::object(
                target,
                usize::try_from(b.as_int()?)
                    .ok()
                    .and_then(|i| a.object_array().ok()?.get(i).copied().flatten()),
            ),
            [0x660f5c52, 0x0adf7be9] => {
                let id = object()?.and_then(|id| {
                    usize::try_from(b.as_int().ok()?)
                        .ok()
                        .and_then(|i| scene.object(id).ok()?.group.get(i).copied())
                });
                Value::object(target, id)
            }
            [0x6a5c5061, 0x5efe7428] => Value::object(
                target,
                object()?.and_then(|id| scene.object(id).unwrap().current_mesh),
            ),
            [0x765f7aa3, 0x33d679b2] => {
                let Some(id) = object()? else { return Ok(None) };
                let (mesh, mapping) = scene.mesh(id)?;
                Value::objects(
                    target,
                    mesh.materials
                        .iter()
                        // Render group zero is the reserved unassigned group;
                        // CKMesh::GetMaterial(i) addresses group i + 1.
                        .skip(1)
                        .map(|id| id.map(|id| mapping[id as usize])),
                )
            }
            guid @ ([0x0f9e20cc, 0x6ea10a47] | [0x13684596, 0x0ab57f34]) => {
                let Some(id) = object()? else { return Ok(None) };
                let object = scene.object(id)?;
                let key = if guid[0] == 0x0f9e20cc {
                    "diffuse"
                } else {
                    "emissive"
                };
                if let Some(value) = object.properties.get(key) {
                    crate::value::convert(value, target)?
                } else {
                    let resource = &scene.resources[&object.resource];
                    let material = resource
                        .source
                        .material(object.local)?
                        .ok_or_else(|| Error("color operation target is not a material".into()))?;
                    Value::floats(
                        target,
                        if key == "diffuse" {
                            material.diffuse
                        } else {
                            material.emissive
                        },
                    )
                }
            }
            [0x6b8c78bd, 0x7b846d3c] => {
                let material = if let Some(id) = object()? {
                    if let Some(entity) = scene.entities_2d.get(&id) {
                        return Ok(Some(Value::object(target, entity.material)));
                    }
                    let (mesh, map) = scene.mesh(id)?;
                    usize::try_from(b.as_int()?)
                        .ok()
                        .and_then(|i| i.checked_add(1))
                        .and_then(|i| mesh.materials.get(i).copied().flatten())
                        .map(|id| map[id as usize])
                } else {
                    None
                };
                Value::object(target, material)
            }
            [0x4bc87aea, 0x6b5b643e] => {
                let Some(id) = object()? else { return Ok(None) };
                if let Some(entity) = scene.entities_2d.get(&id) {
                    let hom = b.guid == BOOL && b.boolean()?;
                    let o = scene.object(id)?;
                    if hom {
                        let homogeneous = o
                            .properties
                            .get("homogeneous_coordinates")
                            .map(|v| v.boolean())
                            .transpose()?
                            .unwrap_or(entity.flags & 0x200 != 0);
                        if !homogeneous {
                            return Ok(None);
                        }
                        if let Some(position) = o.properties.get("position_2d") {
                            crate::value::convert(position, target)?
                        } else {
                            Value::floats(target, entity.rect[..2].iter().copied())
                        }
                    } else {
                        Value::floats(target, scene.rect_2d(id)?[..2].iter().copied())
                    }
                } else {
                    Value::floats(target, scene.matrix(id)?[3][..3].iter().copied())
                }
            }
            [0x389f72bd, 0x7aef3482] => {
                let Some(id) = object()? else { return Ok(None) };
                Value::real(target, scene.matrix(id)?[3][1])
            }
            [0x472851ba, 0x5ccc2831] => {
                let Some(id) = object()? else { return Ok(None) };
                Value::floats(target, scene.matrix(id)?.into_iter().flatten())
            }
            [0x31a7649f, 0x305e5164] => {
                let Some(id) = object()? else { return Ok(None) };
                Value::floats(target, scene.bounding_box(id, false)?)
            }
            _ => {
                return Err(Error(format!(
                    "unregistered context operation {guid:08x?}, {:?}, {:?} -> {target:08x?}",
                    a.guid, b.guid
                )));
            }
        };
        Ok(Some(result))
    }
}

#[path = "session/mechanisms.rs"]
mod mechanisms;

pub struct Session {
    scene: SharedScene,
    values: ParameterContext,
    resources: Resources,
    schedule: Schedule,
    scheduled_objects: Vec<u32>,
    mechanism_frame: Option<mechanisms::Frame>,
    frame: u64,
    valid: bool,
    assembly_capture: RefCell<Option<AssemblyCapture>>,
}

struct AssemblyCapture {
    resource: String,
    assembly: Assembly,
    complete: bool,
    layout: Arc<BTreeSet<u32>>,
}
impl Default for Session {
    fn default() -> Self {
        Self {
            scene: Rc::new(RefCell::new(SceneContext::default())),
            values: ParameterContext::default(),
            resources: Resources::default(),
            schedule: Schedule::default(),
            scheduled_objects: Vec::new(),
            mechanism_frame: None,
            frame: 0,
            valid: true,
            assembly_capture: RefCell::default(),
        }
    }
}
impl Session {
    /// Observe the original construction entry for the offline asset importer.
    pub fn record_assembly(&self, resource: &str, source: &SceneResource, entry: u32) {
        *self.assembly_capture.borrow_mut() = Some(AssemblyCapture {
            resource: resource.into(),
            assembly: Assembly {
                entry,
                frames: Vec::new(),
                sound_preload: None,
                layout: Vec::new(),
            },
            complete: false,
            layout: Arc::new(crate::behavior::layout_scope(source)),
        });
    }

    pub fn take_assembly(&self) -> Option<Assembly> {
        let mut capture = self.assembly_capture.borrow_mut();
        if capture.as_ref().is_some_and(|capture| capture.complete) {
            capture.take().map(|capture| capture.assembly)
        } else {
            None
        }
    }

    pub fn mechanisms() -> Self {
        let mut session = Self::default();
        session.values = ParameterContext::indexed();
        session.mechanism_frame = Some(Default::default());
        session
    }

    pub fn set_particle_mode(&mut self, mode: crate::particles::ParticleMode) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        if mode != scene.particle_mode && !scene.emitters.is_empty() {
            return Err(Error(
                "particle mode cannot change with live emitters".into(),
            ));
        }
        scene.particle_mode = mode;
        Ok(())
    }

    /// Configure whether 2D HUD text registers render bindings before loading a scene.
    pub fn set_hud_render_bindings(&mut self, enabled: bool) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        if enabled != scene.hud_render_bindings && !scene.resources.is_empty() {
            return Err(Error(
                "HUD render bindings cannot change with loaded scenes".into(),
            ));
        }
        scene.hud_render_bindings = enabled;
        Ok(())
    }

    /// Emit native wave cues to presentation as well as the frame clock.
    pub fn set_wave_audio(&mut self, enabled: bool) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        if enabled != scene.wave_audio && !scene.resources.is_empty() {
            return Err(Error("wave audio cannot change with loaded scenes".into()));
        }
        scene.wave_audio = enabled;
        Ok(())
    }

    pub fn set_extra_reward_mode(&mut self, mode: ExtraRewardMode) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        if mode != scene.extra_reward_mode && !scene.extras.is_empty() {
            return Err(Error(
                "extra reward mode cannot change with live rewards".into(),
            ));
        }
        scene.extra_reward_mode = mode;
        Ok(())
    }

    pub fn scene(&self) -> SharedScene {
        self.scene.clone()
    }
    pub fn parameters(&self) -> ParameterContext {
        self.values.clone()
    }
    pub fn frame(&self) -> u64 {
        self.frame
    }
    pub fn gameplay_runtime_stats(&self) -> Option<&GameplayRuntimeStats> {
        self.mechanism_frame
            .as_ref()
            .map(|_| &self.resources.mechanism_stats)
    }

    pub fn executor(&self, key: &str) -> Result<&Executor<'static>> {
        self.resources
            .executors
            .get(key)
            .ok_or_else(|| Error("resource not loaded".into()))
    }
    pub fn parameter(&self, id: u32) -> Result<Value> {
        self.values.read(id)
    }
    pub fn set_parameter(&mut self, id: u32, value: Value) -> Result<()> {
        self.check()?;
        self.values.write(id, value)
    }
    /// Loading does not choose or manually wire game subgraphs. The caller
    /// activates scene scripts using their context IDs after scene selection.
    pub fn load(
        &mut self,
        key: &str,
        resource: Arc<SceneResource>,
        placement: Option<Matrix>,
    ) -> Result<()> {
        self.check()?;
        self.validate_resource(&resource)?;
        self.resources
            .catalog
            .entry(key.to_ascii_lowercase())
            .or_insert_with(|| resource.clone());
        self.load_instance(key, resource, placement)
    }
    fn validate_resource(&self, resource: &SceneResource) -> Result<()> {
        match (self.mechanism_frame.is_some(), resource.execution.is_some()) {
            (true, true) => Ok(()),
            (false, false) => Executor::new(resource, 80_000).map(|_| ()),
            _ => Err(Error(
                "scene resource does not match the session runtime".into(),
            )),
        }
    }

    fn load_instance(
        &mut self,
        key: &str,
        resource: Arc<SceneResource>,
        placement: Option<Matrix>,
    ) -> Result<()> {
        let (mut executor, mapping) = {
            let mut scene = self.scene.borrow_mut();
            scene.load(key, resource, placement)?;
            self.resources
                .suppress_loaded_scripts(&mut scene, key, &mut self.schedule)?;
            let mapping = scene.resources[key].mapping.clone();
            (scene.executor(key)?, mapping)
        };
        executor
            .parameters_mut()?
            .bind_shared(self.values.clone(), mapping)?;
        self.scene
            .borrow_mut()
            .bind_structured_parameters(key, &self.values)?;
        executor
            .parameters_mut()?
            .bind_environment(Rc::new(ContextEnvironment {
                scene: self.scene.clone(),
            }));
        self.resources.executors.insert(key.into(), executor);
        self.resources.initialize.push(key.into());
        Ok(())
    }
    pub fn register(&mut self, key: &str, resource: Arc<SceneResource>) -> Result<()> {
        if self
            .resources
            .catalog
            .insert(key.to_ascii_lowercase(), resource)
            .is_some()
        {
            return Err(Error("duplicate resource catalog key".into()));
        }
        Ok(())
    }
    /// Exclude a named attached script in every instance of its registered
    /// resource. Returns whether the resource contains the script. Configure
    /// exclusions before loading any scenes.
    pub fn suppress_script(&mut self, resource: &str, name: &[u8]) -> Result<bool> {
        self.exclude_script(resource, name, ScriptExclusion::Remove)
    }

    /// Skip an attached script's frame execution while retaining its authored
    /// activation and owner ordering. Use for a script that normally stays
    /// scheduled until explicitly deactivated.
    pub fn suppress_script_body(&mut self, resource: &str, name: &[u8]) -> Result<bool> {
        self.exclude_script(resource, name, ScriptExclusion::KeepScheduled)
    }

    fn exclude_script(
        &mut self,
        resource: &str,
        name: &[u8],
        exclusion: ScriptExclusion,
    ) -> Result<bool> {
        self.check()?;
        if !self.scene.borrow().resources.is_empty() {
            return Err(Error(
                "script exclusions require an unloaded session".into(),
            ));
        }
        let source = self
            .resources
            .catalog
            .get(&resource.to_ascii_lowercase())
            .ok_or_else(|| Error(format!("resource {resource} is not registered")))?;
        let mut scripts = source
            .owners
            .values()
            .flat_map(|owner| owner.scripts.iter().copied())
            .filter(|&script| {
                source
                    .document
                    .objects
                    .get(script as usize)
                    .is_some_and(|object| object.name == name)
            });
        let Some(script) = scripts.next() else {
            return Ok(false);
        };
        if scripts.any(|id| id != script) {
            return Err(Error("ambiguous attached script exclusion".into()));
        }
        if let Some((_, _, mode)) = self
            .resources
            .script_exclusions
            .iter_mut()
            .find(|(entry, slot, _)| Arc::ptr_eq(entry, source) && *slot == script)
        {
            *mode = exclusion;
        } else {
            self.resources
                .script_exclusions
                .push((source.clone(), script, exclusion));
        }
        Ok(true)
    }

    pub fn has_registered_resource(&self, key: &str) -> bool {
        self.resources
            .catalog
            .contains_key(&key.to_ascii_lowercase())
    }
    pub fn load_registered(&mut self, key: &str) -> Result<()> {
        let resource = self
            .resources
            .catalog
            .get(&key.to_ascii_lowercase())
            .cloned()
            .ok_or_else(|| Error(format!("resource {key} is not registered")))?;
        self.load(key, resource, None)
    }
    /// Instantiate an existing source under a separate scene key.
    /// The instance is initialized on the next Play or Process boundary.
    pub fn instantiate_registered(
        &mut self,
        source: &str,
        instance: &str,
        placement: Option<Matrix>,
    ) -> Result<()> {
        self.check()?;
        let resource = self
            .resources
            .catalog
            .get(&source.to_ascii_lowercase())
            .cloned()
            .ok_or_else(|| Error(format!("resource {source} is not registered")))?;
        self.validate_resource(&resource)?;
        self.load_instance(instance, resource, placement)
    }
    /// CKContext::Play starts the scripts selected by the loaded level scene.
    /// Added documents subsequently inherit their own saved scene descriptors.
    pub fn play(&mut self, input: &dyn FrameInput, host: &mut impl Host) -> Result<()> {
        self.check()?;
        self.initialize(input, host)?;
        let scripts = {
            let mut scene = self.scene.borrow_mut();
            let attached: BTreeSet<_> = scene
                .objects()
                .flat_map(|o| o.scripts.iter().copied())
                .collect();
            let ids: Vec<_> = scene.objects().map(|o| o.id).collect();
            let mut scripts = Vec::new();
            for id in ids {
                let object = scene.object_mut(id)?;
                if object.activity & 1 != 0 {
                    object.activity |= 8;
                } else if object.activity & 0x10 != 0 {
                    object.activity &= !8;
                }
                if object.class == 8 && object.activity & 1 != 0 && attached.contains(&id) {
                    scripts.push((id, object.activity & 0x40 != 0));
                }
            }
            scripts
        };
        for (script, reset) in scripts {
            self.activate(script, true, reset, true)?;
        }
        Ok(())
    }
    fn initialize(&mut self, input: &dyn FrameInput, host: &mut impl Host) -> Result<()> {
        while let Some(key) = self.resources.initialize.pop() {
            host.loaded(&RuntimeContext {
                resource: &key,
                scene: &self.scene,
                parameters: &self.values,
            })?;
            let (slot, mut executor) = self
                .resources
                .executors
                .take(&key)
                .ok_or_else(|| Error("loaded resource has no executor".into()))?;
            let mut runner = SessionRunner {
                key: &key,
                scene: &self.scene,
                parameters: &self.values,
                schedule: &mut self.schedule,
                resources: &mut self.resources,
                host,
            };
            executor.initialize(input, &mut runner)?;
            self.resources.executors.slots[slot] = Some(executor);
            host.after_load(&RuntimeContext {
                resource: &key,
                scene: &self.scene,
                parameters: &self.values,
            })?;
        }
        Ok(())
    }
    pub fn copy_resource(
        &mut self,
        source: &str,
        instance: &str,
        placement: Option<Matrix>,
    ) -> Result<()> {
        let resource = self
            .scene
            .borrow()
            .resources
            .get(source)
            .ok_or_else(|| Error("copy source is not loaded".into()))?
            .source
            .clone();
        self.load(instance, resource, placement)
    }
    pub fn activate(&mut self, script: u32, active: bool, reset: bool, awake: bool) -> Result<()> {
        self.check()?;
        if self.schedule.suppressed.contains(&script) {
            return Ok(());
        }
        let mut scene = self.scene.borrow_mut();
        let owner = scene
            .script_owner(script)
            .filter(|_| scene.object(script).is_ok_and(|object| object.class == 8))
            .ok_or_else(|| Error("activation target is not an attached script".into()))?;
        self.schedule
            .request_script(&mut scene, script, owner, active, reset, awake)
    }
    pub fn is_active(&self, script: u32) -> bool {
        self.schedule.active.contains(&script)
    }
    pub fn send(&mut self, message: Message) -> Result<()> {
        self.check()?;
        if message.kind.is_empty() {
            return Err(Error("empty message type".into()));
        }
        self.schedule.outgoing.push(message);
        Ok(())
    }
    /// External manager activation, equivalent to ActivateInput/Activate on a
    /// live behavior. The enclosing authored script resumes without reset.
    pub fn signal(&mut self, behavior: u32, slot: usize, output: bool) -> Result<()> {
        self.check()?;
        self.signal_inner(behavior, slot, output)
    }
    fn signal_inner(&mut self, behavior: u32, slot: usize, output: bool) -> Result<()> {
        let (key, local, root, owner) = {
            let scene = self.scene.borrow();
            let object = scene.object(behavior)?;
            let resource = &scene.resources[&object.resource];
            let fallback;
            let roots = if let Some(entries) = resource.source.wake_entries(object.local) {
                entries
            } else {
                fallback = resource
                    .source
                    .owners
                    .values()
                    .flat_map(|owner| owner.scripts.iter().copied())
                    .filter(|&entry| descendant(&resource.source, object.local, entry))
                    .collect::<Vec<_>>();
                &fallback
            };
            let [root] = roots else {
                return Err(Error(
                    "manager signal requires one enclosing attached script".into(),
                ));
            };
            (
                object.resource.clone(),
                object.local,
                resource.mapping[*root as usize],
                scene.behavior_owner(&object.resource, object.local)?,
            )
        };
        if self.schedule.suppressed.contains(&root) {
            return Ok(());
        }
        let executor = self
            .resources
            .executors
            .get_mut(&key)
            .ok_or_else(|| Error("signal resource has no executor".into()))?;
        if output {
            executor.deliver(local, slot)?;
        } else {
            executor.activate(local, slot)?;
        }
        if self.schedule.active.insert(root) {
            self.invalidate_mechanism_frame();
        }
        if !self.scheduled_objects.contains(&owner) {
            self.schedule.change_owner(&self.scene.borrow(), owner, 1)?;
        }
        Ok(())
    }
    pub fn received(&self, object: u32) -> &[Message] {
        self.schedule
            .received
            .get(&object)
            .map_or(&[], Vec::as_slice)
    }
    fn check(&self) -> Result<()> {
        if self.valid {
            Ok(())
        } else {
            Err(Error(
                "session invalidated by a failed frame; reconstruct context".into(),
            ))
        }
    }
    /// Behavior phase followed by message PostProcess. Physics and other
    /// managers are advanced explicitly by the owning application.
    pub fn step(&mut self, input: &dyn FrameInput, host: &mut impl Host) -> Result<()> {
        self.check()?;
        input.validate()?;
        if self.mechanism_frame.is_some() {
            return Err(Error("machine session requires a level plan".into()));
        }
        self.valid = false;
        self.step_inner(input, host)?;
        self.frame += 1;
        self.valid = true;
        Ok(())
    }
    fn step_inner(&mut self, input: &dyn FrameInput, host: &mut impl Host) -> Result<()> {
        profile_phase!(Phase::InitializeResources, self.initialize(input, host))?;
        profile_phase!(
            Phase::SampleDevicesAndMedia,
            self.sample_devices(input, host)
        )?;
        profile_phase!(
            Phase::ApplyTransitions,
            self.apply_activation_requests(input, host)
        )?;
        profile_phase!(Phase::RunMechanisms, self.run_legacy_scripts(input, host))?;
        profile_phase!(Phase::DeliverMessages, self.post_messages())?;
        profile_phase!(
            Phase::AdvancePhysics,
            host.postprocess(input, &self.scene, &self.values)
        )?;
        profile_phase!(Phase::ApplyHostCommands, self.apply_commands(host))?;
        profile_phase!(Phase::RemoveDestroyed, self.remove_destroyed(input, host))
    }

    fn run_legacy_scripts(&mut self, input: &dyn FrameInput, host: &mut impl Host) -> Result<()> {
        for owner in self.scheduled_objects.clone() {
            let scripts = self.scene.borrow().object(owner)?.scripts.clone();
            let mut executed = false;
            for id in scripts {
                if !self.schedule.active.contains(&id) {
                    continue;
                }
                self.execute_script(id, input, host)?;
                executed = true;
            }
            if !executed {
                self.schedule
                    .change_owner(&self.scene.borrow(), owner, -1)?;
            }
        }
        Ok(())
    }

    /// Run a level frame under the Ballance plan. The session supplies scene
    /// values, input and effects through the phase and script adapters.
    pub fn step_mechanisms(
        &mut self,
        level: &ballance_runtime::level::FramePlan,
        start_entry: bool,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<()> {
        self.check()?;
        input.validate()?;
        if self.mechanism_frame.is_none() {
            return Err(Error("mechanism frame requires a machine session".into()));
        }
        // Activating saved entry descriptors is an import operation. All
        // subsequent flow executes under the loaded plan.
        if start_entry {
            self.play(input, host)?;
        }
        self.valid = false;
        level.run(|phase| {
            profile_phase!(
                phase,
                match phase {
                    Phase::InitializeResources => self.initialize(input, host),
                    Phase::SampleDevicesAndMedia => self.sample_devices(input, host),
                    Phase::ApplyTransitions => self.apply_activation_requests(input, host),
                    Phase::RunMechanisms => self.run_mechanisms(input, host),
                    Phase::DeliverMessages => self.post_messages(),
                    Phase::AdvancePhysics => host.postprocess(input, &self.scene, &self.values),
                    Phase::ApplyHostCommands => self.apply_commands(host),
                    Phase::RemoveDestroyed => self.remove_destroyed(input, host),
                }
            )
        })?;
        self.frame += 1;
        self.valid = true;
        Ok(())
    }

    fn sample_devices(&mut self, input: &dyn FrameInput, host: &mut impl Host) -> Result<()> {
        {
            let mut scene = self.scene.borrow_mut();
            let delta = input.delta_millis();
            scene.mouse_position = input.mouse_absolute().unwrap_or_else(|| {
                let relative = input.mouse_relative();
                std::array::from_fn(|i| scene.mouse_position[i] + relative[i])
            });
            scene.sample_keyboard(input.held_keys());
            let scene = &mut *scene;
            if !scene.wave_audio && !scene.wave_timelines.is_empty() {
                // Play-finished outputs still use the simulated WavePlayer
                // clock. Idle sounds and paused cues do not advance.
                for (&id, timeline) in &mut scene.wave_timelines {
                    if timeline.playing
                        && !timeline.paused
                        && let Some(sound) = scene.sounds.get(&id)
                    {
                        timeline.advance(delta, sound.duration_ms, sound.pitch);
                    }
                }
                for (&id, sound) in &mut scene.sounds {
                    if sound.playing && !sound.paused && !scene.wave_timelines.contains_key(&id) {
                        sound.advance(delta);
                    }
                }
            } else if scene.wave_timelines.is_empty() {
                for sound in scene.sounds.values_mut() {
                    sound.advance(delta);
                }
            } else {
                for (&id, sound) in &mut scene.sounds {
                    if let Some(timeline) = scene.wave_timelines.get_mut(&id) {
                        timeline.advance(delta, sound.duration_ms, sound.pitch);
                        if scene.wave_audio {
                            sound.set_timeline(*timeline);
                        }
                    } else {
                        sound.advance(delta);
                    }
                }
            }
            for instance in &mut scene.sound_instances {
                instance.age_ms += delta;
                instance.sound.advance(delta);
            }
            scene
                .sound_instances
                .retain(|instance| instance.sound.playing);
        }
        host.preprocess(input, &self.scene, &self.values)?;
        Ok(())
    }

    fn apply_activation_requests(
        &mut self,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<()> {
        let mut changed = false;
        let mut added = false;
        for (id, change) in self.schedule.objects.drain() {
            if change < 0 {
                let len = self.scheduled_objects.len();
                self.scheduled_objects.retain(|o| *o != id);
                changed |= len != self.scheduled_objects.len();
            // The retail branch at 0x2400c84d also adds a net-zero entry.
            } else if !self.scheduled_objects.contains(&id) {
                self.scheduled_objects.push(id);
                added = true;
            }
        }
        let pending = std::mem::take(&mut self.schedule.scripts);
        for (id, request) in pending {
            let (key, local) = {
                let scene = self.scene.borrow();
                let object = scene.object(id)?;
                (object.resource.clone(), object.local)
            };
            let (slot, mut executor) = self
                .resources
                .executors
                .take(&key)
                .ok_or_else(|| Error("script resource is not loaded".into()))?;
            if request.reset {
                self.schedule.waits.retain(|w| {
                    w.resource != key
                        || !descendant(&self.scene.borrow().resources[&key].source, w.node, local)
                });
                let mut runner = SessionRunner {
                    key: &key,
                    scene: &self.scene,
                    schedule: &mut self.schedule,
                    parameters: &self.values,
                    resources: &mut self.resources,
                    host,
                };
                executor.reset(local, input, &mut runner)?;
            }
            executor.set_active(local, request.active)?;
            {
                // A script can finish executing while its render callbacks
                // remain installed. Notify explicit activation requests even
                // when it is no longer in the execution queue.
                let mut selected = BTreeSet::new();
                let mut pending = vec![local];
                {
                    let scene = self.scene.borrow();
                    let resource = &scene.resources[&key].source;
                    if let Some(commands) = resource.reset_commands(local) {
                        use crate::assets::frozen::Reset;
                        selected.extend(commands.iter().filter_map(|command| {
                            if let Reset::Restore(slot) = *command {
                                Some(slot)
                            } else {
                                None
                            }
                        }));
                    } else {
                        while let Some(node) = pending.pop() {
                            if selected.insert(node) {
                                pending.extend(
                                    resource.graph.behaviors[&node].children.iter().copied(),
                                );
                            }
                        }
                    }
                }
                let mut runner = SessionRunner {
                    key: &key,
                    scene: &self.scene,
                    schedule: &mut self.schedule,
                    parameters: &self.values,
                    resources: &mut self.resources,
                    host,
                };
                executor.notify_selected(
                    if request.active {
                        Lifecycle::Activate
                    } else {
                        Lifecycle::Deactivate
                    },
                    input,
                    &mut runner,
                    &selected,
                )?;
            }
            self.resources.executors.slots[slot] = Some(executor);
            if request.active {
                changed |= self.schedule.active.insert(id);
            } else {
                changed |= self.schedule.active.remove(&id);
            }
        }
        // The same CK sort is used for equal-priority owners and graph children.
        if added {
            crate::behavior::sort_objects(&mut self.scheduled_objects, |a, b| {
                self.scene
                    .borrow()
                    .object(*b)
                    .unwrap()
                    .priority
                    .wrapping_sub(self.scene.borrow().object(*a).unwrap().priority)
                    .cmp(&0)
            });
        }
        if changed || added {
            self.invalidate_mechanism_frame();
        }
        Ok(())
    }

    fn execute_script(
        &mut self,
        id: u32,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<()> {
        let (key, local) = {
            let scene = self.scene.borrow();
            let object = scene.object(id)?;
            (object.resource.clone(), object.local)
        };
        let index = self
            .resources
            .executors
            .index(&key)
            .ok_or_else(|| Error("script resource is not loaded".into()))?;
        self.advance_bound(id, &key, index, local, input, host)
            .map(|_| ())
    }

    fn advance_bound(
        &mut self,
        id: u32,
        key: &str,
        index: usize,
        local: u32,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<bool> {
        if self.schedule.skipped_bodies.contains(&id) {
            // Retain the original active owner in CK's unstable priority sort.
            return Ok(true);
        }
        #[cfg(feature = "runtime-profile")]
        let _span = crate::profiling::script(key, local, || {
            self.scene.borrow().object(id).map_or_else(
                |_| String::new(),
                |object| String::from_utf8_lossy(&object.name).into_owned(),
            )
        });
        let mut executor = self.resources.executors.slots[index]
            .take()
            .ok_or_else(|| Error("script resource is not loaded".into()))?;
        let mut capture = self.assembly_capture.get_mut().as_mut().filter(|capture| {
            !capture.complete && capture.resource == key && capture.assembly.entry == local
        });
        if let Some(capture) = &capture {
            executor.assembly_capture = Some(crate::behavior::LayoutCapture {
                commands: Vec::new(),
                records: Vec::new(),
                scope: capture.layout.clone(),
                offset: capture.assembly.layout.len(),
            });
        }
        let mut runner = SessionRunner {
            key,
            scene: &self.scene,
            schedule: &mut self.schedule,
            parameters: &self.values,
            resources: &mut self.resources,
            host,
        };
        let layout_before = executor.assembled_layout_operations;
        let result = executor
            .execute_frame(local, input, &mut runner)
            .and_then(|()| executor.is_active(local));
        self.resources.mechanism_stats.level_layout_operations +=
            executor.assembled_layout_operations - layout_before;
        if let (Some(capture), Some(operations), Ok(active)) =
            (capture.take(), executor.assembly_capture.take(), &result)
        {
            capture.assembly.frames.push(operations.commands);
            capture.assembly.layout.extend(operations.records);
            capture.complete = !*active;
        }
        self.resources.executors.slots[index] = Some(executor);
        let active = result?;
        if !active {
            self.schedule.active.remove(&id);
        }
        Ok(active)
    }

    fn apply_commands(&mut self, host: &mut impl Host) -> Result<()> {
        for command in host.commands() {
            match command {
                crate::host::Command::Send(message) => self.schedule.outgoing.push(message),
                crate::host::Command::ActivateInput { behavior, slot } => {
                    self.signal_inner(behavior, slot, false)?
                }
                crate::host::Command::ActivateOutput { behavior, slot } => {
                    self.signal_inner(behavior, slot, true)?
                }
            }
        }
        Ok(())
    }

    fn remove_destroyed(&mut self, input: &dyn FrameInput, host: &mut impl Host) -> Result<()> {
        if self.schedule.destroy.is_empty()
            && self.schedule.destroy_reusable.is_empty()
            && self.schedule.destroy_dynamic.is_empty()
        {
            return Ok(());
        }
        let normal = std::mem::take(&mut self.schedule.destroy);
        let reusable = std::mem::take(&mut self.schedule.destroy_reusable);
        let dynamic = std::mem::take(&mut self.schedule.destroy_dynamic);
        let mut destroyed = normal
            .iter()
            .chain(&reusable)
            .chain(&dynamic)
            .copied()
            .collect::<BTreeSet<_>>();
        if !destroyed.is_empty() {
            self.invalidate_mechanism_frame();
            let mut callbacks = BTreeMap::<String, BTreeSet<u32>>::new();
            {
                let scene = self.scene.borrow();
                scene.include_structured_members(&mut destroyed);
                for &id in &destroyed {
                    if let Ok(object) = scene.object(id)
                        && object.class == 8
                    {
                        callbacks
                            .entry(object.resource.clone())
                            .or_default()
                            .insert(object.local);
                    }
                }
            }
            for (key, selected) in callbacks {
                let (slot, mut executor) = self
                    .resources
                    .executors
                    .take(&key)
                    .ok_or_else(|| Error("deleted behavior has no executor".into()))?;
                let mut runner = SessionRunner {
                    key: &key,
                    scene: &self.scene,
                    parameters: &self.values,
                    schedule: &mut self.schedule,
                    resources: &mut self.resources,
                    host,
                };
                executor.notify_selected(Lifecycle::Delete, input, &mut runner, &selected)?;
                self.resources.executors.slots[slot] = Some(executor);
            }
            host.destroyed(
                &destroyed.iter().copied().collect::<Vec<_>>(),
                &self.scene,
                &self.values,
            )?;
            self.scene
                .borrow_mut()
                .delete_scheduled(&destroyed, normal, reusable, dynamic);
            self.values.remove(&destroyed);
            self.schedule.active.retain(|id| !destroyed.contains(id));
            self.schedule
                .skipped_bodies
                .retain(|id| !destroyed.contains(id));
            self.schedule
                .suppressed
                .retain(|id| !destroyed.contains(id));
            self.schedule
                .scripts
                .retain(|id, _| !destroyed.contains(id));
            self.schedule.objects.remove_deleted(&destroyed);
            self.scheduled_objects.retain(|id| !destroyed.contains(id));
            self.schedule
                .waits
                .retain(|wait| !destroyed.contains(&wait.target));
            self.schedule
                .message_watchers
                .retain(|owner, _| !destroyed.contains(owner));
        }
        Ok(())
    }
    fn post_messages(&mut self) -> Result<()> {
        let mut activated = false;
        self.schedule.received.clear();
        if self.schedule.outgoing.is_empty() {
            return Ok(());
        }
        for message in std::mem::take(&mut self.schedule.outgoing) {
            let scene = self.scene.borrow();
            let mut recipients = match message.recipient {
                Recipient::Single(id) => vec![id],
                Recipient::Group(id) => {
                    let mut group = scene.object(id)?.group.clone();
                    group.push(id);
                    group
                }
                Recipient::Broadcast(class) => scene
                    .objects()
                    .filter(|o| crate::value::is_child_class(o.class, class))
                    .map(|o| o.id)
                    .collect(),
            };
            recipients.retain(|id| scene.object(*id).is_ok());
            for &id in &recipients {
                self.schedule
                    .received
                    .entry(id)
                    .or_default()
                    .push(message.clone());
            }
            let mut retained = Vec::new();
            for wait in std::mem::take(&mut self.schedule.waits) {
                if wait.kind == message.kind && recipients.contains(&wait.target) {
                    self.resources
                        .executors
                        .get_mut(&wait.resource)
                        .ok_or_else(|| Error("message waiter resource was unloaded".into()))?
                        .deliver(wait.node, wait.slot)?;
                    // Wake all script ancestors, without executing the wait again.
                    let resource = &scene.resources[&wait.resource];
                    if let Some(entries) = resource.source.wake_entries(wait.node) {
                        for &entry in entries {
                            let live = resource.mapping[entry as usize];
                            if !self.schedule.suppressed.contains(&live) {
                                activated |= self.schedule.active.insert(live);
                            }
                        }
                    } else {
                        for owner in resource.source.owners.values() {
                            for &root in &owner.scripts {
                                let live = resource.mapping[root as usize];
                                if !self.schedule.suppressed.contains(&live)
                                    && descendant(&resource.source, wait.node, root)
                                {
                                    activated |= self.schedule.active.insert(live);
                                }
                            }
                        }
                    }
                } else {
                    retained.push(wait);
                }
            }
            self.schedule.waits = retained;
        }
        for owner in self.schedule.received.keys() {
            if let Some(watchers) = self.schedule.message_watchers.get(owner) {
                for (resource, node) in watchers {
                    self.resources
                        .executors
                        .get_mut(resource)
                        .ok_or_else(|| Error("message watcher resource was unloaded".into()))?
                        .wake_message_watcher(*node);
                }
            }
        }
        if activated {
            self.invalidate_mechanism_frame();
        }
        Ok(())
    }
}
fn descendant(resource: &SceneResource, node: u32, root: u32) -> bool {
    if root == node {
        return true;
    }
    if let Some(ancestors) = resource.ancestors(node) {
        return ancestors.contains(&root);
    }
    resource.graph.behaviors.get(&root).is_some_and(|b| {
        b.children
            .iter()
            .any(|&child| descendant(resource, node, child))
    })
}

struct SessionRunner<'a, R> {
    key: &'a str,
    scene: &'a SharedScene,
    schedule: &'a mut Schedule,
    parameters: &'a ParameterContext,
    resources: &'a mut Resources,
    host: &'a mut R,
}
impl<R: Host> SessionRunner<'_, R> {
    fn instantiate_resource(
        &mut self,
        file: &[u8],
        policy: crate::context::LoadPolicy,
        add_to_scene: bool,
        input: &dyn FrameInput,
    ) -> Result<Option<(String, Vec<u32>)>> {
        let file = String::from_utf8_lossy(file).replace('\\', "/");
        let base = file.rsplit('/').next().unwrap_or(&file);
        let stem = base.rsplit_once('.').map_or(base, |(stem, _)| stem);
        let Some(source) = self
            .resources
            .catalog
            .get(&stem.to_ascii_lowercase())
            .cloned()
        else {
            return Ok(None);
        };
        let mut key = stem.to_owned();
        if self.scene.borrow().resources.contains_key(&key) {
            self.resources.serial += 1;
            key = format!("{stem}#{}", self.resources.serial);
        }
        {
            let mut scene = self.scene.borrow_mut();
            scene.load_with_policy(&key, source.clone(), None, policy)?;
            self.resources
                .suppress_loaded_scripts(&mut scene, &key, self.schedule)?;
        }
        let mapping = self.scene.borrow().resources[&key].mapping.clone();
        let mut executor = self.scene.borrow().executor(&key)?;
        executor
            .parameters_mut()?
            .bind_shared(self.parameters.clone(), mapping.clone())?;
        self.scene
            .borrow_mut()
            .bind_structured_parameters(&key, self.parameters)?;
        executor
            .parameters_mut()?
            .bind_environment(Rc::new(ContextEnvironment {
                scene: self.scene.clone(),
            }));
        self.host.loaded(&RuntimeContext {
            resource: &key,
            scene: self.scene,
            parameters: self.parameters,
        })?;
        {
            let mut runner = SessionRunner {
                key: &key,
                scene: self.scene,
                parameters: self.parameters,
                schedule: self.schedule,
                resources: self.resources,
                host: self.host,
            };
            executor.initialize(input, &mut runner)?;
        }
        self.resources.executors.insert(key.clone(), executor);
        let mut loaded = Vec::new();
        let mut start = Vec::new();
        use crate::assets::lifecycle::{INTERNAL_IC, START_ACTIVATE, START_RESET};
        const RESET_ON_ADD: u32 = INTERNAL_IC | START_ACTIVATE | START_RESET;
        {
            let mut scene = self.scene.borrow_mut();
            let attached: BTreeSet<_> = scene
                .objects()
                .flat_map(|o| o.scripts.iter().copied())
                .collect();
            for (local, object) in source.document.objects.iter().enumerate() {
                let id = mapping[local];
                if id == 0 || scene.object(id)?.resource != key {
                    continue;
                }
                if crate::value::is_child_class(object.class_id, 19)
                    || [15, 16, 18].contains(&object.class_id)
                {
                    loaded.push(id);
                }
                if object.class_id == 8 && source.graph.behaviors[&(local as u32)].flags & 2 != 0 {
                    loaded.push(id);
                }
                // A standalone object's INTERNAL_IC snapshot is taken by
                // AddObject. START_ACTIVATE with START_RESET then loads
                // that snapshot before BML's Object Load callbacks.
                if add_to_scene
                    && source.lifecycle.level.is_none()
                    && object.class_id == 52
                    && source
                        .lifecycle
                        .descriptors
                        .get(&(local as u32))
                        .is_some_and(|descriptor| descriptor.flags & RESET_ON_ADD == RESET_ON_ADD)
                {
                    scene.reset_added_table(
                        id,
                        self.parameters,
                        &mut self.schedule.destroy_reusable,
                    )?;
                }
                let object = scene.object_mut(id)?;
                if object.activity & 1 != 0 {
                    object.activity |= 8;
                    if object.class == 8 && attached.contains(&id) {
                        start.push((id, object.activity & 0x40 != 0));
                    }
                }
            }
        }
        self.host.after_load(&RuntimeContext {
            resource: &key,
            scene: self.scene,
            parameters: self.parameters,
        })?;
        for (id, reset) in start {
            self.request(id, true, reset, false)?;
        }
        Ok(Some((key, loaded)))
    }
    fn owner(&self, node: u32) -> Result<u32> {
        let scene = self.scene.borrow();
        let resource = &scene.resources[self.key];
        if let Some(owner) = resource.source.indexed_owner(node) {
            return owner
                .map(|id| resource.mapping[id as usize])
                .ok_or_else(|| Error("building block has no script owner".into()));
        }
        resource
            .source
            .owners
            .iter()
            .find(|(_, o)| {
                o.scripts
                    .iter()
                    .any(|&root| descendant(&resource.source, node, root))
            })
            .map(|(&id, _)| resource.mapping[id as usize])
            .ok_or_else(|| Error("building block has no script owner".into()))
    }
    fn target(&self, c: &BlockContext<'_>) -> Result<u32> {
        if let Some(parameter) = c.behavior.target {
            c.target_parameter(parameter)?
                .ok_or_else(|| Error("null block target".into()))
        } else {
            self.owner(c.node)
        }
    }
    fn kind(&self, value: Value) -> Result<Vec<u8>> {
        self.scene
            .borrow()
            .messages
            .get(message_index(&value)? as usize)
            .filter(|s| !s.is_empty())
            .cloned()
            .ok_or_else(|| Error("unregistered message slot".into()))
    }
    fn request(&mut self, script: u32, active: bool, reset: bool, awake: bool) -> Result<()> {
        if self.schedule.suppressed.contains(&script) {
            return Ok(());
        }
        let mut scene = self.scene.borrow_mut();
        let owner = scene
            .script_owner(script)
            .ok_or_else(|| Error("target is not an attached script".into()))?;
        self.schedule
            .request_script(&mut scene, script, owner, active, reset, awake)
    }
}
impl<R: Host> BlockRunner for SessionRunner<'_, R> {
    fn assembly_scene(&self) -> Option<&SharedScene> {
        Some(self.scene)
    }
    fn assemble_scene(
        &mut self,
        parameters: &mut crate::parameters::ParameterStore,
        command: ballance_runtime::assembly::Command,
    ) -> Result<bool> {
        if let ballance_runtime::assembly::Command::WaitForScript { script, .. } = command {
            return Ok(parameters
                .read_with(script, Value::object_id)?
                .is_none_or(|id| !self.schedule.active.contains(&id)));
        }
        let ready = level_assembly::execute(self.scene, parameters, command)?;
        self.resources.mechanism_stats.level_assembly_operations += 1;
        Ok(ready)
    }

    fn fault(&mut self, node: u32, error: crate::behavior::BehaviorError) -> Result<()> {
        self.scene.borrow_mut().diagnostics.push((
            self.key.into(),
            node,
            format!(
                "native building block failure: {error:?} ({:#x})",
                error as u32
            )
            .into_bytes(),
        ));
        Ok(())
    }

    fn trace_unbound_flow(&self) -> bool {
        self.host.trace_unbound_flow()
    }

    fn flow(&mut self, point: crate::behavior::FlowPoint) -> Result<()> {
        self.host.flow(
            point,
            &RuntimeContext {
                resource: self.key,
                scene: self.scene,
                parameters: self.parameters,
            },
        )
    }
    fn lifecycle(&mut self, event: Lifecycle, c: &mut BlockContext<'_>) -> Result<()> {
        // Suspending or resuming a script preserves its waiting functions.
        // Reset/deletion cancels the registration; activation alone must not
        // discard the continuation that a later message will wake.
        if matches!(
            event,
            Lifecycle::Load | Lifecycle::Attach | Lifecycle::Reset | Lifecycle::Delete
        ) {
            self.schedule
                .waits
                .retain(|w| w.resource != self.key || w.node != c.node);
            if c.action() == Some(ballance_runtime::machines::Action::Message) {
                self.remove_message_watcher(c.node);
            }
        }
        if c.behavior.prototype == Some([0x36106bd9, 0x51813906])
            && matches!(
                event,
                Lifecycle::Load
                    | Lifecycle::Attach
                    | Lifecycle::Reset
                    | Lifecycle::Deactivate
                    | Lifecycle::Delete
            )
        {
            self.extra_lifecycle(event, c)?;
        }
        if event == Lifecycle::Reset && c.behavior.prototype == Some([0x7bd977d7, 0x26396c0c]) {
            c.set_output(0, Value::objects(OBJECT_ARRAY, []))?;
        }
        crate::builtins::lifecycle(
            event,
            c,
            &RuntimeContext {
                resource: self.key,
                scene: self.scene,
                parameters: self.parameters,
            },
        )?;
        self.host.lifecycle(
            event,
            c,
            &RuntimeContext {
                resource: self.key,
                scene: self.scene,
                parameters: self.parameters,
            },
        )
    }
    fn execute_scan(
        &mut self,
        c: &mut BlockContext<'_>,
        condition: ballance_runtime::scan::Condition,
    ) -> Result<BlockResult> {
        use ballance_runtime::scan::{Condition, Outcome};
        let runtime = RuntimeContext {
            resource: self.key,
            scene: self.scene,
            parameters: self.parameters,
        };
        if let Some(result) = self.host.override_block(c, &runtime)? {
            return Ok(result);
        }
        let result = self.scan_group(c, condition)?;
        let hit = u64::from(result == BlockResult::Scan(Outcome::Hit));
        let stats = &mut self.resources.mechanism_stats;
        match condition {
            Condition::BelowDepth { .. } => {
                stats.depth_scan_polls += 1;
                stats.depth_scan_hits += hit;
            }
            Condition::BallIntersection { .. } => {
                stats.ball_scan_polls += 1;
                stats.ball_scan_hits += hit;
            }
        }
        Ok(result)
    }

    fn execute_energy(
        &mut self,
        context: &mut BlockContext<'_>,
        binding: ballance_runtime::energy::Binding,
    ) -> Result<Option<ballance_runtime::energy::Return>> {
        let outcome = energy::poll(self, context, binding)?;
        self.resources.mechanism_stats.energy_polls += 1;
        self.resources.mechanism_stats.energy_deductions +=
            u64::from(outcome == Some(ballance_runtime::energy::Return::Deducted));
        Ok(outcome)
    }

    fn advance_energy_frame(
        &mut self,
        parameters: &mut crate::parameters::ParameterStore,
        binding: ballance_runtime::energy::FrameBinding,
        delta_ms: f32,
    ) -> Result<bool> {
        energy::advance_frame(self, parameters, binding, delta_ms)
    }

    fn advance_reward_frame(
        &mut self,
        context: &mut BlockContext<'_>,
        step_controller: bool,
        proximity_delay: Option<u32>,
    ) -> Result<bool> {
        self.advance_quiet_reward(context, step_controller, proximity_delay)
    }

    fn execute(&mut self, c: &mut BlockContext<'_>) -> Result<BlockResult> {
        let runtime = RuntimeContext {
            resource: self.key,
            scene: self.scene,
            parameters: self.parameters,
        };
        if let Some(result) = execute_mechanism(&mut self.resources.mechanism_stats, c, &runtime)? {
            return Ok(result);
        }
        let guid = c
            .behavior
            .prototype
            .ok_or_else(|| Error("missing block prototype".into()))?;
        let version = c.behavior.version.unwrap_or(0);
        if let Some(result) = self.host.override_block(c, &runtime)? {
            return Ok(result);
        }
        use ballance_runtime::machines::Action;
        match c.action() {
            Some(Action::Message) => return self.switch_on_message(c, true),
            Some(Action::Reward) => return self.extra(c),
            Some(Action::WaveCue) => {
                return crate::builtins::media::execute_wave(c, &runtime, true);
            }
            Some(Action::ToolboxClock) => return energy::clock(c, self.scene),
            Some(Action::Energy(rule)) => {
                if let Some(result) =
                    energy::execute(c, &runtime, rule, &mut self.resources.mechanism_stats)?
                {
                    return Ok(result);
                }
            }
            Some(Action::MusicFade { gain })
                if !self.host.trace_unbound_flow()
                    && c.input_active(0)?
                    && !c.input_active(1)? =>
            {
                return self.music_fade(c, gain);
            }
            _ => {}
        }
        match c.dispatch() {
            Dispatch::Legacy([0x36106bd9, 0x51813906], 0x10000) => return self.extra(c),
            Dispatch::Native(Effect::SaveIc)
            | Dispatch::Legacy([0x30362f34, 0x1935316f], 0x10000) => {
                let target = self.target(c)?;
                self.scene.borrow_mut().save_initial(
                    target,
                    c.optional_input_value(0)?
                        .map(|v| v.boolean())
                        .transpose()?
                        .unwrap_or(false),
                )?;
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::RestoreIc7E0F)
            | Dispatch::Legacy([0x7e0f2f58, 0x232d3109], 0x10000) => {
                let target = self.target(c)?;
                let hierarchy = c
                    .optional_input_value(0)?
                    .map(|v| v.boolean())
                    .transpose()?
                    .unwrap_or(false);
                let mut scene = self.scene.borrow_mut();
                let children =
                    if hierarchy && crate::value::is_child_class(scene.object(target)?.class, 33) {
                        scene.descendants(target)?
                    } else {
                        Vec::new()
                    };
                scene.restore_initial(target)?;
                for child in children {
                    scene.restore_initial(child)?;
                }
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::RestoreIc)
            | Dispatch::Legacy([0x766e4e44, 0x4fac6d52], 0x10000) => {
                let target = self.target(c)?;
                self.scene.borrow_mut().restore_initial(target)?;
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::ObjectCopyV1 | Effect::ObjectCopyV2)
            | Dispatch::Legacy([0x3f6b0ac7, 0x47d20f78], 0x10000 | 0x20000) => {
                #[cfg(feature = "runtime-profile")]
                let _span = crate::profiling::component(crate::profiling::Component::ObjectCopy);
                let policy = crate::assets::lifecycle::Dependencies::decode(&c.input_value(0)?)?;
                let dynamic = c
                    .optional_local_value(0)?
                    .map(|v| v.boolean())
                    .transpose()?
                    .unwrap_or(true);
                let awake = version < 0x20000
                    || c.optional_local_value(1)?
                        .map(|v| v.boolean())
                        .transpose()?
                        .unwrap_or(true);
                let mut targets = Vec::new();
                for i in 1..c.behavior.input_parameters.len() {
                    if let Some(id) = c.input_value(i)?.object_id()?
                        && self.scene.borrow().object(id)?.class != 21
                    {
                        targets.push(id);
                    }
                }
                let copied = self
                    .scene
                    .borrow_mut()
                    .copy_objects(&targets, &policy, dynamic)?;
                self.parameters.copy_channels(&copied.mapping)?;
                for (key, selected) in &copied.resources {
                    self.resources.suppress_loaded_scripts(
                        &mut self.scene.borrow_mut(),
                        key,
                        self.schedule,
                    )?;
                    // CKDependenciesContext::Copy remaps the live channels.
                    // They're already installed above, including owner values
                    // and links back into the source resource.
                    let mut executor = {
                        let scene = self.scene.borrow();
                        let copy = &scene.resources[key];
                        Executor::for_copied_objects(
                            copy.source.clone(),
                            80_000,
                            self.parameters.clone(),
                            copy.mapping.clone(),
                        )?
                    };
                    executor
                        .parameters_mut()?
                        .bind_environment(Rc::new(ContextEnvironment {
                            scene: self.scene.clone(),
                        }));
                    let mut runner = SessionRunner {
                        key,
                        scene: self.scene,
                        parameters: self.parameters,
                        schedule: self.schedule,
                        resources: self.resources,
                        host: self.host,
                    };
                    executor.notify_selected(Lifecycle::Attach, c.input, &mut runner, selected)?;
                    self.resources.executors.insert(key.clone(), executor);
                }
                // Waking a copied beobject does not activate all its scripts.
                // CKDependenciesContext::Copy preserves each source script's
                // current scene activation independently of the owner.
                for (&original, &id) in &copied.mapping {
                    let (class, source_active, attached_script) = {
                        let scene = self.scene.borrow();
                        let object = scene.object(id)?;
                        (
                            object.class,
                            scene.object(original)?.activity & 8 != 0,
                            scene.script_owner(id).is_some(),
                        )
                    };
                    if crate::value::is_child_class(class, 19) && (awake || source_active) {
                        let mut scene = self.scene.borrow_mut();
                        let object = scene.object_mut(id)?;
                        object.activity |= 8;
                        if !object.scripts.is_empty() || crate::value::is_child_class(class, 40) {
                            self.schedule.objects.change(object.ck_id, id, 1);
                        }
                    } else if class == 8 && attached_script && source_active {
                        self.request(id, true, true, false)?;
                    }
                }
                for (slot, id) in targets.iter().enumerate() {
                    c.set_output(
                        slot,
                        Value::object(c.output_value(slot)?.guid, Some(copied.mapping[id])),
                    )?;
                }
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::ObjectDelete)
            | Dispatch::Legacy([0x74120ded, 0x76524673], 0x10000 | 0x20000) => {
                let modern = c.behavior.input_parameters.len() > 1;
                let target = if modern {
                    c.input_value(0)?.object_id()?
                } else {
                    Some(self.target(c)?)
                };
                let policy = crate::assets::lifecycle::Dependencies::decode(
                    &c.input_value(usize::from(modern))?,
                )?;
                if let Some(target) = target {
                    self.schedule
                        .destroy
                        .extend(self.scene.borrow().deletion_order(target, &policy)?);
                }
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::ObjectLoad)
            | Dispatch::Legacy([0x7bd977d7, 0x26396c0c], 0x10000) => {
                if c.input_active(0)? {
                    c.consume_input(0)?;
                    let file = c.input_value(0)?.string()?.to_vec();
                    let master = c.input_value(1)?.string()?.to_vec();
                    let class = c.input_value(2)?.as_word()?;
                    let policy = crate::context::LoadPolicy {
                        dynamic: c.local_value(0)?.boolean()?,
                        reuse_meshes: c.input_value(4)?.boolean()?,
                        reuse_materials: c.input_value(5)?.boolean()?,
                    };
                    let add_to_scene = c
                        .optional_input_value(3)?
                        .map(|value| value.boolean())
                        .transpose()?
                        .unwrap_or(true);
                    if let Some((_, loaded)) =
                        self.instantiate_resource(&file, policy, add_to_scene, c.input)?
                    {
                        let mut root = None;
                        {
                            let scene = self.scene.borrow();
                            for &id in &loaded {
                                let object = scene.object(id)?;
                                if crate::value::is_child_class(object.class, class)
                                    && ((!master.is_empty() && object.name == master)
                                        || (master.is_empty()
                                            && object.matrix.is_some()
                                            && object.parent.is_none()))
                                {
                                    root = Some(id);
                                }
                            }
                        }
                        c.set_output(
                            0,
                            Value::objects(OBJECT_ARRAY, loaded.into_iter().map(Some)),
                        )?;
                        c.set_output(1, Value::object(c.output_value(1)?.guid, root))?;
                        c.activate_output(0)?;
                    } else {
                        c.activate_output(2)?;
                    }
                }
                if c.input_active(1)? {
                    c.consume_input(1)?;
                    self.schedule
                        .destroy
                        .extend(c.output_value(0)?.object_array()?.iter().flatten().copied());
                    c.set_output(0, Value::objects(OBJECT_ARRAY, []))?;
                    c.activate_output(1)?;
                }
            }
            Dispatch::Legacy([0x5f003fba, 0x5e574f60], 0x10000) => {
                if let Some(id) = c.input_value(0)?.object_id()? {
                    let reset = c.input_value(1)?.boolean()?;
                    let activate_all = c.input_value(2)?.boolean()?;
                    let reset_scripts = c
                        .optional_input_value(3)?
                        .map_or(Ok(reset), |v| v.boolean())?;
                    let scripts = {
                        let mut scene = self.scene.borrow_mut();
                        let object = scene.object_mut(id)?;
                        let active = object.activity & 8 != 0;
                        object.activity |= 8;
                        if !active
                            && (!object.scripts.is_empty()
                                || crate::value::is_child_class(object.class, 40))
                        {
                            self.schedule.objects.change(object.ck_id, id, 1);
                        }
                        object.scripts.clone()
                    };
                    if activate_all {
                        for script in scripts {
                            self.request(script, true, reset_scripts, false)?;
                        }
                    }
                }
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::DeactivateObject)
            | Dispatch::Legacy([0x160f4b7d, 0x67de224e], 0x10000) => {
                if let Some(id) = c.input_value(0)?.object_id()? {
                    let mut scene = self.scene.borrow_mut();
                    let object = scene.object_mut(id)?;
                    if object.activity & 8 != 0 {
                        object.activity &= !8;
                        if !object.scripts.is_empty()
                            || crate::value::is_child_class(object.class, 40)
                        {
                            self.schedule.objects.change(object.ck_id, id, -1);
                        }
                    }
                }
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Legacy([0x04ca718cc, 0x03520c5a], 0x10000) => {
                let target = self.target(c)?;
                let name = c.input_value(0)?.string()?.to_vec();
                self.scene.borrow_mut().set_name(target, name)?;
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::ObjectCreate)
            | Dispatch::Legacy([0x271538e6, 0x2fae49ac], 0x10000) => {
                let class = c.input_value(0)?.as_word()?;
                let name = c.input_value(1)?.string()?.to_vec();
                let dynamic = c.local_value(0)?.boolean()?;
                let id = self
                    .scene
                    .borrow_mut()
                    .create(class, name, self.key, dynamic)?;
                c.set_output(0, Value::object(c.output_value(0)?.guid, Some(id)))?;
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::DeleteDynamicObjects)
            | Dispatch::Legacy([0x0cba3195, 0x53440e4c], 0x10000) => {
                self.schedule.destroy_dynamic.extend(
                    self.scene
                        .borrow()
                        .objects()
                        .filter(|o| o.dynamic)
                        .map(|o| o.id),
                );
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::ActivateScript)
            | Dispatch::Legacy([0x4c7e7bc3, 0x0b693155], 0x10000) => {
                let first = c.input_value(0)?;
                let modern = first.guid == BOOL;
                let reset = if modern {
                    first.boolean()?
                } else {
                    c.input_value(1)?.boolean()?
                };
                let awake = if modern {
                    c.optional_local_value(0)?
                        .map(|v| v.boolean())
                        .transpose()?
                        .unwrap_or(true)
                } else {
                    true
                };
                let range = if modern {
                    1..c.behavior.input_parameters.len()
                } else {
                    0..1
                };
                for i in range {
                    if let Some(id) = c.input_value(i)?.object_id()? {
                        self.request(id, true, reset, awake)?;
                    }
                }
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::DeactivateScript)
            | Dispatch::Legacy([0x14367c05, 0x635b24f9], 0x10000) => {
                for i in 0..c.behavior.input_parameters.len() {
                    if let Some(id) = c.input_value(i)?.object_id()? {
                        self.request(id, false, false, false)?;
                    }
                }
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::ExecuteScript)
            | Dispatch::Legacy([0x706c5a40, 0x5bb31a0b], 0x10000) => {
                let Some(id) = c.input_value(1)?.object_id()? else {
                    c.activate_output(0)?;
                    return Ok(BlockResult::Done);
                };
                if c.input_active(0)? {
                    c.consume_input(0)?;
                    self.request(
                        id,
                        true,
                        c.input_value(0)?.boolean()?,
                        c.optional_local_value(0)?
                            .map(|v| v.boolean())
                            .transpose()?
                            .unwrap_or(true),
                    )?;
                } else if !self.schedule.active.contains(&id) {
                    c.activate_output(0)?;
                    return Ok(BlockResult::Done);
                }
                return Ok(BlockResult::ActivateNextFrame);
            }
            Dispatch::Native(
                Effect::SendMessage | Effect::SendMessageToGroup | Effect::BroadcastMessage,
            )
            | Dispatch::Legacy([0xa20e8d5b, 0xdf002150], 0x10000)
            | Dispatch::Legacy([0x5f906952, 0x6df11649], 0x10000 | 0x20000)
            | Dispatch::Legacy([0x3d6c4ae1, 0x72ae2cd6], 0x10000 | 0x20000) => {
                let kind = self.kind(c.input_value(0)?)?;
                let sender = Some(self.target(c)?);
                let (recipient, start) = if guid[0] == 0x3d6c4ae1 {
                    if version > 0x10000 {
                        (Recipient::Broadcast(c.input_value(1)?.as_word()?), 2)
                    } else {
                        (Recipient::Broadcast(19), 1)
                    }
                } else {
                    let id = c.input_value(1)?.object_id()?;
                    let Some(id) = id else {
                        c.consume_input(0)?;
                        c.activate_output(0)?;
                        return Ok(BlockResult::Done);
                    };
                    (
                        if guid[0] == 0xa20e8d5b {
                            Recipient::Single(id)
                        } else {
                            Recipient::Group(id)
                        },
                        if version < 0x20000 && guid[0] == 0x5f906952 {
                            1
                        } else {
                            2
                        },
                    )
                };
                let values = (start..c.behavior.input_parameters.len())
                    .map(|i| c.input_value(i))
                    .collect::<Result<_>>()?;
                self.schedule.outgoing.push(Message {
                    kind,
                    sender,
                    recipient,
                    values,
                });
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            Dispatch::Native(Effect::WaitMessage)
            | Dispatch::Legacy([0x4587ffee, 0x4587ffdd], 0x10000) => {
                let kind = self.kind(c.input_value(0)?)?;
                let target = self.target(c)?;
                if c.input_active(0)? {
                    c.consume_input(0)?;
                    if !self
                        .schedule
                        .waits
                        .iter()
                        .any(|w| w.resource == self.key && w.node == c.node && w.kind == kind)
                    {
                        self.schedule.waits.push(Wait {
                            resource: self.key.into(),
                            node: c.node,
                            slot: 0,
                            target,
                            kind: kind.clone(),
                        });
                    }
                }
                if c.input_active(1)? {
                    c.consume_input(1)?;
                    self.schedule
                        .waits
                        .retain(|w| w.resource != self.key || w.node != c.node || w.kind != kind);
                }
                if self
                    .schedule
                    .waits
                    .iter()
                    .any(|w| w.resource == self.key && w.node == c.node)
                {
                    return Ok(BlockResult::WaitMessage);
                }
            }
            Dispatch::Legacy([0x1bb23f1d, 0x17ff14b9], 0x10000) => {
                return self.switch_on_message(c, false);
            }
            _ => {
                if match c.dispatch() {
                    Dispatch::Native(
                        Effect::BinaryMemory
                        | Effect::BinarySwitch
                        | Effect::CounterV1
                        | Effect::CounterV2
                        | Effect::Identity
                        | Effect::MiniCalculator
                        | Effect::Nop
                        | Effect::Op
                        | Effect::ParameterSelector
                        | Effect::Sequencer
                        | Effect::Test
                        | Effect::Threshold
                        | Effect::WaitForAll,
                    ) => true,
                    Dispatch::Native(_) => false,
                    Dispatch::Legacy(guid, version) => BasicBlocks::supports(guid, version),
                } {
                    return BasicBlocks.execute(c);
                }
                if let Some(result) =
                    crate::builtins::execute(c, &runtime, &mut self.schedule.destroy_reusable)?
                {
                    return Ok(result);
                }
                return self.host.execute(c, &runtime);
            }
        }
        Ok(BlockResult::Done)
    }
}

impl<R: Host> SessionRunner<'_, R> {
    fn remove_message_watcher(&mut self, node: u32) {
        self.schedule.message_watchers.retain(|_, watchers| {
            watchers.retain(|(resource, slot)| resource != self.key || *slot != node);
            !watchers.is_empty()
        });
    }

    fn switch_on_message(&mut self, c: &mut BlockContext<'_>, native: bool) -> Result<BlockResult> {
        if native {
            self.resources.mechanism_stats.message_checks += 1;
        }
        if c.input_active(1)? {
            if native {
                self.resources.mechanism_stats.message_wakes += 1;
            }
            c.consume_input(1)?;
            if native {
                self.remove_message_watcher(c.node);
            }
            return Ok(BlockResult::Done);
        }
        let control = c.input_active(0)?;
        if control {
            c.consume_input(0)?;
        }
        let owner = self.owner(c.node)?;
        let received = self
            .schedule
            .received
            .get(&owner)
            .map_or(&[][..], Vec::as_slice);
        let scene = self.scene.borrow();
        if native
            && let Some(kinds) =
                c.parameters
                    .bound_messages(c.node, &c.behavior.input_parameters, &scene.messages)
        {
            let mut active = if received.is_empty() {
                0
            } else {
                kinds.iter().enumerate().fold(0u64, |mask, (slot, &kind)| {
                    let matches = scene
                        .messages
                        .get(kind as usize)
                        .is_some_and(|name| received.iter().any(|m| m.kind == *name));
                    mask | (u64::from(matches) << slot)
                })
            };
            self.resources.mechanism_stats.message_wakes += u64::from(control || active != 0);
            while active != 0 {
                c.activate_output(active.trailing_zeros() as usize)?;
                active &= active - 1;
            }
            // A waiting child keeps its enclosing state live. Direct entry
            // actions and full flow observers retain their tick behavior.
            if !self.host.trace_unbound_flow()
                && scene.resources[self.key]
                    .source
                    .ancestors(c.node)
                    .is_some_and(|ancestors| !ancestors.is_empty())
            {
                let watchers = self.schedule.message_watchers.entry(owner).or_default();
                if !watchers
                    .iter()
                    .any(|(resource, slot)| resource == self.key && *slot == c.node)
                {
                    watchers.insert((self.key.into(), c.node));
                }
                return Ok(BlockResult::WaitMessage);
            }
            return Ok(BlockResult::ActivateNextFrame);
        }
        let mut wake = control;
        for i in 0..c.behavior.input_parameters.len() {
            let index = c.input_with(i, message_index)?;
            let name = scene
                .messages
                .get(index as usize)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| Error("unregistered message slot".into()))?;
            if received.iter().any(|m| m.kind == *name) {
                wake = true;
                c.activate_output(i)?;
            }
        }
        if native {
            self.resources.mechanism_stats.message_wakes += u64::from(wake);
        }
        Ok(BlockResult::ActivateNextFrame)
    }
}

fn message_index(value: &Value) -> Result<i32> {
    if let StoredValue::Manager { guid, index } = value.stored
        && guid == MESSAGE_MANAGER
    {
        Ok(index)
    } else {
        Err(Error(
            "message parameter is not a message-manager value".into(),
        ))
    }
}
