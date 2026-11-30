//! Extract native scene objects, resource bindings and gameplay settings from retail assets.
use ballance_host::binding::Effect;
use std::collections::BTreeMap;
use virtools_runtime::{
    Result,
    assets::{behavior::Graph, scene::SceneResource},
};

pub mod ball;
mod bridge;
pub use bridge::bridge;
mod emitters;
mod extra_life;
pub use extra_life::extra_life;
mod fan;
pub use fan::fan;
mod energy;
pub mod map_load;
mod moving_fixture;
mod swing;
pub use swing::swing;
mod transformation;
pub use transformation::transformation;
mod finish;
pub mod menu_background;
pub use finish::finish;
mod opening;
pub use opening::opening;
pub mod base;
pub mod menu_setup;
mod music;
mod object_refs;
mod pendulum;
mod point;
pub mod sound;
pub use point::point;
mod platform;
pub use moving_fixture::moving_fixture;
pub use pendulum::pendulum;
pub use platform::platform;
mod game_events;
mod ingame;
mod platform_sensors;
mod sectors;
mod weather;

fn source_effects(source: &SceneResource) -> BTreeMap<u32, Effect> {
    source
        .graph
        .behaviors
        .iter()
        .filter_map(|(&id, node)| Some((id, node.effect()?)))
        .collect()
}

/// Object identities released by an offline preparation remain available to the first live copy.
pub(super) fn vacant_slots(source: &SceneResource) -> Vec<u32> {
    source
        .objects
        .iter()
        .enumerate()
        .filter_map(|(i, object)| {
            let id = i as u32;
            let missing = match object.class {
                6 => !source.graph.links.contains_key(&id),
                8 => !source.graph.behaviors.contains_key(&id),
                9 => !source.graph.ports.contains_key(&id),
                _ => false,
            };
            missing.then_some(id)
        })
        .collect()
}
/// Keep template allocation and release order for shared scene objects.
pub fn template_members(source: &SceneResource) -> BTreeMap<u32, Vec<u32>> {
    source
        .graph
        .behaviors
        .iter()
        .map(|(&id, b)| {
            (
                id,
                b.owned_slots()
                    .chain(b.output_parameters.iter().copied())
                    .chain(b.local_parameters.iter().copied())
                    .collect(),
            )
        })
        .collect()
}
/// Bind the common in-game resource to its Rust controllers.
pub fn gameplay(source: &SceneResource) -> Result<ballance_runtime::scene::Gameplay> {
    let mut covered = Default::default();
    let references = object_refs::extract(source, &mut covered);
    let emitters = emitters::extract(source, &mut covered);
    let level = ballance_runtime::level::LevelGameplay {
        events: game_events::extract(source)?
            .ok_or_else(|| virtools_runtime::Error("missing level events".into()))?,
        sectors: sectors::extract(source)?
            .ok_or_else(|| virtools_runtime::Error("missing sector manager".into()))?,
        weather: weather::extract(source)?
            .ok_or_else(|| virtools_runtime::Error("missing weather".into()))?,
        controls: game_events::controls(source)?,
        scoreboard: energy::scoreboard(source)?,
        tutorial: ballance_runtime::level::tutorial::Tutorial {
            controller: source.find(b"Gameplay_Tutorial", 8)?,
            display: energy::display(source, 6743, 6727, 7394, 7374)?,
            sprite: 6678,
        },
        ingame: ingame::bind(source)?,
    };
    Ok(ballance_runtime::scene::Gameplay {
        level_gameplay: Some(level.into()),
        references,
        emitters,
        members: template_members(source),
        vacant_slots: vacant_slots(source),
        ..Default::default()
    })
}
