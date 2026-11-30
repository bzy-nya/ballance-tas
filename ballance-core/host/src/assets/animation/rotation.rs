//! Quaternion spline controls prepared at import time. Playback only samples a segment.
use super::{Track, TrackKind};
use serde::{Deserialize, Serialize};

type Quaternion = [f32; 4];

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct RotationControl {
    incoming: Quaternion,
    outgoing: Quaternion,
    ease_in: f32,
    ease_out: f32,
}

#[derive(Clone, Copy)]
pub struct RotationKey {
    pub time: f32,
    pub rotation: Quaternion,
    pub tension: f32,
    pub continuity: f32,
    pub bias: f32,
    pub ease_in: f32,
    pub ease_out: f32,
}

fn dot(a: Quaternion, b: Quaternion) -> f64 {
    a.into_iter()
        .zip(b)
        .map(|(x, y)| f64::from(x) * f64::from(y))
        .sum()
}
fn product(a: Quaternion, b: Quaternion) -> Quaternion {
    let [x, y, z, w] = a.map(f64::from);
    let [i, j, k, l] = b.map(f64::from);
    [
        (w * i + x * l + y * k - z * j) as f32,
        (w * j + y * l + z * i - x * k) as f32,
        (w * k + z * l + x * j - y * i) as f32,
        (w * l - x * i - y * j - z * k) as f32,
    ]
}
fn log_difference(a: Quaternion, b: Quaternion) -> [f32; 3] {
    let b = if dot(a, b) < 0. { b.map(|v| -v) } else { b };
    let [x, y, z, w] = product([-a[0], -a[1], -a[2], a[3]], b).map(f64::from);
    let magnitude = (x * x + y * y + z * z).sqrt();
    let factor = if magnitude > f64::from(f32::EPSILON) {
        magnitude.atan2(w) / magnitude
    } else {
        1.
    };
    [x, y, z].map(|v| (v * factor) as f32)
}
fn exponential(vector: [f32; 3]) -> Quaternion {
    let [x, y, z] = vector.map(f64::from);
    let angle = (x * x + y * y + z * z).sqrt();
    let factor = if angle > f64::from(f32::EPSILON) {
        angle.sin() / angle
    } else {
        1.
    };
    [
        (x * factor) as f32,
        (y * factor) as f32,
        (z * factor) as f32,
        angle.cos() as f32,
    ]
}

pub fn rotation_track(keys: &[RotationKey]) -> Track {
    let mut controls = Vec::with_capacity(keys.len());
    for (i, key) in keys.iter().enumerate() {
        let prev = i.checked_sub(1).map(|n| keys[n]);
        let next = keys.get(i + 1).copied();
        let before = prev.map(|p| log_difference(p.rotation, key.rotation));
        let after = next.map(|p| log_difference(key.rotation, p.rotation));
        let left = before.or(after).unwrap_or([0.; 3]);
        let right = after.or(before).unwrap_or([0.; 3]);
        let (mut incoming_time, mut outgoing_time) = (1., 1.);
        if let (Some(prev), Some(next)) = (prev, next) {
            let span = f64::from(next.time) - f64::from(prev.time);
            let weight = |delta: f64| {
                let ratio = (2. * delta / span) as f32;
                ratio + key.continuity.abs() - key.continuity.abs() * ratio
            };
            incoming_time = weight(f64::from(key.time) - f64::from(prev.time));
            outgoing_time = weight(f64::from(next.time) - f64::from(key.time));
        }
        let half = (1. - key.tension) * 0.5;
        let c = 1. - key.continuity;
        let b = 1. - key.bias;
        let a1 = half * c * (2. - b) * incoming_time;
        let a2 = half * (2. - c) * b * incoming_time;
        let b1 = half * (2. - c) * (2. - b) * outgoing_time;
        let b2 = half * c * b * outgoing_time;
        let incoming = std::array::from_fn(|i| 0.5 * ((1. - a1) * left[i] - a2 * right[i]));
        let outgoing = std::array::from_fn(|i| 0.5 * (b1 * left[i] + (b2 - 1.) * right[i]));
        controls.push(RotationControl {
            incoming: product(key.rotation, exponential(incoming)),
            outgoing: product(key.rotation, exponential(outgoing)),
            ease_in: key.ease_in,
            ease_out: key.ease_out,
        });
    }
    Track {
        kind: TrackKind::Rotation,
        keys: keys
            .iter()
            .map(|key| (key.time, key.rotation.to_vec()))
            .collect(),
        rotation_curve: controls,
    }
}

fn ease(t: f32, from: f32, to: f32) -> f32 {
    let (mut from, mut to) = (f64::from(from), f64::from(to));
    let sum = from + to;
    if sum == 0. || t == 0. || t == 1. {
        return t;
    }
    if sum > 1. {
        from /= sum;
        to /= sum;
    }
    let t = f64::from(t);
    let scale = (2. - from - to).recip();
    if t < from {
        (scale * t * t / from) as f32
    } else if t < 1. - to {
        ((2. * t - from) * scale) as f32
    } else {
        (1. - scale * (1. - t).powi(2) / to) as f32
    }
}

fn arc(a: Quaternion, b: Quaternion, t: f32) -> Quaternion {
    let dot = dot(a, b) as f32;
    let h = f64::from(dot.abs());
    let t = f64::from(t);
    let (first, second) = if 1. - h > 0.01 {
        let angle = h.acos() as f32;
        let inverse_sine = f64::from(angle).sin().recip() as f32;
        (
            ((1. - t) * f64::from(angle)).sin() * f64::from(inverse_sine),
            (t * f64::from(angle)).sin() * f64::from(inverse_sine),
        )
    } else {
        (1. - t, t)
    };
    let second = if dot < 0. { -second } else { second };
    std::array::from_fn(|i| (first * f64::from(a[i]) + second * f64::from(b[i])) as f32)
}

pub(super) fn sample(track: &Track, high: usize, time: f32) -> Option<Quaternion> {
    let (lo, hi) = (&track.keys[high - 1], &track.keys[high]);
    let (u, v) = (
        track.rotation_curve.get(high - 1)?,
        track.rotation_curve.get(high)?,
    );
    let (a, b) = (
        lo.1.as_slice().try_into().ok()?,
        hi.1.as_slice().try_into().ok()?,
    );
    let elapsed = f64::from(time) - f64::from(lo.0);
    let remaining = f64::from(hi.0) - f64::from(time);
    let span = f64::from(hi.0) - f64::from(lo.0);
    let backwards = elapsed > remaining;
    let (start, first_control, second_control, end, t) = if backwards {
        (
            b,
            v.incoming,
            u.outgoing,
            a,
            ease((remaining / span) as f32, v.ease_in, u.ease_out),
        )
    } else {
        (
            a,
            u.outgoing,
            v.incoming,
            b,
            ease((elapsed / span) as f32, u.ease_out, v.ease_in),
        )
    };
    let result = arc(
        arc(start, end, t),
        arc(first_control, second_control, t),
        2. * t * (1. - t),
    );
    Some(if backwards && dot(a, b) < 0. {
        result.map(|v| -v)
    } else {
        result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn uneven_rotations_match_original_controller_samples() {
        let keys = [
            (0., [0., 0., 0., 1.], [0.25, 0.5, -0.25, 0.4, 0.2]),
            (2., [0.6, 0., 0., 0.8], [-0.35, -0.6, 0.4, 0.3, 0.1]),
            (9., [0., 0.8, 0., 0.6], [0.5, 0.7, -0.5, 0.2, 0.4]),
            (20., [0., 0., -0.6, 0.8], [-0.2, -0.3, 0.6, 0.3, 0.2]),
        ]
        .map(
            |(time, rotation, [tension, continuity, bias, ease_in, ease_out])| RotationKey {
                time,
                rotation,
                tension,
                continuity,
                bias,
                ease_in,
                ease_out,
            },
        );
        let track = rotation_track(&keys);
        // CK2_3D.dll samples, including both halves of a segment with unequal neighbors.
        for (t, predicted) in [
            (0.5, [0.09822565, -0.004285799, 0., 0.9941598]),
            (5.5, [0.62329173, -0.104257494, -0.082208596, 0.77063566]),
            (7.25, [-0.06134616, 0.8616554, 0.06349256, 0.49975535]),
            (14.5, [-0.027623953, 0.6426237, -0.21689036, 0.73432297]),
        ] {
            let actual = super::super::evaluate(&track, t).unwrap();
            for (v, golden) in actual.iter().zip(predicted) {
                assert!((v - golden).abs() < 2e-6, "rotation at {t}: {actual:?}");
            }
        }
    }
}
