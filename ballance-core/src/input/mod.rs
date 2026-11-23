//! Sampled device state consumed by one engine frame. File decoding, device
//! capture and recording-specific key conversion belong to the caller.

use serde::{Deserialize, Serialize};

use crate::utility::DeltaTime;
use crate::{Error, Result};

mod device;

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

impl virtools_runtime::FrameInput for InputFrame {
    fn delta_millis(&self) -> f32 {
        self.delta.millis()
    }
    fn key_held(&self, scan_code: u8) -> bool {
        self.state.keyboard.is_held(scan_code)
    }
    fn held_keys(&self) -> [u64; 4] {
        self.state.keyboard.held
    }
    fn mouse_button(&self, button: usize) -> bool {
        button < 32 && self.state.mouse.buttons & (1 << button) != 0
    }
    fn mouse_absolute(&self) -> Option<[f32; 2]> {
        self.state.mouse.absolute_position
    }
    fn mouse_relative(&self) -> [f32; 3] {
        [
            self.state.mouse.relative_motion[0],
            self.state.mouse.relative_motion[1],
            self.state.mouse.wheel,
        ]
    }
    fn validate(&self) -> Result<()> {
        self.state.validate()
    }
}
