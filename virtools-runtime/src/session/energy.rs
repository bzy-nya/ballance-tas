use super::{SessionRunner, SharedScene};
use crate::{
    Error, Result,
    assets::{
        parameter::{COMP_OPERATOR, INT, TIME, Value},
        table::{Cell, ColumnType},
    },
    behavior::{BlockContext, BlockResult, ParameterStore},
    host::{GameplayRuntimeStats, RuntimeContext},
    operation::Arithmetic,
    parameters::ParameterContext,
};
use ballance_runtime::energy::{
    self, Action, Binding, Change, ClockControl, Field, FrameBinding, LifeCheck, Score,
};

pub(super) fn execute(
    c: &mut BlockContext<'_>,
    runtime: &RuntimeContext<'_>,
    rule: Action,
    stats: &mut GameplayRuntimeStats,
) -> Result<Option<BlockResult>> {
    let output = match rule {
        Action::RewardAmount | Action::Apply(_) => {
            let operator = Arithmetic::for_guid([
                c.local_with(1, Value::as_word)?,
                c.local_with(2, Value::as_word)?,
            ]);
            if !matches!(
                (rule, operator),
                (Action::RewardAmount, Some(Arithmetic::Multiply))
                    | (Action::Apply(Change::SpendLife), Some(Arithmetic::Subtract))
                    | (
                        Action::Apply(Change::AwardPoints | Change::GrantLife),
                        Some(Arithmetic::Add)
                    )
            ) || c.output_value(0)?.guid != INT
            {
                return Ok(None);
            }
            let integer = |slot| {
                c.optional_input_with(slot, |value| {
                    (value.guid == INT).then(|| value.as_int()).transpose()
                })
                .map(Option::flatten)
            };
            let (Some(left), Some(right)) = (integer(0)?, integer(1)?) else {
                return Ok(None);
            };
            let value = match rule {
                Action::Apply(change) => change.apply(left, right),
                _ => energy::reward_amount(left, right),
            };
            c.set_output(0, Value::integer(value))?;
            0
        }
        Action::Check(check) => {
            let operator = match check {
                LifeCheck::CanRespawn => 5,
                LifeCheck::UpdateDisplay => 6,
            };
            if !c.input_with(0, |value| {
                Ok(value.guid == COMP_OPERATOR && value.as_word()? == operator)
            })? || !c.input_with(2, |value| Ok(value.guid == INT && value.as_word()? == 0))?
            {
                return Ok(None);
            }
            let Some(lives) = c.input_with(1, |value| {
                (value.guid == INT).then(|| value.as_int()).transpose()
            })?
            else {
                return Ok(None);
            };
            usize::from(!check.accepts(lives))
        }
        Action::Read(field) => {
            if c.output_value(0)?.guid != INT {
                return Ok(None);
            }
            let Some((table, column)) = cell(c, runtime, field)? else {
                return Ok(None);
            };
            let points = {
                let scene = runtime.scene.borrow();
                match scene.tables[&table]
                    .rows
                    .first()
                    .and_then(|row| row.get(column))
                {
                    Some(Cell::Integer(points)) => Some(*points),
                    None => None,
                    _ => return Ok(None),
                }
            };
            if let Some(points) = points {
                c.set_output(0, Value::integer(points))?;
            }
            usize::from(points.is_none())
        }
        Action::Commit(change) => {
            let Some((table, column)) = cell(c, runtime, change.field())? else {
                return Ok(None);
            };
            let Some(value) = c.optional_input_value(2)?.filter(|value| value.guid == INT) else {
                return Ok(None);
            };
            let written = runtime
                .scene
                .borrow_mut()
                .tables
                .get_mut(&table)
                .unwrap()
                .set_cell(0, column as i32, &value, runtime.parameters)?;
            if written {
                match change {
                    Change::AwardPoints => stats.energy_point_awards += 1,
                    Change::GrantLife => stats.energy_life_grants += 1,
                    Change::SpendLife => stats.energy_life_losses += 1,
                }
            }
            usize::from(!written)
        }
    };
    c.consume_input(0)?;
    c.activate_output(output)?;
    Ok(Some(BlockResult::Done))
}

fn cell(
    c: &BlockContext<'_>,
    runtime: &RuntimeContext<'_>,
    field: Field,
) -> Result<Option<(u32, usize)>> {
    let column = field.column();
    if c.input_with(0, Value::as_int)? != 0 || c.input_with(1, Value::as_int)? != column {
        return Ok(None);
    }
    let Some(id) = runtime.target(c)? else {
        return Ok(None);
    };
    let scene = runtime.scene.borrow();
    let Some(metadata) = scene
        .tables
        .get(&id)
        .and_then(|table| table.columns.get(column as usize))
    else {
        return Ok(None);
    };
    let expected = match field {
        Field::Points => b"Points".as_slice(),
        Field::Lives => b"Lifes".as_slice(),
    };
    Ok(
        (metadata.kind == ColumnType::Integer && metadata.name == expected)
            .then_some((id, column as usize)),
    )
}

pub(super) fn clock(c: &mut BlockContext<'_>, scene: &SharedScene) -> Result<BlockResult> {
    let reset = c.input_active(0)?;
    if reset {
        c.consume_input(0)?;
        c.activate_output(0)?;
    }
    let mut control = None;
    for (port, command) in [
        (1, ClockControl::Pause),
        (2, ClockControl::Play),
        (3, ClockControl::Off),
    ] {
        if c.input_active(port)? {
            control = Some(command);
            c.consume_input(port)?;
            c.activate_output(port)?;
            break;
        }
    }
    let sample = scene
        .borrow_mut()
        .toolbox_timer
        .step(reset, control, c.input.delta_millis());
    if let Some(sample) = sample {
        c.set_output(0, Value::real(c.output_value(0)?.guid, sample))?;
    }
    Ok(if matches!(control, Some(ClockControl::Off)) {
        BlockResult::Done
    } else {
        BlockResult::ActivateNextFrame
    })
}

/// One score cadence at the original scheduler position. Only the live
/// time channel, deadline and Energy table cross the compatibility boundary.
pub(super) fn advance_frame(
    runner: &mut SessionRunner<'_, impl crate::host::Host>,
    parameters: &mut ParameterStore,
    binding: FrameBinding,
    delta_ms: f32,
) -> Result<bool> {
    let mut scene = runner.scene.borrow_mut();
    let show_score = scene.hud_render_bindings;
    let Some(table) = parameters.read_with(binding.read_table, Value::object_id)? else {
        return Ok(false);
    };
    let Some(Cell::Integer(points)) = scene
        .tables
        .get(&table)
        .and_then(|table| table.rows.first()?.first())
    else {
        return Ok(false);
    };
    let points = *points;
    if show_score {
        // The initialization path registers the view. A changed render
        // target or mode goes through that registration path again.
        let view = binding.hud;
        let target = parameters.read_with(view.target, Value::object_id)?;
        let immediate = parameters.read_with(view.properties, Value::as_word)? & 256 != 0;
        let bound = scene.render_bindings.iter().any(|((key, node), current)| {
            *node == view.node
                && key == runner.key
                && target == Some(current.target)
                && immediate == current.immediate
        });
        if !bound || parameters.read_with(view.table, Value::object_id)? != Some(table) {
            return Ok(false);
        }
    }
    let deadline = parameters.read_with(binding.deadline, time)?;
    let elapsed = scene.toolbox_timer.elapsed_ms + delta_ms;
    let due = energy::deadline_reached(elapsed, deadline);
    let next = if due {
        if points != 0
            && parameters.read_with(binding.write_table, Value::object_id)? != Some(table)
        {
            return Ok(false);
        }
        Some(deadline + parameters.read_with(binding.interval, time)?)
    } else {
        None
    };

    if show_score {
        parameters.write(binding.hud.sample, Value::integer(points))?;
    }
    let elapsed = scene.toolbox_timer.sample(delta_ms);
    parameters.write(binding.elapsed, Value::real(TIME, elapsed))?;
    if let Some(next) = next {
        parameters.write(binding.deadline, Value::real(TIME, next))?;
        if points != 0 {
            scene
                .tables
                .get_mut(&table)
                .expect("checked Energy table")
                .set_cell(
                    0,
                    0,
                    &Value::integer(points.wrapping_sub(1)),
                    runner.parameters,
                )?;
        }
    }
    let stats = &mut runner.resources.mechanism_stats;
    stats.energy_frames += 1;
    stats.energy_polls += 1;
    stats.energy_deductions += u64::from(due && points != 0);
    Ok(true)
}

pub(super) fn poll(
    runner: &mut SessionRunner<'_, impl crate::host::Host>,
    context: &mut BlockContext<'_>,
    binding: Binding,
) -> Result<Option<energy::Return>> {
    let outcome = energy::poll(&mut Energy {
        binding,
        local: context.parameters,
        shared: runner.parameters,
        scene: runner.scene,
    })?;
    context.consume_input(0)?;
    Ok(outcome)
}

struct Energy<'a> {
    binding: Binding,
    local: &'a mut ParameterStore,
    shared: &'a ParameterContext,
    scene: &'a SharedScene,
}

impl Energy<'_> {
    fn table(&self, binding: u32) -> Result<u32> {
        self.local
            .read_with(binding, Value::object_id)?
            .ok_or_else(|| Error("null array target".into()))
    }
}

impl Score for Energy<'_> {
    type Error = Error;

    fn time(&self) -> Result<(f32, f32)> {
        Ok((
            self.local.read_with(self.binding.elapsed, time)?,
            self.local.read_with(self.binding.next_check, time)?,
        ))
    }

    fn publish_difference(&mut self, difference_ms: f32) -> Result<()> {
        self.local
            .write(self.binding.difference, Value::real(TIME, difference_ms))
    }

    fn time_factor(&self) -> Result<f32> {
        self.local.read_with(self.binding.time_factor, time)
    }

    fn publish_next_check(&mut self, next_ms: f32) -> Result<()> {
        self.local
            .write(self.binding.updated_check, Value::real(TIME, next_ms))
    }

    fn points(&mut self) -> Result<Option<i32>> {
        let id = self.table(self.binding.table)?;
        let scene = self.scene.borrow();
        let table = scene
            .tables
            .get(&id)
            .ok_or_else(|| Error("array target has no table".into()))?;
        let Some(cell) = table.rows.first().and_then(|row| row.first()) else {
            return Ok(None);
        };
        if let Cell::Integer(points) = cell {
            self.local
                .write(self.binding.read_points, Value::integer(*points))?;
        }
        self.local
            .read_with(self.binding.points, Value::as_int)
            .map(Some)
    }

    fn deduct(&mut self, points: i32) -> Result<bool> {
        let value = Value::integer(points);
        self.local
            .write(self.binding.written_points, value.clone())?;
        let id = self.table(self.binding.write_table)?;
        let mut scene = self.scene.borrow_mut();
        let table = scene
            .tables
            .get_mut(&id)
            .ok_or_else(|| Error("array target has no table".into()))?;
        table.set_cell(0, 0, &value, self.shared)
    }
}

fn time(value: &Value) -> Result<f32> {
    value.as_word().map(f32::from_bits)
}
