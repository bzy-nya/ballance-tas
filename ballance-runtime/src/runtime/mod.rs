//! Advance the active scenes of the game in frame order and coordinate with the physics host.
// Exhaustive destructuring makes omissions in a fast restore a compile error.
// Use standard clone_from unless a field has a more specific reuse strategy.
macro_rules! restore_fields {
    ($dst:ident, $src:ident; $($field:ident $(=> $restore:path)?),* $(,)?) => {{
        let Self { $($field),* } = $src;
        $(restore_fields!(@field &mut $dst.$field, $field $(, $restore)?);)*
    }};
    (@field $dst:expr, $src:expr) => { Clone::clone_from($dst,$src) };
    (@field $dst:expr, $src:expr, $restore:path) => { $restore($dst,$src) };
}

fn restore_shared<T: ?Sized>(dst: &mut Arc<T>, src: &Arc<T>) {
    if !Arc::ptr_eq(dst, src) {
        *dst = src.clone();
    }
}

fn restore_opt_shared<T: ?Sized>(dst: &mut Option<Arc<T>>, src: &Option<Arc<T>>) {
    match (dst.as_ref(), src.as_ref()) {
        (Some(a), Some(b)) if Arc::ptr_eq(a, b) => {}
        (None, None) => {}
        _ => *dst = src.clone(),
    }
}

fn restore_vec<T: Clone>(dst: &mut Vec<T>, src: &Vec<T>) {
    if dst.is_empty() && src.is_empty() {
        return;
    }
    if src.is_empty() {
        dst.clear();
        return;
    }
    dst.clone_from(src);
}

fn restore_btree_map<K: Ord + Clone, V: Clone>(dst: &mut BTreeMap<K, V>, src: &BTreeMap<K, V>) {
    if dst.is_empty() && src.is_empty() {
        return;
    }
    if src.is_empty() {
        dst.clear();
        return;
    }
    dst.clone_from(src);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct InstanceId(usize);
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ControllerId(u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct EntityId(u32);

mod actions;
mod events;
pub(crate) use events::{Controller, Role};
mod instance;
pub mod signal;
use crate::scene::DispatchTarget;
pub(crate) use actions::ActionHost;
pub use instance::SceneInstance;
pub(crate) use instance::StepOutcome;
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

mod order;
use ballance_host::frame::ExtraRewardMode;
use order::CompatibilityOrder;
pub(crate) use order::{MapBatch, PickupPlan, preload_schedule, reserve_rows};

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
    order: CompatibilityOrder,
    sleeping: BTreeMap<u32, tick::Sleep>,
    routes: events::Routes,
    contacts: Vec<crate::MechanismEvent>,
    outgoing: Vec<DispatchedSignal>,
    received: BTreeMap<u32, Vec<Signal>>,
    destroy: Vec<u32>,
    destroy_reusable: Vec<u32>,
    destroy_dynamic: Vec<u32>,
}

impl Schedule {
    fn restore_from(&mut self, source: &Self) {
        restore_fields!(self,source;
            scripts => restore_btree_map,
            active => restore_shared,
            suppressed => restore_shared,
            skipped_bodies => restore_shared,
            order => CompatibilityOrder::restore_from,
            sleeping => restore_btree_map,
            routes => events::Routes::restore_from,
            contacts => restore_vec,
            outgoing => restore_vec,
            received => restore_btree_map,
            destroy => restore_vec,
            destroy_reusable => restore_vec,
            destroy_dynamic => restore_vec,
        );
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
                self.order.change(owner_object, 1);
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
        self.order.change(scene.object(owner)?, delta);
        Ok(())
    }
}
#[derive(Clone, Default)]
struct Executors {
    indices: Arc<BTreeMap<String, InstanceId>>,
    keys: Arc<Vec<Arc<str>>>,
    slots: Vec<Option<Arc<SceneInstance>>>,
}

impl Executors {
    fn index(&self, key: &str) -> Option<InstanceId> {
        self.indices.get(key).copied()
    }

    fn insert(&mut self, key: String, executor: SceneInstance) {
        let key_arc: Arc<str> = Arc::from(key.as_str());
        let indices = Arc::make_mut(&mut self.indices);
        let keys = Arc::make_mut(&mut self.keys);
        let index = *indices.entry(key).or_insert_with(|| {
            let index = InstanceId(self.slots.len());
            keys.push(key_arc.clone());
            self.slots.push(None);
            index
        });
        keys[index.0] = key_arc;
        self.slots[index.0] = Some(Arc::new(executor));
    }

    fn get(&self, key: &str) -> Option<&SceneInstance> {
        self.slots[self.index(key)?.0].as_deref()
    }

    fn get_mut(&mut self, key: &str) -> Option<&mut SceneInstance> {
        let index = self.index(key)?;
        self.slots[index.0].as_mut().map(Arc::make_mut)
    }

    fn take(&mut self, key: &str) -> Option<(InstanceId, Arc<SceneInstance>)> {
        let index = self.index(key)?;
        Some((index, self.slots[index.0].take()?))
    }

    fn restore_from(&mut self, source: &Self) {
        restore_fields!(self, source; indices => restore_shared, keys => restore_shared, slots => Self::restore_slots);
    }

    fn restore_slots(
        dst: &mut Vec<Option<Arc<SceneInstance>>>,
        src: &[Option<Arc<SceneInstance>>],
    ) {
        if dst.len() > src.len() {
            dst.truncate(src.len());
        }
        for (dst, src) in dst.iter_mut().zip(src.iter()) {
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
        if dst.len() < src.len() {
            dst.extend(src[dst.len()..].iter().cloned());
        }
    }
}

/// Optional presentation work, independent of resource and script names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentationSystem {
    Sky,
    Shadow,
    LifeAnimation,
    /// Optional camera follow, fan blades and storm lighting. Gameplay still
    /// advances yaw, air-column checks and the shared storm RNG.
    SceneMotion,
    Music,
    Sound,
}

#[derive(Clone)]
enum ScriptExclusion {
    Remove,
    KeepScheduled,
}

/// Optional changes to the stock Ballance scripts, fixed for a replay.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ReplayFixes {
    /// Clear the held SetPhysicsForce handles on removal of the player body.
    pub release_held_forces: bool,
    /// Use 249 ms quarter turns with exact axis handoff for 264 Hz TAS.
    pub lossless_turns_264: bool,
}

#[derive(Clone, Default)]
pub(crate) struct Resources {
    pub(crate) replay_fixes: ReplayFixes,
    map_rules: Arc<[crate::MapRule]>,
    mechanisms: Arc<[crate::MechanismRegistration]>,
    pub(crate) skip_view_motion: bool,
    pub(super) map: Option<Arc<crate::level::placement::LoadedMap>>,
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
        restore_fields!(self,source;
            map_rules => restore_shared, mechanisms => restore_shared, replay_fixes, skip_view_motion,
            map => restore_opt_shared,
            definitions => restore_shared, extra_reward_mode, executors => Executors::restore_from,
            catalog => restore_shared, script_exclusions => restore_shared,
            initialize => restore_vec, serial,
        );
    }

    pub(super) fn definition(&self, scene: &Arc<SceneResource>) -> Result<&Arc<NativeScene>> {
        self.definitions
            .get(&(Arc::as_ptr(scene) as usize))
            .ok_or_else(|| Error("scene has no registered native scene".into()))
    }
    fn exclude(&mut self, source: &Arc<NativeScene>, script: u32, exclusion: ScriptExclusion) {
        let exclusions = Arc::make_mut(&mut self.script_exclusions);
        if let Some((_, _, mode)) = exclusions
            .iter_mut()
            .find(|(entry, slot, _)| Arc::ptr_eq(entry, source) && *slot == script)
        {
            *mode = exclusion;
        } else {
            exclusions.push((source.clone(), script, exclusion));
        }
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
    plan: tick::ExecutionPlan,
    world: NativeWorld,
    resources: Resources,
    schedule: Schedule,
    stats: GameplayRuntimeStats,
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
            stats: GameplayRuntimeStats::default(),
            plan: Default::default(),
            frame: 0,
            valid: true,
        }
    }
}

impl Runtime {
    /// Install immutable level rules before loading any scene.
    pub fn with_map_rules(rules: Arc<[crate::MapRule]>) -> Self {
        Self::with_mechanisms(rules, Arc::default())
    }

    pub fn with_mechanisms(
        rules: Arc<[crate::MapRule]>,
        mechanisms: Arc<[crate::MechanismRegistration]>,
    ) -> Self {
        let mut runtime = Self::default();
        runtime
            .world
            .game
            .mechanisms
            .resize_with(mechanisms.len(), Default::default);
        runtime.resources.mechanisms = mechanisms;
        runtime.resources.map_rules = rules;
        runtime
    }

    pub fn mechanism_state(&self, key: &str) -> Option<&[i64]> {
        let index = self
            .resources
            .mechanisms
            .iter()
            .position(|m| m.key() == key)?;
        Some(&self.world.game.mechanisms[index].words)
    }

    /// Stable PH rows for a fixture pool, even if models are reused in another sector.
    pub fn placement_indices(&self, pool: &str) -> Option<Vec<u32>> {
        let fixtures = self.world.game.run.fixtures.as_ref()?;
        let name = Value::text(pool.as_bytes());
        Some(
            fixtures
                .rows
                .iter()
                .enumerate()
                .filter(|(_, row)| row.name == name)
                .map(|(i, _)| i as u32)
                .collect(),
        )
    }

    pub fn fixture_count(&self) -> usize {
        self.world.game.run.fixture_count()
    }

    /// Contacts on the last completed tick, in gameplay order.
    pub fn mechanism_events(&self) -> &[crate::MechanismEvent] {
        &self.schedule.contacts
    }

    pub fn world(&self) -> &NativeWorld {
        &self.world
    }

    pub fn world_mut(&mut self) -> &mut NativeWorld {
        &mut self.world
    }

    pub fn set_headless_presentation(&mut self, enabled: bool) -> Result<()> {
        self.world.set_headless_presentation(enabled)
    }

    /// Current gameplay values, copied from the same store as the compatibility cells.
    pub fn level_progress(&self) -> crate::game::LevelProgress {
        self.world.game.progress.get()
    }

    /// Current clock driving gameplay deductions, including the pause sampling phase.
    pub fn score_timer(&self) -> &ballance_host::scene::timing::Clock {
        &self.world.game.run.clock.timer
    }

    /// Check a placement, independent of which model currently represents it.
    pub fn fixture_collected(&self, id: crate::FixtureId) -> bool {
        self.world.game.run.collected(id)
    }

    /// Read the menu's current preferences. The returned snapshot is independent.
    pub fn game_settings(&self) -> crate::game::GameSettings {
        crate::game::GameSettings::read(&self.world.scene.borrow(), &self.world.values)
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
        for (id, slot, text) in key_names {
            scene
                .tables
                .get_mut(&id)
                .unwrap()
                .set_cell(0, slot, &text, &self.world.values)?;
        }
        scene.system.set_registry(
            br"Software\Ballance\Settings\",
            b"Language",
            ballance_host::scene::system::RegistryValue::Dword(registry_index),
        );
        Ok(())
    }

    fn action_host<'a, H>(&'a mut self, key: &'a str, host: &'a mut H) -> ActionHost<'a, H> {
        ActionHost {
            frame: self.frame,
            key,
            host,
            scene: &self.world.scene,
            parameters: &self.world.values,
            resources: &mut self.resources,
            progress: &self.world.game.progress,
            run: &mut self.world.game.run,
            schedule: &mut self.schedule,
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
    /// Choose compatibility before scene registration. The setting travels with snapshots.
    pub fn set_replay_fixes(&mut self, fixes: ReplayFixes) -> Result<()> {
        if self.frame != 0 || !self.resources.catalog.is_empty() {
            return Err(Error("replay settings must precede scene registration".into()));
        }
        self.resources.replay_fixes = fixes;
        Ok(())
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

    pub fn scene(&self) -> ballance_host::scene::WorldView<'_> {
        self.world.scene()
    }
    pub fn parameters(&self) -> &dyn ballance_host::scene::parameters::ParameterReader {
        self.world.values()
    }
    pub fn edit_world(&mut self) -> ballance_host::scene::WorldEdit<'_> {
        self.discard_execution_plan();
        self.world.edit()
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
            self.schedule.routes.bind(&resource, &mapping);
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
    /// Exclude all instances of a presentation system. The sound controller
    /// keeps its ordering slot even when its body is not needed for playback.
    pub fn disable_presentation(&mut self, system: PresentationSystem) -> Result<bool> {
        self.check()?;
        if !self.world.scene.borrow().resources.is_empty() {
            return Err(Error("configure presentation before loading scenes".into()));
        }
        if system == PresentationSystem::SceneMotion {
            self.resources.skip_view_motion = true;
        }
        let mut found = system == PresentationSystem::SceneMotion;
        let catalog = self.resources.catalog.clone();
        for source in catalog.values() {
            let slot = match system {
                PresentationSystem::Sky => source.level_gameplay.as_ref().map(|d| d.weather.sky),
                PresentationSystem::Shadow => source.ball.as_ref().map(|d| d.shadow.controller),
                PresentationSystem::LifeAnimation => match &source.mechanism {
                    Some(crate::scene::Mechanism::ExtraLife(life)) => Some(life.animation),
                    _ => None,
                },
                PresentationSystem::SceneMotion => match &source.mechanism {
                    Some(crate::scene::Mechanism::Fan(fan))
                        if self.world.scene.borrow().particle_mode()
                            == ballance_host::scene::particles::ParticleMode::Skip =>
                    {
                        Some(fan.blades)
                    }
                    _ => None,
                },
                PresentationSystem::Music => source.music.as_ref().map(|d| d.controller),
                PresentationSystem::Sound => source.sound.as_ref().map(|d| d.controller),
            };
            if let Some(slot) = slot {
                let mode = if matches!(
                    system,
                    PresentationSystem::Sound | PresentationSystem::SceneMotion
                ) {
                    ScriptExclusion::KeepScheduled
                } else {
                    ScriptExclusion::Remove
                };
                self.resources.exclude(source, slot, mode);
                found = true;
            }
        }
        Ok(found)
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
            self.resources.executors.slots[slot.0] = Some(executor);
            host.after_load(&RuntimeContext {
                resource: &key,
                scene: &self.world.scene,
                parameters: &self.world.values,
            })?;
            crate::game::state::bind_progress(
                &mut self.world.scene.borrow_mut(),
                &self.world.values,
            );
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
    fn apply_activation_requests(&mut self, host: &mut impl Host) -> Result<()> {
        let owners = self.schedule.order.apply_pending();
        let pending = std::mem::take(&mut self.schedule.scripts);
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
            let skipped = self.take_sleeping_frames(id);
            if skipped != 0 {
                let dispatch = executor.dispatch(local)?;
                Arc::make_mut(&mut executor).fast_forward_sleep(dispatch, skipped);
            }
            let mut runner = self.action_host(&key, host);
            Arc::make_mut(&mut executor).apply_activation(
                local,
                request.active,
                request.reset,
                &mut runner,
            )?;
            self.resources.executors.slots[slot.0] = Some(executor);
            if request.active {
                if !self.schedule.active.contains(&id) {
                    Arc::make_mut(&mut self.schedule.active).insert(id);
                }
            } else if self.schedule.active.contains(&id) {
                Arc::make_mut(&mut self.schedule.active).remove(&id);
            }
        }
        self.schedule
            .order
            .finish_activation(owners, &self.world.scene.borrow());
        Ok(())
    }

    fn advance_bound(
        &mut self,
        binding: tick::BoundController,
        key: &str,
        input: &dyn FrameInput,
        host: &mut impl Host,
    ) -> Result<StepOutcome> {
        let tick::BoundController {
            instance: InstanceId(index),
            actor: ControllerId(id),
            dispatch,
            local,
        } = binding;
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
        let skipped = self.take_sleeping_frames(id);
        if skipped != 0 {
            Arc::make_mut(&mut executor).fast_forward_sleep(dispatch, skipped);
        }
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
                        }
                        let owner = scene
                            .script_owner(menu)
                            .ok_or_else(|| Error("main menu has no owner".into()))?;
                        if !self.schedule.order.owners().contains(&owner) {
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
                self.resources.executors.slots[slot.0] = Some(executor);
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
            self.schedule.routes.unbind(&destroyed);
            self.world.game.progress.update(|level| {
                if level.active_ball.is_some_and(|id| destroyed.contains(&id)) {
                    level.active_ball = None;
                }
            });
            crate::game::state::bind_progress(
                &mut self.world.scene.borrow_mut(),
                &self.world.values,
            );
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
            self.schedule.order.remove(&destroyed);
            self.schedule
                .sleeping
                .retain(|id, _| !destroyed.contains(id));
        }
        Ok(())
    }
}
