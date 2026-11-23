//! Resolve layout constants while the original level script is executing.
use super::super::BlockContext;
use crate::{
    Error, Result,
    assets::{
        parameter::{StoredValue, Value},
        scene::SceneResource,
    },
    context::SceneContext,
};
use ballance_runtime::{
    assembly::{Call, Command, LayoutOperation, LayoutRecord, Operands, SavedValue, SceneRef},
    effect::Effect,
};
use std::{collections::BTreeSet, sync::Arc};

pub(crate) struct Capture {
    pub commands: Vec<Command>,
    pub records: Vec<LayoutRecord>,
    pub scope: Arc<BTreeSet<u32>>,
    pub offset: usize,
}

pub(crate) fn scope(source: &SceneResource) -> BTreeSet<u32> {
    // These original scopes consume the shipped map, template catalog and
    // authored tables. Media/settings queries outside them stay live.
    let mut pending = [
        b"Process Placeholder".as_slice(),
        b"Phys. Floors",
        b"set Floor",
        b"set Resetmatrix",
    ]
    .into_iter()
    .filter_map(|name| source.find(name, 8).ok())
    .collect::<Vec<_>>();
    let mut slots = BTreeSet::new();
    while let Some(slot) = pending.pop() {
        if slots.insert(slot) {
            pending.extend_from_slice(&source.graph.behaviors[&slot].children);
        }
    }
    slots
}

pub(crate) fn fields(effect: Effect) -> bool {
    matches!(
        effect,
        Effect::Iterator
            | Effect::IteratorIf
            | Effect::GetKeyRow
            | Effect::GetCell
            | Effect::Op
            | Effect::Test
            | Effect::TestCell
            | Effect::SwitchOnParameter
            | Effect::ValueCount
            | Effect::GetSubString
            | Effect::HasAttribute
            | Effect::Identity
            | Effect::Counter
            | Effect::CounterV1
            | Effect::CounterV2
    )
}

pub(crate) fn operands(effect: Effect) -> bool {
    matches!(
        effect,
        Effect::SetWorldMatrix
            | Effect::ObjectCopyV1
            | Effect::ObjectCopyV2
            | Effect::Physicalize
            | Effect::AddRow
            | Effect::SetRow
            | Effect::SetCell
    )
}

pub(crate) fn capture_operands(
    c: &BlockContext<'_>,
    scene: &SceneContext,
    effect: Effect,
) -> Option<LayoutOperation> {
    if effect == Effect::SetWorldMatrix {
        let target = c
            .parameters
            .read(c.behavior.target?)
            .ok()?
            .object_id()
            .ok()??;
        let matrix: [f32; 16] = c
            .input_value(0)
            .ok()?
            .float_values()
            .ok()?
            .try_into()
            .ok()?;
        let hierarchy = c
            .optional_input_value(1)
            .ok()?
            .map(|value| value.boolean())
            .transpose()
            .ok()?
            .unwrap_or(true);
        return Some(LayoutOperation::Placement {
            entity: scene_ref(scene, target)?,
            matrix: std::array::from_fn(|row| {
                std::array::from_fn(|column| matrix[row * 4 + column].to_bits())
            }),
            hierarchy,
        });
    }
    let target = c
        .behavior
        .target
        .and_then(|slot| capture_value(scene, c.parameters.read(slot).ok()?));
    let values = |slots: &[u32]| {
        slots
            .iter()
            .map(|&slot| capture_value(scene, c.parameters.read(slot).ok()?))
            .collect()
    };
    let operands = Operands {
        target,
        inputs: values(&c.behavior.input_parameters),
        locals: values(&c.behavior.local_parameters),
    };
    Some(match effect {
        Effect::ObjectCopyV1 | Effect::ObjectCopyV2 => LayoutOperation::Template(operands),
        Effect::Physicalize => LayoutOperation::Body(operands),
        Effect::AddRow | Effect::SetRow | Effect::SetCell => LayoutOperation::Table(operands),
        _ => return None,
    })
}

fn scene_ref(scene: &SceneContext, id: u32) -> Option<SceneRef> {
    let object = scene.object(id).ok()?;
    if object.local == u32::MAX
        || object.resource.split('#').skip(1).any(|part| {
            part.strip_prefix("copy")
                .is_none_or(|n| n.is_empty() || !n.bytes().all(|byte| byte.is_ascii_digit()))
        })
        || scene.resolve(&object.resource, object.local).ok() != Some(id)
    {
        return None;
    }
    Some(SceneRef {
        resource: object.resource.clone(),
        slot: object.local,
    })
}

pub(crate) fn capture_value(scene: &SceneContext, value: Value) -> Option<SavedValue> {
    let guid = value.guid;
    Some(match value.stored {
        StoredValue::Bytes(data) => SavedValue::Bytes(guid, data),
        StoredValue::Object(None) => SavedValue::Object(guid, None),
        StoredValue::Object(Some(id)) => SavedValue::Object(guid, Some(scene_ref(scene, id)?)),
        _ => return None,
    })
}

fn resolve_ref(scene: &SceneContext, value: &SceneRef) -> Option<u32> {
    let id = scene.resolve(&value.resource, value.slot).ok()?;
    scene.object(id).ok()?;
    Some(id)
}

fn restore_value(scene: &SceneContext, value: &SavedValue) -> Option<Value> {
    Some(match value {
        SavedValue::Bytes(guid, data) => Value {
            guid: *guid,
            stored: StoredValue::Bytes(data.clone()),
        },
        SavedValue::Object(guid, None) => Value::object(*guid, None),
        SavedValue::Object(guid, Some(object)) => {
            Value::object(*guid, Some(resolve_ref(scene, object)?))
        }
    })
}

#[derive(Default)]
pub(crate) struct BoundOperands {
    pub target: Option<Value>,
    pub inputs: Vec<Option<Value>>,
    pub locals: Vec<Option<Value>>,
}

pub(crate) enum Resolved {
    Fields(Vec<(u32, Value)>),
    Placement(u32, [[f32; 4]; 4], bool),
    Operands(BoundOperands),
}

pub(crate) fn resolve(scene: &SceneContext, op: &LayoutOperation) -> Option<Resolved> {
    Some(match op {
        LayoutOperation::Fields(fields) => Resolved::Fields(
            fields
                .iter()
                .map(|(slot, value)| Some((*slot, restore_value(scene, value)?)))
                .collect::<Option<_>>()?,
        ),
        LayoutOperation::Placement {
            entity,
            matrix,
            hierarchy,
        } => Resolved::Placement(
            resolve_ref(scene, entity)?,
            matrix.map(|row| row.map(f32::from_bits)),
            *hierarchy,
        ),
        LayoutOperation::Template(operands)
        | LayoutOperation::Body(operands)
        | LayoutOperation::Table(operands) => {
            let values = |slots: &[Option<SavedValue>]| {
                slots
                    .iter()
                    .map(|value| value.as_ref().and_then(|value| restore_value(scene, value)))
                    .collect()
            };
            Resolved::Operands(BoundOperands {
                target: operands
                    .target
                    .as_ref()
                    .and_then(|value| restore_value(scene, value)),
                inputs: values(&operands.inputs),
                locals: values(&operands.locals),
            })
        }
    })
}

impl Capture {
    pub(crate) fn push(&mut self, call: Call, operation: Option<LayoutOperation>) -> Result<()> {
        if let Some(operation) = operation {
            let index = u32::try_from(self.offset + self.records.len())
                .map_err(|_| Error("too many layout records".into()))?;
            self.records.push(LayoutRecord { call, operation });
            self.commands.push(Command::Layout(index));
        } else {
            self.commands.push(Command::Call(call));
        }
        Ok(())
    }
}
