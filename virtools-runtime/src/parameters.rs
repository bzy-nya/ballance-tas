//! Context-wide parameter identity, lazy operations and output propagation.
use crate::assets::{
    operation::Operation,
    parameter::{BOOL, Guid, Parameter, Parameters, StoredValue, Value},
};
use crate::{Error, Result, slots::Slots};
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
};

// The engine uses a separate data GUID from the message manager's GUID.
const MESSAGE_PARAMETER: Guid = [0x03881e12, 0x5ba34e2b];
const KEY_PARAMETER: Guid = [0xfa6e1bdd, 0x62d2abd7];

#[derive(Debug, Clone, Default)]
struct Graph {
    definitions: RefCell<Slots<Parameter>>,
    values: RefCell<Slots<Value>>,
    operations: RefCell<Slots<Operation>>,
    environment: RefCell<Option<Rc<dyn crate::operation::Environment>>>,
    message_revision: Cell<u64>,
    key_revision: Cell<u64>,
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

impl Graph {
    fn indexed() -> Self {
        Self {
            definitions: RefCell::new(Slots::indexed()),
            values: RefCell::new(Slots::indexed()),
            operations: RefCell::new(Slots::indexed()),
            environment: RefCell::default(),
            message_revision: Cell::default(),
            key_revision: Cell::default(),
        }
    }

    fn read(&self, index: u32, parent: Option<&ParameterPath<'_>>) -> Result<Value> {
        self.read_with(index, parent, |value| Ok(value.into_owned()))
    }

    fn read_with<T>(
        &self,
        index: u32,
        parent: Option<&ParameterPath<'_>>,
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
                return self.read_with(source, Some(&path), convert);
            }
            Some((Some(source), _)) => return self.read_with(source, Some(&path), convert),
            Some((None, guid)) => return convert(Cow::Owned(Value::zero(guid)?)),
            None => (),
        }
        let values = self.values.borrow();
        let old = values
            .get(&index)
            .ok_or_else(|| Error(format!("parameter {index} requires owner binding")))?;
        let operation = self.operations.borrow().get(&index).cloned();
        if let Some(op) = operation {
            let old = old.clone();
            drop(values);
            let a = self.operation_argument(op.inputs[0], &path)?;
            let b = self.operation_argument(op.inputs[1], &path)?;
            let result = crate::operation::evaluate(
                op.guid,
                &a,
                &b,
                old.guid,
                self.environment.borrow().as_deref(),
            )?;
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

    fn operation_argument(&self, input: Option<u32>, path: &ParameterPath<'_>) -> Result<Value> {
        let Some(input) = input else {
            return Ok(Value::integer(0));
        };
        if matches!(
            self.definitions.borrow().get(&input),
            Some(Parameter::Input { source: None, .. })
        ) {
            Ok(Value::integer(0))
        } else {
            self.read(input, Some(path))
        }
    }

    fn write(&self, index: u32, value: Value) -> Result<()> {
        let definitions = self.definitions.borrow();
        let (value, destinations) = writable(&definitions, index, value)?;
        if destinations.is_empty() {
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
        crate::value::convert(&value, saved.guid)?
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
pub struct ParameterContext(Rc<Graph>);
impl ParameterContext {
    pub(crate) fn indexed() -> Self {
        Self(Rc::new(Graph::indexed()))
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
            if let Some(mut definition) = self.0.definitions.borrow().get(&old).cloned() {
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
            if let Some(mut value) = self.0.values.borrow().get(&old).cloned() {
                remap_value(&mut value);
                values.push((new, value));
            }
            if let Some(mut op) = self.0.operations.borrow().get(&old).cloned() {
                op.output = map(op.output);
                op.inputs = op.inputs.map(|id| id.map(map));
                operations.push((new, op));
            }
        }
        self.0.definitions.borrow_mut().extend(definitions);
        self.0.values.borrow_mut().extend(values);
        self.0.operations.borrow_mut().extend(operations);
        Ok(())
    }
    pub fn read(&self, id: u32) -> Result<Value> {
        self.0.read(id, None)
    }
    pub fn write(&self, id: u32, value: Value) -> Result<()> {
        self.0.write(id, value)
    }
    pub fn definition(&self, id: u32) -> Result<Parameter> {
        self.0
            .definitions
            .borrow()
            .get(&id)
            .cloned()
            .ok_or_else(|| Error(format!("unknown parameter {id}")))
    }
    pub fn insert(&self, id: u32, value: Value) -> Result<()> {
        if self.0.definitions.borrow().contains_key(&id) {
            return invalid("duplicate parameter identity");
        }
        self.0.definitions.borrow_mut().insert(
            id,
            Parameter::Data {
                value: value.clone(),
                destinations: Vec::new(),
            },
        );
        self.0.values.borrow_mut().insert(id, value);
        Ok(())
    }
    pub(crate) fn insert_direct_input(&self, id: u32, source: u32, guid: Guid) -> Result<()> {
        let mut definitions = self.0.definitions.borrow_mut();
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
    pub fn bind_environment(&self, environment: Rc<dyn crate::operation::Environment>) {
        *self.0.environment.borrow_mut() = Some(environment);
    }
    pub fn contains(&self, id: u32) -> bool {
        self.0.definitions.borrow().contains_key(&id)
    }
    pub fn remove(&self, ids: &BTreeSet<u32>) {
        self.0.invalidate_messages();
        self.0.invalidate_keys();
        let mut values = self.0.values.borrow_mut();
        let mut operations = self.0.operations.borrow_mut();
        let mut definitions = self.0.definitions.borrow_mut();
        for id in ids {
            values.remove(id);
            operations.remove(id);
            definitions.remove(id);
        }
        for value in values.values_mut() {
            value.clear_deleted_objects(ids);
        }
        for definition in definitions.values_mut() {
            match definition {
                Parameter::Input { source, .. } => {
                    if source.is_some_and(|id| ids.contains(&id)) {
                        *source = None;
                    }
                }
                Parameter::Data { destinations, .. } => destinations.retain(|id| !ids.contains(id)),
                _ => (),
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct ParameterStore {
    pub(crate) definitions: Parameters,
    graph: Graph,
    shared: Option<(ParameterContext, Vec<u32>)>,
    message_bindings: BTreeMap<u32, (u64, Option<Vec<i32>>)>,
    key_bindings: Slots<(u64, Option<Box<[u8]>>)>,
    pub(crate) assembly_writes: Option<Vec<(u32, Value)>>,
}
impl ParameterStore {
    pub(crate) fn for_copied_channels(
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
            graph: Graph::default(),
            shared: Some((shared, mapping)),
            message_bindings: BTreeMap::new(),
            key_bindings: Slots::indexed(),
            assembly_writes: None,
        })
    }

    pub fn bind_existing(&mut self, shared: ParameterContext, mapping: Vec<u32>) -> Result<()> {
        if self
            .graph
            .definitions
            .borrow()
            .iter()
            .any(|(id, _)| id as usize >= mapping.len())
        {
            return invalid("parameter mapping outside resource");
        }
        self.message_bindings.clear();
        self.key_bindings = Slots::indexed();
        self.shared = Some((shared, mapping));
        Ok(())
    }
    pub fn new(definitions: &Parameters) -> Self {
        let graph = Graph::default();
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
            shared: None,
            message_bindings: BTreeMap::new(),
            key_bindings: Slots::indexed(),
            assembly_writes: None,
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
    fn graph(&self) -> &Graph {
        self.shared
            .as_ref()
            .map_or(&self.graph, |(shared, _)| &shared.0)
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
    pub fn set_operations(&mut self, operations: &BTreeMap<u32, Operation>) -> Result<()> {
        self.message_bindings.clear();
        self.key_bindings = Slots::indexed();
        for operation in operations.values() {
            if self
                .graph
                .operations
                .get_mut()
                .insert(operation.output, operation.clone())
                .is_some()
            {
                return invalid("parameter has multiple operation producers");
            }
        }
        Ok(())
    }
    pub fn bind_environment(&mut self, environment: Rc<dyn crate::operation::Environment>) {
        *self.graph().environment.borrow_mut() = Some(environment);
    }
    pub fn bind_shared(&mut self, shared: ParameterContext, mapping: Vec<u32>) -> Result<()> {
        self.message_bindings.clear();
        self.key_bindings = Slots::indexed();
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
            if shared
                .0
                .definitions
                .borrow_mut()
                .insert(map(id)?, definition)
                .is_some()
            {
                return invalid("parameter identity already registered");
            }
        }
        for (id, value) in self.graph.values.get_mut().iter() {
            shared.0.values.borrow_mut().insert(map(id)?, value.clone());
        }
        for operation in self.graph.operations.get_mut().values_mut() {
            let mut operation = operation.clone();
            operation.output = map(operation.output)?;
            operation.inputs = operation
                .inputs
                .map(|id| id.map(map).transpose())
                .into_iter()
                .collect::<Result<Vec<_>>>()?
                .try_into()
                .unwrap();
            shared
                .0
                .operations
                .borrow_mut()
                .insert(operation.output, operation);
        }
        self.shared = Some((shared, mapping));
        Ok(())
    }
    pub fn read(&self, id: u32) -> Result<Value> {
        self.graph().read(self.mapped(id)?, None)
    }

    pub(crate) fn read_with<T>(
        &self,
        id: u32,
        convert: impl FnOnce(&Value) -> Result<T>,
    ) -> Result<T> {
        self.graph()
            .read_with(self.mapped(id)?, None, |value| convert(&value))
    }

    pub(crate) fn bound_messages(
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

    /// Cache real key parameters through live aliases. Key reassignment or
    /// removal invalidates the chord, and lazy producers keep ordinary reads.
    pub(crate) fn bound_keys(&mut self, node: u32, inputs: &[u32]) -> Option<&[u8]> {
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

    pub(crate) fn write_boolean(&mut self, id: u32, state: bool) -> Result<()> {
        let id = self.mapped(id)?;
        let graph = self.graph();
        if matches!(graph.definitions.borrow().get(&id),
            Some(Parameter::Data { value, destinations }) if value.guid == BOOL && destinations.is_empty())
            && let Some(value) = graph.values.borrow_mut().get_mut(&id)
            && let StoredValue::Bytes(bytes) = &mut value.stored
            && bytes.len() == 4
        {
            bytes.copy_from_slice(&u32::from(state).to_le_bytes());
            return Ok(());
        }
        graph.write(id, Value::truth(state))
    }

    pub(crate) fn unbound_input(&self, id: u32) -> Result<bool> {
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
        if let Some(writes) = &mut self.assembly_writes {
            writes.push((id, value.clone()));
        }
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
    pub fn evaluate(
        &self,
        guid: Guid,
        a: &Value,
        b: &Value,
        target: Guid,
    ) -> Result<Option<Value>> {
        crate::operation::evaluate(
            guid,
            a,
            b,
            target,
            self.graph().environment.borrow().as_deref(),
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
        let graph = Graph::indexed();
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
        assert_eq!(graph.read(1, None).unwrap(), Value::integer(1));
        assert_eq!(graph.read(2, None).unwrap(), Value::integer(2));
        assert!(graph.read(4, None).unwrap_err().0.contains("cyclic"));
        graph.definitions.borrow_mut().insert(1, data(1, vec![2]));
        graph.write(1, Value::integer(7)).unwrap();
        assert_eq!(graph.read(2, None).unwrap(), Value::integer(7));
    }
}
