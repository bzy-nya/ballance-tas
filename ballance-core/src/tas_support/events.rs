//! BML+ game callbacks resolved from authored topology, not file-local numbers.
//! Adapted from a6300084 GameEventHooks and Behavior After (MIT).
use crate::{Error, Result};
use std::collections::BTreeMap;
use virtools_runtime::{
    assets::{
        lifecycle::Dependencies,
        parameter::{BOOL, FLOAT, StoredValue, TIME, Value},
        scene::SceneResource,
    },
    behavior::FlowPoint,
    context::SceneContext,
    host::RuntimeContext,
    query::Query,
};
#[derive(Debug, Default)]
pub struct EventHooks {
    pub points: BTreeMap<FlowPoint, Vec<String>>,
    pub level_owner_entry: Option<u32>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EventImage {
    pub level_owner_entry: Option<u32>,
    pub signals: Vec<(FlowPoint, Vec<String>)>,
}

impl EventImage {
    pub(crate) fn bind(&self, resource: &SceneResource) -> Result<EventHooks> {
        let mut points = BTreeMap::new();
        for (point, events) in &self.signals {
            let valid = match *point {
                FlowPoint::Link(id) => resource.graph.links.contains_key(&id),
                FlowPoint::Output { node, slot } => resource
                    .graph
                    .behaviors
                    .get(&node)
                    .is_some_and(|behavior| slot < behavior.output_ports.len()),
            };
            if !valid
                || events.is_empty()
                || events.iter().any(String::is_empty)
                || points.insert(*point, events.clone()).is_some()
            {
                return Err(Error("invalid native event binding".into()));
            }
        }
        if self
            .level_owner_entry
            .is_some_and(|slot| !resource.graph.behaviors.contains_key(&slot))
        {
            return Err(Error("invalid native level event owner".into()));
        }
        Ok(EventHooks {
            points,
            level_owner_entry: self.level_owner_entry,
        })
    }
}
const BEHAVIOR_LINK: u32 = 6;
const BEHAVIOR: u32 = 8;
const BEHAVIOR_IO: u32 = 9;
const INPUT_PARAMETER: u32 = 2;
const OUTPUT_PARAMETER: u32 = 3;
const LOCAL_PARAMETER: u32 = 45;

fn register_hook_node(scene: &mut SceneContext, resource: &str) -> Result<()> {
    // CreateHookBlock initializes the prototype locals before adding In and Out.
    for (class, name) in [
        (BEHAVIOR, b"HookBlock".as_slice()),
        (LOCAL_PARAMETER, b"Callback"),
        (LOCAL_PARAMETER, b"Argument"),
        (BEHAVIOR_IO, b"In 0"),
        (BEHAVIOR_IO, b"Out 0"),
    ] {
        scene.create(class, name.to_vec(), resource, false)?;
    }
    Ok(())
}

fn register_hook_block(scene: &mut SceneContext, resource: &str) -> Result<()> {
    register_hook_node(scene, resource)?;
    scene.create(BEHAVIOR_LINK, Vec::new(), resource, false)?;
    Ok(())
}

impl EventHooks {
    pub(super) fn register_options_menu(runtime: &RuntimeContext<'_>) -> Result<()> {
        const ENTITY_2D: u32 = 27;
        const DATA_ARRAY: u32 = 52;
        const ENTITY_2D_TYPE: [u32; 2] = [0x181671e3, 0x1bdc1503];
        let mut scene = runtime.scene.borrow_mut();
        let resource = runtime.resource;
        if scene.find(resource, b"Menu_Options", BEHAVIOR).is_err() {
            return Ok(());
        }

        // BMLPlus.dll OnEditScript_Menu_OptionsMenu copies the first button,
        // then inserts its data array row (0x10015e3f and 0x10015eca).
        let source = scene.find(resource, b"M_Options_But_1", ENTITY_2D)?;
        let array = scene.find(resource, b"Menu_Options_ShowHide", DATA_ARRAY)?;
        // CopyObject receives null options and selects COPY defaults
        // (CK2.dll 0x24034d5c–0x24034d81, 0x2401ccbd). CK2_3D registers
        // mask 3 for CK2dEntity at 0x1005f9cc, including its material.
        let dependencies = Dependencies::Custom(BTreeMap::from([(ENTITY_2D, 3)]));
        let copy = scene.copy_objects(&[source], &dependencies, false)?;
        let button = copy.mapping[&source];
        scene.set_name(button, b"M_Options_But_4".to_vec())?;
        let row = scene.insert_table_row(array, Some(3), runtime.parameters)? as i32;
        let table = scene.tables.get_mut(&array).unwrap();
        table.set_cell(row, 0, &Value::object(ENTITY_2D_TYPE, Some(button)), runtime.parameters)?;
        table.set_cell(row, 1, &Value::word(BOOL, 1), runtime.parameters)?;
        scene.save_initial(array, false)?;

        let mut register = |class, names: &[&str]| -> Result<()> {
            for name in names {
                scene.create(class, name.as_bytes().to_vec(), resource, false)?;
            }
            Ok(())
        };
        // Preserve the CK registration order of the selector pins
        // (0x10015fd1–0x10016093), which outlive this script callback.
        register(LOCAL_PARAMETER, &["Pin 5"])?;
        for (name, port) in [("Pin 5", "Out 5"), ("Pin 5", "Out 5"), ("pIn 4", "In 4"), ("pIn 4", "In 4")] {
            register(INPUT_PARAMETER, &[name])?;
            register(BEHAVIOR_IO, &[port])?;
        }

        // CreateBB initializes each prototype's ports and parameters, then
        // enables the target. Interface.dll 0x25386710 and
        // TT_Toolbox_RT.dll 0x10021040 declare the layouts.
        register(BEHAVIOR, &["2D Text"])?;
        register(BEHAVIOR_IO, &["On", "Off", "Exit On", "Exit Off"])?;
        register(INPUT_PARAMETER, &[
            "Font", "Text", "Alignment", "Margins", "Offset", "Paragraph Indentation",
            "Background Material", "Caret Size", "Caret Material",
        ])?;
        register(OUTPUT_PARAMETER, &["Text Extents", "Line Count"])?;
        register(LOCAL_PARAMETER, &["Text Properties"])?;
        register(INPUT_PARAMETER, &["Target"])?;

        register(BEHAVIOR, &["TT PushButton2"])?;
        register(BEHAVIOR_IO, &["On", "Off", "Released", "Roll Over", "Mouse Down"])?;
        register(LOCAL_PARAMETER, &["", ""])?;
        register(INPUT_PARAMETER, &["Target"])?;
        register(LOCAL_PARAMETER, &["Button", "Text"])?;
        // The first five links attach text rendering and the pushbutton.
        // The sixth uses the added graph output (0x100161ee–0x100162b0).
        register(BEHAVIOR_LINK, &[""; 5])?;
        register(BEHAVIOR_IO, &["Button 5 Pressed"])?;
        register(BEHAVIOR_LINK, &[""])?;
        register_hook_node(&mut scene, resource)?;
        // The Mods Menu hook uses two newly registered links
        // (0x10016319 and 0x1001632c).
        for _ in 0..2 {
            scene.create(BEHAVIOR_LINK, Vec::new(), resource, false)?;
        }
        Ok(())
    }

    pub(super) fn register_level_event_blocks(&self, runtime: &RuntimeContext<'_>) -> Result<()> {
        let mut scene = runtime.scene.borrow_mut();
        // OnEditScript_Base_EventHandler installs blocks in this order.
        // Their FlowPoints already execute the callbacks. The CK registry
        // also needs the block, prototype locals, ports and added link.
        // BMLPlus.dll 0x10001c90, 0x10034ed0, 0x10014bfd–0x10015367.
        for event in [
            "OnPreStartMenu",
            "OnPostStartMenu",
            "OnExitGame",
            "OnPreLoadLevel",
            "OnPostLoadLevel",
            "OnStartLevel",
            "OnPreResetLevel",
            "OnPostResetLevel",
            "OnPauseLevel",
            "OnUnpauseLevel",
            "OnPreExitLevel",
            "OnPostExitLevel",
            "OnPreNextLevel",
            "OnPostNextLevel",
            "OnDead",
            "OnPreEndLevel",
            "OnPostEndLevel",
        ] {
            if event == "OnPreEndLevel" {
                // Highscore adds its Out and one link per Activate Script
                // before either End Level hook (0x100152b2–0x100152d8).
                scene.create(BEHAVIOR_IO, b"Out".to_vec(), runtime.resource, false)?;
                for events in self.points.values() {
                    if events.iter().any(|name| name == "OnPostEndLevel") {
                        scene.create(BEHAVIOR_LINK, Vec::new(), runtime.resource, false)?;
                    }
                }
            }
            register_hook_block(&mut scene, runtime.resource)?;
        }
        Ok(())
    }

    pub(super) fn register_gameplay_event_blocks(runtime: &RuntimeContext<'_>) -> Result<()> {
        let mut scene = runtime.scene.borrow_mut();
        // BMLMod::OnLoadScript edits the gameplay scripts in this order.
        // The constructors and links are at 0x1001597e–0x10015a46
        // (navigation), 0x100153ca–0x1001563c (energy), and
        // 0x100157a1–0x1001587e (checkpoints and termination).
        for (script, hooks) in [
            (b"Gameplay_Ingame".as_slice(), 4),
            (b"Gameplay_Energy", 8),
            (b"Gameplay_Events", 4),
        ] {
            if scene.find(runtime.resource, script, BEHAVIOR).is_ok() {
                for _ in 0..hooks {
                    register_hook_block(&mut scene, runtime.resource)?;
                }
                if script == b"Gameplay_Ingame"
                    && scene.find(runtime.resource, b"Fadeout Manager", BEHAVIOR).is_ok()
                {
                    // NewBallType's OnLoadScript (0x1001b24e) registers
                    // these locals even when the custom ball list is empty.
                    // The CreateLocalParameter calls precede its loop.
                    for (name, value) in [
                        (b"Time".as_slice(), Value::word(TIME, 20_000.0f32.to_bits())),
                        (b"Reset", Value::word(BOOL, 1)),
                        (b"False", Value::word(BOOL, 0)),
                    ] {
                        let id = scene.create(LOCAL_PARAMETER, name.to_vec(), runtime.resource, false)?;
                        runtime.parameters.insert(id, value)?;
                    }
                }
            }
        }
        Ok(())
    }

    pub(super) fn register_level_loading_branch(runtime: &RuntimeContext<'_>) -> Result<()> {
        let resource = runtime.resource;
        let mut scene = runtime.scene.borrow_mut();
        if scene.find(resource, b"Levelinit_build", BEHAVIOR).is_err() {
            return Ok(());
        }
        // OnEditScript_Levelinit_build inserts Binary Switch, then builds
        // the custom-map branch and reconnects the authored fallback.
        // BMLPlus.dll 0x10015c64–0x10015cd6, Logics.dll 0x25484650.
        for (class, name) in [
            (BEHAVIOR, "Binary Switch"),
            (BEHAVIOR_IO, "In"),
            (BEHAVIOR_IO, "True"),
            (BEHAVIOR_IO, "False"),
            (INPUT_PARAMETER, "Condition"),
            (BEHAVIOR_LINK, ""),
            (LOCAL_PARAMETER, "Custom Level"),
            (BEHAVIOR_LINK, ""),
        ] {
            let id = scene.create(class, name.as_bytes().to_vec(), resource, false)?;
            if class == LOCAL_PARAMETER {
                runtime.parameters.insert(id, Value::word(BOOL, 0))?;
            }
        }
        Ok(())
    }

    pub(super) fn fix_extra_life_emitter_inputs(runtime: &RuntimeContext<'_>) -> Result<()> {
        const SPHERICAL_PARTICLE_SYSTEM: [u32; 2] = [0x67c88f47, 0x8880721e];
        let source = runtime.scene.borrow().resources[runtime.resource].source.clone();
        let query = Query::new(&source);
        for (&script, behavior) in &source.graph.behaviors {
            // Object Load dispatches scripts in file order. OnEditScript_ExtraLife_Fix
            // registers a local and direct input for each value (0x10016741–0x100167bf).
            if behavior.flags & 2 == 0
                || !matches!(
                    query.name(script)?,
                    b"P_Extra_Life_Particle_Blob Script" | b"P_Extra_Life_Particle_Fizz Script"
                )
            {
                continue;
            }
            let emitter = query.unique(
                query.nodes(script, SPHERICAL_PARTICLE_SYSTEM)?,
                "extra-life particle emitter",
            )?;
            runtime.append_behavior_input(
                script,
                emitter,
                b"Real-Time Mode",
                Value::word(BOOL, 1),
            )?;
            runtime.append_behavior_input(script, emitter, b"DeltaTime", Value::real(FLOAT, 20.0))?;
        }
        Ok(())
    }

    pub fn bind(resource: &SceneResource) -> Result<Self> {
        let q = Query::new(resource);
        let mut hooks = Self::default();
        let root = |name: &[u8]| -> Result<Option<u32>> {
            let ids: Vec<_> = resource
                .owners
                .values()
                .flat_map(|o| o.scripts.iter().copied())
                .filter(|id| q.name(*id).is_ok_and(|n| n == name))
                .collect();
            if ids.is_empty() {
                Ok(None)
            } else {
                q.unique(ids, "game callback script").map(Some)
            }
        };
        let output = |node, slot| -> Result<u32> {
            q.behavior(node)?
                .output_ports
                .get(slot)
                .copied()
                .ok_or_else(|| Error("game hook output outside behavior".into()))
        };
        let next = |graph, node, slot| -> Result<u32> { q.next(graph, output(node, slot)?) };
        let advance = |graph, mut node, count| -> Result<u32> {
            for _ in 0..count {
                node = next(graph, node, 0)?;
            }
            Ok(node)
        };
        let dispatch = |root| -> Result<u32> {
            q.unique(
                q.behavior(root)?.children.iter().copied().filter(|id| {
                    q.behavior(*id).unwrap().prototype == Some([0x1bb23f1d, 0x17ff14b9])
                }),
                "game message dispatcher",
            )
        };
        let child_graph = |root, name: &[u8]| -> Result<u32> {
            q.unique(
                q.behavior(root)?.children.iter().copied().filter(|id| {
                    q.behavior(*id).unwrap().prototype.is_none()
                        && q.name(*id).is_ok_and(|n| n == name)
                }),
                "direct game hook subgraph",
            )
        };
        let message_slot = |node, name: &[u8]| -> Result<usize> {
            let mut matches = vec![];
            for (slot, id) in q.behavior(node)?.input_parameters.iter().enumerate() {
                if let StoredValue::Manager { index, .. } = resource.parameters.value(*id)?.stored
                    && index >= 0
                    && resource
                        .messages
                        .get(index as usize)
                        .is_some_and(|n| n == name)
                {
                    matches.push(slot as u32);
                }
            }
            Ok(q.unique(matches, "game dispatch message")? as usize)
        };
        if let Some(root) = root(b"Event_handler")? {
            hooks.level_owner_entry = Some(root);
            let d = dispatch(root)?;
            let branch = |message: &[u8]| next(root, d, message_slot(d, message)?);
            for (message, event) in [
                (b"Start Menu".as_slice(), "OnPostStartMenu"),
                (b"Load Level", "OnPostLoadLevel"),
                (b"Start Level", "OnStartLevel"),
                (b"Reset Level", "OnPostResetLevel"),
                (b"Pause Level", "OnPauseLevel"),
                (b"Unpause Level", "OnUnpauseLevel"),
                (b"Dead", "OnDead"),
            ] {
                hooks.add(q.complete_path(root, branch(message)?, 0)?, event);
            }
            for (message, count, event) in [
                (b"Start Menu".as_slice(), 0, "OnPreStartMenu"),
                (b"Exit Game", 0, "OnExitGame"),
                (b"Load Level", 2, "OnPreLoadLevel"),
                (b"Exit Level", 4, "OnPreExitLevel"),
                (b"Next Level", 4, "OnPreNextLevel"),
                (b"End Level", 0, "OnPreEndLevel"),
            ] {
                let node = advance(root, branch(message)?, count)?;
                hooks.add(FlowPoint::Link(q.leaving(root, output(node, 0)?)?), event);
            }
            let reset = child_graph(root, b"reset Level")?;
            let first = q.next(reset, q.behavior(reset)?.input_ports[0])?;
            let second = next(reset, first, 0)?;
            hooks.add(
                FlowPoint::Link(q.leaving(reset, output(second, 0)?)?),
                "OnPreResetLevel",
            );
            let delete = q.unique(
                q.nodes(root, [0x53bf75aa, 0x770c7021])?,
                "collision surface cleanup",
            )?;
            let exits = next(root, delete, 0)?;
            for (slot, event) in [(0, "OnPostExitLevel"), (1, "OnPostNextLevel")] {
                let node = next(root, exits, slot)?;
                hooks.add(FlowPoint::Link(q.leaving(root, output(node, 0)?)?), event);
            }
            let highscore = child_graph(root, b"Highscore")?;
            // BML appends a graph Out to every Activate Script in Highscore.
            // The equivalent observation is its actual primitive Out.
            for &node in &q.behavior(highscore)?.children {
                if q.behavior(node)?.prototype == Some([0x4c7e7bc3, 0x0b693155]) {
                    hooks.add(FlowPoint::Output { node, slot: 0 }, "OnPostEndLevel");
                }
            }
        }
        if let Some(root) = root(b"Gameplay_Energy")? {
            let d = dispatch(root)?;
            for (message, event) in [
                (b"Counter active".as_slice(), "OnCounterActive"),
                (b"Counter inactive", "OnCounterInactive"),
            ] {
                hooks.add(
                    FlowPoint::Link(q.leaving(root, output(d, message_slot(d, message)?)?)?),
                    event,
                );
            }
        }
        if let Some(root) = root(b"Gameplay_Events")? {
            for (message, event, after) in [
                (
                    b"Checkpoint reached".as_slice(),
                    "OnPreCheckpointReached",
                    Some("OnPostCheckpointReached"),
                ),
                (b"Game Over", "OnGameOver", None),
                (b"Level_Finish", "OnLevelFinish", None),
            ] {
                let wait=q.unique(q.nodes(root,[0x4587ffee,0x4587ffdd])?.into_iter().filter(|id| {
                    q.behavior(*id).ok().and_then(|b|b.input_parameters.first()).and_then(|p|resource.parameters.value(*p).ok()).is_some_and(|v|matches!(v.stored,StoredValue::Manager{index,..} if index>=0 && resource.messages.get(index as usize).is_some_and(|n|n==message)))
                }),"game event waiter")?;
                let expected = if after.is_some() {
                    b"set Resetpoint".as_slice()
                } else {
                    b"Send Message"
                };
                let successor = q.next_named(root, output(wait, 0)?, expected)?;
                hooks.add(
                    FlowPoint::Link(q.link_to(root, output(wait, 0)?, successor)?),
                    event,
                );
                if let Some(after) = after {
                    hooks.add(q.complete_path(root, successor, 0)?, after);
                }
            }
        }
        Ok(hooks)
    }
    fn add(&mut self, point: FlowPoint, event: &'static str) {
        self.points.entry(point).or_default().push(event.to_owned());
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hooks_resolve_from_current_resources_and_preserve_callback_contracts() {
        let assets = crate::resources::ResourcePack::load(
            &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets"),
        )
        .unwrap();
        let base = EventHooks::bind(&assets.resource("base").unwrap()).unwrap();
        let gameplay = EventHooks::bind(&assets.resource("Gameplay").unwrap()).unwrap();
        let names: std::collections::BTreeSet<_> = base
            .points
            .values()
            .chain(gameplay.points.values())
            .flatten()
            .map(String::as_str)
            .collect();
        for event in [
            "OnStartLevel",
            "OnPreLoadLevel",
            "OnPostStartMenu",
            "OnPauseLevel",
            "OnUnpauseLevel",
            "OnDead",
            "OnCounterActive",
            "OnCounterInactive",
            "OnPreCheckpointReached",
            "OnPostCheckpointReached",
            "OnLevelFinish",
        ] {
            assert!(names.contains(event), "missing {event}");
        }
    }
}
