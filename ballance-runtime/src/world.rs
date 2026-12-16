//! Owned, `Send` native simulation world without `Rc` or Virtools graph environments.
use crate::{
    Error, Result,
    game::state::{GameSnapshot, GameState},
};
use ballance_host::scene::{
    PresentationSnapshot, SceneContext, SceneSnapshot,
    parameters::{ParameterDataSnapshot, ParameterGraph},
};
use std::cell::RefCell;

/// Owns the live scene and parameter graph for a native `Runtime`.
///
/// Unlike Virtools' `SharedScene = Rc<RefCell<SceneContext>>` and `ParameterContext(Rc<Graph>)`,
/// `NativeWorld` contains zero `Rc` handles and is natively `Send`.
pub struct NativeWorld {
    pub(crate) scene: RefCell<SceneContext>,
    pub(crate) values: ParameterGraph,
    pub(crate) game: GameState,
}

/// Thread-safe, `RefCell`-free snapshot of `NativeWorld` for cross-thread checkpoints.
#[derive(Clone)]
pub struct WorldSnapshot {
    pub(crate) scene: SceneSnapshot,
    pub(crate) values: ParameterDataSnapshot,
    game: GameSnapshot,
}

const _: fn() = || {
    fn assert_send<T: Send>() {}
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send::<NativeWorld>();
    assert_send_sync::<WorldSnapshot>();
};

impl Default for NativeWorld {
    fn default() -> Self {
        let game = GameState::default();
        Self {
            scene: RefCell::new(SceneContext::default()),
            values: ParameterGraph::projecting(&game.progress),
            game,
        }
    }
}

impl NativeWorld {
    pub fn scene(&self) -> ballance_host::scene::WorldView<'_> {
        ballance_host::scene::WorldView::new(&self.scene)
    }

    pub(crate) fn scene_mut(&mut self) -> &mut SceneContext {
        self.scene.get_mut()
    }

    pub fn values(&self) -> &dyn ballance_host::scene::parameters::ParameterReader {
        &self.values
    }

    pub fn edit(&mut self) -> ballance_host::scene::WorldEdit<'_> {
        ballance_host::scene::WorldEdit::new(&self.scene, &self.values)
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
            values: self.values.snapshot_data(),
            game: self.game.snapshot(),
        })
    }

    pub fn from_snapshot(snapshot: WorldSnapshot) -> Self {
        let game = GameState::from_snapshot(snapshot.game);
        Self {
            scene: RefCell::new(snapshot.scene.into_scene()),
            values: ParameterGraph::from_data(snapshot.values, &game.progress),
            game,
        }
    }

    pub fn restore_snapshot(&mut self, snapshot: &WorldSnapshot) -> Result<()> {
        let mut scene = self
            .scene
            .try_borrow_mut()
            .map_err(|_| Error("native checkpoint restore requires an idle scene".into()))?;
        scene.restore_snapshot(&snapshot.scene);
        drop(scene);
        self.values.restore_data(&snapshot.values);
        self.game.restore(&snapshot.game);
        Ok(())
    }
}
