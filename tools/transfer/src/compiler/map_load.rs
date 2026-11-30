//! Bind the selected map, its catalog row and the group which owns the imported objects.
use super::SceneResource;
use ballance_host::binding::Effect;
use ballance_runtime::level::load::MapLoad;
use virtools_runtime::{Error, Result};

pub fn layout(
    s: &SceneResource,
    setup: &SceneResource,
) -> Result<ballance_runtime::level::placement::MapLayout> {
    use ballance_host::assets::table::Cell;
    use ballance_runtime::level::placement::FixturePool;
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
    let mut sectors = std::collections::BTreeMap::new();
    for &id in s.groups.keys() {
        let name = &s.objects[id as usize].name;
        if name.starts_with(b"Sector_") && sectors.insert(number(name)?, id).is_some() {
            return Err(Error("duplicate sector number".into()));
        }
    }
    if sectors.keys().copied().ne(1..=sectors.len() as u32) {
        return Err(Error("missing sector group in map".into()));
    }
    let group = s.find(b"PR_Resetpoints", 23)?;
    let respawns = s.groups[&group]
        .iter()
        .map(|&id| Ok((id, number(&s.objects[id as usize].name)? - 1)))
        .collect::<Result<_>>()?;
    let sectors_by_object: std::collections::BTreeMap<_, _> = sectors
        .iter()
        .flat_map(|(&sector, id)| s.groups[id].iter().map(move |&entity| (entity, sector)))
        .collect();
    let catalog = &setup.tables[&setup.find(b"PH_Groups", 52)?];
    let mut fixtures = Vec::new();
    for row in &catalog.rows {
        let Some(Cell::String(name)) = row.first() else {
            return Err(Error("invalid fixture catalog".into()));
        };
        let Ok(group) = s.find(name, 23) else {
            continue;
        };
        let mut counts = vec![0u32; sectors.len()];
        let mut markers = Vec::new();
        for &entity in &s.groups[&group] {
            let Some(&sector) = sectors_by_object.get(&entity) else {
                return Err(Error(format!(
                    "fixture {} has no sector",
                    String::from_utf8_lossy(&s.objects[entity as usize].name)
                )));
            };
            counts[(sector - 1) as usize] += 1;
            markers.push((entity, sector));
        }
        if !markers.is_empty() {
            fixtures.push(FixturePool {
                name: String::from_utf8(name.clone())
                    .map_err(|_| Error("invalid template name".into()))?,
                capacity: counts.into_iter().max().unwrap_or(0),
                markers,
            });
        }
    }
    Ok(ballance_runtime::level::placement::MapLayout {
        sectors: sectors.into_values().collect(),
        respawns,
        fixtures,
    })
}

pub fn level_setup(s: &SceneResource) -> Result<ballance_runtime::scene::Gameplay> {
    use ballance_host::assets::{lifecycle::Dependencies, parameter::StoredValue, table::Cell};
    use ballance_runtime::level::{
        placement::{MapPlacements, RespawnMarkers},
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
    let respawns = RespawnMarkers {
        table: s.find(b"ResetPoints", 52)?,
        release: Dependencies::decode(s.parameters.value(input(2052, 1)?)?)?,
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
        release_sector: Dependencies::decode(s.parameters.value(input(1301, 1)?)?)?,
        release_marker: Dependencies::decode(s.parameters.value(input(1339, 1)?)?)?,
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
        respawns,
        fix_cube,
        copy_checkpoint: copy(1629)?,
        copy_fixture: copy(1158)?,
        release_group: Dependencies::decode(s.parameters.value(input(1540, 1)?)?)?,
        convex_mesh: q.behavior(2887)?.output_parameters[0],
        initial_fixture_index: usize::try_from(
            s.parameters
                .value(q.behavior(1594)?.output_parameters[1])?
                .as_int()?,
        )
        .map_err(|_| Error("invalid fixture pool cursor".into()))?,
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
