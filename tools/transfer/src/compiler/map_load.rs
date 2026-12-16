//! Compile placement markers and bind the selected map and catalog.
use super::SceneResource;
use ballance_host::binding::Effect;
use ballance_runtime::level::load::MapLoad;
use virtools_runtime::{Error, Result};

/// Lower the four marker passes to final rows and an identity-only allocation plan.
/// Vacant file slots keep the numbering of unrelated meshes and script bindings.
pub fn compile_layout(
    s: &SceneResource,
    setup: &SceneResource,
    scene: &mut ballance_runtime::scene::Scene,
) -> Result<()> {
    use ballance_host::{assets::table::Cell, scene::sort_objects};
    use ballance_runtime::level::placement::{
        FixturePool, FixtureProgram, MapLayout, Placement, Platforms,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use virtools_runtime::query::Query;

    let number = |name: &[u8]| -> Result<u32> {
        name.rsplit(|&b| b == b'_')
            .next()
            .and_then(|value| std::str::from_utf8(value).ok())
            .and_then(|n| n.parse().ok())
            .filter(|&n| n > 0)
            .ok_or_else(|| {
                Error(format!(
                    "invalid numbered map object {}",
                    String::from_utf8_lossy(name)
                ))
            })
    };
    let mut groups = BTreeMap::new();
    for &id in s.groups.keys() {
        let name = &s.objects[id as usize].name;
        if name.starts_with(b"Sector_") && groups.insert(number(name)?, id).is_some() {
            return Err(Error("duplicate sector number".into()));
        }
    }
    if groups.keys().copied().ne(1..=groups.len() as u32) {
        return Err(Error("missing sector group in map".into()));
    }
    let mut recycle: [Vec<u32>; 4] = Default::default();
    let mut fixtures = Vec::new();
    let mut placements = Vec::new();
    let mut sectors = Vec::new();
    let mut by_entity = BTreeMap::new();
    let mut pools = Vec::new();
    let mut markers = BTreeSet::new();
    let catalog = &setup.tables[&setup.find(b"PH_Groups", 52)?];
    for row in &catalog.rows {
        let Some(Cell::String(name)) = row.first() else {
            return Err(Error("invalid fixture group entry".into()));
        };
        let Ok(group) = s.find(name, 23) else {
            continue;
        };
        let members = &s.groups[&group];
        if members.is_empty() {
            continue;
        }
        markers.extend(members.iter().copied());
        pools.push((
            group,
            String::from_utf8(name.clone()).map_err(|_| Error("invalid template name".into()))?,
        ));
    }
    let mut next = s.objects.len() as u32;
    for (sector, group) in groups {
        recycle[0].push(group);
        let mut members = Vec::new();
        for &id in &s.groups[&group] {
            if markers.contains(&id) {
                if by_entity.insert(id, (sector, next)).is_some() {
                    return Err(Error("fixture belongs to multiple sectors".into()));
                }
                members.push(None);
                next += 1;
            } else {
                members.push(Some(id));
            }
        }
        sectors.push(members);
    }
    let entity = |id: u32| {
        s.entities
            .get(&id)
            .ok_or_else(|| Error(format!("missing map entity {id}")))
    };
    let release = |id: u32, parameter: Option<u32>, batch: &mut Vec<u32>| -> Result<()> {
        batch.push(id);
        batch.extend(parameter);
        batch.extend(entity(id)?.current_mesh);
        Ok(())
    };
    for (group, name) in pools {
        let mut counts = vec![0; sectors.len()];
        for &id in &s.groups[&group] {
            let &(sector, attribute) = by_entity
                .get(&id)
                .ok_or_else(|| Error(format!("fixture {name} has no sector")))?;
            counts[sector as usize - 1] += 1;
            placements.push(Placement {
                sector,
                pool: fixtures.len() as u32,
                instance: 0,
                matrix: entity(id)?.world_matrix,
            });
            release(id, Some(attribute), &mut recycle[0])?;
        }
        fixtures.push(FixturePool {
            name,
            capacity: counts.into_iter().max().unwrap_or(0),
        });
    }
    // CKDataArray's sort is unstable. The pool cursor also carries across templates.
    sort_objects(&mut placements, |a, b| a.sector.cmp(&b.sector));
    let cursor = Query::new(setup).behavior(1594)?.output_parameters[1];
    let mut previous = u32::try_from(setup.parameters.value(cursor)?.as_int()?)
        .map_err(|_| Error("invalid fixture cursor".into()))?;
    for (i, pool) in fixtures.iter().enumerate() {
        for row in placements.iter_mut().filter(|row| row.pool as usize == i) {
            previous = if previous < pool.capacity - 1 {
                previous + 1
            } else {
                0
            };
            row.instance = previous;
        }
    }
    let numbered = |members: &[u32]| -> Result<Vec<_>> {
        let mut rows = vec![None; members.len()];
        for &id in members {
            let i = (number(&s.objects[id as usize].name)? - 1) as usize;
            let row = rows
                .get_mut(i)
                .ok_or_else(|| Error("platform number outside table".into()))?;
            if row.replace(entity(id)?.world_matrix).is_some() {
                return Err(Error("duplicate platform number".into()));
            }
        }
        rows.into_iter()
            .map(|m| m.ok_or_else(|| Error("missing platform number".into())))
            .collect()
    };
    let platforms =
        |group: &[u8], checkpoints: bool, batch: &mut Vec<u32>| -> Result<Option<Platforms>> {
            let Ok(g) = s.find(group, 23) else {
                return Ok(None);
            };
            let members = &s.groups[&g];
            let Some(&first) = members.first() else {
                return Ok(None);
            };
            let name = std::str::from_utf8(&s.objects[first as usize].name)
                .map_err(|_| Error("invalid platform template".into()))?;
            let (template, _) = name
                .rsplit_once('_')
                .ok_or_else(|| Error("invalid platform name".into()))?;
            let matrices = if checkpoints {
                numbered(members)?
            } else {
                vec![entity(first)?.world_matrix]
            };
            for &id in members {
                release(id, None, batch)?;
            }
            Ok(Some(Platforms {
                template: template.to_owned(),
                matrices,
            }))
        };
    let checkpoints = platforms(b"PC_Checkpoints", true, &mut recycle[1])?;
    let resets = &s.groups[&s.find(b"PR_Resetpoints", 23)?];
    let respawns = numbered(resets)?;
    for &id in resets {
        release(id, None, &mut recycle[1])?;
    }
    let start = platforms(b"PS_Levelstart", false, &mut recycle[2])?;
    let finish = platforms(b"PE_Levelende", false, &mut recycle[3])?;
    for pool in &fixtures {
        recycle[3].push(s.find(pool.name.as_bytes(), 23)?);
    }

    // A marker can also be present in a collision group (e.g. Level_03).
    // Remove every occurrence while preserving the original traversal order.
    let mut vacant = BTreeSet::new();
    for batch in &mut recycle {
        batch.retain(|&id| vacant.insert(id));
    }
    for &id in &vacant {
        let Some(slot) = scene.slots.get_mut(id as usize) else {
            continue;
        };
        slot.name.clear();
        slot.class = 0;
        scene.meshes.remove(&id);
        scene.entities.remove(&id);
        scene.groups.remove(&id);
        scene.owners.remove(&id);
        scene.descriptors.remove(&id);
        scene.presentation.hidden.remove(&id);
        scene.presentation.initial.remove(&id);
        scene.presentation.deletion_dependencies.remove(&id);
    }
    for members in scene.groups.values_mut() {
        members.retain(|id| !vacant.contains(id));
    }
    let mut layout = MapLayout {
        program: None,
        sectors,
        respawns,
        fixtures,
        placements,
        checkpoints,
        start,
        finish,
        recycle,
    };
    let depth = &setup.tables[&setup.find(b"DepthTestGroups", 52)?];
    layout.program = Some(FixtureProgram::compile(&layout, catalog, depth)?);
    scene.layout = Some(layout);
    Ok(())
}

pub fn level_setup(s: &SceneResource) -> Result<ballance_runtime::scene::Gameplay> {
    use ballance_host::assets::{lifecycle::Dependencies, parameter::StoredValue, table::Cell};
    use ballance_runtime::level::{
        placement::MapPlacements,
        setup::LevelSetup,
        terrain::{FloorGroup, Terrain},
    };
    use virtools_runtime::query::Query;
    let controller = s.find(b"Levelinit_build", 8)?;
    let q = Query::new(s);
    let root = q.graph(controller, b"init Level")?;
    let physics = q.graph(root, b"Phys. Floors")?;
    let node = q.behavior(
        q.unique(
            q.behavior(physics)?
                .children
                .iter()
                .copied()
                .filter(|id| s.graph.behaviors[id].effect() == Some(Effect::Physicalize)),
            "floor body",
        )?,
    )?;
    let template = super::moving_fixture::body_shape(s, node, true)
        .ok_or_else(|| Error("invalid floor body definition".into()))?
        .body;
    let table = &s.tables[&s.find(b"Physicalize_Floors", 52)?];
    let mut floors = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        let [
            Cell::String(name),
            Cell::Float(friction),
            Cell::Float(elasticity),
            Cell::Float(mass),
            Cell::String(group),
            Cell::Parameter(Some(collision)),
        ] = row.as_slice()
        else {
            return Err(Error("invalid floor material row".into()));
        };
        let mut body = template.clone();
        body.friction = *friction;
        body.elasticity = *elasticity;
        body.mass = *mass;
        body.group = String::from_utf8(group.clone())
            .map_err(|_| Error("invalid collision group name".into()))?;
        body.collision = s.parameters.value(*collision)?.boolean()?;
        floors.push(FloorGroup {
            name: name.clone(),
            body,
        });
    }
    let input = |id, slot: usize| {
        q.behavior(id)?
            .input_parameters
            .get(slot)
            .copied()
            .ok_or_else(|| Error("missing terrain parameter".into()))
    };
    let attribute = |id| match s.parameters.value(input(id, 0)?)?.stored {
        StoredValue::Manager { index, .. } if index >= 0 => Ok(index as u32),
        _ => Err(Error("missing terrain attribute type".into())),
    };
    let row = s.parameters.value(input(3311, 0)?)?.as_int()?;
    let resets = &s.tables[&s.find(b"AllLevel", 52)?];
    let Some(Cell::Integer(start_reset)) = usize::try_from(row)
        .ok()
        .and_then(|row| resets.rows.get(row))
        .and_then(|row| row.get(2))
    else {
        return Err(Error("missing first respawn point".into()));
    };
    let terrain = Terrain {
        floors,
        hit_attribute: attribute(3635)?,
        roll_attribute: attribute(3603)?,
        shadow_attribute: attribute(3347)?,
        shadow_value: input(3347, 1)?,
        sky_tint: s
            .parameters
            .value(input(3437, 0)?)?
            .float_values()?
            .try_into()
            .map_err(|_| Error("invalid sky tint".into()))?,
        current_level: q
            .behavior(3322)?
            .target
            .ok_or_else(|| Error("missing live level table".into()))?,
        reset_points: s.find(b"ResetPoints", 52)?,
        start_reset: *start_reset,
    };
    let placements = MapPlacements {
        sector_attribute: attribute(1253)?,
        after_last_sector: *q
            .behavior(1265)?
            .output_parameters
            .first()
            .ok_or_else(|| Error("missing finish sector binding".into()))?,
        table: s.find(b"PH", 52)?,
        groups: s.find(b"PH_Groups", 52)?,
    };
    let map = extract(s, q.graph(controller, b"Load LevelXX")?)
        .ok_or_else(|| Error("invalid map loading resources".into()))?;
    let copy = |node| Dependencies::decode(s.parameters.value(input(node, 0)?)?);
    let fix_cube = super::moving_fixture::body_shape(s, q.behavior(3170)?, false)
        .ok_or_else(|| Error("invalid level anchor body".into()))?
        .body;
    let def = LevelSetup {
        controller,
        map,
        terrain,
        placements,
        fix_cube,
        copy_checkpoint: copy(1629)?,
        copy_fixture: copy(1158)?,
        convex_mesh: q.behavior(2887)?.output_parameters[0],
    };
    Ok(ballance_runtime::scene::Gameplay {
        setup: Some(def.into()),
        references: super::object_refs::extract(s, &mut Default::default()),
        members: super::template_members(s),
        vacant_slots: super::vacant_slots(s),
        ..Default::default()
    })
}

fn extract(s: &SceneResource, root: u32) -> Option<MapLoad> {
    let graph = &s.graph;
    let scope = &graph.behaviors[&root];
    let q = virtools_runtime::query::Query::new(s);
    let node = |id| graph.behaviors.get(&id);
    let output = |id, i: usize| node(id)?.output_ports.get(i).copied();
    let next = |port| q.next(root, port).ok();
    let effect = |id| graph.behaviors.get(&id)?.effect();
    let step = |port, kind| next(port).filter(|&id| effect(id) == Some(kind));
    let [entry] = *scope.input_ports.as_slice() else {
        return None;
    };
    let [end] = *scope.output_ports.as_slice() else {
        return None;
    };
    use Effect::*;
    let selection = step(entry, GetCell)?;
    let index = step(output(selection, 0)?, Op)?;
    let file = step(output(index, 0)?, GetCell)?;
    let path = step(output(file, 0)?, Op)?;
    let load = step(output(path, 0)?, ObjectLoad)?;
    let err = step(output(load, 2)?, Op)?;
    step(output(err, 0)?, Debug)?;
    let group = step(output(load, 0)?, ObjectCreate)?;
    let list = step(output(group, 0)?, CollectionIterator)?;
    let add = step(output(list, 1)?, AddToGroup)?;
    let registry = step(output(list, 0)?, AddRow)?;
    let has = |src, dst| {
        scope.links.iter().any(|id| {
            let e = &graph.links[id];
            e.source_port == Some(src) && e.destination_port == Some(dst)
        })
    };
    if scope.children.len() != 11
        || scope.links.len() != 13
        || !scope
            .links
            .iter()
            .all(|id| graph.links[id].initial_delay == 0)
        || !has(output(add, 0)?, node(list)?.input_ports[1])
        || !has(output(registry, 0)?, end)
    {
        return None;
    }
    let input = |id, i: usize| s.parameters.value(*node(id)?.input_parameters.get(i)?).ok();
    let local = |id, i: usize| s.parameters.value(*node(id)?.local_parameters.get(i)?).ok();
    if input(selection, 0)?.as_int().ok()? != 0
        || input(selection, 1)?.as_int().ok()? != 0
        || input(index, 1)?.as_int().ok()? != 1
        || input(file, 1)?.as_int().ok()? != 0
        || input(group, 0)?.as_word().ok()? != 23
        || input(group, 1)?.string().ok()? != b"All_Level"
        || !local(group, 0)?.boolean().ok()?
        || !local(load, 0)?.boolean().ok()?
        || !(3..=5).all(|i| input(load, i).and_then(|v| v.boolean().ok()) == Some(true))
        || input(registry, 1)?.as_int().ok()? != 1
        || !local(registry, 0)?.boolean().ok()?
    {
        return None;
    }
    Some(MapLoad {
        reset_tables: [
            s.find(b"Checkpoints", 52).ok()?,
            s.find(b"PH_Groups", 52).ok()?,
            s.find(b"ResetPoints", 52).ok()?,
            s.find(b"PH", 52).ok()?,
        ],
        selected_level: node(selection)?.target?,
        catalog: node(file)?.target?,
        loaded_groups: node(registry)?.target?,
        catalog_row: *node(index)?.output_parameters.first()?,
        group: *node(group)?.output_parameters.first()?,
    })
}
