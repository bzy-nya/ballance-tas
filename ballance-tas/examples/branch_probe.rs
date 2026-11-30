//! Persistent Level_01 local-search worker using in-process Rayon parallelism
//! over `Send + Sync` `SimulationCheckpoint<SearchTracker>` snapshots.
//!
//! Usage: branch_probe SEED PREFIX [--instant-extra-rewards] [--threads N].
//! PREFIX counts inputs already played. After READY, send one JSON command per
//! stdin line:
//! - A JSON array of candidates: evaluated in parallel via Rayon and emitted in
//!   submission order.
//! - `{"advance": N, "ranges": [...]}`: advances the cached prefix checkpoint.
//! - `{"prefix": N, "ranges": [...], "siblings": [...]}`: advances once to `N`,
//!   captures a child checkpoint, and evaluates every sibling in parallel.
#[path = "support/level01_finish.rs"]
mod level01_finish;

use level01_finish::Level01Finish;
use ballance_core::{
    Simulation,
    input::InputFrame,
    observation::ObservationMode,
    runtime::GameplayRuntime,
    simulation::{ExtraRewardMode, SimulationCheckpoint},
    tas_support::{FrameEventFlags, SearchTracker},
};
use ballance_tas::{
    compat::{BmlCompatibility, player_hotfix, sr_timer::SrTimerVersion},
    environment, replay,
    tas::{Buttons, KeyBindings, KeyboardSemantics, Recording},
};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    error::Error,
    io::{self, BufRead, Write},
    path::Path,
};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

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

struct SharedPrefix {
    rewards: ExtraRewardMode,
    recording: Recording,
    controls: Vec<InputFrame>,
}

impl SharedPrefix {
    fn edited_keys(&self, start: usize, end: usize, ranges: &[[usize; 3]]) -> Result<Vec<u8>> {
        let frames = self.recording.frames();
        let mut keys: Vec<_> = frames[start..end].iter().map(|f| f.keys.0 as u8).collect();
        for &[a, b, bits] in ranges {
            if a < start || b < a || b > frames.len() || bits > 15 {
                return Err("invalid direction override".into());
            }
            for key in &mut keys[a.min(end) - start..b.min(end) - start] {
                *key = (*key & 0xf0) | bits as u8;
            }
        }
        Ok(keys)
    }

    fn advance(
        &self,
        sim: &mut Simulation<SearchTracker>,
        start: usize,
        end: usize,
        ranges: &[[usize; 3]],
    ) -> Result<()> {
        if end < start || end >= self.recording.frames().len() {
            return Err("invalid prefix advance".into());
        }
        if ranges.iter().any(|r| r[1] > end) {
            return Err("committed edit ends beyond the new prefix".into());
        }
        let keys = self.edited_keys(start, end, ranges)?;
        let mut input = self.controls[0].clone();
        for (frame, bits) in self.recording.frames()[start..end].iter().zip(keys) {
            input.clone_from(&self.controls[usize::from(bits)]);
            input.delta = frame.delta;
            sim.step_headless(&input)?;
            let events = sim.hooks().frame_events();
            if events.intersects(FrameEventFlags::FINISH_REACHED.union(FrameEventFlags::GAME_OVER))
            {
                return Err("prefix already ended the run".into());
            }
        }
        Ok(())
    }

    fn evaluate(
        &self,
        sim: &mut Simulation<SearchTracker>,
        start: usize,
        candidate: Candidate,
    ) -> Result<Value> {
        let frames = self.recording.frames();
        let end = candidate.limit.unwrap_or(frames.len());
        if !(start..=frames.len()).contains(&end) {
            return Err("limit outside the replay suffix".into());
        }
        let keys = self.edited_keys(start, end, &candidate.ranges)?;

        let mut previous = start;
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

        let needs_per_frame_observation = candidate.trace_from.is_some()
            || !candidate.sample_gates.is_empty()
            || candidate.stop_at_gate.is_some()
            || candidate.gate_after_checkpoint.is_some();

        let mut input = self.controls[0].clone();
        let mut last_input = input.clone();
        for ((frame, index), bits) in frames[start..end].iter().zip(start..end).zip(keys) {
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
            input.clone_from(&self.controls[usize::from(bits)]);
            input.delta = frame.delta;
            last_input.clone_from(&input);

            if needs_per_frame_observation {
                sim.step_with_observation(&input, ObservationMode::Gameplay)?;
                steps += 1;
                let events = sim.hooks().frame_events();
                let obs = sim.observation().ok_or("missing observation")?;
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
                    samples.push(json!([start + steps - 1, ball, resources]));
                }
                if candidate.stop_at_checkpoint
                    && checkpoint.is_none()
                    && events.contains(FrameEventFlags::POST_CHECKPOINT)
                {
                    checkpoint = Some(start + steps - 1);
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
                    gate_frame = Some(start + steps - 1);
                    break;
                }
                if result_state.observe_flags(start + steps - 1, events, self.rewards)
                    || (candidate.stop_at_finish && result_state.finish.is_some())
                {
                    break;
                }
                if let Some(gate) = &candidate.stop_at_gate
                    && obs.ball.as_ref().is_some_and(|ball| {
                        (ball.position[gate.axis] - gate.value) * f32::from(gate.sign) >= 0.0
                    })
                {
                    gate_frame = Some(start + steps - 1);
                    break;
                }
            } else {
                sim.step_headless(&input)?;
                steps += 1;
                let events = sim.hooks().frame_events();
                if candidate.stop_at_checkpoint
                    && checkpoint.is_none()
                    && events.contains(FrameEventFlags::POST_CHECKPOINT)
                {
                    checkpoint = Some(start + steps - 1);
                    let obs = sim.sample_gameplay(&last_input)?;
                    checkpoint_resources = obs
                        .world
                        .as_ref()
                        .and_then(|w| w.level.as_ref())
                        .map(|l| [l.score, l.lives]);
                    break;
                }
                if result_state.observe_flags(start + steps - 1, events, self.rewards)
                    || (candidate.stop_at_finish && result_state.finish.is_some())
                {
                    break;
                }
            }
        }

        let obs = match sim.observation() {
            Some(obs) => obs.clone(),
            None => sim.sample_gameplay(&last_input)?.clone(),
        };
        let level = obs
            .world
            .as_ref()
            .and_then(|w| w.level.as_ref())
            .ok_or("missing level")?;
        let mut result = json!({
            "steps": steps,
            "finish": result_state.finish,
            "counter_stop": result_state.counter_stop,
            "energy": level.score,
            "lives": level.lives,
            "score": result_state.score(level.score, level.lives),
            "sr_ms": sim.hooks().timer_state().sr_api_ms
        });
        if candidate.pose {
            result["ball"] = json!(obs.ball);
            result["sector"] = json!(level.sector);
        }
        if candidate.trace_from.is_some() {
            result["trace"] = json!(trace);
        }
        if candidate.witness {
            let world = sim.physics_world();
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
            result["witness"] = json!({
                "psi": world.progress().psi_steps,
                "kind": level.ball_kind,
                "phase": level.phase,
                "contacts": contacts,
                "bodies": bodies
            });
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
            let body = sim.physics_world().body(id).ok();
            result["relative_position"] =
                json!(obs.ball.as_ref().zip(body).map(|(ball, body)| {
                    let origin = body.origin();
                    std::array::from_fn::<_, 3, _>(|i| ball.position[i] - origin[i] as f32)
                }));
        }
        Ok(result)
    }

    fn evaluate_batch(
        &self,
        checkpoint: &SimulationCheckpoint<SearchTracker>,
        start: usize,
        candidates: Vec<Candidate>,
    ) -> Vec<Value> {
        candidates
            .into_par_iter()
            .map_init(
                || checkpoint.clone_simulation().map(|sim| (sim, true)),
                |worker, candidate| match worker {
                    Ok((sim, fresh)) => {
                        if !std::mem::replace(fresh, false)
                            && let Err(e) = sim.restore_checkpoint(checkpoint)
                        {
                            return json!({"error": e.to_string()});
                        }
                        self.evaluate(sim, start, candidate)
                            .unwrap_or_else(|e| json!({"error": e.to_string()}))
                    }
                    Err(e) => json!({"error": e.to_string()}),
                },
            )
            .collect()
    }
}

fn emit_results(results: &[Value]) -> Result<()> {
    let mut output = io::stdout().lock();
    for result in results {
        writeln!(output, "{result}")?;
    }
    output.flush()?;
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let recording = Recording::decode(&std::fs::read(args.next().ok_or("missing seed path")?)?)?;
    let mut start = args
        .next()
        .ok_or("missing prefix length")?
        .parse::<usize>()?;
    if start >= recording.frames().len() {
        return Err("prefix must leave an editable suffix".into());
    }
    let mut instant_rewards = false;
    let mut threads: Option<usize> = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--instant-extra-rewards" => instant_rewards = true,
            "--threads" => {
                let count = args
                    .next()
                    .ok_or("missing value for --threads")?
                    .parse::<usize>()?;
                if count == 0 {
                    return Err("--threads must be positive".into());
                }
                threads = Some(count);
            }
            _ => return Err(format!("unknown argument {arg}").into()),
        }
    }
    if let Some(count) = threads {
        rayon::ThreadPoolBuilder::new()
            .num_threads(count)
            .build_global()?;
    }

    let runtime = GameplayRuntime::Rules;
    let (mut assets, mut config) =
        environment::load_for_headless_runtime(Path::new("assets"), b"..", 1, runtime)?;
    if instant_rewards {
        config.extra_rewards = ExtraRewardMode::Instant;
    }

    player_hotfix::skip_opening(&mut assets)?;
    let hooks =
        BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, 1)?.with_gameplay_runtime(
            runtime,
        )?;
    let rewards = config.extra_rewards;
    let mut bootstrap = Simulation::with_hooks(assets, config, hooks)?;
    for input in replay::startup_inputs().take(20_000) {
        if bootstrap.hooks().ready() {
            break;
        }
        bootstrap.step_headless(&input)?;
    }
    if !bootstrap.hooks().ready() {
        return Err("startup timed out".into());
    }
    let mut sim = bootstrap.into_search()?;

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
    let shared = SharedPrefix {
        rewards,
        recording,
        controls: palette.inputs(bindings, semantics).collect(),
    };
    shared.advance(&mut sim, 0, start, &[])?;
    let mut checkpoint = sim.checkpoint()?;

    println!("READY");
    io::stdout().flush()?;
    for line in io::stdin().lock().lines() {
        match serde_json::from_str::<Command>(&line?)? {
            Command::Batch(batch) => {
                let results = shared.evaluate_batch(&checkpoint, start, batch);
                emit_results(&results)?;
            }
            Command::Siblings {
                prefix: end,
                ranges,
                siblings,
            } => {
                let mut child = checkpoint.clone_simulation()?;
                shared.advance(&mut child, start, end, &ranges)?;
                let child_checkpoint = child.checkpoint()?;
                let results = shared.evaluate_batch(&child_checkpoint, end, siblings);
                emit_results(&results)?;
            }
            Command::Advance { advance, ranges } => {
                sim.restore_checkpoint(&checkpoint)?;
                shared.advance(&mut sim, start, advance, &ranges)?;
                start = advance;
                checkpoint = sim.checkpoint()?;
                println!("READY");
                io::stdout().flush()?;
            }
        }
    }
    Ok(())
}
