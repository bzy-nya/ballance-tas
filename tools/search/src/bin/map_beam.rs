//! Evaluate branches of a 264 Hz recording using input masks. See docs/cloudfall-sr.md.
use ballance_core::{
    Simulation,
    input::InputFrame,
    observation::ObservationMode,
    runtime::GameplayRuntime,
    simulation::{ExtraRewardMode, SimulationCheckpoint},
    tas_support::{FrameEventFlags, PlayMinionMode, SearchTracker},
};
use ballance_tas::{
    replay,
    tas::{Buttons, KeyBindings, KeyboardSemantics, Recording},
};
use rayon::prelude::*;
use serde::Deserialize;
use std::{
    error::Error,
    io::{self, BufRead, Write},
    path::Path,
    sync::Arc,
};
type State = Simulation<SearchTracker>;
type Point = Arc<SimulationCheckpoint<SearchTracker>>;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
// One map per worker process. Do not cache a missing map before the first load.
fn point_rows(s: &State) -> Result<&'static [u32]> {
    static ROWS: std::sync::OnceLock<Vec<u32>> = std::sync::OnceLock::new();
    if let Some(rows) = ROWS.get() {
        return Ok(rows);
    }
    let Some(rows) = s.runtime_state().placement_indices("P_Extra_Point") else {
        return Ok(&[]);
    };
    if rows.len() > u32::BITS as usize {
        return Err("pickup mask exceeds 32 bits".into());
    }
    Ok(ROWS.get_or_init(|| rows))
}
#[derive(serde::Serialize)]
#[serde(untagged)]
enum Row {
    Normal([f64; 18]),
    Checked([f64; 19]),
    Observed(Vec<f64>),
}
fn picked(s: &State) -> Result<u32> {
    let mut flags = 0u32;
    for (j, &index) in point_rows(s)?.iter().enumerate() {
        if s.runtime_state().is_collected(index) {
            flags |= 1 << j;
        }
    }
    Ok(flags)
}
thread_local! { static LOCAL: std::cell::RefCell<Option<State>> = const {std::cell::RefCell::new(None)}; }
fn support(s: &State) -> Result<()> {
    use ballance_core::physics::world::Shape;
    let id = s
        .observation()
        .and_then(|o| o.world.as_ref()?.level.as_ref()?.ball_entity)
        .ok_or("missing player")?;
    let b = s.physics_world().body(id)?;
    fn get(sh: &Shape, v: &mut Vec<[f64; 3]>) {
        match sh {
            Shape::Convex(m) | Shape::TriangleMesh(m) => v.extend_from_slice(&m.vertices),
            Shape::Compound(children) => {
                for t in children {
                    get(t, v);
                }
            }
            _ => (),
        }
    }
    let mut vertices = Vec::new();
    get(&b.shape, &mut vertices);
    if vertices.is_empty() {
        return Err("no paper hull".into());
    }
    println!(
        "{}",
        serde_json::json!({"vertices":vertices,"pos":b.position,"quat":b.orientation,
        "matrix":b.matrix(),"origin":b.origin(),"measured":measure(s)?.to_vec()})
    );
    Ok(())
}
fn ledger(s: &State, id: Option<u32>) -> Result<()> {
    let rt = s.runtime_state();
    let sc = rt.scene().borrow();
    let p = rt.parameters();
    for k in sc.tables.keys() {
        let tb = &sc.tables[k];
        let name = sc
            .object(*k)
            .map(|v| String::from_utf8_lossy(&v.name))
            .unwrap_or_default();
        let shape = (
            tb.rows.len(),
            tb.rows.first().map(|row| row.len()).unwrap_or(0),
        );
        if let Some(key) = id {
            if key != *k {
                continue;
            }
            for j in 0..tb.rows.len() as i32 {
                let sector = tb.cell_value(j, 0, p)?.and_then(|v| v.as_int().ok());
                let owner = tb
                    .cell_value(j, 3, p)?
                    .and_then(|v| v.object_id().ok().flatten());
                let live = tb.cell_value(j, 4, p)?.and_then(|v| v.boolean().ok());
                let label = owner
                    .and_then(|u| sc.object(u).ok())
                    .map(|v| String::from_utf8_lossy(&v.name))
                    .unwrap_or_default();
                println!(
                    "{} {} {:?} {:?} {:?} {} {:?}",
                    k, j, sector, owner, live, label, tb.rows[j as usize][1]
                );
            }
        } else if shape.0 >= 5 && shape.1 >= 4 {
            println!("{} {} {} {}", k, shape.0, shape.1, name);
        }
    }
    Ok(())
}
fn positions(s: &State, lo: &[String]) -> Result<()> {
    let sc = s.runtime_state().scene().borrow();
    let range = lo
        .iter()
        .map(|x| x.parse::<f32>())
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if range.len() != 6 {
        return Err("require minx miny minz maxx maxy maxz".into());
    }
    for x in sc.objects() {
        let id = x.id;
        let Ok(m) = sc.matrix(id) else { continue };
        if (0..3).any(|j| m[3][j] < range[j] || m[3][j] > range[j + 3]) {
            continue;
        }
        println!(
            "{}",
            serde_json::json!([id, String::from_utf8_lossy(&x.name), m])
        );
    }
    Ok(())
}
fn probe_motion(s: &mut State, controls: &[InputFrame], sequence: &[u32]) -> Result<()> {
    for (j, key) in sequence.iter().enumerate() {
        s.step_with_observation(
            &controls[(*key & 0x1ff) as usize],
            ObservationMode::Gameplay,
        )?;
        let Some(id) = s
            .observation()
            .and_then(|o| o.world.as_ref()?.level.as_ref()?.ball_entity)
        else {
            continue;
        };
        let w = s.physics_world();
        let b = w.body(id)?;
        let row = measure(s)?;
        let debug = format!("{b:?}");
        let desc = debug
            .rsplit_once(", forces: ")
            .and_then(|(_, tail)| tail.split_once(", rebuilt_force_count: "))
            .map(|z| z.0);
        let p = w.progress();
        println!(
            "{j} {key} {id} psi={} t={} raw={:?} v={:?} a={:?} pos={:?} vel={:?} om={:?} F={}",
            p.psi_steps,
            p.time_seconds,
            &row[..3],
            &row[3..6],
            &row[6..9],
            b.matrix()[3],
            b.velocity,
            b.angular_velocity,
            desc.unwrap_or("?")
        );
    }
    Ok(())
}
#[derive(Deserialize)]
struct Query {
    branch: Vec<(usize, Vec<u32>)>,
    #[serde(default)]
    samples: Vec<usize>, // number of raw inputs played since start of this branch
    #[serde(default)]
    store: bool, // store terminal states, address them by batch index
    #[serde(default)]
    raw: bool, // otherwise one byte per pair of equal inputs
    #[serde(default)]
    pickups: bool, // send explicit game object flags too
    #[serde(default)]
    contact_ids: Vec<u32>, // observe contacts, no changes to physics
    #[serde(default)]
    reset: bool, // reuse initial root for another search
    #[serde(default)]
    advance: bool, // replace the current frontier with all terminal states
    #[serde(default)]
    select: Option<Vec<usize>>, // select previous stored states
}
fn measure(s: &State) -> Result<[f64; 18]> {
    let obs = s.observation().ok_or("no observation")?;
    let level = obs
        .world
        .as_ref()
        .and_then(|w| w.level.as_ref())
        .ok_or("missing level")?;
    let mut r = [0.0; 18];
    if let Some(ball) = &obs.ball {
        for j in 0..3 {
            r[j] = ball.position[j] as f64;
            r[j + 3] = ball.velocity[j] as f64;
            r[j + 6] = ball.angular_velocity.unwrap_or_default()[j] as f64;
        }
        if let Some(id) = level.ball_entity
            && let Ok(b) = s.physics_world().body(id)
        {
            r[12..16].copy_from_slice(&b.orientation);
        }
        r[16] = match level.ball_kind.as_deref() {
            Some("Ball_Paper") => 1.,
            Some("Ball_Wood") => 2.,
            Some("Ball_Stone") => 3.,
            _ => 4.,
        }
    }
    r[9] = level.sector as f64;
    r[10] = level.score as f64;
    r[11] = level.lives as f64;
    r[17] = s.hooks().timer_state().sr_api_ms as f64;
    Ok(r)
}
fn roll(
    s: &mut State,
    controls: &[InputFrame],
    keys: &[u32],
    q: &Query,
) -> Result<(Vec<Row>, Option<Point>)> {
    let repeat = if q.raw { 1 } else { 2 };
    let limit = keys.len() * repeat;
    let mut samples = Vec::with_capacity(q.samples.len() + 1);
    let mut j = 0;
    // Presence, peak normal impulse, signed forward normal at that peak,
    // first/strongest index and impulse budget for each watched body.
    let mut ledger = vec![0.; 6 * q.contact_ids.len()];
    for i in 0..limit {
        let input = &controls[(keys[i / repeat] & 0x1ff) as usize];
        if i + 1 == limit || q.samples.get(j) == Some(&(i + 1)) {
            s.step_with_observation(input, ObservationMode::Gameplay)?;
            let base = measure(s)?;
            if q.pickups {
                let mut row = [0.; 19];
                row[..18].copy_from_slice(&base);
                row[18] = picked(s)? as f64;
                samples.push(Row::Checked(row));
            } else {
                samples.push(Row::Normal(base));
            }
            j += 1;
        } else {
            s.step_headless(input)?;
        }
        if !q.contact_ids.is_empty() {
            // Read the live identity after every step, including material changes
            // and respawns where the cached observation can be absent.
            let pid = s
                .runtime_state()
                .level_progress()
                .and_then(|level| level.active_ball);
            let world = s.physics_world();
            for c in world.contacts() {
                for (j, &id) in q.contact_ids.iter().enumerate() {
                    let direction = if c.key.b == id && Some(c.key.a) == pid {
                        -1.
                    } else if c.key.a == id && Some(c.key.b) == pid {
                        1.
                    } else {
                        continue;
                    };
                    let entry = &mut ledger[6 * j..6 * j + 6];
                    if entry[0] == 0. {
                        entry[3] = (i + 1) as f64;
                    }
                    entry[0] += 1.;
                    entry[5] += c.normal_impulse as f64;
                    if (c.normal_impulse as f64) > entry[1] || entry[0] == 1. {
                        entry[1] = c.normal_impulse as f64;
                        entry[2] = direction * c.normal[2] as f64;
                        entry[4] = (i + 1) as f64;
                    }
                }
            }
        }
        if s.hooks()
            .frame_events()
            .intersects(FrameEventFlags::GAME_OVER)
            && i + 1 < limit
        {
            return Ok((Vec::new(), None));
        }
    }
    if !ledger.is_empty()
        && let Some(last) = samples.pop()
    {
        let mut v = match last {
            Row::Checked(a) => a.to_vec(),
            Row::Normal(a) => a.to_vec(),
            Row::Observed(a) => a,
        };
        v.extend(ledger);
        samples.push(Row::Observed(v));
    }
    let sn = if q.store || q.advance {
        Some(Arc::new(s.checkpoint()?))
    } else {
        None
    };
    Ok((samples, sn))
}
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    if args.len() < 4 {
        return Err("map_beam RECORD.tas START WORKERS [OPTION]".into());
    }
    let data = Recording::decode(&std::fs::read(&args[1])?)?;
    let first: usize = args[2].parse()?;
    let workers: usize = args[3].parse()?;
    if !(1..=24).contains(&workers) || first >= data.frames().len() {
        return Err("worker or start range".into());
    }
    let dt = (1000f32 / 264f32).to_bits();
    if data
        .frames()
        .iter()
        .any(|f| f.delta.millis().to_bits() != dt)
    {
        return Err("264 Hz only".into());
    }
    rayon::ThreadPoolBuilder::new()
        .num_threads(workers)
        .build_global()?;
    let (bootstrap, _) = replay::bootstrap_headless(
        Path::new("assets"),
        std::env::var("HS_SLOT")
            .unwrap_or_else(|_| "3".into())
            .parse()?,
        GameplayRuntime::Rules,
        ExtraRewardMode::Simulate,
        PlayMinionMode::Original,
        true,
    )?;
    let mut s = bootstrap.into_search()?;
    let semantics = if std::env::var("BALLANCE_TASSUPPORT_R3").as_deref() == Ok("1") {
        KeyboardSemantics::TasSupportR3HeldOnly
    } else {
        KeyboardSemantics::LegacyHeldOnly
    };
    let palette = Recording::new(
        (0..512)
            .map(|u| {
                let mut f = data.frames()[0];
                f.keys = Buttons(u);
                f
            })
            .collect(),
    )?;
    let controls: Vec<_> = palette.inputs(KeyBindings::default(), semantics).collect();
    let events = args.get(4).is_some_and(|x| x == "--events");
    // Observe the same fixed inputs without changing the world or stepping
    // an extra frame. The log is independent from the branch-search worker.
    let contacts_from = if args.get(4).is_some_and(|x| x == "--contact-log") {
        Some(args.get(5).ok_or("missing log start")?.parse::<usize>()?)
    } else {
        None
    };
    let watch: Vec<u32> = args.iter().skip(6).filter_map(|x| x.parse().ok()).collect();
    let mut previous = 0;
    for (i, f) in data.frames().iter().take(first).enumerate() {
        if contacts_from.is_some_and(|t| i >= t) {
            s.step_with_observation(
                &controls[(f.keys.0 & 0x1ff) as usize],
                ObservationMode::Gameplay,
            )?;
            let level = s
                .observation()
                .and_then(|o| o.world.as_ref()?.level.as_ref())
                .ok_or("level")?;
            let world = s.physics_world();
            let player = level.ball_entity;
            let state = measure(&s)?;
            let contacts: Vec<_> = world
                .contacts()
                .filter(|c| Some(c.key.a) == player || Some(c.key.b) == player)
                .map(|c| serde_json::json!([c.key.a, c.key.b, c.point, c.normal, c.normal_impulse]))
                .collect();
            let bodies: Vec<_> = watch
                .iter()
                .map(|&id| {
                    serde_json::json!([
                        id,
                        world.body(id).ok().map(|b| serde_json::json!([
                            b.origin(),
                            b.orientation,
                            b.velocity,
                            b.angular_velocity,
                            b.sleeping
                        ]))
                    ])
                })
                .collect();
            println!(
                "{}",
                serde_json::json!([
                    i,
                    f.keys.0,
                    world.progress().psi_steps,
                    player,
                    state.to_vec(),
                    contacts,
                    bodies,
                    picked(&s)?
                ])
            );
            continue;
        }
        if i + 1 == first && args.get(4).is_some_and(|x| x == "--ledger") {
            s.step_with_observation(
                &controls[(f.keys.0 & 0x1ff) as usize],
                ObservationMode::Gameplay,
            )?;
            return ledger(&s, args.get(5).and_then(|x| x.parse().ok()));
        }
        if i + 1 == first && args.get(4).is_some_and(|x| x == "--xyz") {
            s.step_with_observation(
                &controls[(f.keys.0 & 0x1ff) as usize],
                ObservationMode::Gameplay,
            )?;
            return positions(&s, &args[5..]);
        }
        if i + 1 == first && args.get(4).is_some_and(|x| x == "--support") {
            s.step_with_observation(
                &controls[(f.keys.0 & 0x1ff) as usize],
                ObservationMode::Gameplay,
            )?;
            return support(&s);
        }
        s.step_headless(&controls[(f.keys.0 & 0x1ff) as usize])?;
        if events {
            let bits = picked(&s)?;
            for (j, r) in point_rows(&s)?.iter().enumerate() {
                if (bits ^ previous) & (1 << j) != 0 {
                    println!("{} {} {} {}", i, j, r, (bits >> j) & 1);
                }
            }
            previous = bits;
        }
    }
    if events || contacts_from.is_some() {
        return Ok(());
    }
    if args.get(4).is_some_and(|x| x == "--point-rows") {
        println!("{}", serde_json::to_string(point_rows(&s)?)?);
        return Ok(());
    }
    if args.get(4).is_some_and(|x| x == "--probe-motion") {
        let sequence = args
            .get(5)
            .ok_or("missing input sequence")?
            .split(',')
            .map(|u| u.parse::<u32>())
            .collect::<std::result::Result<Vec<_>, _>>()?;
        return probe_motion(&mut s, &controls, &sequence);
    }
    let mut roots = vec![Arc::new(s.checkpoint()?)];
    let original = roots[0].clone();
    let mut last: Vec<Option<Point>> = Vec::new();
    let mut out = io::BufWriter::new(io::stdout().lock());
    writeln!(out, "READY")?;
    out.flush()?;
    for line in io::stdin().lock().lines() {
        let q: Query = serde_json::from_str(&line?)?;
        if q.reset {
            roots = vec![original.clone()];
            last.clear();
        }
        if let Some(sel) = &q.select {
            roots = sel
                .iter()
                .map(|&i| {
                    last.get(i)
                        .and_then(Option::as_ref)
                        .cloned()
                        .ok_or("selected checkpoint is unavailable")
                })
                .collect::<std::result::Result<_, _>>()?;
            last.clear();
        }
        if (q.store || q.advance) && q.branch.len() > 1024 {
            return Err("frontier too large".into());
        }
        if q.branch.iter().any(|(i, _)| *i >= roots.len()) {
            return Err("unknown branch parent".into());
        }
        let floor = (q.branch.len() / (workers * 3)).max(1);
        let results: Vec<_> = q
            .branch
            .par_iter()
            .with_min_len(floor)
            .map(|(i, k)| {
                LOCAL.with(|cell| {
                    let mut local = cell.borrow_mut();
                    let worker = &mut *local;
                    let root = &roots[*i];
                    let mut attempt = || -> Result<_> {
                        let s = match worker {
                            Some(v) => {
                                v.restore_checkpoint(root)?;
                                v
                            }
                            None => worker.insert(root.clone_simulation()?),
                        };
                        roll(s, &controls, k, &q)
                    };
                    attempt().unwrap_or_else(|e| {
                        eprintln!("rejected parent {}: {}", i, e);
                        (Vec::new(), None)
                    })
                })
            })
            .collect();
        let (states, states_to_store): (Vec<_>, Vec<_>) = results.into_iter().unzip();
        if q.advance {
            roots = states_to_store
                .into_iter()
                .collect::<Option<Vec<_>>>()
                .ok_or("cannot advance a rejected branch")?;
            last.clear();
        } else if q.store {
            last = states_to_store;
        }
        serde_json::to_writer(&mut out, &states)?;
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}
