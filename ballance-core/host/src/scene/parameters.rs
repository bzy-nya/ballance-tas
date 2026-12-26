//! Context-wide parameter identity, lazy operations and output propagation.
use super::cow::CowMap;
use super::progress::{LevelField, LevelProgress, ProgressStore};
use crate::assets::parameter::{Guid, Parameter, Parameters, StoredValue, Value};
use crate::{Error, Result, scene::slots::Slots};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    ops::Deref,
    rc::Rc,
    sync::Arc,
};

// The engine uses a separate data GUID from the message manager's GUID.
const MESSAGE_PARAMETER: Guid = [0x03881e12, 0x5ba34e2b];
const KEY_PARAMETER: Guid = [0xfa6e1bdd, 0x62d2abd7];

/// Only expose reads to frame consumers, even though the compatibility
/// graph also supports writes through shared references inside a tick.
pub trait ParameterReader {
    fn read(&self, id: u32) -> Result<Value>;
    fn level(&self) -> LevelProgress;
}
impl ParameterReader for ParameterGraph {
    fn read(&self, id: u32) -> Result<Value> {
        ParameterGraph::read(self, id)
    }
    fn level(&self) -> LevelProgress {
        ParameterGraph::level(self)
    }
}
impl ParameterReader for ParameterContext {
    fn read(&self, id: u32) -> Result<Value> {
        ParameterContext::read(self, id)
    }
    fn level(&self) -> LevelProgress {
        self.graph().level()
    }
}
impl<P: ParameterReader + ?Sized> ParameterReader for &P {
    fn read(&self, id: u32) -> Result<Value> {
        (**self).read(id)
    }
    fn level(&self) -> LevelProgress {
        (**self).level()
    }
}

/// Owned, `Send` parameter graph without `Rc` or scene environment handles.
#[derive(Debug, Clone, Default)]
pub struct ParameterGraph {
    definitions: RefCell<Slots<Parameter>>,
    values: RefCell<Slots<Value>>,
    operations: RefCell<Slots<crate::scene::operation::Expression>>,
    message_revision: Cell<u64>,
    key_revision: Cell<u64>,
    level: ProgressStore,
    // Parameter-valued table cells keep their public identity. Aliases and
    // table access both resolve to the field, with no second stored value.
    level_fields: RefCell<CowMap<u32, LevelField>>,
}

#[derive(Debug, Clone, Default)]
struct ParameterContextInner {
    graph: ParameterGraph,
    environment: RefCell<Option<Rc<dyn crate::scene::operation::Environment>>>,
}

/// Thread-safe, `RefCell`-free snapshot of a live parameter graph.
#[derive(Debug, Clone)]
pub struct ParameterGraphSnapshot {
    data: ParameterDataSnapshot,
    level: LevelProgress,
}

/// Graph data alone, for a native checkpoint whose game owns the progress.
#[derive(Debug, Clone)]
pub struct ParameterDataSnapshot {
    definitions: Slots<Parameter>,
    values: Slots<Value>,
    operations: Slots<crate::scene::operation::Expression>,
    message_revision: u64,
    key_revision: u64,
    level_fields: CowMap<u32, LevelField>,
}

/// Thread-safe snapshot of an executor's parameter store bound to a shared context.
#[derive(Debug, Clone)]
pub struct ParameterStoreSnapshot {
    definitions: Parameters,
    local_graph: ParameterGraphSnapshot,
    shared_mapping: Vec<u32>,
    message_bindings: BTreeMap<u32, (u64, Option<Vec<i32>>)>,
    key_bindings: Slots<(u64, Option<Box<[u8]>>)>,
}

/// Lightweight, `Send + Sync`, O(1)-cloneable parameter slot mapping for a native scene instance.
#[derive(Debug, Clone, Default)]
pub struct NativeParameters {
    mapping: Arc<[u32]>,
}

/// Zero-allocation borrowed view pairing a scene instance's local slot mapping with a live `ParameterGraph`.
#[derive(Clone, Copy)]
pub struct ParameterView<'a> {
    mapping: &'a [u32],
    graph: &'a ParameterGraph,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send::<ParameterGraph>();
    assert_send_sync::<ParameterGraphSnapshot>();
    assert_send_sync::<ParameterStoreSnapshot>();
    assert_send_sync::<NativeParameters>();
};

impl NativeParameters {
    pub fn from_mapping(definitions: &Parameters, mapping: Vec<u32>) -> Result<Self> {
        if definitions
            .entries
            .keys()
            .any(|&id| id as usize >= mapping.len())
        {
            return invalid("parameter mapping outside resource");
        }
        Ok(Self {
            mapping: mapping.into(),
        })
    }

    #[inline]
    pub fn restore_from(&mut self, src: &Self) {
        if !Arc::ptr_eq(&self.mapping, &src.mapping) {
            self.mapping = Arc::clone(&src.mapping);
        }
    }

    pub fn view<'a>(&'a self, graph: &'a ParameterGraph) -> ParameterView<'a> {
        ParameterView {
            mapping: &self.mapping,
            graph,
        }
    }
}

impl<'a> ParameterView<'a> {
    fn mapped(&self, id: u32) -> Result<u32> {
        self.mapping
            .get(id as usize)
            .copied()
            .ok_or_else(|| Error("parameter mapping outside resource".into()))
    }

    pub fn read(&self, id: u32) -> Result<Value> {
        self.graph.read(self.mapped(id)?)
    }

    pub fn read_with<T>(&self, id: u32, convert: impl FnOnce(&Value) -> Result<T>) -> Result<T> {
        self.graph
            .read_with_env(self.mapped(id)?, None, None, |value| convert(&value))
    }

    pub fn write(&mut self, id: u32, value: Value) -> Result<()> {
        self.graph.write(self.mapped(id)?, value)
    }

    pub fn write_word(&mut self, local: u32, kind: Guid, word: u32) -> Result<()> {
        self.graph.write_word(self.mapped(local)?, kind, word)
    }

    /// Follow `Parameter::Input` links from `local` to the backing `Parameter::Data`
    /// context ID, if any.
    pub fn resolve_data_target(&self, local: u32) -> Result<Option<u32>> {
        self.graph.resolve_data_target(self.mapped(local)?)
    }

    /// Write directly to a resolved context parameter ID.
    pub fn write_context(&mut self, id: u32, value: Value) -> Result<()> {
        self.graph.write(id, value)
    }

    pub fn key_revision(&self) -> u64 {
        self.graph.key_revision()
    }

    pub fn stored_key_codes<const N: usize>(&self, inputs: &[u32; N]) -> Option<[u8; N]> {
        let mut keys = [0; N];
        for (key, &input) in keys.iter_mut().zip(inputs) {
            *key = self.graph.stored_key(self.mapped(input).ok()?)?;
        }
        Some(keys)
    }
}

impl ParameterGraph {
    pub fn indexed() -> Self {
        Self::projecting(&ProgressStore::default())
    }

    pub fn projecting(progress: &ProgressStore) -> Self {
        Self {
            definitions: RefCell::new(Slots::indexed()),
            values: RefCell::new(Slots::indexed()),
            operations: RefCell::new(Slots::indexed()),
            message_revision: Cell::default(),
            key_revision: Cell::default(),
            level: progress.project(),
            level_fields: RefCell::default(),
        }
    }

    /// Stream-bind a loaded resource's parameters directly into this graph without
    /// constructing an intermediate `ParameterStore` or cloning values twice.
    pub fn bind_native_resource(
        &self,
        definitions: &Parameters,
        mapping: Vec<u32>,
        message_mapping: &[i32],
        owners: impl Iterator<Item = (u32, Value)>,
    ) -> Result<NativeParameters> {
        let map = |id: u32| {
            mapping
                .get(id as usize)
                .copied()
                .ok_or_else(|| Error("parameter mapping outside resource".into()))
        };
        let mut target_defs = self.definitions.borrow_mut();
        let mut target_vals = self.values.borrow_mut();
        for (&id, definition) in &definitions.entries {
            let live_id = map(id)?;
            let mapped_def = match definition {
                Parameter::Input {
                    guid,
                    shared,
                    disabled,
                    source,
                } => Parameter::Input {
                    guid: *guid,
                    shared: *shared,
                    disabled: *disabled,
                    source: source.map(map).transpose()?,
                },
                Parameter::Data {
                    value,
                    destinations,
                } => {
                    let mut live_val = value.clone();
                    match &mut live_val.stored {
                        StoredValue::Object(Some(obj)) => {
                            *obj = *mapping
                                .get(*obj as usize)
                                .ok_or_else(|| Error("object remap outside resource".into()))?;
                        }
                        StoredValue::Objects(ids) => {
                            for obj in ids.iter_mut().flatten() {
                                *obj = *mapping.get(*obj as usize).ok_or_else(|| {
                                    Error("object array remap outside resource".into())
                                })?;
                            }
                        }
                        StoredValue::Manager { guid, index }
                            if *guid == crate::assets::scene::MESSAGE_MANAGER && *index >= 0 =>
                        {
                            *index = *message_mapping.get(*index as usize).ok_or_else(|| {
                                Error("manager slot outside resource registry".into())
                            })?;
                        }
                        _ => {}
                    }
                    target_vals.insert(live_id, live_val);
                    Parameter::Data {
                        value: value.clone(),
                        destinations: destinations
                            .iter()
                            .map(|&dest| map(dest))
                            .collect::<Result<Vec<_>>>()?,
                    }
                }
                Parameter::Owner => Parameter::Owner,
            };
            if target_defs.insert(live_id, mapped_def).is_some() {
                return invalid("parameter identity already registered");
            }
        }
        for (local, value) in owners {
            if !matches!(definitions.entries.get(&local), Some(Parameter::Owner))
                || !matches!(value.stored, StoredValue::Object(_))
            {
                return invalid("expected an owner parameter and object value");
            }
            target_vals.insert(map(local)?, value);
        }
        Ok(NativeParameters {
            mapping: mapping.into(),
        })
    }

    pub fn level(&self) -> LevelProgress {
        self.level.get()
    }

    pub fn update_level<T>(&self, edit: impl FnOnce(&mut LevelProgress) -> T) -> T {
        self.level.update(edit)
    }

    /// Project a stored native cell without breaking an external parameter reference.
    pub fn bind_level_parameter(
        &self,
        id: u32,
        field: LevelField,
        state: &mut LevelProgress,
    ) -> bool {
        if let Some(bound) = self.level_fields.borrow().get(&id) {
            return *bound == field;
        }
        let mut values = self.values.borrow_mut();
        let Some(value) = values.get(&id) else {
            return false;
        };
        if value.guid != field.read(*state).guid
            || !matches!(self.definitions.borrow().get(&id), Some(Parameter::Data { destinations, .. }) if destinations.is_empty())
            || self.operations.borrow().contains_key(&id)
            || field.write(state, value).is_err()
        {
            return false;
        }
        values.remove(&id);
        self.level_fields.borrow_mut().insert(id, field);
        true
    }

    pub fn snapshot(&self) -> ParameterGraphSnapshot {
        ParameterGraphSnapshot {
            data: self.snapshot_data(),
            level: self.level(),
        }
    }

    pub fn snapshot_data(&self) -> ParameterDataSnapshot {
        ParameterDataSnapshot {
            definitions: self.definitions.borrow().clone(),
            values: self.values.borrow().clone(),
            operations: self.operations.borrow().clone(),
            message_revision: self.message_revision.get(),
            key_revision: self.key_revision.get(),
            level_fields: self.level_fields.borrow().clone(),
        }
    }

    pub fn from_snapshot(snapshot: ParameterGraphSnapshot) -> Self {
        Self::from_data(snapshot.data, &ProgressStore::new(snapshot.level))
    }

    pub fn from_data(snapshot: ParameterDataSnapshot, progress: &ProgressStore) -> Self {
        Self {
            definitions: RefCell::new(snapshot.definitions),
            values: RefCell::new(snapshot.values),
            operations: RefCell::new(snapshot.operations),
            message_revision: Cell::new(snapshot.message_revision),
            key_revision: Cell::new(snapshot.key_revision),
            level: progress.project(),
            level_fields: RefCell::new(snapshot.level_fields),
        }
    }

    pub fn restore_snapshot(&self, snapshot: &ParameterGraphSnapshot) {
        self.level.set(snapshot.level);
        self.restore_data(&snapshot.data);
    }

    pub fn restore_data(&self, snapshot: &ParameterDataSnapshot) {
        self.definitions
            .borrow_mut()
            .restore_from(&snapshot.definitions);
        self.values.borrow_mut().restore_from(&snapshot.values);
        self.operations
            .borrow_mut()
            .restore_from(&snapshot.operations);
        self.message_revision.set(snapshot.message_revision);
        self.key_revision.set(snapshot.key_revision);
        self.level_fields
            .borrow_mut()
            .restore_from(&snapshot.level_fields);
    }

    pub fn key_revision(&self) -> u64 {
        self.key_revision.get()
    }
}
// Most accesses visit one data slot through one input slot. A borrowed stack
// detects cycles with no allocation and still bounds deep authored graphs.
struct ParameterPath<'a> {
    id: u32,
    depth: u16,
    parent: Option<&'a ParameterPath<'a>>,
}
impl<'a> ParameterPath<'a> {
    fn enter(id: u32, parent: Option<&'a Self>, error: &str) -> Result<Self> {
        let depth = parent.map_or(1, |p| p.depth + 1);
        if depth > 1024 {
            return invalid(error);
        }
        let mut cursor = parent;
        while let Some(entry) = cursor {
            if entry.id == id {
                return invalid(error);
            }
            cursor = entry.parent;
        }
        Ok(Self { id, depth, parent })
    }
}

impl ParameterGraph {
    /// Follow `Parameter::Input` links from a context parameter ID to its
    /// backing `Parameter::Data` context ID, if any.
    pub fn resolve_data_target(&self, mut id: u32) -> Result<Option<u32>> {
        let definitions = self.definitions.borrow();
        for _ in 0..64 {
            match definitions.get(&id) {
                Some(Parameter::Input {
                    source: Some(source),
                    ..
                }) => id = *source,
                Some(Parameter::Data { .. }) => return Ok(Some(id)),
                Some(Parameter::Input { source: None, .. } | Parameter::Owner) => return Ok(None),
                None => return invalid(&format!("unknown parameter {id}")),
            }
        }
        invalid("cyclic/too deep parameter sources")
    }

    pub fn read(&self, index: u32) -> Result<Value> {
        self.read_with_env(index, None, None, |value| Ok(value.into_owned()))
    }

    pub fn read_with<T>(&self, index: u32, convert: impl FnOnce(&Value) -> Result<T>) -> Result<T> {
        self.read_with_env(index, None, None, |value| convert(&value))
    }

    fn read_env(
        &self,
        index: u32,
        parent: Option<&ParameterPath<'_>>,
        env: Option<&dyn crate::scene::operation::Environment>,
    ) -> Result<Value> {
        self.read_with_env(index, parent, env, |value| Ok(value.into_owned()))
    }

    fn read_with_env<T>(
        &self,
        index: u32,
        parent: Option<&ParameterPath<'_>>,
        env: Option<&dyn crate::scene::operation::Environment>,
        convert: impl FnOnce(Cow<'_, Value>) -> Result<T>,
    ) -> Result<T> {
        let path = ParameterPath::enter(
            index,
            parent,
            "cyclic/too deep parameter sources or operations",
        )?;
        // The definition contains variable-sized saved data and output lists.
        // Only the source and type are needed for an input-channel read.
        let input = match self.definitions.borrow().get(&index) {
            Some(Parameter::Input { source, guid, .. }) => Some((*source, *guid)),
            Some(Parameter::Owner | Parameter::Data { .. }) => None,
            None => return invalid(&format!("unknown parameter {index}")),
        };
        match input {
            Some((Some(source), _))
                if parent.is_none() && !self.operations.borrow().contains_key(&source) =>
            {
                // A direct alias to a stored value needs no recursive path
                // bookkeeping. Nested aliases and lazy producers keep it.
                if matches!(
                    self.definitions.borrow().get(&source),
                    Some(Parameter::Data { .. } | Parameter::Owner)
                ) && let Some(value) = self.values.borrow().get(&source)
                    && value.stored != StoredValue::Deferred
                {
                    return convert(Cow::Borrowed(value));
                }
                return self.read_with_env(source, Some(&path), env, convert);
            }
            Some((Some(source), _)) => {
                return self.read_with_env(source, Some(&path), env, convert);
            }
            Some((None, guid)) => return convert(Cow::Owned(Value::zero(guid)?)),
            None => (),
        }
        let values = self.values.borrow();
        let Some(old) = values.get(&index) else {
            if let Some(field) = self.level_fields.borrow().get(&index) {
                return convert(Cow::Owned(field.read(self.level())));
            }
            return invalid(&format!("parameter {index} requires owner binding"));
        };
        let operation = self.operations.borrow().get(&index).cloned();
        if let Some(op) = operation {
            let old = old.clone();
            drop(values);
            let a = self.operation_argument(op.inputs[0], &path, env)?;
            let b = self.operation_argument(op.inputs[1], &path, env)?;
            let result =
                crate::scene::operation::evaluate_operator(op.operator, &a, &b, old.guid, env)?;
            if let Some(value) = result {
                self.write(index, value.clone())?;
                convert(Cow::Owned(value))
            } else if old.stored == StoredValue::Deferred {
                convert(Cow::Owned(Value::zero(old.guid)?))
            } else {
                convert(Cow::Owned(old))
            }
        } else if old.stored == StoredValue::Deferred {
            invalid(&format!("parameter {index} requires operation evaluation"))
        } else {
            convert(Cow::Borrowed(old))
        }
    }

    fn operation_argument(
        &self,
        input: Option<u32>,
        path: &ParameterPath<'_>,
        env: Option<&dyn crate::scene::operation::Environment>,
    ) -> Result<Value> {
        let Some(input) = input else {
            return Ok(Value::integer(0));
        };
        if matches!(
            self.definitions.borrow().get(&input),
            Some(Parameter::Input { source: None, .. })
        ) {
            Ok(Value::integer(0))
        } else {
            self.read_env(input, Some(path), env)
        }
    }

    pub fn write(&self, index: u32, value: Value) -> Result<()> {
        let definitions = self.definitions.borrow();
        let (value, destinations) = writable(&definitions, index, value)?;
        if destinations.is_empty() {
            if let Some(field) = self.level_fields.borrow().get(&index) {
                return self.update_level(|state| field.write(state, &value));
            }
            self.invalidate_binding(value.guid);
            self.values.borrow_mut().insert(index, value);
            return Ok(());
        }

        // Conversion can fail anywhere along the propagation. Collect first
        // and commit together, preserving traversal order at shared leaves.
        let path = ParameterPath {
            id: index,
            depth: 1,
            parent: None,
        };
        let mut changes = vec![(index, value.clone())];
        for &destination in destinations {
            collect(
                &definitions,
                destination,
                value.clone(),
                &path,
                &mut changes,
            )?;
        }
        if changes
            .iter()
            .any(|(_, value)| value.guid == MESSAGE_PARAMETER)
        {
            self.invalidate_messages();
        }
        if changes.iter().any(|(_, value)| value.guid == KEY_PARAMETER) {
            self.invalidate_keys();
        }
        // Preserve the graph's atomic write contract for projected destinations.
        let fields = self.level_fields.borrow();
        if !fields.is_empty() {
            let mut state = self.level();
            for (id, value) in &changes {
                if let Some(field) = fields.get(id) {
                    field.write(&mut state, value)?;
                }
            }
            self.level.set(state);
            changes.retain(|(id, _)| !fields.contains_key(id));
        }
        self.values.borrow_mut().extend(changes);
        Ok(())
    }

    fn invalidate_messages(&self) {
        self.message_revision
            .set(self.message_revision.get().wrapping_add(1));
    }

    fn invalidate_keys(&self) {
        self.key_revision
            .set(self.key_revision.get().wrapping_add(1));
    }

    fn invalidate_binding(&self, guid: Guid) {
        match guid {
            MESSAGE_PARAMETER => self.invalidate_messages(),
            KEY_PARAMETER => self.invalidate_keys(),
            _ => {}
        }
    }

    fn stored_key(&self, mut id: u32) -> Option<u8> {
        let definitions = self.definitions.borrow();
        for _ in 0..1024 {
            match definitions.get(&id)? {
                Parameter::Input {
                    source: Some(source),
                    ..
                } => id = *source,
                Parameter::Data { value, .. } if value.guid == KEY_PARAMETER => {
                    if self.operations.borrow().contains_key(&id) {
                        return None;
                    }
                    return u8::try_from(self.values.borrow().get(&id)?.as_word().ok()?).ok();
                }
                _ => return None,
            }
        }
        None
    }

    fn stored_message(&self, mut id: u32) -> Option<i32> {
        let definitions = self.definitions.borrow();
        for _ in 0..1024 {
            match definitions.get(&id)? {
                Parameter::Input {
                    source: Some(source),
                    ..
                } => id = *source,
                Parameter::Data { value, .. } if value.guid == MESSAGE_PARAMETER => {
                    if self.operations.borrow().contains_key(&id) {
                        return None;
                    }
                    return match self.values.borrow().get(&id)?.stored {
                        StoredValue::Manager { guid, index }
                            if guid == crate::assets::scene::MESSAGE_MANAGER =>
                        {
                            Some(index)
                        }
                        _ => None,
                    };
                }
                _ => return None,
            }
        }
        None
    }
}

fn writable(definitions: &Slots<Parameter>, index: u32, value: Value) -> Result<(Value, &[u32])> {
    let Some(Parameter::Data {
        value: saved,
        destinations,
    }) = definitions.get(&index)
    else {
        return invalid("parameter is not writable");
    };
    let value = if value.guid == saved.guid {
        value
    } else {
        crate::scene::value::convert(&value, saved.guid)?
    };
    if !value.copyable()? {
        return invalid("cannot copy an unevaluated parameter or custom references");
    }
    Ok((value, destinations))
}

fn collect(
    definitions: &Slots<Parameter>,
    index: u32,
    value: Value,
    parent: &ParameterPath<'_>,
    changes: &mut Vec<(u32, Value)>,
) -> Result<()> {
    let path = ParameterPath::enter(index, Some(parent), "cyclic/too deep output propagation")?;
    let (value, destinations) = writable(definitions, index, value)?;
    if destinations.is_empty() {
        changes.push((index, value));
    } else {
        changes.push((index, value.clone()));
        for &destination in destinations {
            collect(definitions, destination, value.clone(), &path, changes)?;
        }
    }
    Ok(())
}
/// Stable context IDs let tables, messages and copied graphs keep live links
/// across resources without borrowing an executor during its own execution.
#[derive(Debug, Clone, Default)]
pub struct ParameterContext(Rc<ParameterContextInner>);

impl Deref for ParameterContext {
    type Target = ParameterGraph;
    fn deref(&self) -> &Self::Target {
        &self.0.graph
    }
}

impl ParameterGraph {
    pub fn write_word(&self, id: u32, kind: Guid, word: u32) -> Result<()> {
        if matches!(
            self.definitions.borrow().get(&id),
            Some(Parameter::Data {
                value,
                destinations
            }) if value.guid == kind && destinations.is_empty()
        ) && let Some(value) = self.values.borrow_mut().get_mut(&id)
            && let StoredValue::Bytes(bytes) = &mut value.stored
            && bytes.len() == 4
        {
            bytes.copy_from_slice(&word.to_le_bytes());
            self.invalidate_binding(kind);
            return Ok(());
        }
        self.write(id, Value::word(kind, word))
    }

    /// Copy live channels, retaining external links and remapping internal ones.
    pub fn copy_channels(&self, mapping: &BTreeMap<u32, u32>) -> Result<()> {
        let map = |id: u32| mapping.get(&id).copied().unwrap_or(id);
        let remap_value = |value: &mut Value| match &mut value.stored {
            StoredValue::Object(Some(id)) => *id = map(*id),
            StoredValue::Objects(ids) => {
                for id in ids.iter_mut().flatten() {
                    *id = map(*id)
                }
            }
            _ => {}
        };
        let mut definitions = Vec::new();
        let mut values = Vec::new();
        let mut operations = Vec::new();
        for (&old, &new) in mapping {
            if self.contains(new) {
                return invalid("copied parameter identity is already registered");
            }
            if let Some(mut definition) = self.definitions.borrow().get(&old).cloned() {
                match &mut definition {
                    Parameter::Input { source, .. } => *source = source.map(map),
                    Parameter::Data {
                        value,
                        destinations,
                    } => {
                        remap_value(value);
                        for id in destinations {
                            *id = map(*id)
                        }
                    }
                    _ => {}
                }
                definitions.push((new, definition));
            }
            if let Some(mut value) = self.values.borrow().get(&old).cloned().or_else(|| {
                self.level_fields
                    .borrow()
                    .get(&old)
                    .map(|field| field.read(self.level()))
            }) {
                remap_value(&mut value);
                values.push((new, value));
            }
            if let Some(mut op) = self.operations.borrow().get(&old).cloned() {
                op.output = map(op.output);
                op.inputs = op.inputs.map(|id| id.map(map));
                operations.push((new, op));
            }
        }
        self.definitions.borrow_mut().extend(definitions);
        self.values.borrow_mut().extend(values);
        self.operations.borrow_mut().extend(operations);
        Ok(())
    }

    pub fn definition(&self, id: u32) -> Result<Parameter> {
        self.definitions
            .borrow()
            .get(&id)
            .cloned()
            .ok_or_else(|| Error(format!("unknown parameter {id}")))
    }

    pub fn insert(&self, id: u32, value: Value) -> Result<()> {
        if self.definitions.borrow().contains_key(&id) {
            return invalid("duplicate parameter identity");
        }
        self.definitions.borrow_mut().insert(
            id,
            Parameter::Data {
                value: value.clone(),
                destinations: Vec::new(),
            },
        );
        self.values.borrow_mut().insert(id, value);
        Ok(())
    }

    pub(crate) fn insert_direct_input(&self, id: u32, source: u32, guid: Guid) -> Result<()> {
        let mut definitions = self.definitions.borrow_mut();
        if definitions.contains_key(&id) || !definitions.contains_key(&source) {
            return invalid("invalid input or source identity");
        }
        definitions.insert(
            id,
            Parameter::Input {
                guid,
                source: Some(source),
                shared: false,
                disabled: false,
            },
        );
        Ok(())
    }

    pub fn contains(&self, id: u32) -> bool {
        self.definitions.borrow().contains_key(&id)
    }

    pub fn remove(&self, ids: &BTreeSet<u32>) {
        self.invalidate_messages();
        self.invalidate_keys();
        let mut values = self.values.borrow_mut();
        let mut operations = self.operations.borrow_mut();
        let mut definitions = self.definitions.borrow_mut();
        if self.level_fields.borrow().keys().any(|id| ids.contains(id)) {
            self.level_fields
                .borrow_mut()
                .retain(|id, _| !ids.contains(id));
        }
        self.update_level(|state| {
            for id in [
                &mut state.active_ball,
                &mut state.ball_frame,
                &mut state.transform_pad,
            ] {
                if id.is_some_and(|id| ids.contains(&id)) {
                    *id = None;
                }
            }
        });
        for id in ids {
            values.remove(id);
            operations.remove(id);
            definitions.remove(id);
        }
        values.mutate_matching(
            |_, value| match &value.stored {
                StoredValue::Object(Some(id)) => ids.contains(id),
                StoredValue::Objects(list) => list
                    .iter()
                    .any(|slot| slot.is_some_and(|id| ids.contains(&id))),
                _ => false,
            },
            |_, value| value.clear_deleted_objects(ids),
        );
        definitions.mutate_matching(
            |_, definition| match definition {
                Parameter::Input { source, .. } => source.is_some_and(|id| ids.contains(&id)),
                Parameter::Data { destinations, .. } => {
                    destinations.iter().any(|id| ids.contains(id))
                }
                _ => false,
            },
            |_, definition| match definition {
                Parameter::Input { source, .. } => {
                    if source.is_some_and(|id| ids.contains(&id)) {
                        *source = None;
                    }
                }
                Parameter::Data { destinations, .. } => destinations.retain(|id| !ids.contains(id)),
                _ => (),
            },
        );
    }
}

impl ParameterContext {
    pub fn indexed() -> Self {
        Self(Rc::new(ParameterContextInner {
            graph: ParameterGraph::indexed(),
            environment: RefCell::default(),
        }))
    }

    pub fn graph(&self) -> &ParameterGraph {
        &self.0.graph
    }

    pub fn checkpoint_copy(&self) -> Self {
        Self(Rc::new(ParameterContextInner {
            graph: self.0.graph.clone(),
            environment: RefCell::default(),
        }))
    }

    /// Capture a thread-safe snapshot of the parameter graph without its scene environment.
    pub fn snapshot(&self) -> ParameterGraphSnapshot {
        self.0.graph.snapshot()
    }

    /// Reconstruct a live parameter context from an owned snapshot.
    pub fn from_snapshot(snapshot: ParameterGraphSnapshot) -> Self {
        Self(Rc::new(ParameterContextInner {
            graph: ParameterGraph::from_snapshot(snapshot),
            environment: RefCell::default(),
        }))
    }

    /// Reconstruct a live parameter context from a reusable snapshot.
    pub fn from_snapshot_ref(snapshot: &ParameterGraphSnapshot) -> Self {
        Self::from_snapshot(snapshot.clone())
    }

    /// Replace live parameter state in place from a snapshot, preserving any bound environment.
    pub fn restore_snapshot(&self, snapshot: &ParameterGraphSnapshot) {
        self.0.graph.restore_snapshot(snapshot);
    }

    pub fn read(&self, id: u32) -> Result<Value> {
        self.0
            .graph
            .read_env(id, None, self.0.environment.borrow().as_deref())
    }

    pub fn bind_environment(&self, environment: Rc<dyn crate::scene::operation::Environment>) {
        *self.0.environment.borrow_mut() = Some(environment);
    }
}

#[derive(Debug, Clone)]
pub struct ParameterStore {
    pub(crate) definitions: Parameters,
    graph: ParameterGraph,
    local_environment: RefCell<Option<Rc<dyn crate::scene::operation::Environment>>>,
    shared: Option<(ParameterContext, Vec<u32>)>,
    message_bindings: BTreeMap<u32, (u64, Option<Vec<i32>>)>,
    key_bindings: Slots<(u64, Option<Box<[u8]>>)>,
}
impl ParameterStore {
    pub fn rebind_checkpoint_context(&mut self, context: &ParameterContext) -> Result<()> {
        let Some((shared, _)) = &mut self.shared else {
            return invalid("native executor lacks live parameter bindings");
        };
        *shared = context.clone();
        Ok(())
    }

    /// Capture a thread-safe snapshot of this bound parameter store.
    pub fn snapshot(&self) -> Result<ParameterStoreSnapshot> {
        let Some((_, mapping)) = &self.shared else {
            return invalid("native executor lacks live parameter bindings");
        };
        Ok(ParameterStoreSnapshot {
            definitions: self.definitions.clone(),
            local_graph: self.graph.snapshot(),
            shared_mapping: mapping.clone(),
            message_bindings: self.message_bindings.clone(),
            key_bindings: self.key_bindings.clone(),
        })
    }

    /// Reconstruct a live parameter store bound to `shared` from an owned snapshot.
    pub fn from_snapshot(snapshot: ParameterStoreSnapshot, shared: ParameterContext) -> Self {
        Self {
            definitions: snapshot.definitions,
            graph: ParameterGraph::from_snapshot(snapshot.local_graph),
            local_environment: RefCell::default(),
            shared: Some((shared, snapshot.shared_mapping)),
            message_bindings: snapshot.message_bindings,
            key_bindings: snapshot.key_bindings,
        }
    }

    /// Reconstruct a live parameter store bound to `shared` from a reusable snapshot.
    pub fn from_snapshot_ref(snapshot: &ParameterStoreSnapshot, shared: ParameterContext) -> Self {
        Self::from_snapshot(snapshot.clone(), shared)
    }

    pub fn for_copied_channels(
        definitions: &Parameters,
        shared: ParameterContext,
        mapping: Vec<u32>,
    ) -> Result<Self> {
        if definitions
            .entries
            .keys()
            .any(|&id| id as usize >= mapping.len())
        {
            return invalid("parameter mapping outside resource");
        }
        Ok(Self {
            definitions: definitions.clone(),
            graph: ParameterGraph::default(),
            local_environment: RefCell::default(),
            shared: Some((shared, mapping)),
            message_bindings: BTreeMap::new(),
            key_bindings: Slots::indexed(),
        })
    }

    pub fn new(definitions: &Parameters) -> Self {
        let graph = ParameterGraph::default();
        graph
            .definitions
            .borrow_mut()
            .extend(definitions.entries.clone());
        *graph.values.borrow_mut() = definitions
            .entries
            .iter()
            .filter_map(|(&id, p)| match p {
                Parameter::Data { value, .. } => Some((id, value.clone())),
                _ => None,
            })
            .collect();
        Self {
            definitions: definitions.clone(),
            graph,
            local_environment: RefCell::default(),
            shared: None,
            message_bindings: BTreeMap::new(),
            key_bindings: Slots::indexed(),
        }
    }
    fn mapped(&self, id: u32) -> Result<u32> {
        if let Some((_, map)) = &self.shared {
            map.get(id as usize)
                .copied()
                .ok_or_else(|| Error("parameter mapping outside resource".into()))
        } else {
            Ok(id)
        }
    }
    fn graph(&self) -> &ParameterGraph {
        self.shared
            .as_ref()
            .map_or(&self.graph, |(shared, _)| &shared.0.graph)
    }
    fn environment(&self) -> &RefCell<Option<Rc<dyn crate::scene::operation::Environment>>> {
        self.shared
            .as_ref()
            .map_or(&self.local_environment, |(shared, _)| &shared.0.environment)
    }
    pub fn remap_objects(&mut self, mapping: &[u32]) -> Result<()> {
        for value in self.graph.values.get_mut().values_mut() {
            if let StoredValue::Object(Some(id)) = &mut value.stored {
                *id = *mapping
                    .get(*id as usize)
                    .ok_or_else(|| Error("object remap outside resource".into()))?;
            }
            if let StoredValue::Objects(ids) = &mut value.stored {
                for id in ids.iter_mut().flatten() {
                    *id = *mapping
                        .get(*id as usize)
                        .ok_or_else(|| Error("object array remap outside resource".into()))?;
                }
            }
        }
        Ok(())
    }
    pub fn remap_manager(&mut self, guid: Guid, mapping: &[i32]) -> Result<()> {
        self.message_bindings.clear();
        for value in self.graph.values.get_mut().values_mut() {
            if let StoredValue::Manager {
                guid: manager,
                index,
            } = &mut value.stored
                && *manager == guid
                && *index >= 0
            {
                *index = *mapping
                    .get(*index as usize)
                    .ok_or_else(|| Error("manager slot outside resource registry".into()))?;
            }
        }
        Ok(())
    }
    pub fn set_expressions(
        &mut self,
        operations: impl Iterator<Item = crate::scene::operation::Expression>,
    ) -> Result<()> {
        self.message_bindings.clear();
        self.key_bindings = Slots::indexed();
        for operation in operations {
            if self
                .graph
                .operations
                .get_mut()
                .insert(operation.output, operation)
                .is_some()
            {
                return invalid("parameter has multiple operation producers");
            }
        }
        Ok(())
    }
    pub fn bind_environment(&mut self, environment: Rc<dyn crate::scene::operation::Environment>) {
        *self.environment().borrow_mut() = Some(environment);
    }

    /// Bind this temporary local parameter store into a `Send` `ParameterGraph`,
    /// returning a lightweight `Send + Sync` `NativeParameters` mapping.
    pub fn into_native_bound(
        mut self,
        target: &ParameterGraph,
        mapping: Vec<u32>,
    ) -> Result<NativeParameters> {
        self.bind_into_graph(target, &mapping)?;
        Ok(NativeParameters {
            mapping: mapping.into(),
        })
    }

    fn bind_into_graph(&mut self, target: &ParameterGraph, mapping: &[u32]) -> Result<()> {
        let map = |id: u32| {
            mapping
                .get(id as usize)
                .copied()
                .ok_or_else(|| Error("parameter mapping outside resource".into()))
        };
        for (id, definition) in self.graph.definitions.get_mut().iter() {
            let mut definition = definition.clone();
            match &mut definition {
                Parameter::Input { source, .. } => *source = source.map(map).transpose()?,
                Parameter::Data { destinations, .. } => {
                    for id in destinations {
                        *id = map(*id)?;
                    }
                }
                _ => (),
            }
            if target
                .definitions
                .borrow_mut()
                .insert(map(id)?, definition)
                .is_some()
            {
                return invalid("parameter identity already registered");
            }
        }
        for (id, value) in self.graph.values.get_mut().iter() {
            target.values.borrow_mut().insert(map(id)?, value.clone());
        }
        for operation in self.graph.operations.get_mut().values_mut() {
            let mut operation = *operation;
            operation.output = map(operation.output)?;
            operation.inputs = operation
                .inputs
                .map(|id| id.map(map).transpose())
                .into_iter()
                .collect::<Result<Vec<_>>>()?
                .try_into()
                .unwrap();
            target
                .operations
                .borrow_mut()
                .insert(operation.output, operation);
        }
        Ok(())
    }

    pub fn bind_shared(&mut self, shared: ParameterContext, mapping: Vec<u32>) -> Result<()> {
        self.message_bindings.clear();
        self.key_bindings = Slots::indexed();
        self.bind_into_graph(&shared.0.graph, &mapping)?;
        self.shared = Some((shared, mapping));
        Ok(())
    }
    pub fn read(&self, id: u32) -> Result<Value> {
        self.graph().read_env(
            self.mapped(id)?,
            None,
            self.environment().borrow().as_deref(),
        )
    }

    pub fn read_with<T>(&self, id: u32, convert: impl FnOnce(&Value) -> Result<T>) -> Result<T> {
        self.graph().read_with_env(
            self.mapped(id)?,
            None,
            self.environment().borrow().as_deref(),
            |value| convert(&value),
        )
    }

    pub fn bound_messages(
        &mut self,
        node: u32,
        inputs: &[u32],
        names: &[Vec<u8>],
    ) -> Option<&[i32]> {
        let revision = self.graph().message_revision.get();
        if !self
            .message_bindings
            .get(&node)
            .is_some_and(|(r, _)| *r == revision)
        {
            let kinds = if inputs.len() > 64 {
                None
            } else {
                inputs
                    .iter()
                    .map(|&input| {
                        let index = self.graph().stored_message(self.mapped(input).ok()?)?;
                        names.get(index as usize).filter(|name| !name.is_empty())?;
                        Some(index)
                    })
                    .collect()
            };
            self.message_bindings.insert(node, (revision, kinds));
        }
        self.message_bindings[&node].1.as_deref()
    }

    pub fn key_revision(&self) -> u64 {
        self.graph().key_revision.get()
    }

    pub fn stored_key_codes<const N: usize>(&self, inputs: &[u32; N]) -> Option<[u8; N]> {
        let graph = self.graph();
        let mut keys = [0; N];
        for (key, &input) in keys.iter_mut().zip(inputs) {
            *key = graph.stored_key(self.mapped(input).ok()?)?;
        }
        Some(keys)
    }

    /// Cache real key parameters through live aliases. Key reassignment or
    /// removal invalidates the chord, and lazy producers keep ordinary reads.
    pub fn bound_keys(&mut self, node: u32, inputs: &[u32]) -> Option<&[u8]> {
        let revision = self.graph().key_revision.get();
        if !self
            .key_bindings
            .get(&node)
            .is_some_and(|(r, _)| *r == revision)
        {
            let graph = self.graph();
            let keys = inputs
                .iter()
                .map(|&input| graph.stored_key(self.mapped(input).ok()?))
                .collect();
            self.key_bindings.insert(node, (revision, keys));
        }
        self.key_bindings[&node].1.as_deref()
    }

    pub fn write_word(&mut self, local: u32, kind: Guid, word: u32) -> Result<()> {
        let id = self.mapped(local)?;
        let graph = self.graph();
        if matches!(graph.definitions.borrow().get(&id), Some(Parameter::Data { value, destinations }) if value.guid == kind && destinations.is_empty())
            && let Some(value) = graph.values.borrow_mut().get_mut(&id)
            && let StoredValue::Bytes(bytes) = &mut value.stored
            && bytes.len() == 4
        {
            bytes.copy_from_slice(&word.to_le_bytes());
            graph.invalidate_binding(kind);
            return Ok(());
        }
        graph.write(id, Value::word(kind, word))
    }

    pub fn unbound_input(&self, id: u32) -> Result<bool> {
        let id = self.mapped(id)?;
        let definitions = self.graph().definitions.borrow();
        let definition = definitions
            .get(&id)
            .ok_or_else(|| Error(format!("unknown parameter {id}")))?;
        Ok(matches!(definition, Parameter::Input { source: None, .. }))
    }

    /// Live definition, including source changes after deleting or copying
    /// objects. References use context IDs when bound to a session.
    pub fn definition(&self, id: u32) -> Result<Parameter> {
        self.graph()
            .definitions
            .borrow()
            .get(&self.mapped(id)?)
            .cloned()
            .ok_or_else(|| Error(format!("unknown parameter {id}")))
    }
    pub fn write(&mut self, id: u32, value: Value) -> Result<()> {
        self.graph().write(self.mapped(id)?, value)
    }
    pub fn bind_owner(&mut self, id: u32, value: Value) -> Result<()> {
        if !matches!(self.definitions.entries.get(&id), Some(Parameter::Owner))
            || !matches!(value.stored, StoredValue::Object(_))
        {
            return invalid("expected an owner parameter and object value");
        }
        self.graph()
            .values
            .borrow_mut()
            .insert(self.mapped(id)?, value);
        Ok(())
    }
    pub fn evaluate_operator(
        &self,
        operator: crate::scene::operation::Operator,
        a: &Value,
        b: &Value,
        target: Guid,
    ) -> Result<Option<Value>> {
        crate::scene::operation::evaluate_operator(
            operator,
            a,
            b,
            target,
            self.environment().borrow().as_deref(),
        )
    }
}
fn invalid<T>(why: &str) -> Result<T> {
    Err(Error(format!("behavior execution: {why}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::parameter::INT;

    #[test]
    fn removing_scene_objects_clears_parameter_references() {
        use crate::assets::parameter::{ENTITY_3D, OBJECT_ARRAY};

        let parameters = ParameterContext::default();
        parameters
            .insert(1, Value::object(ENTITY_3D, Some(10)))
            .unwrap();
        parameters
            .insert(2, Value::objects(OBJECT_ARRAY, [Some(10), Some(20)]))
            .unwrap();

        parameters.remove(&[10].into());

        assert_eq!(parameters.read(1).unwrap().object_id().unwrap(), None);
        assert_eq!(
            parameters.read(2).unwrap().object_array().unwrap(),
            [None, Some(20)]
        );
    }

    #[test]
    fn bound_messages_follow_runtime_writes() {
        let value = |index| Value {
            guid: MESSAGE_PARAMETER,
            stored: StoredValue::Manager {
                guid: crate::assets::scene::MESSAGE_MANAGER,
                index,
            },
        };
        let mut definitions = Parameters {
            entries: BTreeMap::new(),
        };
        definitions.entries.insert(
            10,
            Parameter::Data {
                value: value(0),
                destinations: vec![],
            },
        );
        definitions.entries.insert(
            11,
            Parameter::Input {
                guid: MESSAGE_PARAMETER,
                source: Some(10),
                disabled: false,
                shared: false,
            },
        );
        let mut store = ParameterStore::new(&definitions);
        let names = [b"on".to_vec(), b"off".to_vec()];
        assert_eq!(store.bound_messages(3, &[11], &names), Some(&[0][..]));
        store.write(10, value(1)).unwrap();
        assert_eq!(store.bound_messages(3, &[11], &names), Some(&[1][..]));
        store.write(10, value(-1)).unwrap();
        assert_eq!(store.bound_messages(3, &[11], &names), None);
    }

    #[test]
    fn bound_keys_follow_shared_rebinding_and_source_removal() {
        let definitions = Parameters {
            entries: [
                (
                    0,
                    Parameter::Data {
                        value: Value::word(KEY_PARAMETER, 200),
                        destinations: vec![],
                    },
                ),
                (
                    1,
                    Parameter::Data {
                        value: Value::word(KEY_PARAMETER, 208),
                        destinations: vec![0],
                    },
                ),
                (
                    2,
                    Parameter::Input {
                        guid: KEY_PARAMETER,
                        source: Some(0),
                        shared: true,
                        disabled: false,
                    },
                ),
            ]
            .into(),
        };
        let shared = ParameterContext::default();
        let mut store = ParameterStore::new(&definitions);
        store.bind_shared(shared.clone(), vec![10, 11, 12]).unwrap();
        assert_eq!(store.bound_keys(20, &[2]), Some(&[200][..]));
        shared.write(11, Value::word(KEY_PARAMETER, 205)).unwrap();
        assert_eq!(store.bound_keys(20, &[2]), Some(&[205][..]));
        shared.remove(&[10].into());
        assert_eq!(store.bound_keys(20, &[2]), None);
    }

    #[test]
    fn indexed_propagation_is_atomic_and_alias_cycles_fail() {
        let graph = ParameterGraph::indexed();
        let data = |value, destinations| Parameter::Data {
            value: Value::integer(value),
            destinations,
        };
        graph.definitions.borrow_mut().extend([
            (1, data(1, vec![2, 3])),
            (2, data(2, vec![])),
            (
                3,
                Parameter::Input {
                    guid: INT,
                    source: None,
                    shared: false,
                    disabled: false,
                },
            ),
            (
                4,
                Parameter::Input {
                    guid: INT,
                    source: Some(5),
                    shared: false,
                    disabled: false,
                },
            ),
            (
                5,
                Parameter::Input {
                    guid: INT,
                    source: Some(4),
                    shared: false,
                    disabled: false,
                },
            ),
        ]);
        graph
            .values
            .borrow_mut()
            .extend([(1, Value::integer(1)), (2, Value::integer(2))]);
        assert!(graph.write(1, Value::integer(7)).is_err());
        assert_eq!(graph.read(1).unwrap(), Value::integer(1));
        assert_eq!(graph.read(2).unwrap(), Value::integer(2));
        assert!(graph.read(4).unwrap_err().0.contains("cyclic"));
        graph.definitions.borrow_mut().insert(1, data(1, vec![2]));
        graph.write(1, Value::integer(7)).unwrap();
        assert_eq!(graph.read(2).unwrap(), Value::integer(7));
    }
}

#[test]
fn nested_projection_edits_preserve_unrelated_changes_and_forks_are_independent() {
    let source = ProgressStore::default();
    let graph = ParameterGraph::projecting(&source);
    graph.update_level(|level| {
        level.lives = 4;
        source.update(|inner| {
            inner.score = 971;
            inner.score_interval_ms = -0.0;
        });
    });
    let progress = graph.level();
    assert_eq!((progress.lives, progress.score), (4, 971));
    assert_eq!(progress.score_interval_ms.to_bits(), (-0.0f32).to_bits());
    let fork = graph.clone();
    fork.update_level(|state| state.score += 1);
    assert_eq!(source.get().score, 971);
}
