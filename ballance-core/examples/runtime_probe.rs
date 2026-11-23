//! Trace the authored startup path; no hand-selected subgraph entry points.
use ballance_core::resources::ResourcePack;
use ballance_core::{input::InputFrame, utility::DeltaTime};
use std::path::Path;
use virtools_runtime::{
    behavior::{BlockContext, BlockResult, FlowPoint},
    host::{Host, RejectHost, RuntimeContext},
    session::Session,
};
#[derive(Default)]
struct Probe {
    outputs: std::collections::VecDeque<String>,
}
impl Host for Probe {
    fn execute(
        &mut self,
        c: &mut BlockContext<'_>,
        r: &RuntimeContext<'_>,
    ) -> virtools_runtime::Result<BlockResult> {
        RejectHost.execute(c, r)
    }
    fn flow(&mut self, p: FlowPoint, r: &RuntimeContext<'_>) -> virtools_runtime::Result<()> {
        if let FlowPoint::Output { node, slot } = p {
            let scene = r.scene.borrow();
            let source = &scene.resources[r.resource].source;
            self.outputs.push_back(format!(
                "{}:{} {} out {}",
                r.resource,
                node,
                String::from_utf8_lossy(&source.document.objects[node as usize].name),
                slot
            ));
            if self.outputs.len() > 40 {
                self.outputs.pop_front();
            }
        }
        Ok(())
    }
}
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../assets");
    let assets = ResourcePack::load(&root)?;
    let mut session = Session::default();
    for resource in assets.entries() {
        session.register(&resource.namespace, resource.scene.clone())?;
    }
    session.load_registered("base")?;
    // Optional, explicit database mount for diagnosing the installed snapshot.
    if let Some(database) = std::env::args().nth(2) {
        session
            .scene()
            .borrow_mut()
            .system
            .files
            .insert(b"..\\Database.tdb", std::fs::read(database)?);
    }
    let input = InputFrame {
        delta: DeltaTime::from_millis(1000.0 / 264.0)?,
        state: Default::default(),
    };
    let mut host = Probe::default();
    session.play(&input, &mut host)?;
    let mut failure = None;
    for frame in 0..std::env::args()
        .nth(1)
        .map(|s| s.parse())
        .transpose()?
        .unwrap_or(1000)
    {
        if let Err(error) = session.step(&input, &mut host) {
            failure = Some(format!("frame {frame}: {error}"));
            break;
        }
    }
    {
        let shared = session.scene();
        let scene = shared.borrow();
        eprintln!(
            "loaded={:?} registered_databases={} diagnostics={:?}",
            scene.resources.keys().collect::<Vec<_>>(),
            scene.database.registered.len(),
            scene
                .diagnostics
                .iter()
                .map(|(_, _, text)| String::from_utf8_lossy(text))
                .collect::<Vec<_>>()
        );
        eprintln!("last_outputs={:?}", host.outputs);
        for (&id, table) in &scene.tables {
            let object = scene.object(id)?;
            if object.name.windows(4).any(|s| s == b"Mode") {
                eprintln!(
                    "table {} {:?}",
                    String::from_utf8_lossy(&object.name),
                    table
                );
            }
        }
        for (key, resource) in &scene.resources {
            let Ok(executor) = session.executor(key) else {
                continue;
            };
            for (&node, behavior) in &resource.source.graph.behaviors {
                if behavior.prototype.is_some() && executor.is_active(node)? {
                    eprintln!(
                        "running={key}:{node} {} {:?}",
                        String::from_utf8_lossy(
                            &resource.source.document.objects[node as usize].name
                        ),
                        behavior.prototype
                    );
                }
            }
        }
        for object in scene
            .objects()
            .filter(|o| o.class == 8 && session.is_active(o.id))
        {
            eprintln!(
                "active={} {} activity={:x} owner={:?} executor_active={:?}",
                object.id,
                String::from_utf8_lossy(&object.name),
                object.activity,
                scene
                    .script_owner(object.id)
                    .and_then(|id| scene.object(id).ok())
                    .map(|o| (String::from_utf8_lossy(&o.name), o.activity)),
                session
                    .executor(&object.resource)
                    .and_then(|e| e.is_active(object.local))
            );
        }
    }
    println!(
        "frames={} resources={} objects={}",
        session.frame(),
        session.scene().borrow().resources.len(),
        session.scene().borrow().objects().count()
    );
    if let Some(failure) = failure {
        return Err(failure.into());
    }
    Ok(())
}
