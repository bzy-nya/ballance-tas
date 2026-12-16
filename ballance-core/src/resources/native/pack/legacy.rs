//! Upgrade older native packages once, before binding any scene. Map digests
//! always refer to the unmodified bytes of their matching shared catalog.
use super::{Catalog, Directory};
use crate::{Error, Result};
use ballance_runtime::level::placement::{FixtureProgram, MapLayout};
use serde_json::Value;

pub(super) fn compile_fixtures(layout: &mut MapLayout, catalog: &Catalog) -> Result<()> {
    let setup = catalog
        .get("levelinit")
        .ok_or_else(|| Error("missing Levelinit".into()))?
        .scene();
    let table = |name| {
        let id = setup.find(name, 52)?;
        setup
            .tables
            .get(&id)
            .ok_or_else(|| Error("missing legacy fixture table".into()))
    };
    layout.program = Some(FixtureProgram::compile(
        layout,
        table(b"PH_Groups")?,
        table(b"DepthTestGroups")?,
    )?);
    Ok(())
}

pub(super) fn read_directory(bytes: &[u8]) -> Result<Directory> {
    let invalid = |e: serde_json::Error| Error(e.to_string());
    let mut directory: Value = serde_json::from_slice(bytes).map_err(invalid)?;
    let entries = directory
        .get_mut("scenes")
        .and_then(Value::as_array_mut)
        .ok_or_else(|| Error("missing scene list".into()))?;
    for entry in entries {
        let scene = entry
            .get_mut("scene")
            .ok_or_else(|| Error("missing scene data".into()))?;
        if let Some(layout) = scene.get_mut("layout").and_then(Value::as_object_mut) {
            layout.remove("preload_frames");
        }
        let parameters = scene.get_mut("parameters").map(Value::take);
        let entries = parameters.as_ref().and_then(|p| p.get("entries"));
        if let Some(gameplay) = scene.get_mut("gameplay") {
            upgrade(gameplay, entries)?;
        }
        if let Some(variants) = entry.get_mut("variants").and_then(Value::as_object_mut) {
            for variant in variants.values_mut() {
                if let Some(gameplay) = variant.get_mut("gameplay") {
                    upgrade(gameplay, entries)?;
                }
            }
        }
        if let Some(parameters) = parameters {
            entry["scene"]["parameters"] = parameters;
        }
    }
    let mut result: Directory = serde_json::from_value(directory).map_err(invalid)?;
    for entry in &mut result.scenes {
        entry.resolve_particle_defaults();
    }
    Ok(result)
}

fn upgrade(gameplay: &mut Value, parameters: Option<&Value>) -> Result<()> {
    if let Some(point) = gameplay
        .pointer_mut("/mechanism/point_crystal")
        .and_then(Value::as_object_mut)
    {
        point.remove("energy");
    }
    let Some(level) = gameplay.get_mut("level_gameplay") else {
        return Ok(());
    };
    for (path, fields) in [
        ("/events", &["ball", "checkpoint"][..]),
        ("/controls", &["ball", "current_level"][..]),
        ("/ingame/movement", &["ball"][..]),
        (
            "/ingame",
            &["fall", "fall_group", "loss_group", "limit"][..],
        ),
        ("/scoreboard", &["timer", "initial_values"][..]),
    ] {
        if let Some(binding) = level.pointer_mut(path).and_then(Value::as_object_mut) {
            for &field in fields {
                binding.remove(field);
            }
        }
    }
    if let Some(test) = level.pointer_mut("/ingame/ball_loss")
        && let Some(flags) = test.pointer("/condition/ball_intersection")
    {
        let flag = |name: &str| -> Result<bool> {
            let bad = || Error(format!("invalid legacy loss flag {name}"));
            let id = flags[name].as_u64().ok_or_else(bad)?;
            let stored = parameters
                .and_then(|p| p.pointer(&format!("/{id}/Data/value/stored/Bytes")))
                .ok_or_else(bad)?;
            let word: [u8; 4] = serde_json::from_value(stored.clone()).map_err(|_| bad())?;
            Ok(u32::from_le_bytes(word) != 0)
        };
        let member = flag("member_hierarchy")?;
        let ball = flag("ball_hierarchy")?;
        *test = serde_json::json!({"member_hierarchy": member, "ball_hierarchy": ball});
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_loss_flags_come_from_saved_values_and_require_valid_slots() {
        let original = json!({"level_gameplay": {
            "events":{"checkpoint":5,"ball":11,"owner":8},
            "ingame":{"fall_group":3, "ball_loss":{"condition":{"ball_intersection":{
                "member_hierarchy":4, "ball_hierarchy":9
            }}}},
            "scoreboard":{"timer":{"elapsed":10},"initial_values":[1,2],"controller":6}
        }});
        let slots = json!({
            "4":{"Data":{"value":{"stored":{"Bytes":[0,0,0,0]}}}},
            "9":{"Data":{"value":{"stored":{"Bytes":[1,0,0,0]}}}}
        });
        assert!(upgrade(&mut original.clone(), None).is_err());
        let mut game = original;
        upgrade(&mut game, Some(&slots)).unwrap();
        assert_eq!(
            game["level_gameplay"],
            json!({
                "events":{"owner":8},
                "ingame":{"ball_loss":{"member_hierarchy":false, "ball_hierarchy":true}},
                "scoreboard":{"controller":6}
            })
        );
    }
}
