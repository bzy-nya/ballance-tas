//! Saved CK2dCurve parameters and Hermite evaluation.
use super::{
    lifecycle::embedded,
    nmo::Cursor,
    parameter::{StoredValue, Value},
};
use crate::{Error, Result};
#[derive(Clone, Debug)]
struct Point {
    flags: u32,
    pos: [f32; 2],
    t: f32,
    c: f32,
    b: f32,
    incoming: [f32; 2],
    outgoing: [f32; 2],
}
#[derive(Clone, Debug)]
pub struct Curve(Vec<Point>);
impl Curve {
    pub fn freeze(&self) -> Vec<[u32; 10]> {
        self.0
            .iter()
            .map(|p| {
                [
                    p.flags,
                    p.pos[0].to_bits(),
                    p.pos[1].to_bits(),
                    p.t.to_bits(),
                    p.c.to_bits(),
                    p.b.to_bits(),
                    p.incoming[0].to_bits(),
                    p.incoming[1].to_bits(),
                    p.outgoing[0].to_bits(),
                    p.outgoing[1].to_bits(),
                ]
            })
            .collect()
    }

    pub fn decode(value: &Value) -> Result<Self> {
        if let StoredValue::Curve(rows) = &value.stored {
            return Ok(Self(
                rows.iter()
                    .map(|r| Point {
                        flags: r[0],
                        pos: [r[1], r[2]].map(f32::from_bits),
                        t: f32::from_bits(r[3]),
                        c: f32::from_bits(r[4]),
                        b: f32::from_bits(r[5]),
                        incoming: [r[6], r[7]].map(f32::from_bits),
                        outgoing: [r[8], r[9]].map(f32::from_bits),
                    })
                    .collect(),
            ));
        }
        let StoredValue::Custom(bytes) = &value.stored else {
            return Err(Error("curve is not a custom parameter".into()));
        };
        let saved =
            embedded(&mut Cursor::new(bytes))?.ok_or_else(|| Error("null curve chunk".into()))?;
        let chunk = if let Some(data) = saved.chunk.section(14)? {
            embedded(&mut Cursor::new(data))?
                .ok_or_else(|| Error("null curve data".into()))?
                .chunk
        } else {
            saved.chunk
        };
        let data = chunk
            .section(0x100)?
            .ok_or_else(|| Error("unsupported legacy curve".into()))?;
        let mut c = Cursor::new(data);
        let count = c.count(48)?;
        c.take(count * 4)?;
        c.word()?; // fitting coefficient affects arc length, not GetY
        let mut points = Vec::with_capacity(count);
        for _ in 0..count {
            let flags = c.word()?;
            if flags & 0x10000000 == 0 {
                return Err(Error("legacy curve point".into()));
            }
            let mut f = || c.word().map(f32::from_bits);
            let pos = [f()?, f()?];
            let (t, continuity, b) = (f()?, f()?, f()?);
            f()?;
            f()?;
            points.push(Point {
                flags,
                pos,
                t,
                c: continuity,
                b,
                incoming: [f()?, f()?],
                outgoing: [f()?, f()?],
            });
        }
        c.finish()?;
        if points.iter().any(|p| {
            p.pos
                .iter()
                .chain(&p.incoming)
                .chain(&p.outgoing)
                .chain([&p.t, &p.c, &p.b])
                .any(|v| !v.is_finite())
        }) {
            return Err(Error("non-finite curve data".into()));
        }
        points.sort_by(|a, b| a.pos[0].total_cmp(&b.pos[0]));
        for i in 0..points.len() {
            if points[i].flags & 1 != 0 {
                continue;
            }
            let p = points[i].clone();
            let prev = &points[i.saturating_sub(1)];
            let next = &points[(i + 1).min(points.len() - 1)];
            let before: [f32; 2] = std::array::from_fn(|k| {
                if i == 0 {
                    next.pos[k] - p.pos[k]
                } else {
                    p.pos[k] - prev.pos[k]
                }
            });
            let after: [f32; 2] = std::array::from_fn(|k| {
                if i + 1 == points.len() {
                    p.pos[k] - prev.pos[k]
                } else {
                    next.pos[k] - p.pos[k]
                }
            });
            points[i].incoming = std::array::from_fn(|k| {
                ((1.0 - p.t) * (1.0 - p.c) * (1.0 + p.b) * before[k]
                    + (1.0 - p.t) * (1.0 + p.c) * (1.0 - p.b) * after[k])
                    * 0.5
            });
            points[i].outgoing = std::array::from_fn(|k| {
                ((1.0 - p.t) * (1.0 + p.c) * (1.0 + p.b) * before[k]
                    + (1.0 - p.t) * (1.0 - p.c) * (1.0 - p.b) * after[k])
                    * 0.5
            });
        }
        Ok(Self(points))
    }
    pub fn y(&self, x: f32) -> f32 {
        if self.0.len() < 2 {
            return 0.0;
        }
        let x = x.clamp(0.0, 1.0);
        let segment = self
            .0
            .windows(2)
            .find(|p| p[1].pos[0] >= x)
            .unwrap_or(&self.0[self.0.len() - 2..]);
        let (a, b) = (&segment[0], &segment[1]);
        if x == a.pos[0] {
            return a.pos[1];
        }
        if x == b.pos[0] {
            return b.pos[1];
        }
        if a.flags & 2 != 0 {
            return a.pos[1] + (x - a.pos[0]) / (b.pos[0] - a.pos[0]) * (b.pos[1] - a.pos[1]);
        }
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
                h[0] * a.pos[k] + h[1] * b.pos[k] + h[2] * a.outgoing[k] + h[3] * b.incoming[k]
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
