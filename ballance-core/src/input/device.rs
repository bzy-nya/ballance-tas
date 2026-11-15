use serde::{Deserialize, Serialize};

/// Dense, allocation-free state of all 256 CK keyboard scan codes.
/// `released` is separate because modern record playback marks a release on
/// the LAST held frame using lookahead, rather than on the next idle frame.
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
