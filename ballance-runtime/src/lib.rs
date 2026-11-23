//! Deterministic Ballance gameplay rules. A host supplies sampled inputs and
//! scene positions, executes resulting transitions and advances physics.
pub mod assembly;
pub mod effect;
pub mod energy;
pub mod level;
pub mod machines;
mod proximity;
pub mod reward;
pub mod rules;
pub mod scan;
pub mod signals;
pub mod wave;

pub use proximity::{DistanceRule, Proximity, ProximitySample, Trigger};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyTransition {
    Held,
    Pressed,
    Released,
}

/// Evaluate a chord against its last sampled state. Activation starts a fresh
/// chord, so a key already held on that frame enters the pressed state.
pub fn key_transition(was_held: bool, held: bool, restart: bool) -> KeyTransition {
    match (was_held && !restart, held) {
        (false, true) => KeyTransition::Pressed,
        (true, false) => KeyTransition::Released,
        _ => KeyTransition::Held,
    }
}

/// Authored timing gate for level start, respawn, and scripted transitions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Delay {
    pub elapsed_ms: f32,
    pub complete: bool,
}

pub fn delay(elapsed_ms: f32, duration_ms: f32, delta_ms: f32) -> Option<Delay> {
    let elapsed_ms = elapsed_ms + delta_ms;
    (elapsed_ms.is_finite() && duration_ms.is_finite()).then_some(Delay {
        elapsed_ms,
        complete: elapsed_ms >= duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_chords_restart_and_release_once() {
        assert_eq!(key_transition(false, true, false), KeyTransition::Pressed);
        assert_eq!(key_transition(true, true, false), KeyTransition::Held);
        assert_eq!(key_transition(true, true, true), KeyTransition::Pressed);
        assert_eq!(key_transition(true, false, false), KeyTransition::Released);
        assert_eq!(key_transition(false, false, false), KeyTransition::Held);
    }

    #[test]
    fn delay_counts_supplied_frame_durations_through_the_boundary() {
        let first = delay(0., 5., 0.75).unwrap();
        assert!(!first.complete);
        let second = delay(first.elapsed_ms, 5., 4.25).unwrap();
        assert_eq!(
            second,
            Delay {
                elapsed_ms: 5.,
                complete: true
            }
        );
        assert!(delay(0., f32::NAN, 1.).is_none());
    }
}
