//! Owned, `Send` native simulation world without `Rc` or Virtools graph environments.
use crate::{Error, Result};
use ballance_host::scene::{
    PresentationSnapshot, SceneContext, SceneSnapshot,
    parameters::{ParameterGraph, ParameterGraphSnapshot},
};
use std::cell::RefCell;

/// Owns the live scene and parameter graph for a native `Runtime`.
///
/// Unlike Virtools' `SharedScene = Rc<RefCell<SceneContext>>` and `ParameterContext(Rc<Graph>)`,
/// `NativeWorld` contains zero `Rc` handles and is natively `Send`.
pub struct NativeWorld {
    pub(crate) scene: RefCell<SceneContext>,
    pub(crate) values: ParameterGraph,
}

/// Thread-safe, `RefCell`-free snapshot of `NativeWorld` for cross-thread checkpoints.
#[derive(Clone)]
pub struct WorldSnapshot {
    pub(crate) scene: SceneSnapshot,
    pub(crate) values: ParameterGraphSnapshot,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send::<NativeWorld>();
    assert_send_sync::<WorldSnapshot>();
};

impl Default for NativeWorld {
    fn default() -> Self {
        Self {
            scene: RefCell::new(SceneContext::default()),
            values: ParameterGraph::indexed(),
        }
    }
}

impl NativeWorld {
    pub fn scene(&self) -> &RefCell<SceneContext> {
        &self.scene
    }

    pub fn scene_mut(&mut self) -> &mut SceneContext {
        self.scene.get_mut()
    }

    pub fn values(&self) -> &ParameterGraph {
        &self.values
    }

    pub fn set_headless_presentation(&mut self, enabled: bool) -> Result<()> {
        self.scene.get_mut().set_headless_presentation(enabled)
    }

    pub fn headless_presentation(&self) -> bool {
        self.scene.borrow().headless_presentation()
    }

    pub fn presentation_snapshot(&self) -> PresentationSnapshot {
        self.scene.borrow().presentation_snapshot()
    }

    pub fn snapshot(&self) -> Result<WorldSnapshot> {
        let scene = self
            .scene
            .try_borrow()
            .map_err(|_| Error("native checkpoint requires an idle scene".into()))?;
        Ok(WorldSnapshot {
            scene: scene.snapshot(),
            values: self.values.snapshot(),
        })
    }

    pub fn from_snapshot(snapshot: WorldSnapshot) -> Self {
        Self {
            scene: RefCell::new(snapshot.scene.into_scene()),
            values: ParameterGraph::from_snapshot(snapshot.values),
        }
    }

    pub fn restore_snapshot(&mut self, snapshot: &WorldSnapshot) -> Result<()> {
        let mut scene = self
            .scene
            .try_borrow_mut()
            .map_err(|_| Error("native checkpoint restore requires an idle scene".into()))?;
        scene.restore_snapshot(&snapshot.scene);
        drop(scene);
        self.values.restore_snapshot(&snapshot.values);
        Ok(())
    }
}
