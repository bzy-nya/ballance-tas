//! Persistent Level_01 local-search worker. Usage: branch_probe SEED PREFIX
//! [--instant-extra-rewards]. PREFIX counts inputs already played. After READY,
//! send one JSON array per line, each entry containing direction overrides
//! {"ranges":[[first,end,bits]],"limit":exclusive_input_count}. Later edits win.
//! Optional `omit` intervals remove seed inputs. Edits and limits use original
//! seed indices, while finish and steps count the actual simulated inputs.
//! Set stop_at_finish for timing-only trials. Their score is unsettled. Set
//! relative_to_body to measure the ball's displacement from a body's origin.
//! Set sample_gates to an ordered list of {axis, sign, value} to capture the
//! ball state and resources the first time it meets each threshold in order.
//! Set trace_from to the first seed input to sample on every step. A witness
//! records the current physics phase, player contacts and any requested bodies.
//! Send {"advance":N} to cache a longer seed prefix. Optional direction
//! ranges on that command commit a selected branch to the cached trajectory.
//! A {prefix, ranges, siblings} command restores a search node once in a
//! temporary child, then forks every sibling from that exact engine state.
//! The worker emits one response per entry in submission order.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[path = "support/level01_finish.rs"]
mod level01_finish;

#[cfg(any(target_os = "macos", target_os = "linux"))]
mod worker {
    use super::level01_finish::Level01Finish;
    use ballance_core::{
        Simulation, input::InputFrame, observation::ObservationMode, runtime::GameplayRuntime,
        simulation::ExtraRewardMode,
    };
    use ballance_tas::{
        compat::{BmlCompatibility, player_hotfix, sr_timer::SrTimerVersion},
        environment, replay,
        tas::{Buttons, KeyBindings, KeyboardSemantics, Recording},
    };
    use serde::Deserialize;
    use serde_json::{Value, json};
    use std::{
        error::Error,
        io::{self, BufRead, Write},
        path::Path,
    };

    type Result<T> = std::result::Result<T, Box<dyn Error>>;

    unsafe extern "C" {
        fn fork() -> i32;
        fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
        fn _exit(status: i32) -> !;
        #[cfg(target_os = "macos")]
        fn proc_pidinfo(pid: i32, flavor: i32, arg: u64, buffer: *mut u64, size: i32) -> i32;
    }

    fn single_threaded() -> io::Result<bool> {
        #[cfg(target_os = "macos")]
        {
            // PROC_PIDLISTTHREADS returns bytes of u64 thread IDs. Two slots
            // suffice to distinguish one thread from two or more.
            let mut ids = [0_u64; 2];
            let bytes =
                unsafe { proc_pidinfo(std::process::id() as i32, 6, 0, ids.as_mut_ptr(), 16) };
            Ok(bytes == 8)
        }
        #[cfg(target_os = "linux")]
        {
            Ok(std::fs::read_dir("/proc/self/task")?.take(2).count() == 1)
        }
    }

    #[derive(Deserialize)]
    struct Gate {
        axis: usize,
        value: f32,
        sign: i8,
    }

    #[derive(Deserialize)]
    struct Candidate {
        ranges: Vec<[usize; 3]>,
        limit: Option<usize>,
        #[serde(default)]
        omit: Vec<[usize; 2]>,
        #[serde(default)]
        pose: bool,
        relative_to_body: Option<u32>,
        #[serde(default)]
        stop_at_finish: bool,
        #[serde(default)]
        stop_at_checkpoint: bool,
        gate_after_checkpoint: Option<Gate>,
        stop_at_gate: Option<Gate>,
        #[serde(default)]
        sample_gates: Vec<Gate>,
        trace_from: Option<usize>,
        #[serde(default)]
        witness: bool,
        #[serde(default)]
        witness_bodies: Vec<u32>,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Command {
        Batch(Vec<Candidate>),
        Siblings {
            prefix: usize,
            ranges: Vec<[usize; 3]>,
            siblings: Vec<Candidate>,
        },
        Advance {
            advance: usize,
            #[serde(default)]
            ranges: Vec<[usize; 3]>,
        },
    }

    struct Prefix {
        rewards: ExtraRewardMode,
        sim: Simulation<BmlCompatibility>,
        recording: Recording,
        controls: Vec<InputFrame>,
        start: usize,
    }

    impl Prefix {
        fn edited_keys(&self, end: usize, ranges: &[[usize; 3]]) -> Result<Vec<u8>> {
            let frames = self.recording.frames();
            let mut keys: Vec<_> = frames[self.start..end]
                .iter()
                .map(|f| f.keys.0 as u8)
                .collect();
            for &[a, b, bits] in ranges {
                if a < self.start || b < a || b > frames.len() || bits > 15 {
                    return Err("invalid direction override".into());
                }
                for key in &mut keys[a.min(end) - self.start..b.min(end) - self.start] {
                    *key = (*key & 0xf0) | bits as u8;
                }
            }
            Ok(keys)
        }
        fn advance(&mut self, end: usize, ranges: &[[usize; 3]]) -> Result<()> {
            if end < self.start || end >= self.recording.frames().len() {
                return Err("invalid prefix advance".into());
            }
            if ranges.iter().any(|r| r[1] > end) {
                return Err("committed edit ends beyond the new prefix".into());
            }
            let keys = self.edited_keys(end, ranges)?;
            for (frame, bits) in self.recording.frames()[self.start..end].iter().zip(keys) {
                let input = &mut self.controls[usize::from(bits)];
                input.delta = frame.delta;
                let obs = self
                    .sim
                    .step_with_observation(input, ObservationMode::Gameplay)?;
                if obs
                    .events
                    .iter()
                    .any(|e| matches!(e.name.as_str(), "OnLevelFinish" | "OnGameOver"))
                {
                    return Err("prefix already ended the run".into());
                }
            }
            self.start = end;
            Ok(())
        }

        fn evaluate(&mut self, candidate: Candidate) -> Result<Value> {
            let frames = self.recording.frames();
            let end = candidate.limit.unwrap_or(frames.len());
            if !(self.start..=frames.len()).contains(&end) {
                return Err("limit outside the replay suffix".into());
            }
            let keys = self.edited_keys(end, &candidate.ranges)?;

            let mut previous = self.start;
            for &[a, b] in &candidate.omit {
                if a < previous || a >= b || b > frames.len() {
                    return Err(
                        "omit intervals must be ordered, disjoint, and inside the suffix".into(),
                    );
                }
                previous = b;
            }
            let mut omitted = candidate.omit.into_iter().peekable();
            let mut result_state = Level01Finish::default();
            let mut steps = 0;
            let mut checkpoint = None;
            let mut checkpoint_resources = None;
            let mut gate_frame = None;
            let mut samples = Vec::new();
            let mut trace = Vec::new();
            if candidate
                .sample_gates
                .iter()
                .any(|g| g.axis > 2 || !matches!(g.sign, -1 | 1))
            {
                return Err("invalid sample gate".into());
            }
            if candidate
                .stop_at_gate
                .as_ref()
                .is_some_and(|g| g.axis > 2 || !matches!(g.sign, -1 | 1))
            {
                return Err("invalid stop gate".into());
            }
            if let Some(gate) = &candidate.gate_after_checkpoint
                && (gate.axis > 2 || !matches!(gate.sign, -1 | 1) || !candidate.stop_at_checkpoint)
            {
                return Err("invalid checkpoint gate".into());
            }
            for ((frame, index), bits) in frames[self.start..end]
                .iter()
                .zip(self.start..end)
                .zip(keys)
            {
                if let Some(&[a, b]) = omitted.peek() {
                    if index >= a {
                        if index + 1 == b {
                            omitted.next();
                        }
                        continue;
                    }
                }
                // LegacyHeldOnly consumes eight key bits. The recording's clock
                // and all four injected non-directional keys survive the edit.
                let input = &mut self.controls[usize::from(bits)];
                input.delta = frame.delta;
                let obs = self
                    .sim
                    .step_with_observation(input, ObservationMode::Gameplay)?;
                steps += 1;
                if candidate.trace_from.is_some_and(|first| index >= first) {
                    let level = obs
                        .world
                        .as_ref()
                        .and_then(|w| w.level.as_ref())
                        .ok_or("missing level in trace")?;
                    trace.push(json!([
                        index,
                        obs.ball,
                        level.sector,
                        level.score,
                        level.lives,
                        level.ball_kind
                    ]));
                }
                while let Some(gate) = candidate.sample_gates.get(samples.len())
                    && let Some(ball) = &obs.ball
                    && (ball.position[gate.axis] - gate.value) * f32::from(gate.sign) >= 0.0
                {
                    let resources = obs
                        .world
                        .as_ref()
                        .and_then(|w| w.level.as_ref())
                        .map(|level| [level.score, level.lives]);
                    samples.push(json!([self.start + steps - 1, ball, resources]));
                }
                if candidate.stop_at_checkpoint
                    && checkpoint.is_none()
                    && obs
                        .events
                        .iter()
                        .any(|e| e.name == "OnPostCheckpointReached")
                {
                    checkpoint = Some(self.start + steps - 1);
                    checkpoint_resources = obs
                        .world
                        .as_ref()
                        .and_then(|w| w.level.as_ref())
                        .map(|l| [l.score, l.lives]);
                    if candidate.gate_after_checkpoint.is_none() {
                        break;
                    }
                }
                if let Some(gate) = &candidate.gate_after_checkpoint
                    && checkpoint.is_some()
                    && obs.ball.as_ref().is_some_and(|ball| {
                        (ball.position[gate.axis] - gate.value) * f32::from(gate.sign) >= 0.0
                    })
                {
                    gate_frame = Some(self.start + steps - 1);
                    break;
                }
                if result_state.observe(self.start + steps - 1, &obs.events, self.rewards)
                    || (candidate.stop_at_finish && result_state.finish.is_some())
                {
                    break;
                }
                if let Some(gate) = &candidate.stop_at_gate
                    && obs.ball.as_ref().is_some_and(|ball| {
                        (ball.position[gate.axis] - gate.value) * f32::from(gate.sign) >= 0.0
                    })
                {
                    gate_frame = Some(self.start + steps - 1);
                    break;
                }
            }
            let obs = self.sim.observation().ok_or("missing observation")?;
            let level = obs
                .world
                .as_ref()
                .and_then(|w| w.level.as_ref())
                .ok_or("missing level")?;
            let mut result = json!({"steps":steps, "finish":result_state.finish, "counter_stop":result_state.counter_stop, "energy":level.score,
                "lives":level.lives, "score": result_state.score(level.score, level.lives),
                "sr_ms":self.sim.hooks().timer_state().sr_api_ms});
            if candidate.pose {
                result["ball"] = json!(obs.ball);
                result["sector"] = json!(level.sector);
            }
            if candidate.trace_from.is_some() {
                result["trace"] = json!(trace);
            }
            if candidate.witness {
                let world = self.sim.physics_world();
                let player = level.ball_entity;
                let contacts: Vec<_> = world
                    .contacts()
                    .filter(|c| Some(c.key.a) == player || Some(c.key.b) == player)
                    .map(|c| json!([c.key.a, c.key.b, c.point, c.normal, c.normal_impulse]))
                    .collect();
                let bodies: Vec<_> = candidate
                    .witness_bodies
                    .iter()
                    .map(|&id| {
                        json!([
                            id,
                            world.body(id).ok().map(|b| json!([
                                b.origin(),
                                b.orientation,
                                b.velocity,
                                b.angular_velocity,
                                b.sleeping
                            ]))
                        ])
                    })
                    .collect();
                result["witness"] = json!({"psi":world.progress().psi_steps, "kind":level.ball_kind,
                    "phase":level.phase, "contacts":contacts, "bodies":bodies});
            }
            if !candidate.sample_gates.is_empty() {
                result["samples"] = json!(samples);
            }
            if candidate.stop_at_checkpoint {
                result["checkpoint"] = json!(checkpoint);
                result["checkpoint_resources"] = json!(checkpoint_resources);
                result["gate"] = json!(gate_frame);
            }
            if candidate.stop_at_gate.is_some() {
                result["gate"] = json!(gate_frame);
            }
            if let Some(id) = candidate.relative_to_body {
                // The target can be unloaded when the ball falls out of its sector.
                let body = self.sim.physics_world().body(id).ok();
                result["relative_position"] =
                    json!(obs.ball.as_ref().zip(body).map(|(ball, body)| {
                        let origin = body.origin();
                        std::array::from_fn::<_, 3, _>(|i| ball.position[i] - origin[i] as f32)
                    }));
            }
            Ok(result)
        }

        fn branch(&mut self, candidate: Candidate) -> Result<()> {
            Self::fork_run(|| {
                let result = self
                    .evaluate(candidate)
                    .unwrap_or_else(|e| json!({"error":e.to_string()}));
                let mut output = io::stdout().lock();
                writeln!(output, "{result}")?;
                output.flush()?;
                Ok(())
            })
        }

        fn fork_run(operation: impl FnOnce() -> Result<()>) -> Result<()> {
            // This dedicated process has no background threads or pending
            // output. The child mutates its COW snapshot and exits without
            // dropping the parent's runtime or re-entering its stdin loop.
            io::stdout().flush()?;
            let pid = unsafe { fork() };
            if pid < 0 {
                return Err(io::Error::last_os_error().into());
            }
            if pid == 0 {
                let code = match operation() {
                    Ok(()) => 0,
                    Err(error) => {
                        eprintln!("{error}");
                        1
                    }
                };
                unsafe { _exit(code) }
            }
            let mut status = 0;
            loop {
                if unsafe { waitpid(pid, &mut status, 0) } == pid {
                    break;
                }
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::Interrupted {
                    return Err(error.into());
                }
            }
            if status != 0 {
                return Err(format!("branch child failed with wait status {status}").into());
            }
            Ok(())
        }
    }

    pub fn run() -> Result<()> {
        let mut args = std::env::args().skip(1);
        let recording =
            Recording::decode(&std::fs::read(args.next().ok_or("missing seed path")?)?)?;
        let start = args
            .next()
            .ok_or("missing prefix length")?
            .parse::<usize>()?;
        if start >= recording.frames().len() {
            return Err("prefix must leave an editable suffix".into());
        }
        rayon::ThreadPoolBuilder::new()
            .num_threads(1)
            .use_current_thread()
            .build_global()?;
        let runtime = GameplayRuntime::Rules;
        let (mut assets, mut config) =
            environment::load_for_headless_runtime(Path::new("assets"), b"..", 1, runtime)?;
        for arg in args {
            if arg != "--instant-extra-rewards" {
                return Err(format!("unknown argument {arg}").into());
            }
            config.extra_rewards = ExtraRewardMode::Instant;
        }
        player_hotfix::skip_opening(&mut assets)?;
        let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 1)?
            .with_gameplay_runtime(runtime)?;
        let rewards = config.extra_rewards;
        let mut sim = Simulation::with_hooks(assets, config, hooks)?;
        for input in replay::startup_inputs().take(20_000) {
            if sim.hooks().ready() {
                break;
            }
            sim.step_with_observation(&input, ObservationMode::Gameplay)?;
        }
        if !sim.hooks().ready() {
            return Err("startup timed out".into());
        }
        let bindings = KeyBindings::default();
        let semantics = KeyboardSemantics::LegacyHeldOnly;
        let palette = Recording::new(
            (0..256)
                .map(|bits| {
                    let mut frame = recording.frames()[0];
                    frame.keys = Buttons(bits);
                    frame
                })
                .collect(),
        )?;
        let mut prefix = Prefix {
            rewards,
            sim,
            recording,
            start: 0,
            controls: palette.inputs(bindings, semantics).collect(),
        };
        prefix.advance(start, &[])?;
        if !single_threaded()? {
            return Err("fork requires a single-threaded worker".into());
        }
        println!("READY");
        io::stdout().flush()?;
        for line in io::stdin().lock().lines() {
            match serde_json::from_str::<Command>(&line?)? {
                Command::Batch(batch) => {
                    for candidate in batch {
                        prefix.branch(candidate)?;
                    }
                }
                Command::Siblings {
                    prefix: end,
                    ranges,
                    siblings,
                } => {
                    Prefix::fork_run(|| {
                        prefix.advance(end, &ranges)?;
                        for sibling in siblings {
                            prefix.branch(sibling)?;
                        }
                        Ok(())
                    })?;
                }
                Command::Advance { advance, ranges } => {
                    prefix.advance(advance, &ranges)?;
                    println!("READY");
                    io::stdout().flush()?;
                }
            }
        }
        Ok(())
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        worker::run()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        Err("branch_probe requires macOS or Linux".into())
    }
}
