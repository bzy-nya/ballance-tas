//! Identify the stock sector manager and export its level and material tables.
use super::SceneResource;
use ballance_host::binding::Effect;
use ballance_runtime::level::sectors::Sectors;
use virtools_runtime::{Error, Result, assets::behavior::Behavior};

pub(super) fn extract(source: &SceneResource) -> Result<Option<Sectors>> {
    let Some(&root) = source
        .owners
        .values()
        .flat_map(|o| &o.scripts)
        .find(|&&id| source.objects[id as usize].name == b"Gameplay_SectorManager")
    else {
        return Ok(None);
    };
    bind(source, root)
        .map(Some)
        .ok_or_else(|| Error("unrecognized Gameplay_SectorManager".into()))
}

fn bind(s: &SceneResource, root: u32) -> Option<Sectors> {
    let graph = &s.graph;
    let name = |id: u32| s.objects.get(id as usize).map(|o| o.name.as_slice());
    let child = |parent: u32, n: &[u8]| {
        graph.behaviors[&parent]
            .children
            .iter()
            .copied()
            .find(|&id| name(id) == Some(n))
    };
    let get = |id| graph.behaviors.get(&id);
    let effects = super::source_effects(s);
    let find = |parent: u32, kind| {
        graph.behaviors[&parent]
            .children
            .iter()
            .copied()
            .find(|id| effects.get(id) == Some(&kind))
    };
    let stage = get(root)?;
    let off = child(root, b"Deactivate Sector")?;
    let on = child(root, b"Activate Sector")?;
    let convex = child(on, b"activate Type 2")?;
    let spheres = child(on, b"activate Type 3")?;
    let find_cell = |col: i32| {
        stage.children.iter().copied().find(|id| {
            let b = &graph.behaviors[id];
            effects.get(id) == Some(&Effect::GetCell)
                && b.input_parameters
                    .get(1)
                    .and_then(|k| s.parameters.value(*k).ok())
                    .and_then(|v| v.as_int().ok())
                    == Some(col)
        })
    };
    let next = find_cell(1)?;
    let last = find_cell(2)?;
    let set = |v| {
        stage.children.iter().copied().find(|id| {
            let b = &graph.behaviors[id];
            effects.get(id) == Some(&Effect::SetCell)
                && b.input_parameters
                    .get(2)
                    .and_then(|k| s.parameters.value(*k).ok())
                    .and_then(|p| p.as_word().ok())
                    == Some(v)
        })
    };
    let disable = set(0)?;
    let enable = set(1)?;
    let edge = |a, b| {
        graph
            .links
            .values()
            .find(|link| link.source_port == Some(a) && link.destination_port == Some(b))
            .map(|link| link.initial_delay)
    };
    let input = |id: u32| get(id)?.input_ports.first().copied();
    let output = |id: u32| get(id)?.output_ports.first().copied();
    if stage.links.len() != 6
        || edge(input(root)?, input(next)?) != Some(0)
        || [(next, last), (last, disable), (disable, off), (enable, on)]
            .into_iter()
            .any(|(a, b)| output(a).zip(input(b)).and_then(|(x, y)| edge(x, y)) != Some(0))
    {
        return None;
    }
    let transition_frames = u16::try_from(edge(output(off)?, input(enable)?)?)
        .ok()
        .filter(|n| *n > 0)?;
    let tables = |id: u32, kind| -> Option<&Behavior> { get(find(id, kind)?) };
    let def = Sectors {
        controller: root,
        selection: get(next)?.target?,
        level: get(disable)?.target?,
        placements: tables(on, Effect::IteratorIf)?.target?,
        groups: tables(on, Effect::GetKeyRow)?.target?,
        convex_bodies: tables(convex, Effect::GetKeyRow)?.target?,
        sphere_bodies: tables(spheres, Effect::GetKeyRow)?.target?,
        convex_mesh: *tables(convex, Effect::Op)?.output_parameters.first()?,
        transition_frames,
    };

    Some(def)
}
