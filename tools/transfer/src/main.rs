//! Offline conversion from a Ballance installation to the current runtime assets.
use ballance_core::{
    Error, Result, Simulation, SimulationConfig,
    input::InputFrame,
    physics::DeltaTime,
    resources::{
        ResourcePack,
        native::{
            ASSEMBLY_VERSION, Archive, AssemblyImage, InertiaImage, Preparation, Prepared,
            SceneEntry, SurfaceImage, VERSION, write_bundle,
        },
        player_hotfix,
    },
    tas_support::{
        BmlCompatibility,
        events::{EventHooks, EventImage},
        prepare_ball_explosions, prepare_play_minion,
        sr_timer::SrTimerVersion,
    },
};
use ballance_runtime::{
    assembly::Assembly,
    effect::Effect,
    machines::{Action, FlowPoint, Image},
    scan,
    signals::Destination,
};
use flate2::{Compression, write::GzEncoder};
use std::{collections::BTreeMap, io, path::Path};
use virtools_runtime::{
    assets::{
        animation::Animation,
        appearance::{Camera, Light, Material, Sprite3d, Texture},
        curve::Curve as ParameterCurve,
        curve3d::{Path as Curve, Waypoint},
        effect_contract::CONTRACTS,
        entity2d::Entity2d,
        frozen::{Initial, ObjectSlot, Presentation, Scene, Schedule, ScheduleSpec, hidden},
        lifecycle::Dependencies,
        parameter::{Parameter, StoredValue, Value},
        scene::SceneResource,
    },
    behavior::Executor,
    media::Sound,
};

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let (root, level, assembly_only, bundle) = match args.as_slice() {
        [root, level] => (root, level, false, None),
        [root, level, flag] if level == "1" && flag == "--assembly" => (root, level, true, None),
        [root, level, flag, destination] if level != "--menu" && flag == "--pack" => (root, level, false, Some(Path::new(destination))),
        _ => return Err(Error(
            "usage: transfer SOURCE_ASSETS LEVEL --pack OUTPUT_DIR | SOURCE_ASSETS LEVEL|--menu > SCENE.json.gz | SOURCE_ASSETS 1 --assembly > ASSEMBLY.json".into(),
        )),
    };
    let level = if level == "--menu" {
        0
    } else {
        let number = level
            .parse()
            .map_err(|error| Error(format!("invalid level: {error}")))?;
        if number == 0 {
            return Err(Error("level must be positive".into()));
        }
        number
    };
    let root = Path::new(root);
    let source = ResourcePack::load(root)?;
    if assembly_only {
        let (_, _, assembly) = capture_startup(&source, root, level, true)?;
        return serde_json::to_writer(
            io::stdout().lock(),
            &assembly_image(&source, level, assembly)?,
        )
        .map_err(|error| Error(error.to_string()));
    }
    let mut archive = transfer(&source, level)?;
    let mut assembly = None;
    if level != 0 {
        let layout = bundle.is_some();
        let (inertia, surfaces, build) = if layout {
            capture_startup(&source, root, level, true)?
        } else {
            capture_startup(&source, root, level, false).unwrap_or_else(|error| {
                eprintln!("transfer: Level_{level:02} physics capture unavailable: {error}");
                (InertiaImage::default(), SurfaceImage::default(), None)
            })
        };
        archive.inertia = inertia;
        archive.surfaces = surfaces;
        if layout {
            assembly = Some(assembly_image(&source, level, build)?);
        }
        eprintln!(
            "transfer: Level_{level:02} precomputed {} inertia entries and {} collision surfaces",
            archive.inertia.len(),
            archive.surfaces.len()
        );
    }
    if let Some(destination) = bundle {
        return write_bundle(destination, archive, assembly);
    }
    let mut output = GzEncoder::new(io::stdout().lock(), Compression::default());
    serde_json::to_writer(&mut output, &archive).map_err(|error| Error(error.to_string()))?;
    output
        .finish()
        .map(|_| ())
        .map_err(|error| Error(error.to_string()))
}

fn assembly_image(
    source: &ResourcePack,
    level: u8,
    mut assembly: Option<Assembly>,
) -> Result<AssemblyImage> {
    let mut assembly = assembly
        .take()
        .ok_or_else(|| Error(format!("missing Level_{level:02} assembly")))?;
    source.resource("Levelinit")?.lower_assembly(&mut assembly);
    let map = format!("Level_{level:02}");
    eprintln!(
        "transfer: {map} assembly: {} batches, {} operations",
        assembly.frames.len(),
        assembly.frames.iter().map(Vec::len).sum::<usize>()
    );
    Ok(AssemblyImage {
        version: ASSEMBLY_VERSION,
        level,
        sources: source
            .entries()
            .filter(|entry| included_in_level(&entry.namespace, &map))
            .map(|entry| (entry.namespace.clone(), entry.sha256.clone()))
            .collect(),
        construction: assembly,
    })
}

fn included_in_level(name: &str, level: &str) -> bool {
    !name.to_ascii_lowercase().starts_with("level_") || name.eq_ignore_ascii_case(level)
}

fn transfer(source: &ResourcePack, level: u8) -> Result<Archive> {
    const MENU_RESOURCES: &[&str] = &[
        "base",
        "Intro",
        "Menu",
        "MenuLevel",
        "Language",
        "AnimTrafo",
        "Gameplay",
        "Levelinit",
        "Balls",
        "Camera",
        "Sound",
    ];
    let scene_name = format!("Level_{level:02}");
    if level == 0 {
        for name in MENU_RESOURCES {
            source.resource(name)?;
        }
    } else {
        source.resource(&scene_name)?;
    }
    let mut entries = BTreeMap::new();
    for entry in source.entries().filter(|entry| {
        if level == 0 {
            MENU_RESOURCES.contains(&entry.namespace.as_str())
        } else {
            included_in_level(&entry.namespace, &scene_name)
        }
    }) {
        let name = &entry.namespace;
        let mut events = events(&entry.scene)?;
        if level == 0 && name == "Menu" {
            events.signals.extend(
                player_hotfix::desktop_level_selection(&entry.scene)?
                    .into_iter()
                    .map(|point| (point, vec!["OnDesktopSelectLevel".into()])),
            );
        }
        entries.insert(
            name.clone(),
            SceneEntry {
                namespace: name.clone(),
                source: entry.path.clone(),
                source_sha256: entry.sha256.clone(),
                scene: capture(&entry.scene, &events)
                    .map_err(|error| Error(format!("{}: {error}", entry.path)))?,
                events,
                variants: BTreeMap::new(),
            },
        );
    }
    let preparations = if level == 0 {
        Preparation::SkipOpening as u8
    } else {
        Preparation::MASK
    };
    for mask in 1..=preparations {
        let mut prepared = source.clone();
        for preparation in Preparation::ALL {
            if mask & preparation as u8 == 0 {
                continue;
            }
            match preparation {
                Preparation::SkipOpening => player_hotfix::skip_opening(&mut prepared)?,
                Preparation::TasStartup => prepare_ball_explosions(&mut prepared)?,
                Preparation::RewritePlayMinion => {
                    prepare_play_minion(&mut prepared)?;
                }
            }
        }
        for entry in prepared
            .entries()
            .filter(|entry| !entry.preparations.is_empty())
        {
            let Some(output) = entries.get_mut(&entry.namespace) else {
                continue;
            };
            let applied = Preparation::ALL
                .into_iter()
                .filter(|preparation| {
                    entry
                        .preparations
                        .iter()
                        .any(|name| name == preparation.description())
                })
                .fold(0, |bits, preparation| bits | preparation as u8);
            if applied != mask {
                continue;
            }
            let removed =
                output.scene.schedule.graph.behaviors.len() - entry.scene.graph.behaviors.len();
            let events = events(&entry.scene)?;
            output.variants.insert(
                applied,
                Prepared {
                    schedule: schedule(&entry.scene, &events)
                        .map_err(|error| Error(format!("{}: {error}", entry.path)))?,
                    events,
                    removed_play_minions: removed,
                },
            );
        }
    }
    Ok(Archive {
        version: VERSION,
        level,
        inertia: InertiaImage::default(),
        surfaces: SurfaceImage::default(),
        scenes: entries.into_values().collect(),
    })
}

fn capture_startup(
    source: &ResourcePack,
    root: &Path,
    level: u8,
    record_assembly: bool,
) -> Result<(InertiaImage, SurfaceImage, Option<Assembly>)> {
    // Startup uses the same Physicalize path to resolve surfaces, instances and
    // local scales as the engine. The cloned pack shares its factor cache.
    let mut pack = source.clone();
    player_hotfix::skip_opening(&mut pack)?;
    pack.enable_surface_capture();
    let mut simulation = Simulation::with_hooks(
        pack.clone(),
        SimulationConfig {
            system: ResourcePack::guest_system(root, b"..")?,
            ..Default::default()
        },
        BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlus034, level)?,
    )?;
    if record_assembly {
        let init = source.resource("Levelinit")?;
        let entry = init.find(b"Levelinit_build", 8)?;
        simulation
            .session()
            .record_assembly("Levelinit", &init, entry);
    }
    let input = InputFrame {
        delta: DeltaTime::from_millis(1000.0 / 60.0).map_err(|error| Error(error.0))?,
        state: Default::default(),
    };
    for _ in 0..4_096 {
        if simulation
            .step(&input)?
            .events
            .iter()
            .any(|event| event.name == "OnCounterActive")
        {
            let assembly = simulation.session().take_assembly();
            return Ok((
                source.captured_inertia(),
                pack.captured_surfaces(),
                assembly,
            ));
        }
    }
    Err(Error("level startup did not reach OnCounterActive".into()))
}

fn events(source: &SceneResource) -> Result<EventImage> {
    let bound = EventHooks::bind(source)?;
    Ok(EventImage {
        level_owner_entry: bound.level_owner_entry,
        signals: bound.points.into_iter().collect(),
    })
}

fn capture(source: &SceneResource, events: &EventImage) -> Result<Scene> {
    let mut presentation = Presentation::default();
    let mut camera_targets = BTreeMap::new();
    let mut lights = BTreeMap::new();
    let mut sprites = BTreeMap::new();
    let mut slots = Vec::with_capacity(source.document.objects.len());
    for (id, object) in source.document.objects.iter().enumerate() {
        let id = id as u32;
        slots.push(ObjectSlot {
            original_id: object.saved_id,
            class: object.class_id,
            name: object.name.clone(),
        });
        if hidden(object) {
            presentation.hidden.insert(id);
        }
        if let Some(value) = Sound::decode(object)? {
            presentation.sounds.insert(id, value);
        }
        if let Some(value) = Entity2d::decode(object)? {
            presentation.overlays.insert(id, value);
        }
        if let Some(value) = Material::decode(object)? {
            presentation.materials.insert(id, value);
        }
        if let Some(value) = Texture::decode(object)? {
            presentation.textures.insert(id, value);
        }
        if let Some(value) = Sprite3d::decode(object)? {
            sprites.insert(id, value);
        }
        if let Some(value) = Camera::decode(object)? {
            presentation.cameras.insert(id, value);
        }
        if let Some(target) = Camera::decode_target(object)? {
            camera_targets.insert(id, target);
        }
        if let Some(value) = Light::decode(object)? {
            lights.insert(id, value);
        }
        match Animation::decode(object) {
            Ok(Some(value)) => {
                presentation.animations.insert(id, Ok(value));
            }
            Err(error) => {
                presentation.animations.insert(id, Err(error.0));
            }
            Ok(None) => (),
        }
        if object.class_id == 43
            && let Some(value) = Curve::decode(object)?
        {
            presentation.paths.insert(id, value);
        }
        if object.class_id == 36
            && let Some(value) = Waypoint::decode(object)?
        {
            presentation.waypoints.insert(id, value);
        }
        if let Some(initial) = source
            .lifecycle
            .descriptors
            .get(&id)
            .and_then(|d| d.initial.as_ref())
        {
            let decoded = Initial::decode(object, initial)
                .unwrap_or_else(|error| Initial::Unavailable(error.0));
            presentation.initial.insert(id, decoded);
        }
    }
    presentation.lights = Some(lights);
    presentation.camera_targets = Some(camera_targets);
    presentation.sprites_3d = Some(sprites);
    let mut parameters = source.parameters.clone();
    for parameter in parameters.entries.values_mut() {
        if let Parameter::Data { value, .. } = parameter {
            freeze_custom(value);
        }
    }
    Ok(Scene {
        slots,
        meshes: source.meshes.clone(),
        entities: source.entities.clone(),
        groups: source.groups.clone(),
        tables: source.tables.clone(),
        parameters,
        schedule: schedule(source, events)?,
        operations: source.operations.clone(),
        descriptors: source
            .lifecycle
            .descriptors
            .iter()
            .map(|(&id, d)| (id, d.flags))
            .collect(),
        settings: source.lifecycle.settings,
        environment: source.lifecycle.environment,
        level: source.lifecycle.level,
        owners: source.owners.clone(),
        attribute_types: source.attribute_types.clone(),
        messages: source.messages.clone(),
        presentation,
    })
}

fn freeze_custom(value: &mut Value) {
    use sha2::{Digest, Sha256};
    let StoredValue::Custom(bytes) = &value.stored else {
        return;
    };
    value.stored = if let Ok(curve) = ParameterCurve::decode(value) {
        StoredValue::Curve(curve.freeze())
    } else if let Ok(policy) = Dependencies::decode(value) {
        StoredValue::LoadPolicy(policy)
    } else {
        StoredValue::Opaque {
            sha256: Sha256::digest(bytes).into(),
            copyable: value.copyable().map_err(|error| error.0),
        }
    };
}

fn schedule(source: &SceneResource, events: &EventImage) -> Result<Schedule> {
    // Validate source hierarchy, port ownership and link boundaries before lowering.
    Executor::new(source, 80_000)?;
    let mut graph = source.graph.clone();
    let kinds: BTreeMap<_, _> = CONTRACTS
        .iter()
        .map(|&(effect, prototype, version)| ((prototype, version), effect))
        .collect();
    let mut actions = BTreeMap::new();
    for (&slot, node) in &mut graph.behaviors {
        if let Some(prototype) = node.prototype.take() {
            let version = node.version.take().unwrap_or(0);
            let effect = kinds.get(&(prototype, version)).ok_or_else(|| {
                Error(format!(
                    "unsupported action at slot {slot}: {prototype:08x?}/{version:x}"
                ))
            })?;
            actions.insert(slot, Action::compile(*effect));
        }
    }
    let Schedule { graph, mut plan } = ScheduleSpec {
        graph,
        actions,
        arithmetic: Vec::new(),
        scans: Vec::new(),
    }
    .expand(
        source.document.objects.len(),
        events.signals.iter().map(|(point, _)| *point).collect(),
    )?;
    for (slot, gain) in music_fades(source, &plan) {
        let action = plan
            .actions
            .iter_mut()
            .find(|(node, _)| *node == slot)
            .unwrap();
        action.1 = Action::MusicFade { gain };
    }
    plan.scans = frame_scans(source, &plan);
    plan.arithmetic_continuations = arithmetic_continuations(source, &plan);
    Ok(Schedule { graph, plan })
}

fn frame_scans(source: &SceneResource, plan: &Image) -> Vec<(u32, scan::Rule)> {
    use virtools_runtime::assets::parameter::{COMP_OPERATOR, FLOAT};

    let actions: BTreeMap<_, _> = plan.actions.iter().copied().collect();
    let outputs: BTreeMap<_, _> = plan
        .publications
        .iter()
        .map(|(slot, out)| (*slot, out))
        .collect();
    let nodes = &source.graph.behaviors;
    let parameters = &source.parameters.entries;
    let alias = |input| match parameters.get(&input)? {
        Parameter::Input {
            source,
            disabled: false,
            ..
        } => *source,
        _ => None,
    };
    let data = |parameter| match parameters.get(&parameter)? {
        Parameter::Data {
            value,
            destinations,
        } => Some((value, destinations)),
        _ => None,
    };
    let target = |actor, output: usize| {
        let [edge] = outputs.get(&actor)?.get(output)?.links.as_slice() else {
            return None;
        };
        edge.destination.filter(|d| edge.delay == 0 && d.input)
    };
    plan.transitions.iter().filter_map(|scope| {
        let name = source.document.objects[scope.slot as usize].name.as_slice();
        if !matches!(name, b"DepthTest" | b"BallManager") {
            return None;
        }
        let children = &plan.activations[scope.ready.clone()];
        let &iter = children.iter().find(|id| actions.get(id) == Some(&Action::Effect(Effect::GroupIterator)))?;
        let [member, _] = nodes[&iter].output_parameters.as_slice() else { return None };
        let [start, step] = nodes[&iter].input_ports.as_slice() else { return None };
        let input = target(iter, 1)?;
        let sample = input.owner;
        let single_input = |d: Destination| {
            nodes[&d.owner].priority == nodes[&iter].priority
                && nodes[&d.owner].input_ports.as_slice() == [d.port]
                && source.graph.links.values().filter(|link| link.destination_port == Some(d.port)).count() == 1
        };
        if !single_input(input) {
            return None;
        }
        let (comparison, condition, respawn) = if name == b"DepthTest" {
            let op = &nodes[&sample];
            let [_, op_a, op_b] = op.local_parameters.as_slice() else { return None };
            let [object, _] = op.input_parameters.as_slice() else { return None };
            let [height] = op.output_parameters.as_slice() else { return None };
            let test = target(sample, 0)?;
            if !single_input(test) {
                return None;
            }
            let comparison = test.owner;
            let [operator, y, limit] = nodes[&comparison].input_parameters.as_slice() else { return None };
            if [data(*op_a)?.0.as_word().ok()?, data(*op_b)?.0.as_word().ok()?] != [0x389f72bd, 0x7aef3482]
                || !data(*member)?.1.contains(&alias(*object)?)
                || alias(*y)? != *height || data(*height)?.0.guid != FLOAT
                || data(alias(*limit)?)?.0.guid != FLOAT
                || data(alias(*operator)?)?.0.guid != COMP_OPERATOR
                || data(alias(*operator)?)?.0.as_word().ok()? != 3
                || actions.get(&target(comparison, 0)?.owner)?.effect() != Effect::Physicalize
            {
                return None;
            }
            (comparison, scan::Condition::BelowDepth { height: *height, limit: *limit }, None)
        } else {
            let [volume, ball, member_hierarchy, ball_hierarchy] = nodes[&sample].input_parameters.as_slice() else { return None };
            let deactivate = target(sample, 0)?;
            if alias(*volume)? != *member
                || source.document.objects[deactivate.owner as usize].name != b"Deactivate Ball"
            {
                return None;
            }
            let respawn = *children.iter().find(|&&slot| {
                source.document.objects[slot as usize].name == b"New Ball"
            })?;
            (sample, scan::Condition::BallIntersection {
                ball: *ball, member_hierarchy: *member_hierarchy, ball_hierarchy: *ball_hierarchy,
            }, Some(respawn))
        };
        let repeats_at = |actor: u32, output: usize, port: u32| {
            outputs.get(&actor).and_then(|out| out.get(output)).is_some_and(|out| {
                matches!(out.links.as_slice(), [edge] if edge.delay == 1 && edge.destination.is_some_and(|d| d.port == port))
            })
        };
        if !repeats_at(iter, 0, *start) || !repeats_at(comparison, 1, *step) {
            return None;
        }
        Some((iter, scan::Rule { comparison, condition, respawn }))
    }).collect()
}

fn arithmetic_continuations(source: &SceneResource, plan: &Image) -> Vec<(u32, u32)> {
    let actions: BTreeMap<_, _> = plan.actions.iter().copied().collect();
    let events: std::collections::BTreeSet<_> = plan.events.iter().copied().collect();
    let parents: BTreeMap<_, _> = plan
        .transitions
        .iter()
        .flat_map(|row| {
            plan.activations[row.ready.clone()]
                .iter()
                .map(|&child| (child, row.slot))
        })
        .collect();
    plan.publications.iter().filter_map(|(slot, outputs)| {
        let [output] = outputs.as_slice() else { return None };
        let [edge] = output.links.as_slice() else { return None };
        let dest = edge.destination?;
        if edge.delay != 0 || !dest.input || *slot == dest.owner
            || parents.get(slot)? != parents.get(&dest.owner)?
            || !actions.get(slot)?.fuses_arithmetic_with(*actions.get(&dest.owner)?)
            || events.contains(&FlowPoint::Output { node: *slot, slot: 0 })
            || events.contains(&FlowPoint::Link(edge.id))
        {
            return None;
        }
        let result = source.graph.behaviors[slot].output_parameters.first()?;
        source.graph.behaviors[&dest.owner].input_parameters.iter().any(|p| {
            p == result || matches!(source.parameters.entries.get(p), Some(Parameter::Input { source: Some(id), .. }) if id == result)
        }).then_some((*slot, dest.owner))
    }).collect()
}

fn music_fades(source: &SceneResource, plan: &Image) -> Vec<(u32, u32)> {
    let actions: BTreeMap<_, _> = plan.actions.iter().copied().collect();
    let publications: BTreeMap<_, _> = plan
        .publications
        .iter()
        .map(|(slot, outputs)| (*slot, outputs.as_slice()))
        .collect();
    let bound = |slot, index, edge| {
        plan.events.contains(&FlowPoint::Output {
            node: slot,
            slot: index,
        }) || plan.events.contains(&FlowPoint::Link(edge))
    };
    plan.transitions.iter().filter_map(|scope| {
        if source.document.objects[scope.slot as usize].name != b"Fade In Music" {
            return None;
        }
        let children = &plan.activations[scope.ready.clone()];
        let &iter = children.iter().find(|slot| actions.get(slot).is_some_and(|a| a.effect()==Effect::GroupIterator))?;
        let [done, step] = publications.get(&iter).copied()? else { return None };
        let [to_next_tick] = done.links.as_slice() else { return None };
        let [to_volume] = step.links.as_slice() else { return None };
        let next_tick = to_next_tick.destination?;
        let volume = to_volume.destination?;
        if to_next_tick.delay != 1 || to_volume.delay != 0 || !volume.input || !next_tick.input
            || actions.get(&volume.owner)?.effect() != Effect::VolumeControl
            || actions.get(&next_tick.owner)?.effect() != Effect::LinearProgression
            || !children.contains(&volume.owner) || !children.contains(&next_tick.owner)
            || bound(iter, 0, to_next_tick.id) || bound(iter, 1, to_volume.id)
        {
            return None;
        }
        let iterator = &source.graph.behaviors[&iter];
        let progression = &source.graph.behaviors[&next_tick.owner];
        let setter = &source.graph.behaviors[&volume.owner];
        let [member, _] = iterator.output_parameters.as_slice() else { return None };
        if !iterator.output_parameters.iter().all(|p| {
            matches!(source.parameters.entries.get(p), Some(Parameter::Data { destinations, .. }) if destinations.is_empty())
                && !source.operations.values().any(|op| op.output == *p)
        }) {
            return None;
        }
        let [setter_out] = publications.get(&volume.owner).copied()? else { return None };
        let [back] = setter_out.links.as_slice() else { return None };
        let back_pin = back.destination?;
        let alias = |input, output| matches!(source.parameters.entries.get(&input),
            Some(Parameter::Input { source: Some(id), .. }) if *id == output);
        let [gain_input] = setter.input_parameters.as_slice() else { return None };
        let gain = *progression.output_parameters.get(1)?;
        if source.operations.values().any(|op| op.output == gain)
            || !matches!(source.parameters.entries.get(&gain), Some(Parameter::Data { value, .. }) if value.guid == virtools_runtime::assets::parameter::FLOAT)
            || children.iter().any(|slot| {
                let rank = source.graph.behaviors[slot].priority;
                rank > iterator.priority || rank > setter.priority
            })
        {
            return None;
        }
        if back.delay != 0 || back_pin.owner != iter || !back_pin.input
            || iterator.input_ports.get(1) != Some(&back_pin.port)
            || progression.input_ports.get(1) != Some(&next_tick.port)
            || setter.input_ports.as_slice() != [volume.port]
            || !alias(setter.target?, *member) || !alias(*gain_input, gain)
            || bound(volume.owner, 0, back.id)
        {
            return None;
        }
        // All updates are in the same scope. Start is supplied by the
        // progression output and Loop In has only the batched volume setter.
        let start_pin = *iterator.input_ports.first()?;
        let [_, loop_out] = publications.get(&next_tick.owner).copied()? else { return None };
        let [start] = loop_out.links.as_slice() else { return None };
        if start.delay != 0 || start.destination.is_none_or(|d| d.port != start_pin) {
            return None;
        }
        for port in [start_pin, back_pin.port, volume.port] {
            if source.graph.links.values().filter(|link| link.destination_port == Some(port)).count() != 1 {
                return None;
            }
        }
        Some((iter, gain))
    }).collect()
}
