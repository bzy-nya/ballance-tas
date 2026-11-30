//! Piecewise linear and Hermite interpolation over prepared control points.
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The bits retain the exact parameter values across serialization and comparison.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurvePoint {
    pub linear: bool,
    pub position: [u32; 2],
    pub incoming: [u32; 2],
    pub outgoing: [u32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Curve(pub Arc<[CurvePoint]>);
impl Curve {
    pub fn y(&self, x: f32) -> f32 {
        if self.0.len() < 2 {
            return 0.0;
        }
        let x = x.clamp(0.0, 1.0);
        let segment = self
            .0
            .windows(2)
            .find(|p| f32::from_bits(p[1].position[0]) >= x)
            .unwrap_or(&self.0[self.0.len() - 2..]);
        let (a, b) = (&segment[0], &segment[1]);
        let start = a.position.map(f32::from_bits);
        let end = b.position.map(f32::from_bits);
        if x == start[0] {
            return start[1];
        }
        if x == end[0] {
            return end[1];
        }
        if a.linear {
            return start[1] + (x - start[0]) / (end[0] - start[0]) * (end[1] - start[1]);
        }
        let outgoing = a.outgoing.map(f32::from_bits);
        let incoming = b.incoming.map(f32::from_bits);
        let (mut low, mut high, mut t) = (0.0, 1.0, 0.5);
        let mut y = 0.0;
        for _ in 0..1000 {
            let t2 = t * t;
            let t3 = t2 * t;
            let h = [
                2.0 * t3 - 3.0 * t2 + 1.0,
                -2.0 * t3 + 3.0 * t2,
                t3 - 2.0 * t2 + t,
                t3 - t2,
            ];
            let interpolate = |k: usize| {
                h[0] * start[k] + h[1] * end[k] + h[2] * outgoing[k] + h[3] * incoming[k]
            };
            let current = interpolate(0);
            y = interpolate(1);
            if (current - x).abs() < 1e-5 {
                break;
            }
            if current < x {
                low = t
            } else {
                high = t
            }
            t = (low + high) * 0.5;
        }
        y.clamp(0.0, 1.0)
    }
}
