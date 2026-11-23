//! Bind and execute ordered construction batches at the original owner slot.
use super::{ACTIVE, Action, BlockRunner, Executor};
use crate::assets::{behavior::Behavior, scene::SceneResource};
use crate::{Error, FrameInput, Result};
use ballance_runtime::{
    assembly::{
        Assembly, Call, Command, LayoutOperation, LayoutRecord, MemberSelection, SoundPreload,
    },
    effect::Effect,
};
pub(crate) mod layout;
mod sound;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

impl SceneResource {
    /// Eliminate routing-only operations and replace collection traversal with
    /// ordered member selections. Keep object references in scene channels.
    pub fn lower_assembly(&self, assembly: &mut Assembly) {
        self.lower_assembly_waits(assembly);
        let mut ordinals = BTreeMap::new();
        for frame in &mut assembly.frames {
            frame.retain_mut(|operation| {
                let Command::Call(Call(binding, effect, inputs, outputs)) = *operation else {
                    return true;
                };
                let actor = &self.graph.behaviors[&binding];
                match effect {
                    Effect::Nop => return false,
                    Effect::AddToGroup if outputs == 1 => {
                        if let (Some(member), [group]) =
                            (actor.target, actor.input_parameters.as_slice())
                        {
                            *operation = Command::InsertMember {
                                binding,
                                group: *group,
                                member,
                            };
                        }
                    }
                    Effect::SetWorldMatrix if outputs == 1 => {
                        if let (Some(entity), [transform, hierarchy @ ..]) =
                            (actor.target, actor.input_parameters.as_slice())
                        {
                            *operation = Command::Place {
                                binding,
                                entity,
                                transform: *transform,
                                hierarchy: hierarchy.first().copied(),
                            };
                        }
                    }
                    Effect::GroupIterator | Effect::CollectionIterator
                        if matches!(outputs, 1 | 2) =>
                    {
                        if let ([source], [member, ordinal]) = (
                            actor.input_parameters.as_slice(),
                            actor.output_parameters.as_slice(),
                        ) {
                            let present = outputs == 2;
                            let index = if inputs & 1 != 0 {
                                0
                            } else {
                                let previous = ordinals.get(&binding).copied().or_else(|| {
                                    self.parameters.value(*ordinal).ok()?.as_int().ok()
                                });
                                let Some(previous) = previous else {
                                    return true;
                                };
                                previous.wrapping_add(1)
                            };
                            if present {
                                ordinals.insert(binding, index);
                            }
                            *operation = Command::SelectMember {
                                selection: MemberSelection {
                                    binding,
                                    source: *source,
                                    group: effect == Effect::GroupIterator,
                                    member: *member,
                                    ordinal: *ordinal,
                                },
                                index,
                                present: Some(present),
                            };
                        }
                    }
                    _ => (),
                }
                true
            });
        }
        sound::lower(self, assembly);
    }

    fn lower_assembly_waits(&self, assembly: &mut Assembly) {
        // A child may complete sooner or later under a different owner
        // activation order. Only the continuation belongs in the asset.
        let mut awaiting = None;
        let mut polls = BTreeSet::new();
        for (index, frame) in assembly.frames.iter_mut().enumerate().rev() {
            match frame.as_mut_slice() {
                [
                    command @ Command::Call(Call(_, Effect::ExecuteScript, 0, 1)),
                    ..,
                ] => {
                    let Command::Call(Call(binding, ..)) = *command else {
                        unreachable!()
                    };
                    awaiting =
                        self.graph.behaviors[&binding]
                            .input_parameters
                            .get(1)
                            .map(|&script| {
                                *command = Command::WaitForScript { binding, script };
                                binding
                            });
                }
                [Command::Call(Call(binding, Effect::ExecuteScript, 0, 0))]
                    if awaiting == Some(*binding) =>
                {
                    polls.insert(index);
                }
                _ => awaiting = None,
            }
        }
        let mut index = 0;
        assembly.frames.retain(|_| {
            let keep = !polls.contains(&index);
            index += 1;
            keep
        });
    }

    pub fn bind_assembly(&mut self, assembly: Assembly) -> Result<()> {
        let entry = assembly.entry;
        let valid_entry = self.find(b"Levelinit_build", 8).ok() == Some(entry)
            && self
                .owners
                .values()
                .any(|owner| owner.scripts.contains(&entry));
        if !valid_entry || assembly.frames.is_empty() || assembly.frames.len() > 4096 {
            return Err(Error("invalid Levelinit_build assembly entry".into()));
        }
        for frame in &assembly.frames {
            for (index, &command) in frame.iter().enumerate() {
                if let Command::Layout(record) = command {
                    let record = assembly
                        .layout
                        .get(record as usize)
                        .ok_or_else(|| Error("invalid level layout record index".into()))?;
                    if !self.is_layout_record(entry, record) {
                        return Err(Error(format!(
                            "invalid level layout binding {}",
                            record.call.0
                        )));
                    }
                    continue;
                }
                let (binding, _) = binding(command);
                if !self.is_assembly_operation(entry, command)
                    || index != 0 && matches!(command, Command::WaitForScript { .. })
                {
                    return Err(Error(format!(
                        "invalid Levelinit_build assembly operation {binding}"
                    )));
                }
            }
        }
        if let Some(preload) = &assembly.sound_preload {
            if !preload.sounds.group
                || !self.is_assembly_operation(
                    entry,
                    Command::SelectMember {
                        selection: preload.sounds,
                        index: 0,
                        present: Some(true),
                    },
                )
                || [&preload.start, &preload.stop, &preload.finish]
                    .into_iter()
                    .any(|calls| {
                        calls.is_empty()
                            || calls.iter().any(|&call| {
                                !self.is_assembly_operation(entry, Command::Call(call))
                            })
                    })
            {
                return Err(Error("invalid Levelinit_build sound preload".into()));
            }
        }
        self.execution
            .as_mut()
            .ok_or_else(|| Error("level assembly requires frozen execution bindings".into()))?
            .assembly = Some(Arc::new(assembly));
        Ok(())
    }

    pub(super) fn assembly(&self, entry: u32) -> Option<&Arc<Assembly>> {
        self.execution
            .as_ref()?
            .assembly
            .as_ref()
            .filter(|plan| plan.entry == entry)
    }

    fn is_assembly_operation(&self, entry: u32, command: Command) -> bool {
        let (binding, effect) = binding(command);
        self.effect(binding) == Some(effect)
            && self
                .ancestors(binding)
                .is_some_and(|parents| parents.contains(&entry))
            && validate_binding(&self.graph.behaviors[&binding], command)
    }

    fn is_layout_record(&self, entry: u32, record: &LayoutRecord) -> bool {
        let Call(binding, effect, ..) = record.call;
        if !self.is_assembly_operation(entry, Command::Call(record.call)) {
            return false;
        }
        match &record.operation {
            LayoutOperation::Fields(values) => {
                layout::fields(effect)
                    && values
                        .iter()
                        .all(|(slot, _)| self.parameters.entries.contains_key(slot))
            }
            LayoutOperation::Placement { matrix, .. } => {
                effect == Effect::SetWorldMatrix
                    && matrix
                        .iter()
                        .flatten()
                        .all(|&v| f32::from_bits(v).is_finite())
            }
            LayoutOperation::Template(operands)
            | LayoutOperation::Body(operands)
            | LayoutOperation::Table(operands) => {
                let shape_matches = match record.operation {
                    LayoutOperation::Template(_) => {
                        matches!(effect, Effect::ObjectCopyV1 | Effect::ObjectCopyV2)
                    }
                    LayoutOperation::Body(_) => effect == Effect::Physicalize,
                    _ => matches!(effect, Effect::AddRow | Effect::SetRow | Effect::SetCell),
                };
                let actor = &self.graph.behaviors[&binding];
                shape_matches
                    && operands.inputs.len() == actor.input_parameters.len()
                    && operands.locals.len() == actor.local_parameters.len()
                    && (operands.target.is_none() || actor.target.is_some())
            }
        }
    }
}

fn binding(command: Command) -> (u32, Effect) {
    match command {
        Command::Call(Call(binding, effect, ..)) => (binding, effect),
        Command::Layout(_) => unreachable!("layout bindings are stored in the layout table"),
        Command::WaitForScript { binding, .. } => (binding, Effect::ExecuteScript),
        Command::InsertMember { binding, .. } => (binding, Effect::AddToGroup),
        Command::Place { binding, .. } => (binding, Effect::SetWorldMatrix),
        Command::SelectMember { selection, .. } => (
            selection.binding,
            if selection.group {
                Effect::GroupIterator
            } else {
                Effect::CollectionIterator
            },
        ),
    }
}

fn validate_binding(actor: &Behavior, command: Command) -> bool {
    match command {
        Command::Call(Call(_, _, inputs, outputs)) => {
            actor.input_ports.len() <= u32::BITS as usize
                && actor.output_ports.len() <= u32::BITS as usize
                && u32::BITS - inputs.leading_zeros() <= actor.input_ports.len() as u32
                && u32::BITS - outputs.leading_zeros() <= actor.output_ports.len() as u32
        }
        Command::Layout(_) => unreachable!("layout bindings are validated separately"),
        Command::WaitForScript { script, .. } => actor.input_parameters.get(1) == Some(&script),
        Command::InsertMember { group, member, .. } => {
            actor.target == Some(member) && actor.input_parameters == [group]
        }
        Command::Place {
            entity,
            transform,
            hierarchy,
            ..
        } => {
            actor.target == Some(entity)
                && actor.input_parameters.first() == Some(&transform)
                && actor.input_parameters.get(1).copied() == hierarchy
        }
        Command::SelectMember {
            selection:
                MemberSelection {
                    source,
                    member,
                    ordinal,
                    ..
                },
            index,
            present,
        } => {
            actor.input_parameters == [source]
                && actor.output_parameters == [member, ordinal]
                && index >= 0
                && present.is_some()
        }
    }
}

impl Executor<'_> {
    pub(super) fn assemble(
        &mut self,
        entry: u32,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
    ) -> Result<bool> {
        let Some(assembly) = self.resource.assembly(entry).cloned() else {
            return Ok(false);
        };
        if self.assembly_frame == 0 && runner.trace_unbound_flow() {
            return Ok(false);
        }
        let resource = self.resource.clone();
        if let Some(batch) = assembly.frames.get(self.assembly_frame) {
            for &command in batch {
                match command {
                    Command::Call(call) => self.assembly_call(&resource, input, runner, call)?,
                    Command::Layout(record) => {
                        self.assembly_layout(
                            &resource,
                            input,
                            runner,
                            &assembly.layout[record as usize],
                        )?;
                    }
                    Command::WaitForScript { binding, .. } => {
                        if !runner.assemble_scene(&mut self.parameters, command)? {
                            return Ok(true);
                        }
                        self.change_flags(binding, ACTIVE, 0);
                    }
                    _ => {
                        runner.assemble_scene(&mut self.parameters, command)?;
                    }
                }
            }
            self.assembly_frame += 1;
        }
        for &port in &resource.graph.behaviors[&entry].input_ports {
            self.pins.insert(port, false);
        }
        let mut active = self.assembly_frame < assembly.frames.len();
        if !active && let Some(preload) = &assembly.sound_preload {
            active = self.assembly_preload(&resource, input, runner, preload)?;
        }
        if !active {
            self.assembly_frame = 0;
            self.assembly_sound = 0;
        }
        self.change_flags(entry, ACTIVE, u32::from(active));
        Ok(true)
    }

    fn assembly_layout(
        &mut self,
        resource: &SceneResource,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
        record: &LayoutRecord,
    ) -> Result<()> {
        let prepared = runner
            .assembly_scene()
            .and_then(|scene| layout::resolve(&scene.borrow(), &record.operation));
        match prepared {
            Some(layout::Resolved::Fields(fields)) => {
                for (channel, value) in fields {
                    self.parameters.write(channel, value)?;
                }
            }
            Some(layout::Resolved::Placement(target, matrix, hierarchy)) => {
                runner
                    .assembly_scene()
                    .unwrap()
                    .borrow_mut()
                    .set_matrix(target, matrix, hierarchy)?;
            }
            Some(layout::Resolved::Operands(operands)) => {
                self.prepared_assembly = Some(operands);
                let result = self.assembly_call(resource, input, runner, record.call);
                self.prepared_assembly = None;
                result?;
            }
            None => return self.assembly_call(resource, input, runner, record.call),
        }
        self.assembled_layout_operations += 1;
        Ok(())
    }

    fn assembly_preload(
        &mut self,
        resource: &SceneResource,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
        preload: &SoundPreload,
    ) -> Result<bool> {
        if self.assembly_sound > 0 {
            for &call in &preload.stop {
                self.assembly_call(resource, input, runner, call)?;
            }
        }
        let present = runner.assemble_scene(
            &mut self.parameters,
            Command::SelectMember {
                selection: preload.sounds,
                index: self.assembly_sound,
                present: None,
            },
        )?;
        let calls = if present {
            &preload.start
        } else {
            &preload.finish
        };
        for &call in calls {
            self.assembly_call(resource, input, runner, call)?;
        }
        self.assembly_sound += i32::from(present);
        Ok(present)
    }

    fn assembly_call(
        &mut self,
        resource: &SceneResource,
        input: &dyn FrameInput,
        runner: &mut impl BlockRunner,
        Call(slot, effect, inputs, outputs): Call,
    ) -> Result<()> {
        let actor = &resource.graph.behaviors[&slot];
        for (index, &port) in actor.input_ports.iter().enumerate() {
            self.pins.insert(port, inputs & (1 << index) != 0);
        }
        self.execute_primitive(
            slot,
            input,
            runner,
            Some(actor),
            Some(Action::compile(effect)),
            false,
            BlockRunner::execute,
        )?;
        let actual = self.port_mask(&actor.output_ports);
        if actual != outputs {
            return Err(Error(format!(
                "Levelinit_build assembly batch {} at {} ({slot}) produced outputs {actual:#x}, expected {outputs:#x}",
                self.assembly_frame,
                String::from_utf8_lossy(&resource.document.objects[slot as usize].name),
            )));
        }
        for &port in actor.output_ports.iter().chain(&actor.input_ports) {
            self.pins.insert(port, false);
        }
        Ok(())
    }

    pub(super) fn port_mask(&self, ports: &[u32]) -> u32 {
        ports
            .iter()
            .take(32)
            .enumerate()
            .fold(0, |mask, (index, port)| {
                mask | (u32::from(self.pins[port]) << index)
            })
    }
}
