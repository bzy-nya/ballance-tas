//! Measure native `SimulationCheckpoint<SearchTracker>` capture, in-place restore,
//! clone, and multi-threaded parallel restore latency and determinism.
//!
//! Run from the workspace root with `--release`:
//!   cargo run --release --offline -p ballance-tas --example checkpoint_benchmark -- \
//!     Level_01 fixtures/tas/HS01_6f53e941c213.tas 4390 500 200
use ballance_core::{
    Simulation,
    input::InputFrame,
    runtime::GameplayRuntime,
    simulation::SimulationCheckpoint,
    tas_support::{BmlCompatibility, SearchTracker, sr_timer::SrTimerVersion},
};
use ballance_tas::{
    compat::player_hotfix,
    environment, replay,
    tas::{KeyBindings, KeyboardSemantics, Recording},
};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    path::Path,
    sync::{
        Barrier,
        atomic::{AtomicBool, AtomicIsize, Ordering},
    },
    time::{Duration, Instant},
};

struct CountingAlloc;

static TRACK_ALLOC: AtomicBool = AtomicBool::new(false);
static LIVE_BYTES: AtomicIsize = AtomicIsize::new(0);

#[global_allocator]
static GLOBAL_ALLOC: CountingAlloc = CountingAlloc;

unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() && TRACK_ALLOC.load(Ordering::Relaxed) {
            LIVE_BYTES.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if TRACK_ALLOC.load(Ordering::Relaxed) {
            LIVE_BYTES.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        }
        unsafe { System.dealloc(ptr, layout) };
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() && TRACK_ALLOC.load(Ordering::Relaxed) {
            LIVE_BYTES.fetch_add(layout.size() as isize, Ordering::Relaxed);
        }
        ptr
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let out = unsafe { System.realloc(ptr, layout, new_size) };
        if !out.is_null() && TRACK_ALLOC.load(Ordering::Relaxed) {
            LIVE_BYTES.fetch_add(
                new_size as isize - layout.size() as isize,
                Ordering::Relaxed,
            );
        }
        out
    }
}

fn live_bytes() -> isize {
    LIVE_BYTES.load(Ordering::Relaxed)
}

fn stats_us(mut samples: Vec<f64>) -> serde_json::Value {
    samples.sort_by(f64::total_cmp);
    let n = samples.len();
    let total_us: f64 = samples.iter().sum();
    let mean_us = total_us / n as f64;
    let p50_us = if n % 2 == 1 {
        samples[n / 2]
    } else {
        (samples[n / 2 - 1] + samples[n / 2]) * 0.5
    };
    let p95_us = samples[(n * 95 / 100).min(n - 1)];
    let p99_us = samples[(n * 99 / 100).min(n - 1)];
    json!({
        "iterations": n,
        "mean_us": mean_us,
        "p50_us": p50_us,
        "p95_us": p95_us,
        "p99_us": p99_us,
        "ops_per_sec": 1e6 / mean_us,
    })
}

fn hash_current_state(sim: &Simulation<SearchTracker>) -> String {
    let mut hash = Sha256::new();
    let flags = format!("{:?}", sim.hooks().frame_events());
    hash.update(flags.as_bytes());
    for body in sim.physics_world().bodies() {
        hash.update(body.id.to_le_bytes());
        for x in body.position.into_iter().chain(body.orientation) {
            hash.update(x.to_bits().to_le_bytes());
        }
        for x in body.velocity.into_iter().chain(body.angular_velocity) {
            hash.update(x.to_bits().to_le_bytes());
        }
        hash.update([u8::from(body.sleeping)]);
    }
    format!("{:x}", hash.finalize())
}

fn hash_step_trace(
    sim: &mut Simulation<SearchTracker>,
    inputs: &[InputFrame],
) -> Result<String, Box<dyn std::error::Error>> {
    let mut hash = Sha256::new();
    for input in inputs {
        sim.step_headless(input)?;
        let flags = format!("{:?}", sim.hooks().frame_events());
        hash.update(flags.as_bytes());
        for body in sim.physics_world().bodies() {
            hash.update(body.id.to_le_bytes());
            for x in body.position.into_iter().chain(body.orientation) {
                hash.update(x.to_bits().to_le_bytes());
            }
            for x in body.velocity.into_iter().chain(body.angular_velocity) {
                hash.update(x.to_bits().to_le_bytes());
            }
            hash.update([u8::from(body.sleeping)]);
        }
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn measure_parallel_restore(
    checkpoint: &SimulationCheckpoint<SearchTracker>,
    next_input: &InputFrame,
    expected_sha: &str,
    threads: usize,
    total_ops: usize,
) -> Result<serde_json::Value, Box<dyn std::error::Error>> {
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()?;
    let per_worker = total_ops / threads;
    let actual_ops = per_worker * threads;
    let ready = Barrier::new(threads);
    let done = Barrier::new(threads);

    let results: Vec<Result<(Duration, String), String>> = pool.broadcast(|_| {
        let mut sim = checkpoint.clone_simulation().map_err(|e| e.to_string())?;
        // Warm up restore once on each worker thread before timing.
        sim.step_headless(next_input).map_err(|e| e.to_string())?;
        sim.restore_checkpoint(checkpoint)
            .map_err(|e| e.to_string())?;
        ready.wait();
        let start = Instant::now();
        for _ in 0..per_worker {
            sim.restore_checkpoint(checkpoint)
                .map_err(|e| e.to_string())?;
            sim.step_headless(next_input).map_err(|e| e.to_string())?;
        }
        done.wait();
        let elapsed = start.elapsed();
        Ok((elapsed, hash_current_state(&sim)))
    });
    let mut wall = Duration::ZERO;
    for res in results {
        let (elapsed, sha) = res.map_err(|e| format!("worker failed: {e}"))?;
        wall = wall.max(elapsed);
        if sha != expected_sha {
            return Err(format!(
                "parallel restore hash mismatch on {threads} threads: {sha} != {expected_sha}"
            )
            .into());
        }
    }
    let total_ms = wall.as_secs_f64() * 1000.0;
    let ops_per_sec = actual_ops as f64 / wall.as_secs_f64();
    Ok(json!({
        "threads": threads,
        "ops": actual_ops,
        "total_ms": total_ms,
        "us_per_op": wall.as_secs_f64() * 1e6 / actual_ops as f64,
        "ops_per_sec": ops_per_sec,
    }))
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if cfg!(debug_assertions) {
        return Err("use --release for this benchmark".into());
    }
    let args: Vec<_> = std::env::args().skip(1).collect();
    if !(3..=5).contains(&args.len()) {
        return Err(
            "expected LEVEL TAS PREFIX [ITERATIONS] [DIRTY_STEPS], e.g. Level_01 fixtures/tas/HS01_6f53e941c213.tas 4390 500 200"
                .into(),
        );
    }
    let level: u8 = args[0]
        .strip_prefix("Level_")
        .ok_or("expected Level_XX")?
        .parse()?;
    let tas_path = &args[1];
    let prefix: usize = args[2].parse()?;
    let iterations: usize = args.get(3).map(|s| s.parse()).transpose()?.unwrap_or(500);
    let dirty_steps: usize = args.get(4).map(|s| s.parse()).transpose()?.unwrap_or(200);
    if iterations == 0 || dirty_steps == 0 {
        return Err("ITERATIONS and DIRTY_STEPS must be positive".into());
    }

    let (mut assets, config) = environment::load_for_headless_runtime(
        Path::new("assets"),
        b"..",
        level,
        GameplayRuntime::Rules,
    )?;
    player_hotfix::skip_opening(&mut assets)?;
    let movie = Recording::decode(&std::fs::read(tas_path)?)?;
    let inputs: Vec<InputFrame> = movie
        .inputs(KeyBindings::default(), KeyboardSemantics::LegacyHeldOnly)
        .collect();
    if prefix + dirty_steps >= inputs.len() {
        return Err("PREFIX + DIRTY_STEPS exceeds recording length".into());
    }

    let hooks = BmlCompatibility::with_tas_startup(SrTimerVersion::BmlPlus034, level)?
        .with_gameplay_runtime(GameplayRuntime::Rules)?;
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
    for input in &inputs[..prefix] {
        sim.step_headless(input)?;
    }

    let bodies = sim.physics_world().bodies().count();
    let awake_dynamic = sim
        .physics_world()
        .bodies()
        .filter(|b| !b.fixed && !b.sleeping)
        .count();
    let contacts = sim.physics_world().contacts().count();

    let checkpoint = sim.checkpoint()?;

    // Reference hashes for uninterrupted 1-step and dirty_steps runs from the checkpoint frame.
    let single_step_ref = hash_step_trace(&mut sim, &inputs[prefix..prefix + 1])?;
    sim.restore_checkpoint(&checkpoint)?;
    let dirty_ref = hash_step_trace(&mut sim, &inputs[prefix..prefix + dirty_steps])?;
    sim.restore_checkpoint(&checkpoint)?;

    // Verify restored simulation reproduces the exact dirty_steps trace.
    let mut verify_sim = checkpoint.clone_simulation()?;
    let verify_sha = hash_step_trace(&mut verify_sim, &inputs[prefix..prefix + dirty_steps])?;
    if verify_sha != dirty_ref {
        return Err(format!("determinism mismatch: {verify_sha} != {dirty_ref}").into());
    }
    drop(verify_sim);

    // 1. Measure `checkpoint()` capture latency (warmup 10).
    for _ in 0..10 {
        let cp = sim.checkpoint()?;
        std::hint::black_box(cp);
    }
    let mut save_us = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        let cp = sim.checkpoint()?;
        save_us.push(start.elapsed().as_secs_f64() * 1e6);
        std::hint::black_box(cp);
    }

    // 2. Measure `restore_checkpoint()` after 1 step of drift (warmup 10).
    for _ in 0..10 {
        sim.step_headless(&inputs[prefix])?;
        sim.restore_checkpoint(&checkpoint)?;
    }
    let mut restore_1_us = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        sim.step_headless(&inputs[prefix])?;
        let start = Instant::now();
        sim.restore_checkpoint(&checkpoint)?;
        restore_1_us.push(start.elapsed().as_secs_f64() * 1e6);
    }

    // 3. Measure `restore_checkpoint()` after `dirty_steps` of drift (50 iterations, warmup 3).
    let dirty_iters = iterations.min(50);
    for _ in 0..3 {
        for input in &inputs[prefix..prefix + dirty_steps] {
            sim.step_headless(input)?;
        }
        sim.restore_checkpoint(&checkpoint)?;
    }
    let mut restore_dirty_us = Vec::with_capacity(dirty_iters);
    let mut step_dirty_ms = Duration::ZERO;
    for _ in 0..dirty_iters {
        let step_start = Instant::now();
        for input in &inputs[prefix..prefix + dirty_steps] {
            sim.step_headless(input)?;
        }
        step_dirty_ms += step_start.elapsed();
        let start = Instant::now();
        sim.restore_checkpoint(&checkpoint)?;
        restore_dirty_us.push(start.elapsed().as_secs_f64() * 1e6);
    }

    // 4. Measure `clone_simulation()` latency (warmup 10).
    for _ in 0..10 {
        let cloned = checkpoint.clone_simulation()?;
        std::hint::black_box(cloned);
    }
    let mut clone_us = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let start = Instant::now();
        let cloned = checkpoint.clone_simulation()?;
        clone_us.push(start.elapsed().as_secs_f64() * 1e6);
        std::hint::black_box(cloned);
    }

    // 5. Measure retained checkpoint pool (same state + stepped MCTS/beam pool).
    let pool_count = iterations.min(200);
    let mut same_pool = Vec::with_capacity(pool_count);
    let mut retained_same_us = Vec::with_capacity(pool_count);
    LIVE_BYTES.store(0, Ordering::Relaxed);
    TRACK_ALLOC.store(true, Ordering::Relaxed);
    let before_same = live_bytes();
    for _ in 0..pool_count {
        let start = Instant::now();
        let cp = sim.checkpoint()?;
        retained_same_us.push(start.elapsed().as_secs_f64() * 1e6);
        same_pool.push(cp);
    }
    let after_same = live_bytes();
    TRACK_ALLOC.store(false, Ordering::Relaxed);
    let same_kib_per_cp = (after_same - before_same) as f64 / (pool_count as f64 * 1024.0);
    std::hint::black_box(&same_pool);
    drop(same_pool);

    let step_stride = 2usize;
    let stepped_count = pool_count.min((inputs.len() - prefix) / step_stride);
    let mut stepped_pool = Vec::with_capacity(stepped_count);
    let mut retained_stepped_us = Vec::with_capacity(stepped_count);
    LIVE_BYTES.store(0, Ordering::Relaxed);
    TRACK_ALLOC.store(true, Ordering::Relaxed);
    let before_stepped = live_bytes();
    for idx in 0..stepped_count {
        let base = prefix + idx * step_stride;
        for input in &inputs[base..base + step_stride] {
            sim.step_headless(input)?;
        }
        let start = Instant::now();
        let cp = sim.checkpoint()?;
        retained_stepped_us.push(start.elapsed().as_secs_f64() * 1e6);
        stepped_pool.push(cp);
    }
    let after_stepped = live_bytes();
    TRACK_ALLOC.store(false, Ordering::Relaxed);
    let stepped_kib_per_cp =
        (after_stepped - before_stepped) as f64 / (stepped_count as f64 * 1024.0);
    std::hint::black_box(&stepped_pool);
    drop(stepped_pool);
    sim.restore_checkpoint(&checkpoint)?;

    // 6. Measure multi-threaded parallel `restore_checkpoint + 1 step` scaling (1, 4, 8 threads).
    let parallel_ops = 800usize;
    let mut parallel = Vec::new();
    for threads in [1usize, 4, 8] {
        parallel.push(measure_parallel_restore(
            &checkpoint,
            &inputs[prefix],
            &single_step_ref,
            threads,
            parallel_ops,
        )?);
    }

    let report = json!({
        "level": args[0],
        "tas": tas_path,
        "prefix": prefix,
        "dirty_steps": dirty_steps,
        "scene_at_checkpoint": {
            "bodies": bodies,
            "awake_dynamic_bodies": awake_dynamic,
            "contacts": contacts,
        },
        "trace_sha256_after_dirty_steps": dirty_ref,
        "checkpoint_save": stats_us(save_us),
        "retained_same_state": {
            "count": pool_count,
            "heap_kib_per_checkpoint": same_kib_per_cp,
            "save": stats_us(retained_same_us),
        },
        "retained_stepped_pool": {
            "count": stepped_count,
            "step_stride": step_stride,
            "heap_kib_per_checkpoint": stepped_kib_per_cp,
            "save": stats_us(retained_stepped_us),
        },
        "restore_after_1_step": stats_us(restore_1_us),
        "restore_after_dirty_steps": stats_us(restore_dirty_us),
        "dirty_rollout_mean_ms": step_dirty_ms.as_secs_f64() * 1000.0 / dirty_iters as f64,
        "clone_simulation": stats_us(clone_us),
        "parallel_restore_plus_1_step": parallel,
    });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
