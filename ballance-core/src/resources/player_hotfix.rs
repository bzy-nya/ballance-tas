//! Explicit Player compatibility transformations, applied before simulation.
use crate::{
    Error, Result,
    resources::{Preparation::SkipOpening, ResourcePack},
};
use ballance_host::assets::{
    parameter::{Parameter, StoredValue},
    query::Query,
    scene::SceneResource,
    table::Cell,
};

/// Keep the authored gameplay initialization, but hand it the desktop
/// player's selection before the entry scene starts running.
pub(crate) fn start_selected_level(pack: &mut ResourcePack, level: u8) -> Result<()> {
    skip_opening(pack)?;
    pack.prepare("base", "Desktop player level entry", |scene| {
        if let Some(parameter) = scene.game_bindings().startup_message {
            set_message_parameter(scene, parameter, b"Load Level")
        } else {
            let node = message_node(scene, b"Default Level", b"Start Menu")?;
            replace_message(scene, node, b"Load Level")
        }
    })?;
    pack.prepare("Gameplay", "Desktop player level selection", |scene| {
        let query = Query::new(scene);
        let id = query.unique(
            scene
                .tables
                .keys()
                .copied()
                .filter(|&id| query.name(id).is_ok_and(|name| name == b"CurrentLevel")),
            "CurrentLevel table",
        )?;
        let table = scene.tables.get_mut(&id).unwrap();
        let column = table.columns.iter().position(|c| c.name == b"Level ID");
        let Some(Cell::Integer(selected)) =
            column.and_then(|column| table.rows.first_mut()?.get_mut(column))
        else {
            return Err(Error("Missing CurrentLevel selection".into()));
        };
        *selected = i32::from(level);
        Ok(())
    })?;
    pack.resources.remove("intro");
    pack.resources.remove("menulevel");
    Ok(())
}

const CHOOSE_LEVEL: &[u8] = b"Load Level";
const LEVEL_PICKERS: [&[u8]; 2] = [b"Menu_Start", b"Menu_Zone"];

pub(crate) fn desktop_level_selection(
    scene: &SceneResource,
) -> Result<Vec<ballance_host::action::FlowPoint>> {
    LEVEL_PICKERS
        .into_iter()
        .map(|script| {
            let node = message_node(scene, script, b"Desktop Select Level")?;
            Ok(ballance_host::action::FlowPoint::Output { node, slot: 0 })
        })
        .collect()
}

pub(crate) fn redirect_menu_selection(pack: &mut ResourcePack) -> Result<()> {
    pack.prepare("Menu", "Desktop menu level selection", |scene| {
        for script in LEVEL_PICKERS {
            let node = message_node(scene, script, CHOOSE_LEVEL)?;
            replace_message(scene, node, b"Desktop Select Level")?;
        }
        Ok(())
    })
}

fn message_node(scene: &SceneResource, script: &[u8], message: &[u8]) -> Result<u32> {
    let query = Query::new(scene);
    let root = query.script(script)?;
    let has_message = |node| {
        matches!(
            query.input_source(node, 0)
                .and_then(|id| scene.parameters.value(id))
                .map(|value| &value.stored),
            Ok(StoredValue::Manager { index, .. }) if
                scene.messages.get(*index as usize).is_some_and(|name| name == message)
        )
    };
    query.unique(
        scene
            .actions(ballance_host::binding::Effect::SendMessage, Some(root))
            .map(|(node, _)| node)
            .filter(|&node| has_message(node)),
        "desktop message",
    )
}

fn replace_message(scene: &mut SceneResource, node: u32, to: &[u8]) -> Result<()> {
    let parameter = Query::new(scene).input_source(node, 0)?;
    set_message_parameter(scene, parameter, to)
}
fn set_message_parameter(scene: &mut SceneResource, parameter: u32, to: &[u8]) -> Result<()> {
    let target = scene
        .messages
        .iter()
        .position(|name| name == to)
        .unwrap_or_else(|| {
            let index = scene.messages.len();
            scene.messages.push(to.to_vec());
            index
        });
    let Some(Parameter::Data { value, .. }) = scene.parameters.entries.get_mut(&parameter) else {
        return Err(Error("Missing desktop message parameter".into()));
    };
    let StoredValue::Manager { index, .. } = &mut value.stored else {
        return Err(Error("Invalid desktop message parameter".into()));
    };
    *index = target as i32;
    Ok(())
}

/// Player 0.3.3's SkipOpening option bypasses the intro graphs and their cleanup
/// and delay. It does not fast-forward them. Resolve the two original edges by
/// hierarchy and ports; no saved node numbers or resource revisions are used.
/// Audited against the archived Env_A Player executable (SkipOpening enabled).
pub fn skip_opening(pack: &mut ResourcePack) -> Result<()> {
    #[cfg(feature = "ballance-runtime")]
    if pack.use_native_preparation(SkipOpening)?.is_some() {
        return Ok(());
    }
    #[cfg(feature = "virtools")]
    return pack.prepare_original("base", SkipOpening.description(), prepare_skip_opening);
    #[cfg(not(feature = "virtools"))]
    Err(Error("missing native opening configuration".into()))
}

#[cfg(feature = "virtools")]
fn prepare_skip_opening(scene: &mut virtools_runtime::assets::scene::SceneResource) -> Result<()> {
    let q = virtools_runtime::query::Query::new(scene);
    let root = q.script(b"Default Level")?;
    let child = |name: &[u8]| {
        q.unique(
            q.behavior(root)?
                .children
                .iter()
                .copied()
                .filter(|id| q.name(*id).is_ok_and(|n| n == name)),
            &format!("Default Level child {}", String::from_utf8_lossy(name)),
        )
    };
    let intro = child(b"Intro Start")?;
    let end = child(b"Intro Ende")?;
    let loading = child(b"Main Loading")?;
    let preload = child(b"Preload Sound")?;
    let sync = child(b"Synch to Screen")?;
    let port = |node, input| -> Result<u32> {
        let b = q.behavior(node)?;
        let ports = if input {
            &b.input_ports
        } else {
            &b.output_ports
        };
        ports
            .first()
            .copied()
            .ok_or_else(|| Error("Player SkipOpening: missing control port".into()))
    };
    let intro_edge = q.link_to(root, port(sync, false)?, intro)?;
    let activate = q.next_named(root, port(end, false)?, b"Activate Script")?;
    if q.behavior(activate)?.prototype != Some([0x4c7e7bc3, 0x0b693155]) {
        return Err(Error(
            "Player SkipOpening: expected Activate Script prototype".into(),
        ));
    }
    let destination = Some(port(activate, true)?);
    let wait = q.next_named(root, port(preload, false)?, b"Wait For All")?;
    let preload_edge = q.link_to(root, port(preload, false)?, wait)?;
    let loading_input = port(loading, true)?;
    scene
        .graph
        .links
        .get_mut(&intro_edge)
        .unwrap()
        .destination_port = Some(loading_input);
    scene
        .graph
        .links
        .get_mut(&preload_edge)
        .unwrap()
        .destination_port = destination;
    Ok(())
}
