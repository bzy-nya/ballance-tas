//! Resource loading, scene ownership and controller activation.
use super::*;
use ballance_host::{
    assets::lifecycle::Dependencies,
    scene::{LoadPolicy, value::is_child_class},
};
pub(crate) struct ActionHost<'a, R> {
    pub(crate) frame: u64,
    pub(crate) key: &'a str,
    pub(crate) scene: &'a RefCell<SceneContext>,
    pub(super) schedule: &'a mut Schedule,
    pub(crate) parameters: &'a ParameterGraph,
    pub(super) resources: &'a mut Resources,
    pub(super) progress: &'a ballance_host::scene::progress::ProgressStore,
    pub(crate) run: &'a mut crate::level::run::LevelRun,
    pub(crate) host: &'a mut R,
    pub(crate) stats: &'a mut GameplayRuntimeStats,
}
impl<'host, R: Host> ActionHost<'host, R> {
    pub(super) fn deactivate(&mut self, actor: ControllerId) {
        Arc::make_mut(&mut self.schedule.active).remove(&actor.0);
    }

    pub(crate) fn loaded_map(&self) -> Option<&crate::level::placement::LoadedMap> {
        self.resources.map.as_deref()
    }

    pub(crate) fn edit_map(&mut self) -> Result<&mut crate::level::placement::LoadedMap> {
        self.resources
            .map
            .as_mut()
            .map(Arc::make_mut)
            .ok_or_else(|| Error("missing map".into()))
    }

    pub(crate) fn clear_map(&mut self) {
        self.resources.map = None;
    }
    pub(crate) fn reward_mode(&self) -> ExtraRewardMode {
        self.resources.extra_reward_mode
    }
    pub(crate) fn replay_fixes(&self) -> crate::ReplayFixes {
        self.resources.replay_fixes
    }
    pub(crate) fn skip_view_motion(&self) -> bool {
        self.resources.skip_view_motion
    }

    pub(crate) fn level(&self) -> crate::LevelProgress {
        self.progress.get()
    }

    pub(crate) fn active_ball(&self) -> Result<u32> {
        self.level()
            .active_ball
            .ok_or_else(|| Error("missing active player ball".into()))
    }

    pub(crate) fn ball_frame(&self) -> Result<u32> {
        self.level()
            .ball_frame
            .ok_or_else(|| Error("missing ball position frame".into()))
    }

    pub(crate) fn settled_result(&self) -> Result<crate::LevelResult> {
        self.level()
            .result
            .ok_or_else(|| Error("score requested before settlement".into()))
    }

    pub(crate) fn update_level(&self, edit: impl FnOnce(&mut crate::LevelProgress)) {
        self.progress.update(edit);
    }

    pub(crate) fn context(&self) -> RuntimeContext<'host> {
        RuntimeContext {
            resource: self.key,
            scene: self.scene,
            parameters: self.parameters,
        }
    }

    pub(crate) fn required_object(&self, name: &[u8], class: u32) -> Result<u32> {
        self.scene.borrow().find_global(name, class).ok_or_else(|| {
            Error(format!(
                "missing scene object {}",
                String::from_utf8_lossy(name)
            ))
        })
    }

    pub(crate) fn group_members(&self, name: &[u8]) -> Vec<u32> {
        let scene = self.scene.borrow();
        scene
            .find_global(name, 23)
            .and_then(|id| scene.object(id).ok())
            .map(|object| object.group.clone())
            .unwrap_or_default()
    }

    pub(crate) fn table_cell(&self, table: u32, row: i32, column: i32) -> Result<Value> {
        self.scene
            .borrow()
            .tables
            .get(&table)
            .ok_or_else(|| Error(format!("missing scene table {table}")))?
            .cell_value(row, column, self.parameters)?
            .ok_or_else(|| Error(format!("missing scene table cell {table}/{row}/{column}")))
    }

    pub(crate) fn set_table_cell(
        &mut self,
        table: u32,
        row: i32,
        column: i32,
        value: &Value,
    ) -> Result<()> {
        self.scene
            .borrow_mut()
            .tables
            .get_mut(&table)
            .ok_or_else(|| Error(format!("missing scene table {table}")))?
            .set_cell(row, column, value, self.parameters)?;
        Ok(())
    }

    fn for_instance<'a>(&'a mut self, key: &'a str) -> ActionHost<'a, R> {
        ActionHost {
            frame: self.frame,
            key,
            scene: self.scene,
            schedule: self.schedule,
            parameters: self.parameters,
            resources: self.resources,
            progress: self.progress,
            run: self.run,
            host: self.host,
            stats: self.stats,
        }
    }
    pub(crate) fn received(&self, owner: u32) -> &[Signal] {
        self.schedule
            .received
            .get(&owner)
            .map_or(&[], Vec::as_slice)
    }
    pub(crate) fn send_signal(&mut self, signal: DispatchedSignal) {
        self.schedule.outgoing.push(signal);
    }
    pub(crate) fn send_if_bound(&mut self, kind: Signal, target: Option<u32>) {
        if let Some(target) = target {
            self.send_to(kind, target);
        }
    }
    pub(crate) fn send_to(&mut self, kind: Signal, target: u32) {
        self.schedule
            .outgoing
            .push(DispatchedSignal::single(kind, target));
    }
    pub(crate) fn change_owner(&mut self, owner: &ballance_host::scene::ContextObject, delta: i32) {
        self.schedule.order.change(owner, delta);
    }
    pub(crate) fn instantiate_resource(
        &mut self,
        file: &[u8],
        policy: LoadPolicy,
        add_to_scene: bool,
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
            let ids = scene.load_with_slot_ids(&key, source.scene.clone(), None, policy)?;
            if let Some(layout) = &source.map {
                self.resources.map = Some(Arc::new(crate::level::placement::LoadedMap {
                    layout: layout.clone(),
                    key: key.clone(),
                    ids,
                }));
            }
            self.resources
                .suppress_loaded_scripts(&mut scene, &key, self.schedule)?;
        }
        let mapping = self.scene.borrow().resources[&key].mapping.clone();
        self.schedule.routes.bind(&source, &mapping);
        let mut executor = SceneInstance::from_scene(
            &self.scene.borrow(),
            &key,
            source.clone(),
            self.parameters,
            mapping.clone(),
        )?;
        self.scene
            .borrow_mut()
            .bind_structured_parameters(&key, self.parameters)?;
        self.host.loaded(&RuntimeContext {
            resource: &key,
            scene: self.scene,
            parameters: self.parameters,
        })?;
        {
            let mut runner = self.for_instance(&key);
            executor.initialize(&mut runner)?;
        }
        self.resources.executors.insert(key.clone(), executor);
        let mut loaded = Vec::new();
        let mut start = Vec::new();
        use ballance_host::assets::lifecycle::{INTERNAL_IC, START_ACTIVATE, START_RESET};
        const RESET_ON_ADD: u32 = INTERNAL_IC | START_ACTIVATE | START_RESET;
        {
            let mut scene = self.scene.borrow_mut();
            for (local, object) in source.objects.iter().enumerate() {
                let id = mapping[local];
                if id == 0 || scene.object(id)?.resource != key {
                    continue;
                }
                if is_child_class(object.class, 19) || [15, 16, 18].contains(&object.class) {
                    loaded.push(id);
                }
                if object.class == 8 && source.dispatch(local as u32).is_some() {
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
                let attached = object.class == 8 && scene.script_owner(id).is_some();
                let object = scene.object_mut(id)?;
                if object.activity & 1 != 0 {
                    object.activity |= 8;
                    if attached {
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
        crate::game::state::bind_progress(&mut self.scene.borrow_mut(), self.parameters);
        for (id, reset) in start {
            self.request(id, true, reset, false)?;
        }
        Ok(Some((key, loaded)))
    }
    pub(crate) fn is_scheduled(&self, actor: u32) -> bool {
        self.schedule.scripts.get(&actor).map_or_else(
            || self.schedule.active.contains(&actor),
            |request| request.active,
        )
    }
    pub(crate) fn deactivate_object(&mut self, id: u32) -> Result<()> {
        let mut scene = self.scene.borrow_mut();
        let object = scene.object_mut(id)?;
        if object.activity & 8 != 0 {
            object.activity &= !8;
            if !object.scripts().is_empty() || is_child_class(object.class, 40) {
                self.change_owner(object, -1);
            }
        }
        Ok(())
    }
    pub(crate) fn retire_table_cells(
        &mut self,
        table: u32,
        cells: Vec<ballance_host::assets::table::Cell>,
    ) {
        self.scene
            .borrow()
            .collect_owned_cells(table, cells, &mut self.schedule.destroy_reusable);
    }
    pub(crate) fn copy_entities(
        &mut self,
        targets: &[u32],
        policy: &Dependencies,
        dynamic: bool,
        awake: bool,
    ) -> Result<BTreeMap<u32, u32>> {
        let copied = self
            .scene
            .borrow_mut()
            .copy_objects(targets, policy, dynamic)?;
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
                SceneInstance::for_copied_objects(
                    self.resources.definition(&copy.source)?.clone(),
                    copy.mapping.clone(),
                )?
            };
            let mut runner = self.for_instance(key);
            executor.notify_selected(Lifecycle::Attach, &mut runner, selected.iter().copied())?;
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
            if is_child_class(class, 19) && (awake || source_active) {
                let mut scene = self.scene.borrow_mut();
                let object = scene.object_mut(id)?;
                object.activity |= 8;
                if !object.scripts().is_empty() || is_child_class(class, 40) {
                    self.change_owner(object, 1);
                }
            } else if class == 8 && attached_script && source_active {
                self.request(id, true, true, false)?;
            }
        }
        Ok(copied.mapping)
    }
    pub(crate) fn retire_dynamic_objects(&mut self) {
        self.schedule.destroy_dynamic.extend(
            self.scene
                .borrow()
                .objects()
                .filter(|object| object.dynamic)
                .map(|object| object.id),
        );
    }
    pub(crate) fn retire_object(&mut self, id: u32, policy: &Dependencies) -> Result<()> {
        self.schedule
            .destroy
            .extend(self.scene.borrow().deletion_order(id, policy)?);
        Ok(())
    }
    pub(crate) fn request(
        &mut self,
        script: u32,
        active: bool,
        reset: bool,
        awake: bool,
    ) -> Result<()> {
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
