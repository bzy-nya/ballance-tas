//! Offline conversion from a Ballance installation to the current runtime assets.
mod level_values;
mod media;
use ballance_core::{
    Error, Result, Simulation, SimulationConfig,
    input::InputFrame,
    physics::DeltaTime,
    resources::{
        Preparation, ResourcePack,
        native::{
            Archive, InertiaImage, MenuLayout, Prepared, SceneEntry, SurfaceImage, VERSION,
            write_bundle, write_menu_pack,
        },
        player_hotfix,
    },
    tas_support::{
        BmlCompatibility, prepare_ball_explosions, prepare_play_minion, sr_timer::SrTimerVersion,
    },
};
use ballance_host::assets::scene::ObjectSlot;
use ballance_runtime::scene::{Gameplay, Scene};
use std::{collections::BTreeMap, path::Path};
use virtools_runtime::assets::scene::SceneResource;

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if let [root, flag, directory] = args.as_slice()
        && flag == "--resources"
    {
        return media::pack_resources(Path::new(root), Path::new(directory));
    }
    let (root, level, destination) = match args.as_slice() {
        [root, flag, directory] if flag == "--menu" => (Path::new(root), 0, Path::new(directory)),
        [root, number, flag, directory] if flag == "--pack" => {
            let level = number.parse::<u8>().ok().filter(|&n| n > 0)
                .ok_or_else(|| Error(format!("invalid level: {number}")))?;
            (Path::new(root), level, Path::new(directory))
        }
        _ => return Err(Error("usage: transfer SOURCE_ASSETS LEVEL --pack OUTPUT_DIR | SOURCE_ASSETS --menu OUTPUT_DIR | SOURCE_ASSETS --resources OUTPUT_DIR".into())),
    };
    let source = ResourcePack::load(root)?;
    let mut archive = transfer(&source, level)?;
    if level == 0 {
        return write_menu_pack(destination, archive, MenuLayout::default());
    }
    let (inertia, surfaces) = capture_startup(&source, root, level)?;
    archive.inertia = inertia;
    archive.surfaces = surfaces;
    eprintln!(
        "transfer: Level_{level:02} precomputed {} inertia entries and {} collision surfaces",
        archive.inertia.len(),
        archive.surfaces.len()
    );
    write_bundle(destination, archive)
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
        entries.insert(
            name.clone(),
            SceneEntry {
                namespace: name.clone(),
                source: entry.path.clone(),
                source_sha256: entry.sha256.clone(),
                scene: capture(name, entry.original()?, source)
                    .map_err(|error| Error(format!("{}: {error}", entry.path)))?,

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
            let removed = source
                .original_resource(&entry.namespace)?
                .graph
                .behaviors
                .len()
                .checked_sub(entry.original()?.graph.behaviors.len())
                .ok_or_else(|| Error("preparation added unexpected script objects".into()))?;
            output.variants.insert(
                applied,
                Prepared {
                    gameplay: gameplay(&entry.namespace, entry.original()?)
                        .map_err(|error| Error(format!("{}: {error}", entry.path)))?,

                    removed_play_minions: removed,
                },
            );
        }
    }
    for entry in entries.values_mut() {
        level_values::reduce(entry)?;
        if entry.scene.gameplay.menu_background.is_some() {
            compile_backdrop(&mut entry.scene)?;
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

/// Compute the release permutation on the fully bound native menu, including
/// structured parameter members. The headless player needs only the numbering.
fn compile_backdrop(scene: &mut Scene) -> Result<()> {
    use ballance_host::{
        assets::lifecycle::Dependencies,
        scene::{LoadPolicy, SceneContext, parameters::ParameterGraph},
    };
    let native = scene.clone().load()?;
    let mut context = SceneContext::default();
    let key = "MenuLevel";
    context.load_with_policy(
        key,
        native.scene().clone(),
        None,
        LoadPolicy {
            dynamic: true,
            ..Default::default()
        },
    )?;
    context.bind_structured_parameters(key, &ParameterGraph::indexed())?;
    let background = std::sync::Arc::make_mut(scene.gameplay.menu_background.as_mut().unwrap());
    let owner = context.resolve(key, background.group)?;
    let first = context
        .objects()
        .map(|o| o.id)
        .min()
        .ok_or_else(|| Error("empty menu background".into()))?;
    let order = context.deletion_order(owner, &Dependencies::Full)?;
    if order.len() != context.objects().count() {
        return Err(Error(
            "menu background has objects outside its owner".into(),
        ));
    }
    background.release_order = order.into_iter().map(|id| id - first).collect();
    Ok(())
}

fn capture_startup(
    source: &ResourcePack,
    root: &Path,
    level: u8,
) -> Result<(InertiaImage, SurfaceImage)> {
    // Startup uses the same Physicalize path to resolve surfaces, instances and
    // local scales as the engine. The cloned pack shares its factor cache.
    let mut pack = source.clone();
    player_hotfix::skip_opening(&mut pack)?;
    pack.enable_surface_capture();
    let slot = format!("Level_{level:02}");
    if cloudfall_level(&slot, pack.original_resource(&slot)?.as_ref()) {
        // This temporary clone is stepped only to capture collision surfaces.
        // It has no renderer for the script's Set FOV operation. Keep the
        // original scene intact for layout compilation and CK allocation.
        pack.prepare_original(&slot, "Cloudfall surface capture", |scene| {
            let flight = scene
                .objects
                .iter()
                .position(|o| o.class == 8 && o.name == b"Cloudfall Flight");
            if let Some(index) = flight
                && let Some(script) = scene.graph.behaviors.get_mut(&(index as u32))
            {
                script.links.clear();
            }
            Ok(())
        })?;
    }
    let mut simulation = Simulation::with_hooks(
        pack.clone(),
        SimulationConfig {
            system: ResourcePack::guest_system(root, b"..")?,
            ..Default::default()
        },
        BmlCompatibility::with_level_startup(SrTimerVersion::BmlPlus034, level)?,
    )?;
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
            return Ok((source.captured_inertia(), pack.captured_surfaces()));
        }
    }
    Err(Error("level startup did not reach OnCounterActive".into()))
}

fn capture(name: &str, source: &SceneResource, resources: &ResourcePack) -> Result<Scene> {
    let gameplay = gameplay(name, source)?;
    let entries: std::collections::BTreeSet<_> = source
        .owners
        .values()
        .flat_map(|owner| owner.scripts.iter().copied())
        .collect();
    let mut slots = Vec::with_capacity(source.objects.len());
    for (id, object) in source.objects.iter().enumerate() {
        let id = id as u32;
        // Anonymous reservations preserve the order of live object allocation.
        let private = matches!(object.class, 6 | 9)
            || (object.class == 8 && !entries.contains(&id))
            || source.operations.contains_key(&id);
        slots.push(ObjectSlot {
            class: if private { 0 } else { object.class },
            name: if private {
                Vec::new()
            } else {
                object.name.clone()
            },
        });
    }
    let mut scene = Scene {
        slots,
        meshes: source.meshes.clone(),
        entities: source.entities.clone(),
        groups: source.groups.clone(),
        tables: source.tables.clone(),
        parameters: source.parameters.clone(),
        structures: source.structures.clone(),
        layout: None,
        gameplay,
        descriptors: source.lifecycle.descriptors.clone(),
        settings: source.lifecycle.settings,
        environment: source.lifecycle.environment,
        level: source.lifecycle.level,
        owners: source.owners.clone(),
        attribute_types: source.attribute_types.clone(),
        messages: source.messages.clone(),
        presentation: source.presentation.clone(),
    };
    if cloudfall_level(name, source) {
        // Leave the allocation slots in place for CK ordering. The branch's
        // native controller handles the gate instead of scheduling the graph.
        for slot in &mut scene.slots {
            if slot.class == 8 {
                slot.class = 0;
                slot.name.clear();
            }
        }
        for owner in scene.owners.values_mut() {
            owner.scripts.clear();
        }
    }
    if name.to_ascii_lowercase().starts_with("level_") {
        ballance_transfer::compiler::map_load::compile_layout(
            source,
            resources.original_resource("Levelinit")?.as_ref(),
            &mut scene,
        )?;
    }
    Ok(scene)
}

// Only the Cloudfall Flight tower layouts have a native replacement in
// PlayState. Leave the rejection of all other unknown scripts intact.
fn cloudfall_level(name: &str, source: &SceneResource) -> bool {
    name.starts_with("Level_")
        && source
            .objects
            .iter()
            .any(|o| o.class == 8 && o.name == b"Cloudfall Flight")
        && source
            .objects
            .iter()
            .any(|o| o.class == 41 && o.name == b"HT_Observatory")
        && source
            .objects
            .iter()
            .any(|o| o.class == 41 && o.name == b"HT_IV_NeedleLaunch")
}

fn gameplay(name: &str, source: &SceneResource) -> Result<Gameplay> {
    if cloudfall_level(name, source) {
        return Ok(Gameplay::default());
    }
    use ballance_transfer::compiler;
    if source.graph.behaviors.is_empty()
        && source.operations.is_empty()
        && !source.objects.iter().any(|o| matches!(o.class, 6 | 8 | 9))
    {
        return Ok(Gameplay::default());
    }
    if name == "Levelinit" {
        return compiler::map_load::level_setup(source).map_err(Into::into);
    }
    if name == "base" {
        return compiler::base::gameplay(source).map_err(Into::into);
    }
    if name == "Gameplay" {
        return compiler::gameplay(source).map_err(Into::into);
    }
    match name {
        "PC_TwoFlames" | "PS_FourFlames" => {
            compiler::platform(source, name == "PC_TwoFlames").map_err(Into::into)
        }
        "Menu" => compiler::menu_setup::extract(source).map_err(Into::into),
        "Sound" => compiler::sound::extract(source).map_err(Into::into),
        "Balls" => compiler::ball::extract(source).map_err(Into::into),
        "AnimTrafo" => compiler::transformation(source).map_err(Into::into),
        "MenuLevel" => compiler::menu_background::extract(source).map_err(Into::into),
        "PE_Balloon" => compiler::finish(source).map_err(Into::into),
        "Intro" => compiler::opening(source).map_err(Into::into),
        "P_Modul_26" => compiler::pendulum(source).map_err(Into::into),
        "P_Extra_Life" => compiler::extra_life(source).map_err(Into::into),
        "P_Extra_Point" => compiler::point(source).map_err(Into::into),
        "P_Modul_18" => compiler::fan(source).map_err(Into::into),
        "P_Modul_29" => compiler::bridge(source).map_err(Into::into),
        "P_Modul_08" => compiler::swing(source).map_err(Into::into),
        "P_Modul_01" | "P_Modul_03" | "P_Modul_17" | "P_Modul_19" | "P_Modul_25" | "P_Modul_30"
        | "P_Modul_34" | "P_Modul_37" | "P_Modul_41" => {
            compiler::moving_fixture(source).map_err(Into::into)
        }
        _ => Err(Error(format!("no native gameplay defined for {name}"))),
    }
}
