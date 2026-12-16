//! Time the physics manager and postprocessing on real authored movie inputs.
//! Run with --release: LEVEL TAS START COUNT RUNS [held|lookahead|env-a].
//! Enable the physics-profile feature to report individual component timings.
//! Resource load and startup,
//! scripts, observation capture and trace hashing are outside the phase timer.
#[cfg(feature = "physics-profile")]
use ballance_core::physics::world::profiling;
use ballance_core::{
    Result, Simulation,
    input::InputFrame,
    observation::FrameOutput,
    physics::DeltaTime,
    resources::ResourcePack,
    simulation::{FrameContext, SimulationHooks},
};
use ballance_host::{
    action::FlowPoint,
    host::{Command, RuntimeContext},
};
use ballance_tas::{
    compat::{BmlCompatibility, sr_timer::SrTimerVersion},
    tas::{KeyBindings, KeyboardSemantics, Recording},
};
use sha2::{Digest, Sha256};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::Path,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Default)]
struct Timing {
    enabled: bool,
    start: Option<(Instant, u64)>,
    rows: Vec<(Duration, u64, usize, usize, usize)>,
}
struct Hooks {
    plugin: BmlCompatibility,
    timing: Rc<RefCell<Timing>>,
}
impl SimulationHooks for Hooks {
    fn has_commands(&self) -> bool {
        self.plugin.has_commands()
    }

    fn prepare_resources(&mut self, resources: &mut ResourcePack) -> Result<()> {
        self.plugin.prepare_resources(resources)
    }
    fn after_load(&mut self, r: &RuntimeContext<'_>) -> Result<()> {
        self.plugin.after_load(r)
    }
    fn level_event(
        &mut self,
        event: ballance_host::host::LevelEvent,
        r: &RuntimeContext<'_>,
    ) -> Result<()> {
        self.plugin.level_event(event, r)
    }
    fn flow(&mut self, p: FlowPoint, r: &RuntimeContext<'_>) -> Result<()> {
        self.plugin.flow(p, r)
    }
    fn before_scripts(&mut self, f: FrameContext<'_>) -> Result<()> {
        self.plugin.before_scripts(f)
    }
    fn before_physics(&mut self, f: FrameContext<'_>) -> Result<()> {
        let mut t = self.timing.borrow_mut();
        if t.enabled {
            t.start = Some((Instant::now(), f.physics.progress().psi_steps));
        }
        Ok(())
    }
    fn after_physics(&mut self, f: FrameContext<'_>) -> Result<()> {
        let elapsed = self
            .timing
            .borrow_mut()
            .start
            .take()
            .map(|(start, steps)| (start.elapsed(), f.physics.progress().psi_steps - steps));
        if let Some((elapsed, steps)) = elapsed {
            let bodies = f.physics.bodies().count();
            let active = f
                .physics
                .bodies()
                .filter(|b| !b.fixed && !b.sleeping)
                .count();
            let contacts = f.physics.contacts().count();
            self.timing
                .borrow_mut()
                .rows
                .push((elapsed, steps, bodies, active, contacts));
        }
        self.plugin.after_physics(f)
    }
    fn commands(&mut self) -> Vec<Command> {
        self.plugin.commands()
    }
    fn finish_frame(&mut self, frame: u64, out: &mut FrameOutput) -> Result<()> {
        self.plugin.finish_frame(frame, out)
    }
}
fn summary(rows: &[(Duration, u64, usize, usize, usize)]) -> serde_json::Value {
    let mut times = rows
        .iter()
        .map(|r| r.0.as_secs_f64() * 1e6)
        .collect::<Vec<_>>();
    times.sort_by(f64::total_cmp);
    let us = times.iter().sum::<f64>();
    serde_json::json!({"frames":rows.len(),"phase_total_ms":us/1000.,"phase_mean_us":us/rows.len() as f64,"phase_equivalent_frames_per_second":rows.len() as f64*1e6/us,"phase_median_us":times[times.len()/2],"phase_p95_us":times[times.len()*95/100],"phase_p99_us":times[times.len()*99/100],"mean_us_with_psi":rows.iter().filter(|r|r.1>0).map(|r|r.0.as_secs_f64()*1e6).sum::<f64>()/rows.iter().filter(|r|r.1>0).count().max(1) as f64,"mean_us_without_psi":rows.iter().filter(|r|r.1==0).map(|r|r.0.as_secs_f64()*1e6).sum::<f64>()/rows.iter().filter(|r|r.1==0).count().max(1) as f64,"psi_steps":rows.iter().map(|r|r.1).sum::<u64>(),"frames_with_psi":rows.iter().filter(|r|r.1>0).count(),"bodies_min":rows.iter().map(|r|r.2).min(),"bodies_max":rows.iter().map(|r|r.2).max(),"awake_dynamic_bodies_max":rows.iter().map(|r|r.3).max(),"contacts_max":rows.iter().map(|r|r.4).max()})
}

#[cfg(feature = "physics-profile")]
fn component_summary(
    runs: &[BTreeMap<&'static str, profiling::ComponentTiming>],
) -> BTreeMap<&'static str, serde_json::Value> {
    runs[0]
        .keys()
        .copied()
        .map(|name| {
            let mut times: Vec<_> = runs.iter().map(|run| run[name].total_ms).collect();
            times.sort_unstable_by(f64::total_cmp);
            let median_ms = (times[(times.len() - 1) / 2] + times[times.len() / 2]) / 2.;
            let calls_per_run: Vec<_> = runs.iter().map(|run| run[name].calls).collect();
            (
                name,
                serde_json::json!({"median_total_ms": median_ms, "calls_per_run": calls_per_run}),
            )
        })
        .collect()
}

fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    if cfg!(debug_assertions) {
        return Err("use --release".into());
    }
    let native =
        !cfg!(feature = "virtools") || std::env::args().any(|arg| arg == "--ballance-runtime");
    let args = std::env::args()
        .skip(1)
        .filter(|arg| arg != "--bench" && arg != "--ballance-runtime")
        .collect::<Vec<_>>();
    if !(5..=6).contains(&args.len()) {
        return Err("expected LEVEL TAS START COUNT RUNS [held|lookahead|env-a]".into());
    }
    let input_profile = args.get(5).map(String::as_str).unwrap_or("lookahead");
    let env_a = input_profile == "env-a";
    let semantics = match input_profile {
        "held" | "env-a" => KeyboardSemantics::LegacyHeldOnly,
        "lookahead" => KeyboardSemantics::LookAheadRelease,
        _ => return Err("expected held, lookahead, or env-a".into()),
    };
    let level = args[0]
        .strip_prefix("Level_")
        .ok_or("expected Level_XX")?
        .parse::<u8>()?;
    let start = args[2].parse::<usize>()?;
    let count = args[3].parse::<usize>()?;
    let runs = args[4].parse::<usize>()?;
    if count == 0 || runs == 0 {
        return Err("COUNT and RUNS must be positive".into());
    }
    let (mut pack, mut config) = if native {
        ballance_tas::environment::load_for_headless_runtime(
            Path::new("assets"),
            b"..",
            level,
            ballance_core::runtime::GameplayRuntime::Rules,
        )?
    } else {
        ballance_tas::environment::load(Path::new("assets"), b"..")?
    };
    let timer = if env_a {
        // The native pack already incorporates the player screen-mode preparation.
        if !native {
            ballance_tas::environment::apply_reference_environment(
                &mut pack,
                &mut config,
                Some("A"),
            )?;
        }
        ballance_tas::compat::player_hotfix::skip_opening(&mut pack)?;
        SrTimerVersion::BmlPlus034
    } else {
        SrTimerVersion::BmlPlusA6300084
    };
    let movie = Recording::decode(&std::fs::read(&args[1])?)?;
    let inputs = movie
        .inputs(KeyBindings::default(), semantics)
        .take(start + count)
        .collect::<Vec<_>>();
    if inputs.len() != start + count {
        return Err("input interval exceeds movie".into());
    }
    let input_sha256 = format!("{:x}", Sha256::digest(serde_json::to_vec(&inputs)?));
    let tas_sha256 = format!("{:x}", Sha256::digest(std::fs::read(&args[1])?));
    let executable_sha256 = format!(
        "{:x}",
        Sha256::digest(std::fs::read(std::env::current_exe()?)?)
    );
    let mut results = Vec::new();
    let mut all = Vec::new();
    #[cfg(feature = "physics-profile")]
    let mut component_runs = Vec::with_capacity(runs);
    for _ in 0..runs {
        let timing = Rc::new(RefCell::new(Timing {
            rows: Vec::with_capacity(count),
            ..Default::default()
        }));
        let hooks = Hooks {
            plugin: BmlCompatibility::with_tas_startup(timer, level)?,
            timing: timing.clone(),
        };
        let mut simulation = Simulation::with_hooks(pack.clone(), config.clone(), hooks)?;
        let input = InputFrame {
            delta: DeltaTime::from_hz(264.)?,
            state: Default::default(),
        };
        let mut startup = 0;
        let mut reference_startup = ballance_tas::replay::startup_inputs();
        while !simulation.hooks().plugin.ready() {
            if startup >= 20_000 {
                return Err("startup limit".into());
            }
            if env_a {
                simulation.step(&reference_startup.next().unwrap())?;
            } else {
                simulation.step(&input)?;
            }
            startup += 1;
        }
        for input in &inputs[..start] {
            simulation.step(input)?;
        }
        let body_shapes=simulation.physics_world().bodies().map(|b| {
            use ballance_core::physics::world::Shape;
            let kind=match &b.shape {Shape::Sphere(_)=>"sphere",Shape::TriangleMesh(_)=>"mesh",Shape::Convex(_)=>"convex",Shape::Compound(_)=>"compound"};
            let triangles=match &b.shape {Shape::TriangleMesh(m)|Shape::Convex(m)=>m.triangle_count(),_=>0};
            (b.id,serde_json::json!({"kind":kind,"triangles":triangles,"fixed":b.fixed,"sleeping":b.sleeping,"position":b.position,"name":simulation.runtime_state().scene().borrow().object(b.id).map(|o|o.name.clone()).unwrap_or_default(),"vertices":match &b.shape {Shape::TriangleMesh(m)|Shape::Convex(m)=>m.vertices.len(),_=>0}}))
        }).collect::<BTreeMap<_,_>>();
        let initial_contacts = simulation
            .physics_world()
            .contacts()
            .map(|c| (c.key.a, c.key.b, c.key.feature))
            .collect::<Vec<_>>();
        timing.borrow_mut().enabled = true;
        #[cfg(feature = "physics-profile")]
        profiling::start();
        let host = Instant::now();
        let mut hash = Sha256::new();
        let mut buffer = Vec::new();
        for input in &inputs[start..] {
            let observation = simulation.step(input)?;
            buffer.clear();
            serde_json::to_writer(&mut buffer, observation)?;
            hash.update(&buffer);
        }
        let host_ms = host.elapsed().as_secs_f64() * 1000.;
        let mut result = summary(&timing.borrow().rows);
        #[cfg(feature = "physics-profile")]
        {
            let components = profiling::finish();
            result["component_timings"] = serde_json::to_value(&components)?;
            component_runs.push(components);
        }
        result["host_ms_including_scripts_and_hashing"] = host_ms.into();
        result["startup_frames"] = startup.into();
        result["runtime_identity_sha256"] = format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(simulation.identity())?)
        )
        .into();
        result["observation_sha256"] = format!("{:x}", hash.finalize()).into();
        result["initial_body_shapes"] = serde_json::to_value(body_shapes)?;
        result["initial_contacts"] = serde_json::to_value(initial_contacts)?;
        all.extend_from_slice(&timing.borrow().rows);
        results.push(result);
    }
    let output = serde_json::json!({"runtime":if native {"ballance-runtime"} else {"virtools"},"level":args[0],"tas":args[1],"start":start,"count":count,"runs":results,"aggregate":summary(&all),"target_phase_frames_per_second":200_000,"environment":env_a.then_some("A"),"input_semantics":format!("{semantics:?}"),"input_sha256":input_sha256,"tas_sha256":tas_sha256,"executable_sha256":executable_sha256,"scope":"Full LevelHost physics manager postprocess, including callbacks and scene pose synchronization. Per-frame monotonic timer overhead included; scripts, compatibility after_physics, observation/hash and startup excluded. Equivalent phase throughput is not whole-simulation throughput."});
    #[cfg(feature = "physics-profile")]
    let output = {
        let mut output = output;
        output["component_summary"] = serde_json::to_value(component_summary(&component_runs))?;
        output
    };
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}
