//! Trace the ordinary authored startup and optionally TASSupport level loading.
use ballance_core::{
    Result, Simulation,
    input::InputFrame,
    observation::Observation,
    physics::DeltaTime,
    simulation::{FrameContext, SimulationHooks},
};
use ballance_tas::compat::{BmlCompatibility, sr_timer::SrTimerVersion};
use virtools_runtime::{
    behavior::FlowPoint,
    host::{Command, RuntimeContext},
};
struct Trace {
    plugin: BmlCompatibility,
    outputs: std::collections::VecDeque<String>,
}
impl SimulationHooks for Trace {
    fn after_load(&mut self, r: &RuntimeContext<'_>) -> Result<()> {
        eprintln!("loaded {}", r.resource);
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
        if let FlowPoint::Output { node, slot } = p {
            let scene = r.scene.borrow();
            let source = &scene.resources[r.resource].source;
            self.outputs.push_back(format!(
                "{}:{} {} out{slot}",
                r.resource,
                node,
                String::from_utf8_lossy(&source.objects[node as usize].name)
            ));
            if self.outputs.len() > 30 {
                self.outputs.pop_front();
            }
        }
        self.plugin.flow(p, r)
    }
    fn before_scripts(&mut self, f: FrameContext<'_>) -> Result<()> {
        self.plugin.before_scripts(f)
    }
    fn after_physics(&mut self, f: FrameContext<'_>) -> Result<()> {
        self.plugin.after_physics(f)
    }
    fn commands(&mut self) -> Vec<Command> {
        self.plugin.commands()
    }
    fn observe(&mut self, o: &mut Observation) -> Result<()> {
        self.plugin.observe(o)?;
        for event in &o.events {
            eprintln!("frame {} event {}", o.frame, event.name);
        }
        Ok(())
    }
}
fn main() -> std::result::Result<(), Box<dyn std::error::Error>> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let (assets, config) = ballance_tas::environment::load(&root, b"..")?;
    let mut args = std::env::args().skip(1);
    let level = args.next().map(|s| s.parse::<u8>()).transpose()?;
    let frames = args
        .next()
        .map(|s| s.parse::<usize>())
        .transpose()?
        .unwrap_or(10000);
    let mode = args.next().unwrap_or_else(|| "anchor".into());
    let stop_at_anchor = mode == "anchor";
    let stop_at_started = mode == "started";
    let movie = if mode == "replay" {
        Some(ballance_tas::tas::Recording::decode(&std::fs::read(
            args.next().ok_or("missing recording path")?,
        )?)?)
    } else {
        None
    };
    let mut movie_inputs = movie.as_ref().map(|movie| {
        movie.inputs(
            Default::default(),
            ballance_tas::tas::KeyboardSemantics::LegacyHeldOnly,
        )
    });

    let plugin = if let Some(level) = level {
        BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, level)?
    } else {
        BmlCompatibility::new(SrTimerVersion::BmlPlusA6300084)
    };
    let mut sim = Simulation::with_hooks(
        assets,
        config,
        Trace {
            plugin,
            outputs: Default::default(),
        },
    )?;
    let input = InputFrame {
        delta: DeltaTime::from_hz(264.0)?,
        state: Default::default(),
    };
    let mut startup = ballance_tas::replay::startup_inputs();
    let mut failure = None;
    for _ in 0..frames {
        let movie_input = if sim.hooks().plugin.ready() {
            movie_inputs.as_mut().and_then(Iterator::next)
        } else {
            None
        };
        let wall_input;
        let input = match &movie_input {
            Some(input) => input,
            None if movie.is_some() && !sim.hooks().plugin.ready() => {
                wall_input = startup.next().unwrap();
                &wall_input
            }
            None if movie.is_some() => break,
            None => &input,
        };
        match sim.step(input) {
            Err(e) => {
                failure = Some(e);
                break;
            }
            Ok(observation) => {
                if stop_at_started
                    && observation.ball.is_some()
                    && sim.hooks().plugin.phase()
                        == Some(ballance_core::observation::LevelPhase::Playing)
                {
                    eprintln!("player ready at frame {}", sim.next_frame());
                    break;
                }
            }
        }
        if stop_at_anchor && sim.hooks().plugin.ready() {
            eprintln!("TAS anchor at frame {}", sim.next_frame());
            break;
        }
    }
    let shared = sim.runtime_state().scene();
    let scene = shared.borrow();
    eprintln!(
        "frames={} resources={:?} bodies={} diagnostics={:?}",
        sim.next_frame(),
        scene.resources.keys(),
        sim.physics_world().bodies().count(),
        scene
            .diagnostics
            .iter()
            .map(|(_, _, s)| String::from_utf8_lossy(s))
            .collect::<Vec<_>>()
    );
    eprintln!("last_outputs={:?}", sim.hooks().outputs);
    for (key, resource) in &scene.resources {
        let Some(executor) = sim
            .runtime_state()
            .virtools()
            .and_then(|session| session.executor(key).ok())
        else {
            continue;
        };
        for (&id, b) in &executor.graph().behaviors {
            if b.prototype.is_some() && executor.is_active(id)? {
                eprintln!(
                    "running {key}:{id} {} {:?}",
                    String::from_utf8_lossy(&resource.source.objects[id as usize].name),
                    b.prototype
                );
            }
        }
    }
    if let Some(e) = failure {
        return Err(e.into());
    }
    Ok(())
}
