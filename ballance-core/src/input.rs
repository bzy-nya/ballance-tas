//! Sampled device state consumed by one engine frame. File decoding, device
//! capture and recording-specific key conversion belong to the caller.

use serde::{Deserialize, Serialize};

use crate::physics::DeltaTime;
use crate::{Error, Result};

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

/// Dense, allocation-free state of all 256 CK keyboard scan codes.
/// A frame can mark the same key as both held and released. This preserves
/// recordings that report a release on the last held frame.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyboardState {
    pub held: [u64; 4],
    pub released: [u64; 4],
}

impl KeyboardState {
    pub fn set(&mut self, scan_code: u8, held: bool, released: bool) {
        let word = usize::from(scan_code) / 64;
        let bit = 1u64 << (scan_code % 64);
        self.held[word] = (self.held[word] & !bit) | if held { bit } else { 0 };
        self.released[word] = (self.released[word] & !bit) | if released { bit } else { 0 };
    }

    pub fn is_held(&self, scan_code: u8) -> bool {
        self.held[usize::from(scan_code) / 64] & (1u64 << (scan_code % 64)) != 0
    }

    pub fn is_released(&self, scan_code: u8) -> bool {
        self.released[usize::from(scan_code) / 64] & (1u64 << (scan_code % 64)) != 0
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct MouseState {
    pub buttons: u32,
    pub released_buttons: u32,
    /// CK viewport pixel coordinates, when available. Viewport geometry belongs
    /// in [`crate::runtime::RuntimeIdentity::settings`]. None leaves the
    /// absolute cursor unspecified.
    pub absolute_position: Option<[f32; 2]>,
    pub relative_motion: [f32; 2],
    pub wheel: f32,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ButtonState {
    pub held: bool,
    pub released: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JoystickState {
    pub device: u8,
    /// Position XYZ followed by rotation XYZ, in the target CK API's units.
    pub axes: [f32; 6],
    pub sliders: [f32; 2],
    pub buttons: Vec<ButtonState>,
    /// Target CK POV angle; None means centered/absent, not angle zero.
    pub pov: Option<f32>,
}
