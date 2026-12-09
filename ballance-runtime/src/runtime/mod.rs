//! Advance the active scenes of the game in frame order and coordinate with the physics host.
mod actions;
mod instance;
pub mod signal;
pub(crate) use actions::ActionHost;
pub use instance::SceneInstance;
pub(crate) use instance::{DispatchTarget, StepOutcome};
pub use signal::{DispatchedSignal, Signal, SignalTarget};
pub use tick::RuntimeSnapshot;

use crate::scene::NativeScene;
use crate::world::NativeWorld;
use crate::{Error, FrameInput, Result};
use ballance_host::assets::{parameter::*, scene::SceneResource};
use ballance_host::scene::{Matrix, SceneContext};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use ballance_host::activation::PendingActivations;
use ballance_host::frame::ExtraRewardMode;

macro_rules! profile_phase {
    ($phase:expr, $operation:expr) => {{
        #[cfg(feature = "runtime-profile")]
        let _span = crate::profiling::phase($phase);
        $operation
    }};
}

use crate::host::{GameplayRuntimeStats, Host, Lifecycle, RuntimeContext};
use ballance_host::scene::parameters::ParameterGraph;

// A receiver may be suspended between message delivery and its next update.
#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum Notification {
    #[default]
    Unarmed,
    Waiting,
    Pending,
}

impl Notification {
    pub(crate) fn receive(&mut self) -> bool {
        if *self != Self::Waiting {
            return false;
        }
        *self = Self::Pending;
        true
    }

    pub(crate) fn take(&mut self) -> bool {
        if *self != Self::Pending {
            return false;
        }
        *self = Self::Unarmed;
        true
    }
}

#[derive(Debug, Clone, Copy)]
struct Activation {
    active: bool,
    reset: bool,
}
#[derive(Clone, Debug, Default)]
struct Schedule {
    scripts: BTreeMap<u32, Activation>,
    active: Arc<BTreeSet<u32>>,
    suppressed: Arc<BTreeSet<u32>>,
    skipped_bodies: Arc<BTreeSet<u32>>,
    objects: PendingActivations,
    outgoing: Vec<DispatchedSignal>,
    received: BTreeMap<u32, Vec<Signal>>,
    destroy: Vec<u32>,
    destroy_reusable: Vec<u32>,
    destroy_dynamic: Vec<u32>,
}

impl Schedule {
    fn restore_from(&mut self, source: &Self) {
        if !self.scripts.is_empty() || !source.scripts.is_empty() {
            self.scripts.clone_from(&source.scripts);
        }
        if !Arc::ptr_eq(&self.active, &source.active) {
            if let Some(dst) = Arc::get_mut(&mut self.active) {
                dst.clone_from(&source.active);
            } else {
                self.active = Arc::clone(&source.active);
            }
        }
        if !Arc::ptr_eq(&self.suppressed, &source.suppressed) {
            self.suppressed = source.suppressed.clone();
        }
        if !Arc::ptr_eq(&self.skipped_bodies, &source.skipped_bodies) {
            self.skipped_bodies = source.skipped_bodies.clone();
        }
        self.objects.clone_from(&source.objects);
        if !self.outgoing.is_empty() || !source.outgoing.is_empty() {
            self.outgoing.clone_from(&source.outgoing);
        }
        if !self.received.is_empty() || !source.received.is_empty() {
            self.received.clone_from(&source.received);
        }
        if !self.destroy.is_empty() || !source.destroy.is_empty() {
            self.destroy.clone_from(&source.destroy);
        }
        if !self.destroy_reusable.is_empty() || !source.destroy_reusable.is_empty() {
            self.destroy_reusable.clone_from(&source.destroy_reusable);
        }
        if !self.destroy_dynamic.is_empty() || !source.destroy_dynamic.is_empty() {
            self.destroy_dynamic.clone_from(&source.destroy_dynamic);
        }
    }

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
    indices: Arc<BTreeMap<String, usize>>,
    keys: Arc<Vec<Arc<str>>>,
    slots: Vec<Option<Arc<SceneInstance>>>,
}

impl Executors {
    fn index(&self, key: &str) -> Option<usize> {
        self.indices.get(key).copied()
    }

    fn insert(&mut self, key: String, executor: SceneInstance) {
        let key_arc: Arc<str> = Arc::from(key.as_str());
        let indices = Arc::make_mut(&mut self.indices);
        let keys = Arc::make_mut(&mut self.keys);
        let index = *indices.entry(key).or_insert_with(|| {
            let index = self.slots.len();
            keys.push(key_arc.clone());
            self.slots.push(None);
            index
        });
        keys[index] = key_arc;
        self.slots[index] = Some(Arc::new(executor));
    }

    fn get(&self, key: &str) -> Option<&SceneInstance> {
        self.slots[self.index(key)?].as_deref()
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut SceneInstance> {
        let index = self.index(key)?;
        self.slots[index].as_mut().map(Arc::make_mut)
    }

    fn take(&mut self, key: &str) -> Option<(usize, Arc<SceneInstance>)> {
        let index = self.index(key)?;
        Some((index, self.slots[index].take()?))
    }

    fn restore_from(&mut self, source: &Self) {
        if !Arc::ptr_eq(&self.indices, &source.indices) {
            self.indices = source.indices.clone();
        }
        if !Arc::ptr_eq(&self.keys, &source.keys) {
            self.keys = source.keys.clone();
        }
        if self.slots.len() > source.slots.len() {
            self.slots.truncate(source.slots.len());
        }
        for (dst, src) in self.slots.iter_mut().zip(source.slots.iter()) {
            match (dst.as_mut(), src.as_ref()) {
                (Some(a), Some(b)) if Arc::ptr_eq(a, b) => continue,
                (Some(a), Some(b)) => {
                    if let Some(a_mut) = Arc::get_mut(a) {
                        a_mut.restore_from(b);
                    } else {
                        *a = Arc::clone(b);
                    }
                }
                (None, None) => continue,
                _ => *dst = src.clone(),
            }
        }
        if self.slots.len() < source.slots.len() {
            self.slots
                .extend(source.slots[self.slots.len()..].iter().cloned());
        }
    }
}

#[derive(Clone)]
enum ScriptExclusion {
    Remove,
    KeepScheduled,
}

#[derive(Clone, Default)]
pub(crate) struct Resources {
    pub(super) map: Option<Arc<crate::level::placement::MapLayout>>,
    definitions: Arc<BTreeMap<usize, Arc<NativeScene>>>,
    pub(crate) extra_reward_mode: ExtraRewardMode,
    executors: Executors,
    catalog: Arc<BTreeMap<String, Arc<NativeScene>>>,
    script_exclusions: Arc<Vec<(Arc<NativeScene>, u32, ScriptExclusion)>>,
    initialize: Vec<String>,
    serial: u64,
}

impl Resources {
    fn restore_from(&mut self, source: &Self) {
        match (&self.map, &source.map) {
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => {}
            (None, None) => {}
            _ => self.map = source.map.clone(),
        }
        if !Arc::ptr_eq(&self.definitions, &source.definitions) {
            self.definitions = source.definitions.clone();
        }
        self.extra_reward_mode = source.extra_reward_mode;
        self.executors.restore_from(&source.executors);
        if !Arc::ptr_eq(&self.catalog, &source.catalog) {
            self.catalog = source.catalog.clone();
        }
        if !Arc::ptr_eq(&self.script_exclusions, &source.script_exclusions) {
            self.script_exclusions = source.script_exclusions.clone();
        }
        if !self.initialize.is_empty() || !source.initialize.is_empty() {
            self.initialize.clone_from(&source.initialize);
        }
        self.serial = source.serial;
    }

    pub(super) fn definition(&self, scene: &Arc<SceneResource>) -> Result<&Arc<NativeScene>> {
        self.definitions
            .get(&(Arc::as_ptr(scene) as usize))
            .ok_or_else(|| Error("scene has no registered native scene".into()))
    }
    fn suppress_loaded_scripts(
        &self,
        scene: &mut SceneContext,
        key: &str,
        schedule: &mut Schedule,
    ) -> Result<()> {
        for (source, script, exclusion) in self.script_exclusions.iter() {
            let loaded = &scene.resources[key];
            if Arc::ptr_eq(&source.scene, &loaded.source) {
                let live = loaded.mapping[*script as usize];
                if live != 0 {
                    match exclusion {
                        ScriptExclusion::Remove => {
                            scene.object_mut(live)?.activity &= !(1 | 8);
                            Arc::make_mut(&mut schedule.suppressed).insert(live);
                        }
                        ScriptExclusion::KeepScheduled => {
                            Arc::make_mut(&mut schedule.skipped_bodies).insert(live);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

mod tick;

/// Owns the scene, gameplay state and ordered list of active objects for a native simulation.
pub struct Runtime {
    gameplay_frame: tick::Frame,
    world: NativeWorld,
    resources: Resources,
    schedule: Schedule,
    progress: crate::game::LevelProgress,
    settings: crate::game::GameSettings,
    stats: GameplayRuntimeStats,
    scheduled_objects: Arc<Vec<u32>>,
    schedule_revision: u64,
    frame: u64,
    valid: bool,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<Runtime>();
};

impl Default for Runtime {
    fn default() -> Self {
        Self {
            world: NativeWorld::default(),
            resources: Resources::default(),
            schedule: Schedule::default(),
            progress: crate::game::LevelProgress::default(),
            settings: crate::game::GameSettings::default(),
            stats: GameplayRuntimeStats::default(),
            scheduled_objects: Arc::new(Vec::new()),
            gameplay_frame: Default::default(),
            schedule_revision: 0,
            frame: 0,
            valid: true,
        }
    }
}

impl Runtime {
    pub fn world(&self) -> &NativeWorld {
        &self.world
    }

    pub fn world_mut(&mut self) -> &mut NativeWorld {
        &mut self.world
    }

    pub fn set_headless_presentation(&mut self, enabled: bool) -> Result<()> {
        self.world.set_headless_presentation(enabled)
    }

    pub fn level_progress(&self) -> &crate::game::LevelProgress {
        &self.progress
    }

    pub fn game_settings(&self) -> &crate::game::GameSettings {
        &self.settings
    }

    /// Switch the active menu language natively without requiring callers to probe Virtools tables.
    pub fn apply_menu_language(&mut self, column_name: &[u8], registry_index: u32) -> Result<()> {
        self.check()?;
        let (language_id, settings_id, settings_column, column, strings, key_names) = {
            let scene = self.world.scene.borrow();
            let menu = scene
                .resources
                .get("Menu")
                .ok_or_else(|| Error("Options menu is not loaded".into()))?;
            let menu_text = menu
                .source
                .game_bindings()
                .menu_text
                .as_ref()
                .ok_or_else(|| Error("Menu has no language bindings".into()))?;
            let language_id = scene.resolve("Menu", menu_text.language)?;
            let table_id = |name: &[u8]| {
                scene.find_global(name, 52).ok_or_else(|| {
                    Error(format!(
                        "Missing menu table {}",
                        String::from_utf8_lossy(name)
                    ))
                })
            };
            let find_column = |table: &ballance_host::assets::table::Table| -> Result<i32> {
                table
                    .columns
                    .iter()
                    .position(|col| col.name.eq_ignore_ascii_case(column_name))
                    .map(|idx| idx as i32)
                    .ok_or_else(|| {
                        Error(format!(
                            "The game resources do not include language {}",
                            String::from_utf8_lossy(column_name)
                        ))
                    })
            };
            let translations_id = table_id(b"language")?;
            let translations = &scene.tables[&translations_id];
            let column = find_column(translations)?;
            let settings_id = table_id(b"GameSettings")?;
            let settings_column = scene.tables[&settings_id]
                .columns
                .iter()
                .position(|col| col.name == b"Language")
                .ok_or_else(|| Error("Missing GameSettings language column".into()))?
                as i32;

            let mut strings = Vec::with_capacity(menu_text.labels.len());
            for &(row, label) in &menu_text.labels {
                let output = scene.resolve("Menu", label)?;
                let text = translations
                    .cell_value(row, column, &self.world.values)?
                    .ok_or_else(|| Error(format!("Missing translation row {row}")))?;
                strings.push((output, text));
            }
            if strings.is_empty() {
                return Err(Error("Menu has no localized string bindings".into()));
            }
            let keys = &scene.tables[&table_id(b"all_keys")?];
            let key_column = find_column(keys)?;
            let mut key_names = Vec::new();
            for (codes, names) in [
                (b"Keyboard".as_slice(), b"Keyboard_Strings".as_slice()),
                (b"Keyboard_Backup", b"Keyboard_Strings_Backup"),
            ] {
                let codes = &scene.tables[&scene.find("Menu", codes, 52)?];
                let names = scene.find("Menu", names, 52)?;
                for slot in 0..codes.columns.len() as i32 {
                    let Some(code) = codes.cell_value(0, slot, &self.world.values)? else {
                        continue;
                    };
                    if let Some(row) = keys.find_row(0, 1, &code, 0, &self.world.values)?
                        && let Some(text) =
                            keys.cell_value(row as i32, key_column, &self.world.values)?
                    {
                        key_names.push((names, slot, text));
                    }
                }
            }
            (
                language_id,
                settings_id,
                settings_column,
                column,
                strings,
                key_names,
            )
        };
        self.world
            .values
            .write(language_id, Value::integer(column))?;
        for (id, text) in strings {
            self.world.values.write(id, text)?;
        }
        let mut scene = self.world.scene.borrow_mut();
        let lang_val = Value::integer(column);
        scene.tables.get_mut(&settings_id).unwrap().set_cell(
            0,
            settings_column,
            &lang_val,
            &self.world.values,
        )?;
        self.settings
            .on_table_write(settings_id, 0, settings_column, &lang_val);
        for (id, slot, text) in key_names {
            scene
                .tables
                .get_mut(&id)
                .unwrap()
                .set_cell(0, slot, &text, &self.world.values)?;
            self.settings.on_table_write(id, 0, slot, &text);
        }
        scene.system.set_registry(
            br"Software\Ballance\Settings\",
            b"Language",
            ballance_host::scene::system::RegistryValue::Dword(registry_index),
        );
        self.settings.sync_bindings(&scene, &self.world.values);
        Ok(())
    }

    fn action_host<'a, H>(&'a mut self, key: &'a str, host: &'a mut H) -> ActionHost<'a, H> {
        ActionHost {
            key,
            host,
            scene: &self.world.scene,
            parameters: &self.world.values,
            resources: &mut self.resources,
            schedule: &mut self.schedule,
            progress: &mut self.progress,
            settings: &mut self.settings,
            stats: &mut self.stats,
        }
    }
    pub fn set_particle_mode(
        &mut self,
        mode: ballance_host::scene::particles::ParticleMode,
    ) -> Result<()> {
        self.world.scene_mut().set_particle_mode(mode)
    }
    pub fn set_hud_render_bindings(&mut self, enabled: bool) -> Result<()> {
        self.world.scene_mut().set_hud_render_bindings(enabled)
    }
    pub fn set_wave_audio(&mut self, enabled: bool) -> Result<()> {
        self.world.scene_mut().set_wave_audio(enabled)
    }
    pub fn set_extra_reward_mode(&mut self, mode: ExtraRewardMode) -> Result<()> {
        if mode != self.resources.extra_reward_mode
            && self
                .resources
                .executors
                .slots
                .iter()
                .flatten()
                .any(|i| i.has_live_crystal())
        {
            return Err(Error(
                "extra reward mode cannot change with live rewards".into(),
            ));
        }
        self.resources.extra_reward_mode = mode;
        Ok(())
    }

    pub fn scene(&self) -> &RefCell<SceneContext> {
        &self.world.scene
    }
    pub fn parameters(&self) -> &ParameterGraph {
        &self.world.values
    }
    pub fn frame(&self) -> u64 {
        self.frame
    }
    pub fn gameplay_runtime_stats(&self) -> &GameplayRuntimeStats {
        &self.stats
    }

    pub fn executor(&self, key: &str) -> Result<&SceneInstance> {
        self.resources
            .executors
            .get(key)
            .ok_or_else(|| Error("resource not loaded".into()))
    }
    pub fn parameter(&self, id: u32) -> Result<Value> {
        self.world.values.read(id)
    }
    pub fn load(
        &mut self,
        key: &str,
        resource: Arc<NativeScene>,
        placement: Option<Matrix>,
    ) -> Result<()> {
        self.check()?;
        Arc::make_mut(&mut self.resources.catalog)
            .entry(key.to_ascii_lowercase())
            .or_insert_with(|| resource.clone());
        self.load_instance(key, resource, placement)
    }

    fn load_instance(
        &mut self,
        key: &str,
        resource: Arc<NativeScene>,
        placement: Option<Matrix>,
    ) -> Result<()> {
        let executor = {
            let mut scene = self.world.scene.borrow_mut();
            scene.load(key, resource.scene.clone(), placement)?;
            Arc::make_mut(&mut self.resources.definitions)
                .insert(Arc::as_ptr(&resource.scene) as usize, resource.clone());
            self.resources
                .suppress_loaded_scripts(&mut scene, key, &mut self.schedule)?;
            let mapping = scene.resources[key].mapping.clone();
            let executor =
                SceneInstance::from_scene(&scene, key, resource, &self.world.values, mapping)?;
            scene.bind_structured_parameters(key, &self.world.values)?;
            executor
        };
        self.resources.executors.insert(key.into(), executor);
        self.resources.initialize.push(key.into());
        Ok(())
    }
    pub fn register(&mut self, key: &str, resource: Arc<NativeScene>) -> Result<()> {
        let std::collections::btree_map::Entry::Vacant(entry) =
            Arc::make_mut(&mut self.resources.catalog).entry(key.to_ascii_lowercase())
        else {
            return Err(Error("duplicate resource catalog key".into()));
        };
        Arc::make_mut(&mut self.resources.definitions)
            .insert(Arc::as_ptr(&resource.scene) as usize, resource.clone());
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
        if !self.world.scene.borrow().resources.is_empty() {
            return Err(Error(
                "script exclusions require an unloaded session".into(),
            ));
        }
        let source = self
            .resources
            .catalog
            .get(&resource.to_ascii_lowercase())
            .cloned()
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
        let exclusions = Arc::make_mut(&mut self.resources.script_exclusions);
        if let Some((_, _, mode)) = exclusions
            .iter_mut()
            .find(|(entry, slot, _)| Arc::ptr_eq(entry, &source) && *slot == script)
        {
            *mode = exclusion;
        } else {
            exclusions.push((source, script, exclusion));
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
        self.load_instance(instance, resource, placement)
    }
    /// CKContext::Play starts the scripts selected by the loaded level scene.
    /// Added documents subsequently inherit their own saved scene descriptors.
    fn start(&mut self, host: &mut impl Host) -> Result<()> {
        self.check()?;
        self.initialize(host)?;
        let scripts = {
            let mut scene = self.world.scene.borrow_mut();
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
    fn initialize(&mut self, host: &mut impl Host) -> Result<()> {
        while let Some(key) = self.resources.initialize.pop() {
            host.loaded(&RuntimeContext {
                resource: &key,
                scene: &self.world.scene,
                parameters: &self.world.values,
            })?;
            let (slot, mut executor) = self
                .resources
                .executors
                .take(&key)
                .ok_or_else(|| Error("loaded resource has no executor".into()))?;
            let mut runner = self.action_host(&key, host);
            Arc::make_mut(&mut executor).initialize(&mut runner)?;
            self.resources.executors.slots[slot] = Some(executor);
            host.after_load(&RuntimeContext {
                resource: &key,
                scene: &self.world.scene,
                parameters: &self.world.values,
            })?;
            let scene_ref = self.world.scene.borrow();
            self.progress.sync_bindings(&scene_ref, &self.world.values);
            self.settings.sync_bindings(&scene_ref, &self.world.values);
        }
        Ok(())
    }
    pub fn activate(&mut self, script: u32, active: bool, reset: bool, awake: bool) -> Result<()> {
        self.check()?;
        if self.schedule.suppressed.contains(&script) {
            return Ok(());
        }
        let mut scene = self.world.scene.borrow_mut();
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
    pub fn received_signals(&self, object: u32) -> &[Signal] {
        self.schedule
            .received
            .get(&object)
            .map_or(&[], Vec::as_slice)
    }
    pub fn received_kind_count(&self, object: u32, kind: &[u8]) -> usize {
        let Some(signal) = Signal::from_bytes(kind) else {
            return 0;
        };
        self.received_signals(object)
            .iter()
            .filter(|&&s| s == signal)
            .count()
    }
    fn check(&self) -> Result<()> {
        if self.valid {
            Ok(())
        } else {
            Err(Error("level invalidated by a failed frame".into()))
        }
    }
    fn sample_devices(&mut self, input: &dyn FrameInput, host: &mut impl Host) -> Result<()> {
        self.world
            .scene
            .borrow_mut()
            .sample_devices_and_media(input);
        host.preprocess(input, &self.world.scene, &self.world.values)?;
        Ok(())
    }

    fn apply_activation_requests(
        &mut self,
        frame: &mut tick::Frame,
        host: &mut impl Host,
    ) -> Result<()> {
        let mut changed = false;
        let mut added = false;
        for (id, change) in self.schedule.objects.drain() {
            if change < 0 {
                if self.scheduled_objects.contains(&id) {
                    Arc::make_mut(&mut self.scheduled_objects).retain(|o| *o != id);
                    changed = true;
                }
            // The retail branch at 0x2400c84d also adds a net-zero entry.
            } else if !self.scheduled_objects.contains(&id) {
                Arc::make_mut(&mut self.scheduled_objects).push(id);
                added = true;
            }
        }
        let pending = std::mem::take(&mut self.schedule.scripts);
        if !pending.is_empty() {
            self.flush_sleeping_frames(frame);
        }
        for (id, request) in pending {
            let (key, local) = {
                let scene = self.world.scene.borrow();
                let object = scene.object(id)?;
                (object.resource.clone(), object.local)
            };
            let (slot, mut executor) = self
                .resources
                .executors
                .take(&key)
                .ok_or_else(|| Error("script resource is not loaded".into()))?;
            let mut runner = self.action_host(&key, host);
            Arc::make_mut(&mut executor).apply_activation(
                local,
                request.active,
                request.reset,
                &mut runner,
            )?;
            self.resources.executors.slots[slot] = Some(executor);
            if request.active {
                if !self.schedule.active.contains(&id) {
                    Arc::make_mut(&mut self.schedule.active).insert(id);
                    changed = true;
                }
            } else if self.schedule.active.contains(&id) {
                Arc::make_mut(&mut self.schedule.active).remove(&id);
                changed = true;
            }
        }
        // The same CK sort is used for equal-priority owners and graph children.
        if added {
            ballance_host::scene::sort_objects(
                Arc::make_mut(&mut self.scheduled_objects).as_mut_slice(),
                |a, b| {
                    self.world
                        .scene
                        .borrow()
                        .object(*b)
                        .unwrap()
                        .priority
                        .wrapping_sub(self.world.scene.borrow().object(*a).unwrap().priority)
                        .cmp(&0)
                },
            );
        }
        if changed || added {
            self.schedule_revision = self.schedule_revision.wrapping_add(1);
        }
        Ok(())
    }

    fn advance_bound(
        &mut self,
        id: u32,
        index: usize,
        dispatch: DispatchTarget,
        local: u32,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<StepOutcome> {
        let mut key_stack = [0u8; 64];
        let mut key_heap = String::new();
        let key: &str = {
            let src = self.resources.executors.keys[index].as_bytes();
            if src.len() <= key_stack.len() {
                key_stack[..src.len()].copy_from_slice(src);
                // SAFETY: `src` came from a valid UTF-8 `&str` (`Arc<str>`).
                unsafe { std::str::from_utf8_unchecked(&key_stack[..src.len()]) }
            } else {
                key_heap.push_str(&self.resources.executors.keys[index]);
                key_heap.as_str()
            }
        };
        #[cfg(feature = "runtime-profile")]
        let _span = crate::profiling::script(key, local, || {
            self.world.scene.borrow().object(id).map_or_else(
                |_| String::new(),
                |object| String::from_utf8_lossy(&object.name).into_owned(),
            )
        });
        let mut executor = self.resources.executors.slots[index]
            .take()
            .ok_or_else(|| Error("script resource is not loaded".into()))?;
        let mut runner = self.action_host(key, host);
        let result =
            Arc::make_mut(&mut executor).advance_dispatched(dispatch, local, input, &mut runner);
        self.resources.executors.slots[index] = Some(executor);
        let outcome = result?;
        if outcome == StepOutcome::Deactivate && self.schedule.active.contains(&id) {
            Arc::make_mut(&mut self.schedule.active).remove(&id);
        }
        Ok(outcome)
    }

    fn apply_commands(&mut self, host: &mut impl Host) -> Result<()> {
        for command in host.commands() {
            match command {
                crate::host::Command::Send(message) => {
                    if let Some(signal) = DispatchedSignal::from_message(&message) {
                        if signal.kind == Signal::LoadLevel {
                            self.progress
                                .refresh_level_id(&self.world.scene.borrow(), &self.world.values);
                        }
                        self.schedule.outgoing.push(signal);
                    }
                }
                crate::host::Command::CloseMainMenu { menu } => {
                    if !self.schedule.suppressed.contains(&menu) {
                        let scene = self.world.scene.borrow();
                        let obj = scene.object(menu)?;
                        let instance = self
                            .resources
                            .executors
                            .get_mut(&obj.resource)
                            .ok_or_else(|| Error("main menu resource is not loaded".into()))?;
                        instance.close_main_menu(obj.local)?;
                        if !self.schedule.active.contains(&menu) {
                            Arc::make_mut(&mut self.schedule.active).insert(menu);
                            self.schedule_revision = self.schedule_revision.wrapping_add(1);
                        }
                        let owner = scene
                            .script_owner(menu)
                            .ok_or_else(|| Error("main menu has no owner".into()))?;
                        if !self.scheduled_objects.contains(&owner) {
                            self.schedule.change_owner(&scene, owner, 1)?;
                        }
                    }
                }
                crate::host::Command::ActivateOutput { .. } => {
                    return Err(Error(
                        "unexpected graph callback from a native physics binding".into(),
                    ));
                }
            }
        }
        Ok(())
    }

    fn remove_destroyed(&mut self, host: &mut impl Host) -> Result<()> {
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
            self.schedule_revision = self.schedule_revision.wrapping_add(1);
            let mut callbacks = BTreeMap::<String, BTreeSet<u32>>::new();
            {
                let scene = self.world.scene.borrow();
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
                let mut runner = self.action_host(&key, host);
                Arc::make_mut(&mut executor).notify_selected(
                    Lifecycle::Delete,
                    &mut runner,
                    selected,
                )?;
                self.resources.executors.slots[slot] = Some(executor);
            }
            host.destroyed(
                &destroyed.iter().copied().collect::<Vec<_>>(),
                &self.world.scene,
                &self.world.values,
            )?;
            self.world
                .scene
                .borrow_mut()
                .delete_scheduled(&destroyed, normal, reusable, dynamic);
            self.world.values.remove(&destroyed);
            self.progress.on_destroyed(&destroyed);
            self.settings.on_removed(&destroyed);
            let scene_ref = self.world.scene.borrow();
            self.progress.sync_bindings(&scene_ref, &self.world.values);
            self.settings.sync_bindings(&scene_ref, &self.world.values);
            drop(scene_ref);
            if self.schedule.active.iter().any(|id| destroyed.contains(id)) {
                Arc::make_mut(&mut self.schedule.active).retain(|id| !destroyed.contains(id));
            }
            if self
                .schedule
                .skipped_bodies
                .iter()
                .any(|id| destroyed.contains(id))
            {
                Arc::make_mut(&mut self.schedule.skipped_bodies)
                    .retain(|id| !destroyed.contains(id));
            }
            if self
                .schedule
                .suppressed
                .iter()
                .any(|id| destroyed.contains(id))
            {
                Arc::make_mut(&mut self.schedule.suppressed).retain(|id| !destroyed.contains(id));
            }
            self.schedule
                .scripts
                .retain(|id, _| !destroyed.contains(id));
            self.schedule.objects.remove_deleted(&destroyed);
            if self.scheduled_objects.iter().any(|id| destroyed.contains(id)) {
                Arc::make_mut(&mut self.scheduled_objects).retain(|id| !destroyed.contains(id));
            }
        }
        Ok(())
    }
    fn post_messages(&mut self, frame: &mut tick::Frame) -> Result<()> {
        let mut activated = false;
        if !self.schedule.received.is_empty() {
            self.schedule.received.clear();
        }
        if self.schedule.outgoing.is_empty() {
            return Ok(());
        }
        frame.wake_signal_sleepers();
        for signal in std::mem::take(&mut self.schedule.outgoing) {
            let scene = self.world.scene.borrow();
            let mut recipients = match signal.target {
                SignalTarget::Single(id) => vec![id],
                SignalTarget::Group(id) => {
                    let mut group = scene.object(id)?.group.clone();
                    group.push(id);
                    group
                }
                SignalTarget::Broadcast(class) => scene
                    .objects()
                    .filter(|o| ballance_host::scene::value::is_child_class(o.class, class))
                    .map(|o| o.id)
                    .collect(),
            };
            recipients.retain(|id| scene.object(*id).is_ok());
            for &id in &recipients {
                let recipient = scene.object(id)?;
                if let Some(executor) = self.resources.executors.get_mut(&recipient.resource)
                    && let Some(controller) = executor.receive_signal(recipient.local, signal.kind)
                {
                    let live = scene.resources[&recipient.resource].mapping[controller as usize];
                    if !self.schedule.suppressed.contains(&live)
                        && !self.schedule.active.contains(&live)
                    {
                        Arc::make_mut(&mut self.schedule.active).insert(live);
                        activated = true;
                    }
                }
                self.schedule
                    .received
                    .entry(id)
                    .or_default()
                    .push(signal.kind);
            }
        }
        if activated {
            self.schedule_revision = self.schedule_revision.wrapping_add(1);
        }
        Ok(())
    }
}
