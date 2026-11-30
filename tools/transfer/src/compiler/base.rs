use super::SceneResource;
use ballance_host::assets::lifecycle::Dependencies;
use ballance_runtime::game::Base;
use ballance_runtime::game::diagnostics::{DebugLabel, Diagnostics};
use virtools_runtime::{Error, Result};

fn extract(s: &SceneResource) -> Result<Base> {
    let load = s.find(b"Loading_Manager", 8)?;
    let get = |id, index: usize| {
        let parameter = s
            .graph
            .behaviors
            .get(&id)
            .and_then(|b| b.input_parameters.get(index))
            .ok_or_else(|| Error("missing loading setting".into()))?;
        s.parameters.value(*parameter)
    };
    let input_policy = |id| Dependencies::decode(get(id, 1)?);
    let color = |index| {
        get(5226, index)?
            .float_values()?
            .try_into()
            .map_err(|_| Error("invalid loading bar color".into()))
    };
    let dependencies = input_policy(23)?;
    if input_policy(107)? != dependencies || input_policy(4761)? != dependencies {
        return Err(Error("inconsistent resource group policies".into()));
    }
    let owner = *s
        .owners
        .iter()
        .find(|(_, o)| o.scripts.contains(&load))
        .ok_or_else(|| Error("missing loading owner".into()))?
        .0;
    let label = |id| -> Result<DebugLabel> {
        let size = s
            .graph
            .behaviors
            .get(&id)
            .and_then(|node| node.local_parameters.get(4))
            .ok_or_else(|| Error("missing debug label size".into()))?;
        let vector = |value: &ballance_host::assets::parameter::Value| {
            value
                .float_values()?
                .try_into()
                .map_err(|_| Error("invalid debug label coordinates".into()))
        };
        Ok(DebugLabel {
            position: vector(get(id, 0)?)?,
            size: vector(s.parameters.value(*size)?)?,
        })
    };
    let q = virtools_runtime::query::Query::new(s);
    let controller = s.find(b"Default Level", 8)?;
    let startup = ballance_runtime::game::startup::Startup {
        controller,
        show_intro: q.next(controller, q.behavior(1659)?.output_ports[0])? == 1753,
        message: 1662,
        init: s.find(b"Level_Init", 8)?,
        events: s.find(b"Event_handler", 8)?,
        database_tables: q
            .behavior(1057)?
            .input_parameters
            .iter()
            .map(|id| {
                s.parameters
                    .value(*id)?
                    .object_id()?
                    .ok_or_else(|| Error("missing database table".into()))
            })
            .collect::<Result<_>>()?,
    };
    let flow = ballance_runtime::game::flow::GameFlow {
        fade_curve: get(4281, 3)?.clone().into_curve()?,
        level_fog: [
            get(4536, 0)?.clone(),
            get(4536, 1)?.clone(),
            get(4536, 2)?.clone(),
            get(4536, 3)?.clone(),
            get(4536, 4)?.clone(),
        ],
        gravity: get(2240, 0)?
            .float_values()?
            .try_into()
            .map_err(|_| Error("invalid level gravity".into()))?,
        remove_group: Dependencies::decode(get(3185, 1)?)?,
        remove_template: Dependencies::decode(get(2646, 1)?)?,
        ball_attribute: match &get(2616, 0)?.stored {
            ballance_host::assets::parameter::StoredValue::Manager { index, .. } => *index as u32,
            _ => return Err(Error("invalid ball attribute".into())),
        },
    };
    let base = Base {
        startup,
        flow,
        owner,
        load,
        unload_all: s.find(b"Delete_All_Loaded_NMO", 8)?,
        unload_group: s.find(b"Delete_Loaded_NMO", 8)?,
        unload_batch: s.find(b"Delete_LoadID", 8)?,
        show_progress: s.find(b"Loading_Screen", 8)?,
        load_request: s.find(b"Loading_Parameter", 52)?,
        unload_request: s.find(b"Loading_Del_Parameter", 52)?,
        registry: s.find(b"RegisterNMO", 52)?,
        dependencies,
        progress_sprite: s.find(b"Ladebalken", 27)?,
        progress_material: s.find(b"Ladebalken", 30)?,
        progress_parts: get(5243, 0)?.float()?,
        progress_height: get(5183, 1)?.float()?,
        progress_colors: [color(0)?, color(1)?],
        diagnostics: Diagnostics {
            controller: s.find(b"Debug_Info", 8)?,
            settings: s.find(b"GameSettings", 52)?,
            labels: [
                label(5414)?,
                label(5472)?,
                label(5682)?,
                label(5893)?,
                label(5986)?,
            ],
            color: get(5414, 1)?
                .float_values()?
                .try_into()
                .map_err(|_| Error("invalid debug text color".into()))?,
            font_size: get(5414, 3)?.as_int()?,
        },
    };
    Ok(base)
}

pub fn gameplay(s: &SceneResource) -> Result<ballance_runtime::scene::Gameplay> {
    let base = extract(s)?;
    Ok(ballance_runtime::scene::Gameplay {
        base: Some(base.into()),
        references: super::object_refs::extract(s, &mut Default::default()),
        members: super::template_members(s),
        vacant_slots: super::vacant_slots(s),
        ..Default::default()
    })
}
