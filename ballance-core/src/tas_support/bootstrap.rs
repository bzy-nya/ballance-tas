//! TASSupport's resource edits, menu autoload and one-tick physics-clock reset.
use super::*;
use virtools_runtime::{
    assets::parameter::Value,
    context::SceneContext,
    host::Command,
    query::Query,
    session::{Message, Recipient},
};

pub fn prepare_ball_explosions(resources: &mut ResourcePack) -> Result<()> {
    use crate::resources::native::Preparation::TasStartup;
    if resources.use_native_preparation(TasStartup)?.is_some() {
        return Ok(());
    }
    if !resources
        .entries()
        .any(|resource| resource.namespace.eq_ignore_ascii_case("Balls"))
    {
        return Ok(());
    }
    resources.prepare("Balls", TasStartup.description(), |scene| {
        for name in [
            b"Ball_Explosion_Wood".as_slice(),
            b"Ball_Explosion_Paper",
            b"Ball_Explosion_Stone",
        ] {
            let query = Query::new(scene);
            let root = query.script(name)?;
            let script = query.behavior(root)?;
            let [entry] = script.input_ports.as_slice() else {
                return Err(Error("expected one ball explosion script input".into()));
            };
            let position = query.behavior(query.next_named(root, *entry, b"Set Position")?)?;
            if position.prototype != Some([0xe456e78a, 0x456789aa]) {
                return Err(Error(
                    "expected ball explosion Set Position prototype".into(),
                ));
            }
            let disconnected: Vec<_> = script
                .links
                .iter()
                .copied()
                .filter(|id| {
                    let link = &scene.graph.links[id];
                    link.source_port
                        .is_some_and(|port| position.output_ports.contains(&port))
                        || link
                            .destination_port
                            .is_some_and(|port| position.input_ports.contains(&port))
                })
                .collect();
            // DeleteBB redirects both ends of each incident link to a detached
            // Nop. The fragment physicalization never receives an activation.
            for id in disconnected {
                let link = scene.graph.links.get_mut(&id).unwrap();
                link.source_port = None;
                link.destination_port = None;
            }
        }
        Ok(())
    })
}

const DEFAULT_LOAD_ACTIONS: [LoadAction; 5] = [
    LoadAction::SelectLevel,
    LoadAction::RequestLevelLoad,
    LoadAction::PlayMenuLoadSound,
    LoadAction::HideBlackScreen,
    LoadAction::ExitMainMenu,
];

fn object(scene: &SceneContext, name: &[u8], class: u32) -> Result<u32> {
    let ids: Vec<_> = scene
        .objects()
        .filter(|object| {
            object.name == name && virtools_runtime::value::is_child_class(object.class, class)
        })
        .map(|object| object.id)
        .collect();
    match ids.as_slice() {
        [id] => Ok(*id),
        _ => Err(Error(format!(
            "expected one plugin object {}",
            String::from_utf8_lossy(name)
        ))),
    }
}

pub(super) fn send(kind: &[u8], target: u32) -> Command {
    Command::Send(Message {
        kind: kind.to_vec(),
        sender: None,
        recipient: Recipient::Single(target),
        values: vec![],
    })
}

pub(super) fn register_bml_on_load(runtime: &RuntimeContext<'_>) -> Result<()> {
    const PARAMETER_IN: u32 = 2;
    const PARAMETER_OUT: u32 = 3;
    const BEHAVIOR: u32 = 8;
    const PORT: u32 = 9;
    const MATERIAL: u32 = 30;
    const TEXTURE: u32 = 31;
    const LOCAL: u32 = 45;

    let mut scene = runtime.scene.borrow_mut();
    // ExecuteBB::Init (BMLPlus.dll 0x10035c50) attaches callable helpers to
    // Level_Init. The Rust host implements their operations directly, but
    // these objects also occupy CK IDs used by the script dispatcher.
    if scene
        .find(runtime.resource, b"Level_Init", BEHAVIOR)
        .is_err()
    {
        return Ok(());
    }
    let register = |scene: &mut SceneContext, class, names: &[&str]| -> Result<()> {
        for name in names {
            scene.create(class, name.as_bytes().into(), runtime.resource, false)?;
        }
        Ok(())
    };

    // The physicalize prototype (Physics_RT.dll 0x10002130) initially has
    // one convex input. The ball and concave builders invoke SettingsEdited
    // (0x100355f3–0x10035609 and 0x1003574e–0x10035764) before wiring their
    // geometry. The callback destroys the old input with default CK flags.
    let geometries: [(&[&str], &[&str]); 3] = [
        (&[], &["Mesh"]),
        (
            &["ball position 1", "ball radius 1"],
            &["Ball Position", "Ball Radius"],
        ),
        (&["concave 1"], &["Mesh"]),
    ];
    for (replacement_inputs, sources) in geometries {
        register(&mut scene, BEHAVIOR, &["Physicalize"])?;
        register(
            &mut scene,
            PORT,
            &["Physicalize", "Unphysicalize", "Out1", "Out2"],
        )?;
        register(
            &mut scene,
            PARAMETER_IN,
            &[
                "Fixed ?",
                "Friction",
                "Elasticity",
                "Mass",
                "Collision Group",
                "Start Frozen",
                "Enable Collision",
                "Automatic Calculate Mass Center",
                "Linear Speed Dampening",
                "Rot Speed Dampening",
                "Collision Surface",
            ],
        )?;
        let convex = scene.create(PARAMETER_IN, b"Convex".to_vec(), runtime.resource, false)?;
        register(
            &mut scene,
            LOCAL,
            &[
                "Convex Count",
                "Ball Count",
                "Concave Count",
                "Shift Mass Center",
            ],
        )?;
        register(&mut scene, PARAMETER_IN, &["Target"])?;
        register(
            &mut scene,
            LOCAL,
            &[
                "Target",
                "Fixed",
                "Friction",
                "Elasticity",
                "Mass",
                "Collision Group",
                "Start Frozen",
                "Enable Collision",
                "Calculate Mass Center",
                "Linear Speed Damp",
                "Rot Speed Damp",
                "Collision Surface",
            ],
        )?;
        if !replacement_inputs.is_empty() {
            scene.delete(&[convex].into());
            register(&mut scene, PARAMETER_IN, replacement_inputs)?;
        }
        register(&mut scene, LOCAL, sources)?;
    }

    // CKBehavior::InitFromPrototype registers ports, input parameters,
    // output parameters, then locals. CreateBB calls UseTarget afterward
    // for the three targeted helpers below.
    for (name, ports, inputs, outputs, locals, targets, sources) in [
        (
            "Object Load",
            &["Load", "Unload", "Loaded", "Unloaded", "Failed"][..],
            &[
                "File",
                "Master Object Name",
                "Filter Class",
                "Add To Current Scene",
                "Reuse Meshes",
                "Reuse Materials/Textures",
            ][..],
            &["Loaded Objects", "Master Object"][..],
            &["Dynamic"][..],
            &[][..],
            &[
                "File",
                "Master Name",
                "Filter",
                "Add to Scene",
                "Reuse Mesh",
                "Reuse Material",
            ][..],
        ),
        (
            "Physics Impulse",
            &["In", "Out"][..],
            &[
                "Position",
                "Referential",
                "Direction",
                "Direction Ref",
                "Impulse",
            ][..],
            &[][..],
            &["2 pos instead of dir ?", "Constant Force ?"][..],
            &["Target"][..],
            &[
                "Target",
                "Position",
                "PosRef",
                "Direction",
                "DirRef",
                "Impulse",
            ][..],
        ),
        (
            "SetPhysicsForce",
            &["Create", "Destroy", "Out1", "Out2"][..],
            &[
                "Position",
                "Pos Referential",
                "Direction",
                "Direction Ref",
                "Force Value",
            ][..],
            &[][..],
            &["IVP_Handle"][..],
            &["Target"][..],
            &[
                "Target",
                "Position",
                "Pos Referential",
                "Direction",
                "Direction Ref",
                "Force Value",
            ][..],
        ),
        (
            "Physics WakeUp",
            &["In", "Out"][..],
            &[][..],
            &[][..],
            &[][..],
            &["Target"][..],
            &["Target"][..],
        ),
    ] {
        register(&mut scene, BEHAVIOR, &[name])?;
        for (class, names) in [
            (PORT, ports),
            (PARAMETER_IN, inputs),
            (PARAMETER_OUT, outputs),
            (LOCAL, locals),
            (PARAMETER_IN, targets),
            (LOCAL, sources),
        ] {
            register(&mut scene, class, names)?;
        }
    }

    // Immediately after ExecuteBB and config initialization, InitGUI calls
    // Bui::InitTextures and Bui::InitMaterials (0x10014566, 0x1001456e).
    register(
        &mut scene,
        TEXTURE,
        &[
            "TEX_Button_Deselect",
            "TEX_Button_Select",
            "TEX_Button_Special",
            "TEX_Font_1",
        ],
    )?;
    register(
        &mut scene,
        MATERIAL,
        &[
            "MAT_Button_Up",
            "MAT_Button_Over",
            "MAT_Button_Inactive",
            "MAT_Keys_Highlight",
        ],
    )?;
    Ok(())
}

impl BmlCompatibility {
    pub(super) fn register_tas_link_endpoint(&mut self, runtime: &RuntimeContext<'_>) -> Result<()> {
        let resource = runtime.resource.split('#').next().unwrap_or("");
        if !self.tas_startup
            || self.tas_link_endpoint_registered
            || !resource.eq_ignore_ascii_case("Balls")
        {
            return Ok(());
        }
        // TASSupport::OnLoadScript calls DeleteBB for the three explosion scripts.
        // BMLPlus.dll 0x10036f11 creates one detached, non-dynamic behavior for
        // the first redirected link. InitFromGuid at 0x10036f27 constructs its
        // two ports from the Logics.dll Nop prototype. The disconnected graph
        // links carry the equivalent flow in Rust.
        let mut scene = runtime.scene.borrow_mut();
        scene.create(8, b"Nop".to_vec(), runtime.resource, false)?;
        scene.create(9, b"In 0".to_vec(), runtime.resource, false)?;
        scene.create(9, b"Out 0".to_vec(), runtime.resource, false)?;
        self.tas_link_endpoint_registered = true;
        Ok(())
    }

    pub(super) fn plugin_process(&mut self, frame: FrameContext<'_>) -> Result<()> {
        let FrameContext {
            input,
            scene,
            parameters: p,
            physics,
        } = frame;
        if self.load_at.is_some_and(|tick| self.tick >= tick) {
            self.load_at = None;
            let selected = self
                .selected_level
                .ok_or_else(|| Error("missing requested original level".into()))?;
            let mut scene = scene.borrow_mut();
            let actions = self.load_actions.take();
            for &action in actions.as_deref().unwrap_or(&DEFAULT_LOAD_ACTIONS) {
                match action {
                    LoadAction::SelectLevel => {
                        let current = object(&scene, b"CurrentLevel", 52)?;
                        let table = scene
                            .tables
                            .get_mut(&current)
                            .ok_or_else(|| Error("CurrentLevel is not a data array".into()))?;
                        let columns: Vec<_> = table
                            .columns
                            .iter()
                            .enumerate()
                            .filter(|(_, column)| column.name == b"Level ID")
                            .map(|(i, _)| i)
                            .collect();
                        let [column] = columns.as_slice() else {
                            return Err(Error("ambiguous level ID column".into()));
                        };
                        if !table.set_cell(
                            0,
                            *column as i32,
                            &Value::integer(i32::from(selected)),
                            p,
                        )? {
                            return Err(Error("CurrentLevel has no selection row".into()));
                        }
                    }
                    LoadAction::RequestLevelLoad => {
                        let owner = self
                            .level_owner
                            .ok_or_else(|| Error("game event handler has no level owner".into()))?;
                        self.commands.push(send(b"Load Level", owner));
                    }
                    LoadAction::PlayMenuLoadSound => {
                        let sound = object(&scene, b"All_Sound", 23)?;
                        self.commands.push(send(b"Menu_Load", sound));
                    }
                    LoadAction::HideBlackScreen => {
                        let black = object(&scene, b"M_BlackScreen", 27)?;
                        scene.object_mut(black)?.hidden = true;
                    }
                    LoadAction::ExitMainMenu => {
                        let menu = object(&scene, b"Menu_Main", 8)?;
                        let o = scene.object(menu)?;
                        let resource = &scene.resources[&o.resource];
                        let query = Query::new(&resource.source);
                        let exit = query.unique(
                            query
                                .behavior(o.local)?
                                .children
                                .iter()
                                .copied()
                                .filter(|id| {
                                    query.name(*id).is_ok_and(|name| name == b"Exit")
                                        && query.behavior(*id).is_ok_and(|behavior| {
                                            behavior.input_ports.len() == 1
                                                && behavior.output_ports.is_empty()
                                        })
                                }),
                            "Menu_Main exit",
                        )?;
                        self.commands.push(Command::ActivateInput {
                            behavior: resource.mapping[exit as usize],
                            slot: 0,
                        });
                    }
                }
            }
        }
        if std::mem::take(&mut self.restore_menu_movement_phase) {
            // Env_A initializes and removes the 51 ball fragments in the menu.
            // In the retail captures the empty world enters playback with four
            // checks left and the movement RNG advanced 21 times from seed 1.
            // The first-load clock reset preserves this state.
            physics.set_movement_schedule(4, 3_560_118_427);
        }
        if self.clock_reset_at.is_some_and(|tick| self.tick >= tick) {
            self.clock_reset_at = None;
            let delta = DeltaTime::from_millis(input.delta_millis()).map_err(physics_error)?;
            physics.reset_simulation_clock(delta);
        }
        self.tick = self
            .tick
            .checked_add(1)
            .ok_or_else(|| Error("manager tick overflow".into()))?;
        Ok(())
    }
}
