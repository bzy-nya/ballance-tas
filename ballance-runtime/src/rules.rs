//! Level lifecycle transitions and typed behavior bindings.
use crate::level::FramePlan;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Boot,
    Menu,
    Loading,
    Starting,
    Playing,
    Paused,
    Dead,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CounterEvent {
    StartLevel,
    Pause,
    Resume,
    Enable,
    Disable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LoadAction {
    SelectLevel,
    RequestLevelLoad,
    PlayMenuLoadSound,
    HideBlackScreen,
    ExitMainMenu,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    LoadSelectedLevel {
        frames: u32,
        actions: Vec<LoadAction>,
    },
    ResetReplayClock {
        frames: u32,
    },
    ReachInputAnchor,
    Counter {
        event: CounterEvent,
    },
    BeginCheckpoint,
    CommitCheckpoint,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Transition {
    pub event: String,
    #[serde(default)]
    pub from: Vec<State>,
    pub to: Option<State>,
    pub actions: Vec<Action>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Definition {
    pub version: u32,
    pub level: u8,
    pub frame: FramePlan,
    pub initial: State,
    pub transitions: Vec<Transition>,
}

#[derive(Debug)]
pub struct Machine {
    definition: Definition,
    state: State,
    checkpoint_pending: bool,
    checkpoints: u32,
}

impl Machine {
    pub fn new(definition: Definition) -> Option<Self> {
        if definition.version != 1
            || definition.level == 0
            || !definition.frame.valid()
            || definition.transitions.iter().any(|t| {
                t.event.is_empty() || t.actions.iter().any(|action| {
                    matches!(action, Action::LoadSelectedLevel { actions, .. } if actions.is_empty())
                })
            })

        {
            return None;
        }
        Some(Self {
            state: definition.initial,
            definition,
            checkpoint_pending: false,
            checkpoints: 0,
        })
    }

    pub fn frame(&self) -> &FramePlan {
        &self.definition.frame
    }

    pub fn state(&self) -> State {
        self.state
    }

    pub fn checkpoints(&self) -> u32 {
        self.checkpoints
    }

    pub fn signal(&mut self, event: &str) -> &[Action] {
        let Some(transition) = self
            .definition
            .transitions
            .iter()
            .find(|t| t.event == event && (t.from.is_empty() || t.from.contains(&self.state)))
        else {
            return &[];
        };
        if let Some(state) = transition.to {
            self.state = state;
        }
        &transition.actions
    }

    pub fn begin_checkpoint(&mut self) {
        self.checkpoint_pending = true;
    }

    pub fn commit_checkpoint(&mut self) {
        if std::mem::take(&mut self.checkpoint_pending) {
            self.checkpoints += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching_transition_keeps_action_order_and_respects_current_state() {
        let mut machine = Machine::new(Definition {
            version: 1,
            level: 1,
            frame: FramePlan {
                entry: "Base".into(),
                scene: "Level_01".into(),
                phases: crate::level::Phase::ORDER,
            },
            initial: State::Menu,
            transitions: vec![
                Transition {
                    event: "Load".into(),
                    from: vec![State::Menu],
                    to: Some(State::Loading),
                    actions: vec![
                        Action::ResetReplayClock { frames: 1 },
                        Action::ReachInputAnchor,
                    ],
                },
                Transition {
                    event: "Load".into(),
                    from: vec![],
                    to: None,
                    actions: vec![Action::ReachInputAnchor],
                },
            ],
        })
        .unwrap();

        assert_eq!(
            machine.signal("Load"),
            [
                Action::ResetReplayClock { frames: 1 },
                Action::ReachInputAnchor
            ]
        );
        assert_eq!(machine.state(), State::Loading);
        assert_eq!(machine.signal("Load"), [Action::ReachInputAnchor]);
        assert!(machine.signal("Other").is_empty());
    }
}
