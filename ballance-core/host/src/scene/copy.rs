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
impl SceneContext {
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
        let mut ck_ids = BTreeMap::new();
        let mut handles = Vec::with_capacity(selected.len());
        // CKContext::CopyObjects constructs a fresh dependency context at
        // 0x24034dd7. Copy creates objects in its bucket order (0x2401ce56).
        let mut bucket_count = object_ids::INITIAL_DEPENDENCY_BUCKETS;
        for (_, original) in object_ids::dependency_order(insertion_order, &mut bucket_count) {
            let (new, ck_id) = self.object_ids.register()?;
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
                            let digits_len = suffix
                                .iter()
                                .take_while(|b| b.is_ascii_digit())
                                .count();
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
