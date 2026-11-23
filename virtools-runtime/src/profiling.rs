//! Wall-clock timings for the current thread's replay window.

use ballance_runtime::level::Phase;
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default)]
struct Timing {
    calls: u64,
    elapsed: Duration,
}

impl Timing {
    fn record(&mut self, elapsed: Duration) {
        self.calls += 1;
        self.elapsed += elapsed;
    }

    fn total_ms(self) -> f64 {
        self.elapsed.as_secs_f64() * 1_000.
    }
}

#[derive(Default)]
struct Profile {
    phases: [Timing; Phase::ORDER.len()],
    script_indices: BTreeMap<String, BTreeMap<u32, usize>>,
    scripts: Vec<Script>,
    components: Option<[Timing; Component::NAMES.len()]>,
}

struct Script {
    instance: String,
    slot: u32,
    name: String,
    timing: Timing,
}

thread_local! {
    static PROFILE: RefCell<Option<Profile>> = const { RefCell::new(None) };
}

#[derive(Serialize)]
pub struct Report {
    clock: &'static str,
    phases: Vec<PhaseTiming>,
    scripts: Vec<ScriptTiming>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    components: BTreeMap<&'static str, ComponentTiming>,
}

#[derive(Clone, Copy)]
pub(crate) enum Component {
    DepthScan,
    BallScan,
    ObjectCopy,
}

impl Component {
    const NAMES: [&'static str; 3] = ["depth_scan", "ball_scan", "object_copy"];
}

#[derive(Serialize)]
struct ComponentTiming {
    calls: u64,
    total_ms: f64,
}

#[derive(Serialize)]
struct PhaseTiming {
    phase: Phase,
    calls: u64,
    total_ms: f64,
}

#[derive(Serialize)]
struct ScriptTiming {
    instance: String,
    slot: u32,
    name: String,
    calls: u64,
    total_ms: f64,
}

pub fn start() {
    PROFILE.set(Some(Profile {
        components: std::env::var_os("BALLANCE_RUNTIME_DETAIL_PROFILE")
            .map(|_| [Timing::default(); Component::NAMES.len()]),
        ..Profile::default()
    }));
}

pub fn finish() -> Report {
    let profile = PROFILE.take().expect("runtime profiling must be started");
    let phases = Phase::ORDER
        .into_iter()
        .map(|phase| {
            let timing = profile.phases[phase as usize];
            PhaseTiming {
                phase,
                calls: timing.calls,
                total_ms: timing.total_ms(),
            }
        })
        .collect();
    let mut scripts: Vec<_> = profile
        .scripts
        .into_iter()
        .map(|script| ScriptTiming {
            instance: script.instance,
            slot: script.slot,
            name: script.name,
            calls: script.timing.calls,
            total_ms: script.timing.total_ms(),
        })
        .collect();
    scripts.sort_by(|a, b| b.total_ms.total_cmp(&a.total_ms));
    Report {
        clock: "wall",
        phases,
        scripts,
        components: profile.components.map_or_else(BTreeMap::new, |components| {
            Component::NAMES
                .into_iter()
                .zip(components.map(|timing| ComponentTiming {
                    calls: timing.calls,
                    total_ms: timing.total_ms(),
                }))
                .collect()
        }),
    }
}

enum Scope {
    Phase(Phase),
    Script(usize),
    Component(Component),
}

pub(crate) struct Span {
    scope: Scope,
    start: Instant,
}

pub(crate) fn phase(phase: Phase) -> Option<Span> {
    PROFILE.with_borrow(|profile| {
        profile.as_ref().map(|_| Span {
            scope: Scope::Phase(phase),
            start: Instant::now(),
        })
    })
}

pub(crate) fn component(component: Component) -> Option<Span> {
    PROFILE.with_borrow(|profile| {
        profile.as_ref()?.components.as_ref().map(|_| Span {
            scope: Scope::Component(component),
            start: Instant::now(),
        })
    })
}

pub(crate) fn script(instance: &str, slot: u32, name: impl FnOnce() -> String) -> Option<Span> {
    PROFILE.with_borrow_mut(|state| {
        let profile = state.as_mut()?;
        let index = profile
            .script_indices
            .get(instance)
            .and_then(|slots| slots.get(&slot));
        let index = match index {
            Some(&index) => index,
            None => {
                let index = profile.scripts.len();
                profile.scripts.push(Script {
                    instance: instance.to_owned(),
                    slot,
                    name: name(),
                    timing: Timing::default(),
                });
                profile
                    .script_indices
                    .entry(instance.to_owned())
                    .or_default()
                    .insert(slot, index);
                index
            }
        };
        Some(Span {
            scope: Scope::Script(index),
            start: Instant::now(),
        })
    })
}

impl Drop for Span {
    fn drop(&mut self) {
        let elapsed = self.start.elapsed();
        PROFILE.with_borrow_mut(|state| {
            if let Some(profile) = state {
                match self.scope {
                    Scope::Phase(phase) => profile.phases[phase as usize].record(elapsed),
                    Scope::Script(index) => profile.scripts[index].timing.record(elapsed),
                    Scope::Component(component) => {
                        if let Some(times) = &mut profile.components {
                            times[component as usize].record(elapsed);
                        }
                    }
                }
            }
        });
    }
}
