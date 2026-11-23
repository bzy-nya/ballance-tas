//! Main-thread timing for the physics benchmark's measured input window.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
pub(crate) enum Component {
    Manager,
    ManagerNotifications,
    ManagerSceneSync,
    WorldAdvance,
    Psi,
    RefreshProximities,
    FirstEvent,
    ContactSolve,
    ContactDetection,
    ContactResponse,
}

const COMPONENTS: [(Component, &str); 10] = [
    (Component::Manager, "manager"),
    (Component::ManagerNotifications, "manager_notifications"),
    (Component::ManagerSceneSync, "manager_scene_sync"),
    (Component::WorldAdvance, "world_advance"),
    (Component::Psi, "psi"),
    (Component::RefreshProximities, "refresh_proximities"),
    (Component::FirstEvent, "first_event"),
    (Component::ContactSolve, "contact_solve"),
    (Component::ContactDetection, "contact_detection"),
    (Component::ContactResponse, "contact_response"),
];

#[derive(Clone, Copy)]
struct Totals {
    calls: u64,
    elapsed: Duration,
}

const EMPTY: [Totals; COMPONENTS.len()] = [Totals {
    calls: 0,
    elapsed: Duration::ZERO,
}; COMPONENTS.len()];

thread_local! {
    static ACTIVE: Cell<bool> = const { Cell::new(false) };
    static TOTALS: RefCell<[Totals; COMPONENTS.len()]> = const { RefCell::new(EMPTY) };
}

#[derive(serde::Serialize)]
pub struct ComponentTiming {
    pub calls: u64,
    pub total_ms: f64,
}

pub fn start() {
    TOTALS.set(EMPTY);
    ACTIVE.set(true);
}

pub fn finish() -> BTreeMap<&'static str, ComponentTiming> {
    ACTIVE.set(false);
    let totals = TOTALS.replace(EMPTY);
    COMPONENTS
        .into_iter()
        .map(|(component, name)| {
            let total = totals[component as usize];
            (
                name,
                ComponentTiming {
                    calls: total.calls,
                    total_ms: total.elapsed.as_secs_f64() * 1_000.,
                },
            )
        })
        .collect()
}

pub(crate) struct Span {
    component: Component,
    start: Option<Instant>,
}

pub(crate) fn span(component: Component) -> Span {
    Span {
        component,
        start: ACTIVE.get().then(Instant::now),
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            let elapsed = start.elapsed();
            TOTALS.with_borrow_mut(|totals| {
                let total = &mut totals[self.component as usize];
                total.elapsed += elapsed;
                total.calls += 1;
            });
        }
    }
}
