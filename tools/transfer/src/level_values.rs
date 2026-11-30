//! Reduce the original level controllers to the values used by their Rust implementations.
use ballance_core::{Error, Result, resources::native::SceneEntry};
use ballance_host::{
    assets::{
        parameter::{Parameter, StoredValue, Value},
        scene::Initial,
        table::{Cell, Table},
    },
    rigid_body::CollisionShape,
};
use ballance_runtime::{
    level::checks::Condition,
    scene::{Gameplay, object_refs::Startup},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// Visit mutable state and resource bindings. Object IDs, timing constants, curves
/// and copy-allocation reservations belong to separate parts of the archive.
fn level_bindings(g: &mut Gameplay, mut visit: impl FnMut(&mut u32)) {
    macro_rules! slots {
        ($owner:expr, $($field:ident),+ $(,)?) => {
            $(visit(&mut $owner.$field);)+
        };
    }
    for refs in g.references.values_mut() {
        for r in &mut refs.objects {
            visit(&mut r.output);
        }
        if let Some(ball) = &mut refs.ball {
            visit(&mut ball.level_table);
            visit(&mut ball.output);
            for r in &mut ball.objects {
                visit(&mut r.output);
            }
        }
        if let Some(Startup::Gameplay {
            settings,
            god_mode,
            debug_mode,
            interface,
        }) = &mut refs.startup
        {
            for slot in [settings, god_mode, debug_mode] {
                visit(slot);
            }
            for r in interface {
                visit(&mut r.output);
            }
        }
    }
    if let Some(base) = &mut g.base {
        visit(&mut Arc::make_mut(base).startup.message);
    }
    if let Some(setup) = &mut g.setup {
        let s = Arc::make_mut(setup);
        slots!(
            s.map,
            selected_level,
            catalog,
            loaded_groups,
            catalog_row,
            group
        );
        slots!(s.terrain, shadow_value, current_level);
        visit(&mut s.placements.after_last_sector);
        visit(&mut s.convex_mesh);
        if let CollisionShape::Mesh {
            convex, concave, ..
        } = &mut s.fix_cube.shape
        {
            convex.iter_mut().chain(concave).for_each(&mut visit);
        }
    }
    let Some(level) = &mut g.level_gameplay else {
        return;
    };
    let l = Arc::make_mut(level);
    slots!(
        l.events,
        checkpoints,
        reset_points,
        checkpoint,
        disable_pause,
        was_paused,
        god_mode,
        level_manager,
        sounds,
        balls,
        ball,
        camera_frame,
        camera,
        cloud
    );
    slots!(
        l.sectors,
        selection,
        level,
        placements,
        groups,
        convex_bodies,
        sphere_bodies,
        convex_mesh
    );
    slots!(
        l.weather,
        current_level,
        levels,
        materials,
        options,
        cloud_reference,
        sounds
    );
    let controls = &mut l.controls;
    controls
        .keys
        .iter_mut()
        .chain(&mut controls.camera_turn)
        .for_each(&mut visit);
    slots!(
        controls,
        keyboard,
        ball_types,
        ball,
        options,
        game_settings,
        force,
        freeze
    );
    let play = &mut l.ingame;
    slots!(play, fall_group, loss_group, limit, ball_frame);
    let movement = Arc::make_mut(&mut play.movement);
    movement.keys.iter_mut().for_each(&mut visit);
    slots!(
        movement,
        ball,
        camera,
        strength,
        lift_enabled,
        lift_strength,
        lift_sample
    );
    for check in [&mut play.fall, &mut play.ball_loss] {
        for slot in [&mut check.group, &mut check.cursor, &mut check.member] {
            visit(slot);
        }
        match &mut check.condition {
            Condition::BelowDepth { height, limit } => {
                visit(height);
                visit(limit);
            }
            Condition::BallIntersection {
                ball,
                member_hierarchy,
                ball_hierarchy,
            } => {
                for slot in [ball, member_hierarchy, ball_hierarchy] {
                    visit(slot);
                }
            }
        }
    }
    let score = &mut l.scoreboard;
    score.initial_values.iter_mut().for_each(&mut visit);
    slots!(
        score,
        life_group,
        icon_sprite,
        end_sprite,
        point_sprite,
        point_material
    );
    slots!(score.timer, elapsed, deadline, interval, points);
    visit(&mut l.tutorial.sprite);
    for text in [&mut l.tutorial.display, &mut score.display] {
        slots!(
            text,
            sprite,
            sample,
            glyph_table,
            font_texture,
            font_handle,
            flags
        );
        text.style
            .iter_mut()
            .chain(&mut text.extents)
            .for_each(&mut visit);
    }
}

fn visit_entry(entry: &mut SceneEntry, mut visit: impl FnMut(&mut u32)) {
    level_bindings(&mut entry.scene.gameplay, &mut visit);
    for v in entry.variants.values_mut() {
        level_bindings(&mut v.gameplay, &mut visit);
    }
}

fn table_values(t: &Table) -> impl Iterator<Item = u32> + '_ {
    t.rows.iter().flatten().filter_map(|c| match *c {
        Cell::Parameter(id) | Cell::Object(id) => id,
        _ => None,
    })
}

pub fn reduce(entry: &mut SceneEntry) -> Result<()> {
    if !matches!(entry.namespace.as_str(), "Levelinit" | "Gameplay" | "base") {
        return Ok(());
    }
    let mut values = std::mem::take(&mut entry.scene.parameters.entries);
    let s = &entry.scene;
    let mut keep: BTreeSet<_> = s
        .owners
        .values()
        .flat_map(|o| o.attributes.iter().filter_map(|a| a.parameter))
        .chain(s.tables.values().flat_map(table_values))
        .chain(
            s.presentation
                .initial
                .values()
                .filter_map(|v| {
                    if let Initial::Table(t) = v {
                        Some(t)
                    } else {
                        None
                    }
                })
                .flat_map(table_values),
        )
        .chain(s.structures.keys().copied())
        .chain(s.groups.values().flatten().copied())
        .filter(|id| values.contains_key(id))
        .collect();
    // Bind each controller directly to a stored value at export time. An
    // unbound optional input supplies its type's default, as it did on read.
    let mut inputs = BTreeSet::new();
    visit_entry(entry, |id| {
        inputs.insert(*id);
    });
    let mut bindings = BTreeMap::new();
    for id in inputs {
        let mut slot = id;
        let mut seen = BTreeSet::new();
        while let Some(Parameter::Input { source, guid, .. }) = values.get(&slot) {
            if !seen.insert(slot) {
                return Err(Error(format!("cyclic level value {id}")));
            }
            if let Some(source) = source {
                slot = *source;
            } else {
                let value = Value::zero(*guid).map_err(|e| Error(e.0))?;
                values.insert(
                    slot,
                    Parameter::Data {
                        value,
                        destinations: Vec::new(),
                    },
                );
                break;
            }
        }
        if !values.contains_key(&slot) {
            return Err(Error(format!(
                "missing {} level value {slot}",
                entry.namespace
            )));
        }
        keep.insert(slot);
        bindings.insert(id, slot);
    }
    // A named object binding or a HUD write can feed a persistent value.
    // Redirect the writer to that storage rather than retaining its old output.
    let mut writers = BTreeMap::new();
    for &id in &keep {
        let Some(Parameter::Data { destinations, .. }) = values.get(&id) else {
            continue;
        };
        let mut live = destinations.iter().copied().filter(|d| keep.contains(d));
        if let Some(target) = live.next() {
            if live.next().is_some() {
                return Err(Error(format!(
                    "ambiguous native level value {}:{id}",
                    entry.namespace
                )));
            }
            writers.insert(id, target);
        }
    }
    for storage in bindings.values_mut() {
        let mut seen = BTreeSet::new();
        while let Some(&next) = writers.get(storage) {
            if !seen.insert(*storage) {
                return Err(Error(format!(
                    "cyclic native storage {}:{storage}",
                    entry.namespace
                )));
            }
            *storage = next;
        }
    }
    visit_entry(entry, |id| *id = bindings[id]);
    keep.retain(|id| !writers.contains_key(id));
    let mut pending: Vec<_> = keep.iter().copied().collect();
    while let Some(id) = pending.pop() {
        if let Some(Parameter::Data { value, .. }) = values.get(&id) {
            let refs = match &value.stored {
                StoredValue::Object(id) => std::slice::from_ref(id),
                StoredValue::Objects(ids) => ids.as_slice(),
                _ => &[],
            };
            for &child in refs.iter().flatten() {
                if values.contains_key(&child) && keep.insert(child) {
                    pending.push(child);
                }
            }
        }
    }
    values.retain(|id, p| {
        if !keep.contains(id) {
            let slot = &mut entry.scene.slots[*id as usize];
            slot.class = 0;
            slot.name.clear();
            return false;
        }
        if let Parameter::Data { destinations, .. } = p {
            destinations.clear();
        }
        true
    });
    entry.scene.parameters.entries = values;
    Ok(())
}
