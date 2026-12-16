//! Dependency-selected live copies. Unselected objects retain their identities.
use super::*;
use crate::assets::{
    lifecycle::Dependencies,
    parameter::{StoredValue, Value},
};
use std::collections::{BTreeMap, BTreeSet};
pub struct CopyResult {
    pub mapping: BTreeMap<u32, u32>,
    pub resources: Vec<(String, BTreeSet<u32>)>,
}
struct CopySelection {
    selected: BTreeSet<u32>,
    insertion_order: Vec<(u32, u32)>,
}
impl SceneContext {
    // Headless scenes omit live sprites. Their copy dependencies still consume
    // IDs, which determine activation order for subsequently loaded mechanisms.
    fn saved_sprite_dependencies(&self, sprite: &ContextObject, mask: u32, out: &mut Vec<u32>) {
        if mask & 1 != 0
            && let Some(instance) = self.resources.get(&sprite.resource)
            && let Some(overlay) = instance.source.presentation.overlays.get(&sprite.local)
            && let Some(slot) = overlay.material
            && let Some(&id) = instance.mapping.get(slot as usize)
            && self.objects.contains_key(&id)
        {
            out.push(id);
        }
        if mask & 2 == 0 {
            return;
        }

        // A copied child can still point to its original parent. Visit only
        // overlay slots, skipping aliases, and match the live map's handle order.
        let first = out.len();
        for (key, instance) in &self.resources {
            for (&slot, child) in &instance.source.presentation.overlays {
                if let Some(parent) = child.parent
                    && instance.mapping.get(parent as usize) == Some(&sprite.id)
                    && let Some(&id) = instance.mapping.get(slot as usize)
                    && self.objects.get(&id).is_some_and(|o| &o.resource == key)
                {
                    out.push(id);
                }
            }
        }
        out[first..].sort_unstable();
    }

    fn select_copy(&self, targets: &[u32], policy: &Dependencies) -> Result<CopySelection> {
        let mut selected = BTreeSet::new();
        let mut pending = targets.iter().rev().copied().collect::<Vec<_>>();
        let mut insertion_order = Vec::new();
        let mut dependencies = Vec::new();
        while let Some(id) = pending.pop() {
            let o = self.object(id)?;
            if o.class == 21 || !selected.insert(id) {
                continue;
            }
            insertion_order.push((o.ck_id, id));
            if let Some(members) = self.structured_parameters.get(&id) {
                dependencies.extend(members.iter().flatten());
            }
            if policy.mask(19) & 1 != 0 {
                dependencies.extend(&o.scripts);
            }
            if policy.mask(19) & 2 != 0 {
                dependencies.extend(o.attributes.values().flatten());
            }
            if self.owns_instruction_data(o) {
                dependencies.extend(self.behavior_dependencies(o));
            }
            if o.class == 4 {
                let r = &self.resources[&o.resource];
                if let Some((inputs, output)) = r.source.expression_operands(o.local) {
                    dependencies
                        .extend(inputs.into_iter().flatten().map(|i| r.mapping[i as usize]));
                    dependencies.push(r.mapping[output as usize]);
                }
            }
            if crate::scene::value::is_child_class(o.class, 33) {
                if policy.mask(33) & 1 != 0 {
                    dependencies.extend(o.current_mesh);
                }
                if policy.mask(33) & 2 != 0 {
                    dependencies.extend(self.children.get(&id).into_iter().flatten());
                }
            }
            if let Some(entity) = self.entities_2d.get(&id) {
                if policy.mask(27) & 1 != 0 {
                    dependencies.extend(entity.material);
                }
                if policy.mask(27) & 2 != 0 {
                    dependencies.extend(
                        self.entities_2d
                            .iter()
                            .filter(|(_, e)| e.parent == Some(id))
                            .map(|(&id, _)| id),
                    );
                }
            } else if self.headless_presentation && crate::scene::value::is_child_class(o.class, 27)
            {
                self.saved_sprite_dependencies(o, policy.mask(27), &mut dependencies);
            }
            if o.class == 23 && policy.mask(23) & 1 != 0 {
                dependencies.extend(&o.group);
            }
            if let Some(table) = self.tables.get(&id) {
                for cell in table.rows.iter().flatten() {
                    match cell {
                        Cell::Parameter(Some(id)) if policy.mask(52) & 2 != 0 => {
                            dependencies.push(*id)
                        }
                        Cell::Object(Some(id)) if policy.mask(52) & 1 != 0 => {
                            dependencies.push(*id)
                        }
                        _ => {}
                    }
                }
            }
            pending.extend(dependencies.drain(..).rev());
        }
        Ok(CopySelection {
            selected,
            insertion_order,
        })
    }

    /// Keep the allocator order of an omitted visual copy, including its material.
    /// Only the root would be released by deletion of the containing sprite group.
    pub fn reserve_sprite_copy(&mut self, root: u32, policy: &Dependencies) -> Result<u32> {
        let selection = self.select_copy(&[root], policy)?;
        let mut buckets = object_ids::INITIAL_DEPENDENCY_BUCKETS;
        let mut sprite = None;
        for (_, original) in object_ids::dependency_order(selection.insertion_order, &mut buckets) {
            let slot = self.reserve_identity()?;
            if original == root {
                sprite = Some(slot);
            }
        }
        sprite.ok_or_else(|| Error("missing sprite copy root".into()))
    }

    pub fn copy_objects(
        &mut self,
        targets: &[u32],
        policy: &Dependencies,
        dynamic: bool,
    ) -> Result<CopyResult> {
        let prev_lookup_rev = self.object_lookup_revision;
        self.data_array_binding_revision = self.data_array_binding_revision.wrapping_add(1);
        self.object_lookup_revision = self.object_lookup_revision.wrapping_add(1);
        self.object_lookup_epoch = next_layout_epoch();
        self.resources_epoch = next_resources_epoch();
        let CopySelection {
            selected,
            insertion_order,
        } = self.select_copy(targets, policy)?;
        let mut ck_ids = BTreeMap::new();
        let mut handles = Vec::with_capacity(selected.len());
        // CKContext::CopyObjects constructs a fresh dependency context at
        // 0x24034dd7. Copy creates objects in its bucket order (0x2401ce56).
        let mut bucket_count = object_ids::INITIAL_DEPENDENCY_BUCKETS;
        for (_, original) in object_ids::dependency_order(insertion_order, &mut bucket_count) {
            let (new, ck_id) = Arc::make_mut(&mut self.object_ids).register()?;
            handles.push(new);
            ck_ids.insert(original, ck_id);
        }
        // Stable handles retain their existing order for scene references,
        // while CK IDs follow the original allocator.
        let mapping: BTreeMap<_, _> = selected.iter().copied().zip(handles).collect();
        let remap = |id: u32| mapping.get(&id).copied().unwrap_or(id);
        let mut names = BTreeMap::new();
        let mut resources = Vec::new();
        for &id in &selected {
            let source_key = &self.object(id)?.resource;
            if names.contains_key(source_key) {
                continue;
            }
            let mut n = 1;
            let key = loop {
                let key = format!("{source_key}#copy{n}");
                if !self.resources.contains_key(&key) {
                    break key;
                }
                n += 1;
            };
            names.insert(source_key.clone(), key.clone());
            let r = &self.resources[source_key];
            let mut copied = r.clone();
            copied.mapping.iter_mut().for_each(|id| *id = remap(*id));
            let locals = selected
                .iter()
                .filter_map(|id| self.object(*id).ok())
                .filter(|o| o.resource == *source_key && o.local != u32::MAX)
                .map(|o| o.local)
                .collect();
            self.resources.insert(key.clone(), copied);
            resources.push((key, locals));
        }
        let mut class_names: std::collections::HashMap<u32, Vec<Vec<u8>>> =
            std::collections::HashMap::new();
        if policy.mask(1) & 2 != 0 {
            for &old in mapping.keys() {
                let class = self.object(old)?.class;
                if crate::scene::value::is_child_class(class, 19) {
                    class_names.entry(class).or_default();
                }
            }
            if !class_names.is_empty() {
                for other in self.objects.values() {
                    if let Some(names) = class_names.get_mut(&other.class) {
                        names.push(other.name.clone());
                    }
                }
            }
        }
        let remap_value = |value: &mut Value| match &mut value.stored {
            StoredValue::Object(Some(id)) => *id = remap(*id),
            StoredValue::Objects(ids) => {
                for id in ids.iter_mut().flatten() {
                    *id = remap(*id)
                }
            }
            _ => {}
        };
        for (&old, &new) in &mapping {
            let mut object = self.object(old)?.clone();
            object.id = new;
            object.ck_id = ck_ids[&old];
            object.resource = names[&object.resource].clone();
            object.dynamic = dynamic;
            object.parameter_owner = object.parameter_owner.map(remap);
            if let Some(members) = self.structured_parameters.get(&old) {
                let members = members.iter().map(|id| id.map(remap)).collect();
                Arc::make_mut(&mut self.structured_parameters).insert(new, members);
            }
            if let Some(mut parameters) = self.behavior_parameters.get(&old).cloned() {
                for id in parameters
                    .inputs
                    .iter_mut()
                    .chain(&mut parameters.locals)
                    .flatten()
                {
                    *id = remap(*id);
                }
                Arc::make_mut(&mut self.behavior_parameters).insert(new, parameters);
            }
            object.activity &= !8;
            object.parent = object.parent.map(remap);
            object.current_mesh = object.current_mesh.map(remap);
            if policy.mask(19) & 1 == 0 {
                object.scripts.clear();
            } else {
                object.scripts.iter_mut().for_each(|id| *id = remap(*id));
            }
            if policy.mask(19) & 2 == 0 {
                object.attributes.clear();
            } else {
                for id in object.attributes.values_mut().flatten() {
                    *id = remap(*id)
                }
            }
            object.group.iter_mut().for_each(|id| *id = remap(*id));
            for value in object.properties.values_mut() {
                remap_value(value);
            }
            if policy.mask(1) & 2 != 0 && crate::scene::value::is_child_class(object.class, 19) {
                let mut base = object.name.clone();
                let mut highest = -1;
                if base.len() > 3 && base[base.len() - 3..].iter().all(u8::is_ascii_digit) {
                    highest = std::str::from_utf8(&base[base.len() - 3..])
                        .unwrap()
                        .parse::<i32>()
                        .unwrap();
                    base.truncate(base.len() - 3);
                }
                if let Some(existing) = class_names.get_mut(&object.class) {
                    for other_name in existing.iter() {
                        if let Some(suffix) = other_name.strip_prefix(base.as_slice()) {
                            let digits_len =
                                suffix.iter().take_while(|b| b.is_ascii_digit()).count();
                            let n = std::str::from_utf8(&suffix[..digits_len])
                                .ok()
                                .and_then(|s| s.parse::<i32>().ok())
                                .unwrap_or(0);
                            highest = highest.max(n);
                        }
                    }
                    object.name = base;
                    if highest >= 0 {
                        object.name.extend(format!("{:03}", highest + 1).bytes());
                    }
                    existing.push(object.name.clone());
                } else {
                    object.name = base;
                    if highest >= 0 {
                        object.name.extend(format!("{:03}", highest + 1).bytes());
                    }
                }
            }
            if let Some(parent) = object.parent {
                self.children.get_or_insert_default(parent).push(new);
            }
            if let Some(table) = self.tables.get(&old).cloned() {
                let mut table = table;
                for cell in table.rows.iter_mut().flatten() {
                    if let Cell::Object(Some(id)) | Cell::Parameter(Some(id)) = cell {
                        *id = remap(*id);
                    }
                }
                self.tables.insert(new, table);
            }
            if let Some((mesh, mut materials)) = self.generated_meshes.get(&old).cloned() {
                materials.iter_mut().for_each(|id| *id = remap(*id));
                self.generated_meshes.insert(new, (mesh, materials));
            }
            if let Some(animation) = self.animations.get(&old).cloned() {
                self.animations.insert(new, animation);
            }
            if let Some(mut initial) = self.live_initial.get(&old).cloned() {
                initial.object.id = new;
                initial.object.ck_id = object.ck_id;
                initial.object.resource = object.resource.clone();
                initial.object.parent = initial.object.parent.map(remap);
                initial.object.current_mesh = initial.object.current_mesh.map(remap);
                initial
                    .object
                    .scripts
                    .iter_mut()
                    .for_each(|id| *id = remap(*id));
                initial
                    .object
                    .group
                    .iter_mut()
                    .for_each(|id| *id = remap(*id));
                for id in initial.object.attributes.values_mut().flatten() {
                    *id = remap(*id);
                }
                for value in initial.object.properties.values_mut() {
                    remap_value(value);
                }
                if let Some(table) = &mut initial.table {
                    for cell in table.rows.iter_mut().flatten() {
                        if let Cell::Object(Some(id)) | Cell::Parameter(Some(id)) = cell {
                            *id = remap(*id);
                        }
                    }
                }
                if let Some(entity) = &mut initial.entity_2d {
                    entity.parent = entity.parent.map(remap);
                    entity.material = entity.material.map(remap);
                }
                Arc::make_mut(&mut self.live_initial).insert(new, initial);
            }
            if let Some(sound) = self.sounds.get(&old).cloned() {
                self.sounds.insert(new, sound);
            }
            if let Some(timeline) = self.wave_timelines.get(&old).copied() {
                self.wave_timelines.insert(new, timeline);
            }
            if let Some(mut entity) = self.entities_2d.get(&old).cloned() {
                entity.parent = entity.parent.map(remap);
                entity.material = entity.material.map(remap);
                self.entities_2d.insert(new, entity);
            }
            if let Some(local) = self.local_matrices.get(&old).copied() {
                self.local_matrices.insert(new, local);
            }
            let lookup = self.object_lookup.get_mut();
            if lookup.revision == Some(prev_lookup_rev) {
                lookup.insert_object(new, object.class, &object.name, &object.scripts);
            }
            self.objects.insert(new, Arc::new(object));
        }
        self.note_visual_full_dirty();
        {
            let lookup = self.object_lookup.get_mut();
            if lookup.revision == Some(prev_lookup_rev) {
                lookup.revision = Some(self.object_lookup_revision);
            }
        }
        if policy.mask(19) & 4 != 0 {
            self.objects.mutate_matching(
                |_, o| o.class == 23 && o.group.iter().any(|id| mapping.contains_key(id)),
                |_, slot| {
                    let object = Arc::make_mut(slot);
                    let additions = object
                        .group
                        .iter()
                        .filter_map(|id| mapping.get(id))
                        .copied()
                        .collect::<Vec<_>>();
                    for id in additions {
                        if !object.group.contains(&id) {
                            object.group.push(id)
                        }
                    }
                },
            );
        }
        Ok(CopyResult { mapping, resources })
    }
}

#[cfg(test)]
#[test]
fn headless_sprite_copies_preserve_material_and_child_ids() {
    use crate::assets::{entity2d::Entity2d, scene::ObjectSlot};

    let mut source = SceneResource::default();
    source.objects = [27, 29, 30]
        .map(|class| ObjectSlot {
            class,
            name: vec![],
        })
        .into();
    Arc::get_mut(&mut source.bindings)
        .unwrap()
        .reserved
        .extend(0..3);
    for (local, parent) in [(0, None), (1, Some(0))] {
        source.presentation.overlays.insert(
            local,
            Entity2d {
                flags: 0,
                rect: [0.; 4],
                source: [0.; 4],
                z_order: 0,
                parent,
                material: Some(2),
            },
        );
    }
    let source = Arc::new(source);
    let run = |headless| {
        let mut scene = SceneContext::default();
        scene.set_headless_presentation(headless).unwrap();
        scene.load("menu", source.clone(), None).unwrap();
        let root = scene.resolve("menu", 0).unwrap();
        let policy = Dependencies::Custom(BTreeMap::from([(27, 3)]));
        let copy = scene.copy_objects(&[root], &policy, false).unwrap();
        assert_eq!(copy.mapping.len(), 3);
        let button = copy.mapping[&root];
        let material = copy.mapping[&scene.resolve("menu", 2).unwrap()];
        let copied = scene.select_copy(&[button], &policy).unwrap();
        assert_eq!(copied.selected, copy.mapping.values().copied().collect());
        let material_only = Dependencies::Custom(BTreeMap::from([(27, 1)]));
        assert_eq!(
            scene
                .select_copy(&[button], &material_only)
                .unwrap()
                .selected,
            BTreeSet::from([button, material])
        );
        let reserved = scene.reserve_sprite_copy(button, &policy).unwrap();
        let child = scene.resolve("menu", 1).unwrap();
        let extra = scene
            .copy_objects(&[child], &Dependencies::None, false)
            .unwrap();
        let children_only = Dependencies::Custom(BTreeMap::from([(27, 2)]));
        assert_eq!(
            scene.select_copy(&[root], &children_only).unwrap().selected,
            BTreeSet::from([root, child, extra.mapping[&child]])
        );
        scene.delete(&BTreeSet::from([material]));
        let remaining = scene.select_copy(&[button], &policy).unwrap();
        assert_eq!(remaining.selected.len(), 2);
        assert_eq!(scene.entities_2d.is_empty(), headless);
        (
            copied.insertion_order,
            reserved,
            scene.reserve_identity().unwrap(),
        )
    };
    assert_eq!(run(true), run(false));
}
