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

use crate::behavior::{BasicBlocks, BlockContext, BlockResult, BlockRunner, Executor};
use crate::context::{Matrix, SceneContext};
use crate::{Error, FrameInput, Result};
#[cfg(feature = "runtime-profile")]
use ballance_host::frame::Phase;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::Arc,
};

use ballance_host::activation::PendingActivations;
mod extra;
pub use ballance_host::{
    frame::ExtraRewardMode,
    scene::{Message, Recipient, SharedScene, operation::ContextEnvironment},
};

macro_rules! profile_phase {
    ($phase:expr, $operation:expr) => {{
        #[cfg(feature = "runtime-profile")]
        let _span = crate::profiling::phase($phase);
        $operation
    }};
}

use crate::host::{Host, Lifecycle, RuntimeContext};
use crate::parameters::ParameterContext;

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
#[derive(Clone, Debug, Default)]
struct Schedule {
    scripts: BTreeMap<u32, Activation>,
    active: BTreeSet<u32>,
    suppressed: BTreeSet<u32>,
    skipped_bodies: BTreeSet<u32>,
    objects: PendingActivations,
    waits: Vec<Wait>,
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
#[derive(Clone, Default)]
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

#[derive(Clone)]
enum ScriptExclusion {
    Remove,
    KeepScheduled,
}

#[derive(Clone, Default)]
struct Resources {
    executors: Executors,
    definitions: BTreeMap<usize, Arc<SceneResource>>,
    catalog: BTreeMap<String, Arc<SceneResource>>,
    script_exclusions: Vec<(Arc<SceneResource>, u32, ScriptExclusion)>,
    initialize: Vec<String>,
    serial: u64,
    extras: BTreeMap<u32, extra::Extra>,
    calculators: crate::builtins::calculator::Cache,
    extra_reward_mode: ExtraRewardMode,
}

impl Resources {
    fn definition(
        &self,
        scene: &Arc<ballance_host::assets::scene::SceneResource>,
    ) -> Result<Arc<SceneResource>> {
        self.definitions
            .get(&(Arc::as_ptr(scene) as usize))
            .cloned()
            .ok_or_else(|| Error("unknown scene definition".into()))
    }
    fn suppress_loaded_scripts(
        &self,
        scene: &mut SceneContext,
        key: &str,
        schedule: &mut Schedule,
    ) -> Result<()> {
        for (source, script, exclusion) in &self.script_exclusions {
            let loaded = &scene.resources[key];
            if Arc::ptr_eq(&source.scene, &loaded.source) {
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

/// A Virtools session owns the active CK objects, pending scripts and messages.
pub struct Session {
    scene: SharedScene,
    values: ParameterContext,
    resources: Resources,
    schedule: Schedule,
    scheduled_objects: Vec<u32>,
    frame: u64,
    valid: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            scene: Rc::new(RefCell::new(SceneContext::default())),
            values: ParameterContext::default(),
            resources: Resources::default(),
            schedule: Schedule::default(),
            scheduled_objects: Vec::new(),
            frame: 0,
            valid: true,
        }
    }
}
impl Session {
    pub fn set_particle_mode(&mut self, mode: crate::particles::ParticleMode) -> Result<()> {
        self.scene.borrow_mut().set_particle_mode(mode)
    }
    pub fn set_hud_render_bindings(&mut self, enabled: bool) -> Result<()> {
        self.scene.borrow_mut().set_hud_render_bindings(enabled)
    }
    pub fn set_wave_audio(&mut self, enabled: bool) -> Result<()> {
        self.scene.borrow_mut().set_wave_audio(enabled)
    }
    pub fn set_extra_reward_mode(&mut self, mode: ExtraRewardMode) -> Result<()> {
        if mode != self.resources.extra_reward_mode && !self.resources.extras.is_empty() {
            return Err(Error(
                "extra reward mode cannot change with live rewards".into(),
            ));
        }
        self.resources.extra_reward_mode = mode;
        Ok(())
    }

    pub fn set_headless_presentation(&mut self, enabled: bool) -> Result<()> {
        self.scene.borrow_mut().set_headless_presentation(enabled)
    }

    pub fn scene(&self) -> SharedScene {
        self.scene.clone()
    }
    pub fn scene_ref(&self) -> &RefCell<SceneContext> {
        &self.scene
    }
    pub fn parameters(&self) -> ParameterContext {
        self.values.clone()
    }
    pub fn parameters_ref(&self) -> &ParameterContext {
        &self.values
    }
    pub fn frame(&self) -> u64 {
        self.frame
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
        Executor::new(resource, 80_000).map(|_| ())
    }

    fn load_instance(
        &mut self,
        key: &str,
        resource: Arc<SceneResource>,
        placement: Option<Matrix>,
    ) -> Result<()> {
        let (mut executor, mapping) = {
            let mut scene = self.scene.borrow_mut();
            self.resources
                .definitions
                .insert(Arc::as_ptr(&resource.scene) as usize, resource.clone());
            scene.load(key, resource.scene.clone(), placement)?;
            self.resources
                .suppress_loaded_scripts(&mut scene, key, &mut self.schedule)?;
            let mapping = scene.resources[key].mapping.clone();
            (Executor::from_scene(&scene, key, resource)?, mapping)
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
        let std::collections::btree_map::Entry::Vacant(entry) =
            self.resources.catalog.entry(key.to_ascii_lowercase())
        else {
            return Err(Error("duplicate resource catalog key".into()));
        };
        entry.insert(resource);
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
                .flat_map(|o| o.scripts().iter().copied())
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
        self.load(instance, self.resources.definition(&resource)?, placement)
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
            let roots = resource
                .source
                .owners
                .values()
                .flat_map(|owner| owner.scripts.iter().copied())
                .filter(|&entry| descendant(&resource.source, object.local, entry))
                .collect::<Vec<_>>();
            let [root] = roots.as_slice() else {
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
        self.schedule.active.insert(root);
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
        profile_phase!(Phase::RunGameplay, self.run_scripts(input, host))?;
        profile_phase!(Phase::DeliverMessages, self.post_messages())?;
        profile_phase!(
            Phase::AdvancePhysics,
            host.postprocess(input, &self.scene, &self.values)
        )?;
        profile_phase!(Phase::ApplyHostCommands, self.apply_commands(host))?;
        profile_phase!(Phase::RemoveDestroyed, self.remove_destroyed(input, host))
    }

    fn run_scripts(&mut self, input: &dyn FrameInput, host: &mut impl Host) -> Result<()> {
        for owner in self.scheduled_objects.clone() {
            let scripts = self.scene.borrow().object(owner)?.scripts().to_vec();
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

    fn sample_devices(&mut self, input: &dyn FrameInput, host: &mut impl Host) -> Result<()> {
        self.scene.borrow_mut().sample_devices_and_media(input);
        host.preprocess(input, &self.scene, &self.values)?;
        Ok(())
    }

    fn apply_activation_requests(
        &mut self,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<()> {
        let mut added = false;
        for (id, change) in self.schedule.objects.drain() {
            if change < 0 {
                self.scheduled_objects.retain(|o| *o != id);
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
                    let graph = executor.graph();
                    while let Some(node) = pending.pop() {
                        if selected.insert(node) {
                            pending.extend(graph.behaviors[&node].children.iter().copied());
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
                self.schedule.active.insert(id);
            } else {
                self.schedule.active.remove(&id);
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
        Ok(())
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
        let mut runner = SessionRunner {
            key,
            scene: &self.scene,
            schedule: &mut self.schedule,
            parameters: &self.values,
            resources: &mut self.resources,
            host,
        };
        let result = executor
            .execute_frame(local, input, &mut runner)
            .and_then(|()| executor.is_active(local));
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
                crate::host::Command::CloseMainMenu { menu } => {
                    let exit = {
                        let scene = self.scene.borrow();
                        let obj = scene.object(menu)?;
                        let resource = &scene.resources[&obj.resource];
                        let source = self.resources.definition(&resource.source)?;
                        let id = source.main_menu_exit(obj.local)?;
                        resource.mapping[id as usize]
                    };
                    self.signal_inner(exit, 0, false)?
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
            self.resources
                .extras
                .retain(|id, _| !destroyed.contains(id));
            self.resources
                .calculators
                .retain(|id, _| !destroyed.contains(id));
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
        }
        Ok(())
    }
    fn post_messages(&mut self) -> Result<()> {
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
                    for owner in resource.source.owners.values() {
                        for &root in &owner.scripts {
                            let live = resource.mapping[root as usize];
                            if !self.schedule.suppressed.contains(&live)
                                && descendant(&resource.source, wait.node, root)
                            {
                                self.schedule.active.insert(live);
                            }
                        }
                    }
                } else {
                    retained.push(wait);
                }
            }
            self.schedule.waits = retained;
        }
        Ok(())
    }
}
fn descendant(
    resource: &ballance_host::assets::scene::SceneResource,
    node: u32,
    root: u32,
) -> bool {
    root == node
        || resource
            .ancestors(node)
            .is_some_and(|parents| parents.contains(&root))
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
            self.resources
                .definitions
                .insert(Arc::as_ptr(&source.scene) as usize, source.clone());
            scene.load_with_policy(&key, source.scene.clone(), None, policy)?;
            self.resources
                .suppress_loaded_scripts(&mut scene, &key, self.schedule)?;
        }
        let mapping = self.scene.borrow().resources[&key].mapping.clone();
        let mut executor = Executor::from_scene(&self.scene.borrow(), &key, source.clone())?;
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
                .flat_map(|o| o.scripts().iter().copied())
                .collect();
            for (local, object) in source.objects.iter().enumerate() {
                let id = mapping[local];
                if id == 0 || scene.object(id)?.resource != key {
                    continue;
                }
                if crate::value::is_child_class(object.class, 19)
                    || [15, 16, 18].contains(&object.class)
                {
                    loaded.push(id);
                }
                if object.class == 8 && source.graph.behaviors[&(local as u32)].flags & 2 != 0 {
                    loaded.push(id);
                }
                // A standalone object's INTERNAL_IC snapshot is taken by
                // AddObject. START_ACTIVATE with START_RESET then loads
                // that snapshot before BML's Object Load callbacks.
                if add_to_scene
                    && source.lifecycle.level.is_none()
                    && object.class == 52
                    && source
                        .lifecycle
                        .descriptors
                        .get(&(local as u32))
                        .is_some_and(|descriptor| *descriptor & RESET_ON_ADD == RESET_ON_ADD)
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
        }
        if c.prototype() == Some([0x36106bd9, 0x51813906])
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
        if event == Lifecycle::Reset && c.prototype() == Some([0x7bd977d7, 0x26396c0c]) {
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
    fn execute(&mut self, c: &mut BlockContext<'_>) -> Result<BlockResult> {
        let runtime = RuntimeContext {
            resource: self.key,
            scene: self.scene,
            parameters: self.parameters,
        };
        let guid = c
            .prototype()
            .ok_or_else(|| Error("missing block prototype".into()))?;
        let version = c.version().unwrap_or(0);
        if let Some(result) = self.host.override_block(c, &runtime)? {
            return Ok(result);
        }
        match (guid, version) {
            ([0x36106bd9, 0x51813906], 0x10000) => return self.extra(c),
            ([0x30362f34, 0x1935316f], 0x10000) => {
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
            ([0x7e0f2f58, 0x232d3109], 0x10000) => {
                let target = self.target(c)?;
                let hierarchy = c
                    .optional_input_value(0)?
                    .map(|v| v.boolean())
                    .transpose()?
                    .unwrap_or(false);
                self.scene
                    .borrow_mut()
                    .restore_initial_hierarchy(target, hierarchy)?;
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            ([0x766e4e44, 0x4fac6d52], 0x10000) => {
                let target = self.target(c)?;
                self.scene.borrow_mut().restore_initial(target)?;
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            ([0x3f6b0ac7, 0x47d20f78], 0x10000 | 0x20000) => {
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
                            self.resources.definition(&copy.source)?,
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
                        if !object.scripts().is_empty() || crate::value::is_child_class(class, 40) {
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
            ([0x74120ded, 0x76524673], 0x10000 | 0x20000) => {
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
            ([0x7bd977d7, 0x26396c0c], 0x10000) => {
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
            ([0x5f003fba, 0x5e574f60], 0x10000) => {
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
                            && (!object.scripts().is_empty()
                                || crate::value::is_child_class(object.class, 40))
                        {
                            self.schedule.objects.change(object.ck_id, id, 1);
                        }
                        object.scripts().to_vec()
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
            ([0x160f4b7d, 0x67de224e], 0x10000) => {
                if let Some(id) = c.input_value(0)?.object_id()? {
                    let mut scene = self.scene.borrow_mut();
                    let object = scene.object_mut(id)?;
                    if object.activity & 8 != 0 {
                        object.activity &= !8;
                        if !object.scripts().is_empty()
                            || crate::value::is_child_class(object.class, 40)
                        {
                            self.schedule.objects.change(object.ck_id, id, -1);
                        }
                    }
                }
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            ([0x04ca718cc, 0x03520c5a], 0x10000) => {
                let target = self.target(c)?;
                let name = c.input_value(0)?.string()?.to_vec();
                self.scene.borrow_mut().set_name(target, name)?;
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            ([0x271538e6, 0x2fae49ac], 0x10000) => {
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
            ([0x0cba3195, 0x53440e4c], 0x10000) => {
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
            ([0x4c7e7bc3, 0x0b693155], 0x10000) => {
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
            ([0x14367c05, 0x635b24f9], 0x10000) => {
                for i in 0..c.behavior.input_parameters.len() {
                    if let Some(id) = c.input_value(i)?.object_id()? {
                        self.request(id, false, false, false)?;
                    }
                }
                c.consume_input(0)?;
                c.activate_output(0)?;
            }
            ([0x706c5a40, 0x5bb31a0b], 0x10000) => {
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
            ([0xa20e8d5b, 0xdf002150], 0x10000)
            | ([0x5f906952, 0x6df11649], 0x10000 | 0x20000)
            | ([0x3d6c4ae1, 0x72ae2cd6], 0x10000 | 0x20000) => {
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
            ([0x4587ffee, 0x4587ffdd], 0x10000) => {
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
            ([0x1bb23f1d, 0x17ff14b9], 0x10000) => {
                return self.switch_on_message(c);
            }
            _ => {
                if BasicBlocks::supports(guid, version) {
                    return BasicBlocks.execute(c);
                }
                if let Some(result) = crate::builtins::execute(
                    c,
                    &runtime,
                    &mut self.schedule.destroy_reusable,
                    &mut self.resources.calculators,
                )? {
                    return Ok(result);
                }
                return self.host.execute(c, &runtime);
            }
        }
        Ok(BlockResult::Done)
    }
}

impl<R: Host> SessionRunner<'_, R> {
    fn switch_on_message(&mut self, c: &mut BlockContext<'_>) -> Result<BlockResult> {
        if c.input_active(1)? {
            c.consume_input(1)?;
            return Ok(BlockResult::Done);
        }
        if c.input_active(0)? {
            c.consume_input(0)?;
        }
        let owner = self.owner(c.node)?;
        let received = self
            .schedule
            .received
            .get(&owner)
            .map_or(&[][..], Vec::as_slice);
        let scene = self.scene.borrow();
        for i in 0..c.behavior.input_parameters.len() {
            let index = c.input_with(i, message_index)?;
            let name = scene
                .messages
                .get(index as usize)
                .filter(|name| !name.is_empty())
                .ok_or_else(|| Error("unregistered message slot".into()))?;
            if received.iter().any(|m| m.kind == *name) {
                c.activate_output(i)?;
            }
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
