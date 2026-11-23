use super::{FlowPoint, Graph, Image, SceneResource};
use crate::assets::{
    effect_contract::contract,
    parameter::{COMP_OPERATOR, Guid, INT, Parameter, STRING, TIME},
    table::ColumnType,
};
use ballance_runtime::{
    effect::Effect,
    energy::{Binding, FrameBinding, ScoreView},
    machines::{EnergyFrame, EnergyPoll},
    signals::{Destination, Link},
};

/// Lower the connected periodic Timer inside Gameplay_Energy. Match its
/// authored operands, aliases and edges; other graphs keep ordinary dispatch.
pub(super) fn bind(resource: &SceneResource, graph: &Graph, image: &Image) -> Option<EnergyPoll> {
    let name = |id: u32| resource.document.objects[id as usize].name.as_slice();
    let (&entry, energy) = graph
        .behaviors
        .iter()
        .find(|&(&id, _)| name(id) == b"Gameplay_Energy")?;
    let &id = energy.children.iter().find(|&&id| name(id) == b"Timer")?;
    let timer = &graph.behaviors[&id];
    let &[time_test, node, points_test, add_time, set, get, subtract] = timer.children.as_slice()
    else {
        return None;
    };
    if timer.prototype.is_some() || timer.links.len() != 10 || !timer.output_ports.is_empty() {
        return None;
    }
    let block = |id, effect| {
        let block = graph.behaviors.get(&id)?;
        (block.prototype.zip(block.version) == Some(contract(effect))).then_some(block)
    };
    let (&clock_id, clock) = energy
        .children
        .iter()
        .find_map(|id| Some((id, block(*id, Effect::Timer)?)))?;
    let time_test = block(time_test, Effect::Test)?;
    let elapsed = block(node, Effect::Op)?;
    let points_test = block(points_test, Effect::Test)?;
    let add_time = block(add_time, Effect::Op)?;
    let set = block(set, Effect::SetCell)?;
    let get = block(get, Effect::GetCell)?;
    let subtract = block(subtract, Effect::Op)?;
    let edge = |from, to, delay| {
        let (&id, link) = graph.links.iter().find(|&(_, link)| {
            (link.source_port, link.destination_port) == (Some(from), Some(to))
        })?;
        (link.initial_delay == delay && !image.events.contains(&FlowPoint::Link(id))).then_some(id)
    };
    let &[enter] = timer.input_ports.as_slice() else {
        return None;
    };
    let &poll = elapsed.input_ports.first()?;
    let start = edge(*clock.output_ports.first()?, enter, 0)?;
    if !energy.links.contains(&start) {
        return None;
    }
    let no_time = *time_test.output_ports.get(1)?;
    let no_points = *points_test.output_ports.get(1)?;
    let deducted = *set.output_ports.first()?;
    for (from, to, delay) in [
        (enter, poll, 0),
        (
            *elapsed.output_ports.first()?,
            *time_test.input_ports.first()?,
            0,
        ),
        (
            *time_test.output_ports.first()?,
            *add_time.input_ports.first()?,
            0,
        ),
        (
            *add_time.output_ports.first()?,
            *get.input_ports.first()?,
            0,
        ),
        (
            *get.output_ports.first()?,
            *points_test.input_ports.first()?,
            0,
        ),
        (
            *points_test.output_ports.first()?,
            *subtract.input_ports.first()?,
            0,
        ),
        (
            *subtract.output_ports.first()?,
            *set.input_ports.first()?,
            0,
        ),
        (no_time, poll, 1),
        (no_points, poll, 1),
        (deducted, poll, 1),
    ] {
        if !timer.links.contains(&edge(from, to, delay)?) {
            return None;
        }
    }
    if image.events.iter().any(
        |point| matches!(point, FlowPoint::Output { node, .. } if timer.children.contains(node)),
    ) {
        return None;
    }
    let data = |id, guid| match resource.parameters.entries.get(&id)? {
        Parameter::Data {
            value,
            destinations,
        } if value.guid == guid => Some((value, destinations.as_slice())),
        _ => None,
    };
    let source = |id, expected| match resource.parameters.entries.get(&id)? {
        Parameter::Input {
            source: Some(source),
            shared: false,
            disabled: false,
            ..
        } => {
            data(*source, expected)?;
            Some(*source)
        }
        _ => None,
    };
    let literal = |input, guid, word| {
        data(source(input, guid)?, guid).filter(|(value, destinations)| {
            destinations.is_empty() && value.as_word().ok() == Some(word)
        })
    };
    let operator = |locals: &[u32], guid: Guid| {
        let actual = [*locals.get(1)?, *locals.get(2)?]
            .map(|id| data(id, INT).and_then(|(value, _)| value.as_word().ok()));
        (actual == guid.map(Some)).then_some(())
    };
    const SUBTRACT: Guid = [0x67641171, 0x6499077a];
    operator(&elapsed.local_parameters, SUBTRACT)?;
    operator(&add_time.local_parameters, [0x33cc6b49, 0x3589282b])?;
    operator(&subtract.local_parameters, SUBTRACT)?;
    let &[realtime, verify_time] = elapsed.input_parameters.as_slice() else {
        return None;
    };
    let difference = *elapsed.output_parameters.first()?;
    let &[condition, difference_input, zero] = time_test.input_parameters.as_slice() else {
        return None;
    };
    literal(condition, COMP_OPERATOR, 6)?;
    if source(difference_input, TIME)? != difference
        || !matches!(
            resource.parameters.entries.get(&zero),
            Some(Parameter::Input { source: None, .. })
        )
    {
        return None;
    }
    let &[verify_again, time_factor] = add_time.input_parameters.as_slice() else {
        return None;
    };
    let updated_check = *add_time.output_parameters.first()?;
    let check = source(verify_time, TIME)?;
    if source(verify_again, TIME)? != check || data(updated_check, TIME)?.1 != [check] {
        return None;
    }
    let &[condition, points, zero] = points_test.input_parameters.as_slice() else {
        return None;
    };
    literal(condition, COMP_OPERATOR, 2)?;
    literal(zero, INT, 0)?;
    let &[points_in, one] = subtract.input_parameters.as_slice() else {
        return None;
    };
    literal(one, INT, 1)?;
    let points = source(points, INT)?;
    let read_points = *get.output_parameters.first()?;
    let written_points = *subtract.output_parameters.first()?;
    let &[read_row, read_col] = get.input_parameters.as_slice() else {
        return None;
    };
    let &[write_row, write_col, set_points] = set.input_parameters.as_slice() else {
        return None;
    };
    for index in [read_row, read_col, write_row, write_col] {
        literal(index, INT, 0)?;
    }
    if source(points_in, INT)? != points
        || source(set_points, INT)? != points
        || data(read_points, INT)?.1 != [points]
        || data(written_points, INT)?.1 != [points]
    {
        return None;
    }
    let table = get.target?;
    let write_table = set.target?;
    let array = |param| {
        resource
            .parameters
            .value(param)
            .ok()
            .and_then(|v| v.object_id().ok().flatten())
    };
    let table_id = array(table)?;
    let column = resource.tables.get(&table_id)?.columns.first()?;
    if array(write_table)? != table_id
        || name(table_id) != b"Energy"
        || column.name != b"Points"
        || column.kind != ColumnType::Integer
    {
        return None;
    }
    let realtime_channel = source(realtime, TIME)?;
    let interval = source(time_factor, TIME)?;
    let delayed = |from| -> Option<Link> {
        Some(Link {
            id: edge(from, poll, 1)?,
            source: from,
            destination: Some(Destination {
                port: poll,
                owner: node,
                input: true,
            }),
            delay: 1,
        })
    };
    let frame = (|| {
        let only_reader = |parameter, reader| {
            resource.parameters.entries.iter().all(|(&id, definition)| {
                !matches!(definition, Parameter::Input { source: Some(source), .. } if *source == parameter)
                    || Some(id) == reader
            }) && resource.operations.values().all(|operation| !operation.inputs.contains(&Some(parameter)))
        };
        let (&sample_id, sample) = energy.children.iter().find_map(|id| {
            let sample = block(*id, Effect::GetCell)?;
            let &[row, col] = sample.input_parameters.as_slice() else {
                return None;
            };
            literal(row, INT, 0)?;
            literal(col, INT, 0)?;
            (array(sample.target?)? == table_id).then_some((id, sample))
        })?;
        let &[score] = sample.output_parameters.as_slice() else {
            return None;
        };
        let &[sample_in] = sample.input_ports.as_slice() else {
            return None;
        };
        let &[sample_found, sample_missing] = sample.output_ports.as_slice() else {
            return None;
        };
        let repeat = edge(sample_found, sample_in, 1)?;
        let (&text_id, text) = energy.children.iter().find_map(|id| {
            let text = block(*id, Effect::Ui2TextV1).or_else(|| block(*id, Effect::Ui2TextV2))?;
            let text_input = *text.input_parameters.get(1)?;
            let input = source(text_input, STRING)?;
            let conversion = energy.operations.iter().find_map(|op| {
                let op = resource.operations.get(op)?;
                (op.output == input).then_some(op)
            })?;
            let score_input = conversion.inputs[0]?;
            (source(score_input, INT)? == score
                && data(score, INT)?.1.is_empty()
                && only_reader(score, Some(score_input))
                && only_reader(input, Some(text_input)))
            .then_some((id, text))
        })?;
        let &[clock_sample] = clock.output_parameters.as_slice() else {
            return None;
        };
        if data(clock_sample, TIME)?.1 != [realtime_channel]
            || !only_reader(clock_sample, None)
            || !only_reader(difference, Some(difference_input))
            || !only_reader(read_points, None)
            || !only_reader(written_points, None)
            || !only_reader(updated_check, None)
            || !data(realtime_channel, TIME)?.1.is_empty()
            || !data(check, TIME)?.1.is_empty()
            || !energy.links.contains(&repeat)
            || graph.links.iter().any(|(&id, link)| {
                (link.source_port == Some(sample_found) && id != repeat)
                    || link.source_port == Some(sample_missing)
                    || link
                        .source_port
                        .is_some_and(|p| text.output_ports.contains(&p))
            })
            || image.events.iter().any(|point| {
                matches!(point,
                FlowPoint::Output { node, .. } if [clock_id, sample_id, text_id].contains(node))
            })
        {
            return None;
        }
        Some(EnergyFrame {
            entry,
            sample_score: sample_id,
            draw_score: text_id,
            clock: clock_id,
            countdown: id,
            control_ports: clock
                .input_ports
                .iter()
                .chain(&clock.output_ports)
                .chain(&text.input_ports)
                .chain(&text.output_ports)
                .chain(&sample.output_ports)
                .copied()
                .collect(),
            binding: FrameBinding {
                elapsed: realtime_channel,
                deadline: check,
                interval,
                read_table: table,
                write_table,
                hud: ScoreView {
                    node: text_id,
                    table: sample.target?,
                    target: text.target?,
                    properties: *text.local_parameters.first()?,
                    sample: score,
                },
            },
        })
    })();
    Some(EnergyPoll {
        node,
        binding: Binding {
            elapsed: realtime,
            next_check: verify_time,
            difference,
            time_factor,
            updated_check,
            table,
            write_table,
            points,
            read_points,
            written_points,
        },
        wait: delayed(no_time)?,
        empty: delayed(no_points)?,
        deducted: delayed(deducted)?,
        frame,
    })
}
