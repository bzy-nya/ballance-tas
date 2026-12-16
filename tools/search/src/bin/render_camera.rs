//! Apply CK's render-time target-camera update to a camera_trace dump.
//! No game reference files, input events or physics states are needed.
use std::{error::Error, fs, path::Path};

type Vector = [f32; 3];
type Basis = [Vector; 3];

fn squared_length(v: Vector) -> f32 {
    let [x, y, z] = v.map(f64::from);
    (x * x + y * y + z * z) as f32
}

/// Return the basis CK writes during drawing. The direction normalization
/// rounds the length to f32 before taking its reciprocal. SetOrientation
/// instead rounds the reciprocal and preserves the previous scale.
pub fn look_at(previous: Basis, camera: Vector, target: Vector) -> Basis {
    let delta = std::array::from_fn(|i| target[i] - camera[i]);
    let length = squared_length(delta).sqrt();
    if !length.is_finite() || length == 0.0 {
        return previous;
    }
    let forward = delta.map(|v| v * (1.0 / length));
    let right = [forward[2], 0.0, -forward[0]];
    let [x, y, z] = forward.map(f64::from);
    let up = [(-x * y) as f32, (z * z + x * x) as f32, (-y * z) as f32];
    let axes = [right, up, forward];
    std::array::from_fn(|i| {
        let scale = squared_length(previous[i]).sqrt();
        let scale = if scale == 0.0 { 1e-6 } else { scale };
        let axis = axes[i].map(|v| if v == 0.0 { 1e-6 } else { v });
        let inv = (1.0 / f64::from(squared_length(axis)).sqrt()) as f32;
        axis.map(|v| (v * inv) * scale)
    })
}

/// The trajectory logger samples before drawing. A script replacement of
/// the camera basis wins over a pending draw. Panning only moves its origin.
#[derive(Default, Clone)]
pub struct TargetCamera {
    last: Option<Basis>,
    pending: Option<Basis>,
}
impl TargetCamera {
    pub fn update(
        &mut self,
        basis: Basis,
        eye: Vector,
        target: Vector,
        draw: bool,
    ) -> (Basis, Basis) {
        let sampled = if self.last == Some(basis) {
            self.pending.unwrap_or(basis)
        } else {
            basis
        };
        let drawn = if draw {
            look_at(sampled, eye, target)
        } else {
            sampled
        };
        self.last = Some(basis);
        self.pending = Some(drawn);
        (sampled, drawn)
    }
}

fn vector(data: &[u8], row: usize) -> Vector {
    std::array::from_fn(|i| {
        let k = row * 16 + i * 4;
        f32::from_le_bytes(data[k..k + 4].try_into().unwrap())
    })
}
fn store(data: &mut [u8], rows: Basis) {
    for (j, row) in rows.iter().enumerate() {
        for (i, x) in row.iter().enumerate() {
            let k = j * 16 + i * 4;
            data[k..k + 4].copy_from_slice(&x.to_le_bytes());
        }
    }
}
fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<_> = std::env::args_os().collect();
    if !(4..=5).contains(&args.len()) {
        return Err("render_camera.exe CAMERAS.bin SAMPLED.bin RENDER_FROM [DRAWN.bin]".into());
    }
    for i in [2, 4].into_iter().filter(|i| *i < args.len()) {
        if Path::new(&args[i]).extension().is_none_or(|e| e != "bin") || args[i] == args[1] {
            return Err("Choose a separate .bin output path".into());
        }
    }
    let mut data = fs::read(&args[1])?;
    let mut display = (args.len() == 5).then(|| data.clone());
    let start = args[3].to_string_lossy().parse::<usize>()?;
    let mut state = TargetCamera::default();
    const STRIDE: usize = 6 * 64;
    if data.is_empty() || data.len() % STRIDE != 0 {
        return Err("Expected six 4x4 matrices per frame".into());
    }
    let mut previous = None;
    for (frame, packet) in data.chunks_exact_mut(STRIDE).enumerate() {
        let anchor = vector(packet, 3);
        let target = vector(&packet[4 * 64..], 3);
        // Respawning at the same checkpoint writes the same logical
        // basis again. Discard the previous render's look-at transform
        // when the target returns to the unmoved camera anchor.
        if target == anchor && previous.is_some_and(|(a, t)| a == anchor && t != target) {
            state = TargetCamera::default();
        }
        previous = Some((anchor, target));
        let camera = &mut packet[5 * 64..];
        let eye = vector(camera, 3);
        let raw = std::array::from_fn(|j| vector(camera, j));
        let (sampled, drawn) = state.update(raw, eye, target, frame >= start);
        store(camera, sampled);
        if let Some(ref mut buf) = display {
            store(&mut buf[frame * STRIDE + 5 * 64..], drawn);
        }
    }
    fs::write(&args[2], &data)?;
    if let Some(display) = display {
        fs::write(&args[4], display)?;
    }
    Ok(())
}
