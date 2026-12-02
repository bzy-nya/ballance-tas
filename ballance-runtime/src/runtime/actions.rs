//! Resource loading, scene ownership and controller activation.
use super::*;
use ballance_host::{
    assets::lifecycle::Dependencies,
    scene::{LoadPolicy, value::is_child_class},
};
pub(crate) struct ActionHost<'a, R> {
    pub(crate) key: &'a str,
    pub(crate) scene: &'a RefCell<SceneContext>,
    pub(super) schedule: &'a mut Schedule,
    pub(crate) parameters: &'a ParameterGraph,
    pub(crate) resources: &'a mut Resources,
    pub(crate) progress: &'a mut crate::game::LevelProgress,
    pub(crate) settings: &'a mut crate::game::GameSettings,
    pub(crate) host: &'a mut R,
    pub(crate) stats: &'a mut GameplayRuntimeStats,
}
impl<'host, R: Host> ActionHost<'host, R> {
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
        self.progress.on_table_write(table, row, column, value);
        self.settings.on_table_write(table, row, column, value);
        Ok(())
    }

    fn for_instance<'a>(&'a mut self, key: &'a str) -> ActionHost<'a, R> {
        ActionHost {
            key,
            scene: self.scene,
            schedule: self.schedule,
            parameters: self.parameters,
            resources: self.resources,
            progress: self.progress,
            settings: self.settings,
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
    pub(crate) fn send_to(&mut self, kind: Signal, target: u32) {
        self.schedule
            .outgoing
            .push(DispatchedSignal::single(kind, target));
    }
    pub(crate) fn change_owner(&mut self, ck_id: u32, handle: u32, delta: i32) {
        self.schedule.objects.change(ck_id, handle, delta);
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
            scene.load_with_policy(&key, source.scene.clone(), None, policy)?;
            self.resources
                .suppress_loaded_scripts(&mut scene, &key, self.schedule)?;
        }
        let mapping = self.scene.borrow().resources[&key].mapping.clone();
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
                if object.class == 8 && source.is_entry(local as u32) {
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
        {
            let scene = self.scene.borrow();
            self.progress.sync_bindings(&scene, self.parameters);
            self.settings.sync_bindings(&scene, self.parameters);
        }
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
            if !object.scripts.is_empty() || is_child_class(object.class, 40) {
                self.schedule.objects.change(object.ck_id, id, -1);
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
                if !object.scripts.is_empty() || is_child_class(class, 40) {
                    self.schedule.objects.change(object.ck_id, id, 1);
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
