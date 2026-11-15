//! Shared input frames and adapters from input sources.
//!
//! [`InputFrame`] is the engine-facing value for a single tick. Construct it
//! directly for interactive input or optimization, or use [`tas::Recording::inputs`]
//! to adapt a legacy recording. [`crate::replay::Session`] consumes these same
//! frames regardless of their source.

use serde::{Deserialize, Serialize};

use crate::utility::DeltaTime;
use crate::{Error, Result};

mod device;
pub mod tas;

pub use device::{ButtonState, JoystickState, KeyboardState, MouseState};

/// Complete sampled input for one engine tick. A backend maps these values to
/// its input manager; legacy .tas files populate the keyboard subset only.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputState {
    pub keyboard: KeyboardState,
    pub mouse: MouseState,
    pub joysticks: Vec<JoystickState>,
}

/// Input consumed by one engine tick, independent of how it was produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InputFrame {
    pub delta: DeltaTime,
    pub state: InputState,
}

impl InputState {
    pub fn validate(&self) -> Result<()> {
        if self
            .mouse
            .relative_motion
            .iter()
            .chain([&self.mouse.wheel])
            .chain(self.mouse.absolute_position.iter().flatten())
            .any(|v| !v.is_finite())
            || self
                .joysticks
                .iter()
                .flat_map(|j| j.axes.into_iter().chain(j.sliders).chain(j.pov))
                .any(|v| !v.is_finite())
        {
            return Err(Error("input axes must be finite".into()));
        }
        let mut devices = [false; 256];
        for joystick in &self.joysticks {
            if std::mem::replace(&mut devices[usize::from(joystick.device)], true) {
                return Err(Error("duplicate joystick device".into()));
            }
        }
        Ok(())
    }
}
