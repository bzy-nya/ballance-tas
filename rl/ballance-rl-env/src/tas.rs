//! Minimal, exact `.tas` recording decoder/encoder and keyboard input palette.
use ballance_core::{
    input::{InputFrame, InputState},
    physics::DeltaTime,
};
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};
use std::io::Write;

/// The 9 valid directional key bitmasks (low 4 bits: 1=Up, 2=Down, 4=Left, 8=Right).
/// Indices 0..9 are the camera-relative discrete key indices.
pub const DIR_KEYS: [u8; 9] = [0, 1, 2, 4, 8, 5, 9, 6, 10];

/// The 9 canonical world-space XZ force directions (invariant to 90-degree camera rotations!).
/// 0: neutral, 1: +Z, 2: -Z, 3: -X, 4: +X, 5: (-X,+Z), 6: (+X,+Z), 7: (-X,-Z), 8: (+X,-Z).
pub const WORLD_DIRS: [(f32, f32); 9] = [
    (0.0, 0.0),
    (0.0, 1.0),
    (0.0, -1.0),
    (-1.0, 0.0),
    (1.0, 0.0),
    (-1.0, 1.0),
    (1.0, 1.0),
    (-1.0, -1.0),
    (1.0, -1.0),
];

/// Map a canonical world-space action `0..9` to the exact camera-relative key palette index `0..9`
/// given the current camera horizontal basis `(cam_right, cam_fwd)`.
#[inline]
pub fn world_action_to_cam_action(world_act: u8, cam_right: [f32; 2], cam_fwd: [f32; 2]) -> u8 {
    let (wx, wz) = WORLD_DIRS[(world_act as usize).min(8)];
    if wx == 0.0 && wz == 0.0 {
        return 0;
    }
    let cr = wx * cam_right[0] + wz * cam_right[1];
    let cf = wx * cam_fwd[0] + wz * cam_fwd[1];
    let mut bits = 0u32;
    if cf > 0.5 {
        bits |= 1; // Up
    } else if cf < -0.5 {
        bits |= 2; // Down
    }
    if cr < -0.5 {
        bits |= 4; // Left
    } else if cr > 0.5 {
        bits |= 8; // Right
    }
    dir_bits_to_action(bits)
}

/// Map raw camera-relative TAS key bits (`bits & 0x0f`) to the canonical world-space action `0..9`
/// given the current camera horizontal basis `(cam_right, cam_fwd)`.
/// Exact bijection for all 4 cardinal camera orientations; nearest 8-way direction mid-rotation.
#[inline]
pub fn cam_bits_to_world_action(bits: u32, cam_right: [f32; 2], cam_fwd: [f32; 2]) -> u8 {
    let low = (bits & 0x0f) as u8;
    let cf = (if (low & 1) != 0 { 1.0f32 } else { 0.0 })
        - (if (low & 2) != 0 { 1.0f32 } else { 0.0 });
    let cr = (if (low & 8) != 0 { 1.0f32 } else { 0.0 })
        - (if (low & 4) != 0 { 1.0f32 } else { 0.0 });
    if cr == 0.0 && cf == 0.0 {
        return 0;
    }
    let wx = cr * cam_right[0] + cf * cam_fwd[0];
    let wz = cr * cam_right[1] + cf * cam_fwd[1];
    let len = wx.hypot(wz);
    if len < 1e-4 {
        return 0;
    }
    let nx = wx / len;
    let nz = wz / len;
    // sin(22.5 deg) = 0.3826834 partitions the circle evenly into 8 cardinal/diagonal sectors.
    const THRESH: f32 = 0.382_683_4;
    let sx: i8 = if nx > THRESH {
        1
    } else if nx < -THRESH {
        -1
    } else {
        0
    };
    let sz: i8 = if nz > THRESH {
        1
    } else if nz < -THRESH {
        -1
    } else {
        0
    };
    match (sx, sz) {
        (0, 0) => 0,
        (0, 1) => 1,
        (0, -1) => 2,
        (-1, 0) => 3,
        (1, 0) => 4,
        (-1, 1) => 5,
        (1, 1) => 6,
        (-1, -1) => 7,
        (1, -1) => 8,
        _ => 0,
    }
}

/// Default DirectInput scan codes matching `ballance-tas::tas::KeyBindings::default()`.
/// Up, Down, Left, Right, Shift, Space, Q, Escape.
const SCAN_CODES: [u8; 8] = [0xc8, 0xd0, 0xcb, 0xcd, 0x2a, 0x39, 0x10, 0x01];

#[derive(Clone, Copy, Debug)]
pub struct TasFrame {
    pub delta_ms: f32,
    pub keys: u32,
}

pub fn dir_bits_to_action(bits: u32) -> u8 {
    let low = (bits & 0x0f) as u8;
    DIR_KEYS.iter().position(|&k| k == low).unwrap_or(0) as u8
}

pub fn decode_tas(bytes: &[u8]) -> Result<Vec<TasFrame>, String> {
    if bytes.len() < 4 {
        return Err("truncated TAS header".into());
    }
    let size = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    if size == 0 || !size.is_multiple_of(8) || size > 64 * 1024 * 1024 {
        return Err(format!("invalid TAS decompressed size: {size}"));
    }
    let mut decoder = Decompress::new(true);
    let mut raw = Vec::with_capacity(size + 1);
    let status = decoder
        .decompress_vec(&bytes[4..], &mut raw, FlushDecompress::Finish)
        .map_err(|e| format!("invalid TAS zlib stream: {e}"))?;
    if status != Status::StreamEnd || raw.len() != size {
        return Err("TAS stream size or boundary mismatch".into());
    }
    let mut frames = Vec::with_capacity(size / 8);
    for chunk in raw.chunks_exact(8) {
        let delta_ms = f32::from_le_bytes(chunk[..4].try_into().unwrap());
        let keys = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
        frames.push(TasFrame { delta_ms, keys });
    }
    Ok(frames)
}

pub fn encode_tas(frames: &[TasFrame]) -> Result<Vec<u8>, String> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::best());
    for frame in frames {
        encoder
            .write_all(&frame.delta_ms.to_le_bytes())
            .and_then(|()| encoder.write_all(&frame.keys.to_le_bytes()))
            .map_err(|e| format!("TAS encode failed: {e}"))?;
    }
    let payload = encoder
        .finish()
        .map_err(|e| format!("TAS encode finish failed: {e}"))?;
    let mut out = ((frames.len() * 8) as u32).to_le_bytes().to_vec();
    out.extend(payload);
    Ok(out)
}

pub fn expand_input(delta_ms: f32, keys: u32) -> Result<InputFrame, String> {
    let delta = DeltaTime::from_millis(delta_ms).map_err(|e| e.to_string())?;
    let mut state = InputState::default();
    for (bit, &scan_code) in SCAN_CODES.iter().enumerate() {
        let held = (keys & (1u32 << bit)) != 0;
        state.keyboard.set(scan_code, held, false);
    }
    Ok(InputFrame { delta, state })
}

/// Pre-built 9 directional `InputFrame`s at a fixed delta_ms (e.g. 264 FPS = 3.787879 ms).
pub fn build_action_palette(delta_ms: f32) -> Result<[InputFrame; 9], String> {
    let mut frames = Vec::with_capacity(9);
    for &bits in &DIR_KEYS {
        frames.push(expand_input(delta_ms, u32::from(bits))?);
    }
    Ok(frames.try_into().unwrap())
}
