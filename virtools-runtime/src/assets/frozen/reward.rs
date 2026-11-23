use super::{Document, Graph, Image};
use ballance_runtime::{effect::Effect, machines::RewardFrame};

pub(super) fn bind(document: &Document, graph: &Graph, image: &Image) -> Option<RewardFrame> {
    let (&entry, root) = graph
        .behaviors
        .iter()
        .find(|&(&id, _)| document.objects[id as usize].name == b"P_Extra_Point_MF Script")?;
    let action = |effect| {
        image.actions.iter().find_map(|&(id, a)| {
            (a.effect() == effect && root.children.contains(&id))
                .then(|| (id, &graph.behaviors[&id]))
        })
    };
    let (controller, extra) = action(Effect::Extra)?;
    let (proximity, check) = action(Effect::ScaleableProximity)?;
    if extra.priority <= check.priority
        || !root.output_ports.is_empty()
        || check.input_ports.len() != 2
        || extra.input_ports.len() != 3
    {
        return None;
    }
    Some(RewardFrame {
        entry,
        controller,
        proximity,
        proximity_delay: *check.local_parameters.get(1)?,
        event_ports: extra
            .input_ports
            .iter()
            .chain(&extra.output_ports)
            .chain(&check.input_ports)
            .chain(&check.output_ports)
            .copied()
            .collect(),
    })
}
