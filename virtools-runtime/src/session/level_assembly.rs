use crate::assets::parameter::Value;
use crate::parameters::ParameterStore;
use crate::{Error, Result, session::SharedScene};
use ballance_runtime::assembly::{Command, MemberSelection};

pub(super) fn execute(
    scene: &SharedScene,
    parameters: &mut ParameterStore,
    command: Command,
) -> Result<bool> {
    match command {
        Command::InsertMember { group, member, .. } => {
            let target = parameters.read_with(member, Value::object_id)?;
            let group = parameters
                .read_with(group, Value::object_id)?
                .ok_or_else(|| Error("null assembly group".into()))?;
            if let Some(target) = target {
                scene.borrow_mut().insert_group_member(group, target)?;
            }
        }
        Command::Place {
            entity,
            transform,
            hierarchy,
            ..
        } => {
            let target = parameters
                .read_with(entity, Value::object_id)?
                .ok_or_else(|| Error("null assembly placement target".into()))?;
            let values = parameters.read_with(transform, Value::float_values)?;
            let matrix = values.as_chunks::<4>();
            let matrix = <[[f32; 4]; 4]>::try_from(matrix.0)
                .ok()
                .filter(|_| matrix.1.is_empty())
                .ok_or_else(|| Error("invalid assembly world matrix".into()))?;
            let mut children = true;
            if let Some(hierarchy) = hierarchy
                && !parameters.unbound_input(hierarchy)?
            {
                children = parameters.read_with(hierarchy, Value::boolean)?;
            }
            scene.borrow_mut().set_matrix(target, matrix, children)?;
        }
        Command::SelectMember {
            selection:
                MemberSelection {
                    binding,
                    source,
                    group,
                    member,
                    ordinal,
                },
            index,
            present,
        } => {
            let position = index as usize;
            let selected = if parameters.unbound_input(source)? {
                None
            } else if group {
                match parameters.read_with(source, Value::object_id)? {
                    Some(id) => scene
                        .borrow()
                        .object(id)?
                        .group
                        .get(position)
                        .copied()
                        .map(Some),
                    None => None,
                }
            } else {
                parameters.read_with(source, |value| {
                    Ok(value.object_array()?.get(position).copied())
                })?
            };
            if present.is_some_and(|expected| expected != selected.is_some()) {
                return Err(Error(format!(
                    "Levelinit_build assembly collection {binding} differs at index {index}"
                )));
            }
            if let Some(selected) = selected {
                let id = selected.filter(|&id| scene.borrow().object(id).is_ok());
                let guid = parameters.read_with(member, |value| Ok(value.guid))?;
                parameters.write(member, Value::object(guid, id))?;
                parameters.write(ordinal, Value::integer(index))?;
            }
            return Ok(present.is_some() || selected.is_some());
        }
        Command::Call(_) | Command::Layout(_) | Command::WaitForScript { .. } => {
            unreachable!("calls and waits dispatch through the session")
        }
    }
    Ok(true)
}
