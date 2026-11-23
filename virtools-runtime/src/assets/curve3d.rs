//! CKCurve's live control points, fitting, tangents and sampled arc lengths.
use super::nmo::{Cursor, Object};
use crate::{
    Error, Result,
    context::{SceneContext, inverse, point},
};
#[derive(Clone)]
struct Control {
    pos: [f32; 3],
    incoming: [f32; 3],
    outgoing: [f32; 3],
    linear: bool,
    tcb: bool,
    t: f32,
    c: f32,
    b: f32,
    length: f32,
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Path {
    locals: Vec<u32>,
    fitting: f32,
    opened: bool,
}

impl Path {
    pub fn decode(object: &Object) -> Result<Option<Self>> {
        let Some(chunk) = &object.chunk else {
            return Ok(None);
        };
        let Some(data) = chunk.section(0xffc00000)? else {
            return Ok(None);
        };
        let mut c = Cursor::new(data);
        let locals = c.list(true)?;
        let fitting = f32::from_bits(c.word()?);
        c.word()?;
        let opened = c.word()? != 0;
        c.finish()?;
        Ok(Some(Self {
            locals,
            fitting,
            opened,
        }))
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Waypoint {
    tcb: bool,
    linear: bool,
    coefficients: [f32; 3],
    incoming: [f32; 3],
    outgoing: [f32; 3],
}

impl Waypoint {
    pub fn decode(object: &Object) -> Result<Option<Self>> {
        let Some(chunk) = &object.chunk else {
            return Ok(None);
        };
        let Some(data) = chunk.section(0x10000000)? else {
            return Ok(None);
        };
        let mut c = Cursor::new(data);
        c.word()?;
        let tcb = c.word()? != 0;
        let linear = c.word()? != 0;
        let mut number = || c.word().map(f32::from_bits);
        let coefficients = [number()?, number()?, number()?];
        let incoming = [number()?, number()?, number()?];
        let outgoing = [number()?, number()?, number()?];
        c.finish()?;
        Ok(Some(Self {
            tcb,
            linear,
            coefficients,
            incoming,
            outgoing,
        }))
    }
}

fn sample(a: &Control, b: &Control, t: f32) -> [f32; 3] {
    if a.linear {
        return std::array::from_fn(|k| a.pos[k] + (b.pos[k] - a.pos[k]) * t);
    }
    let t2 = t * t;
    let t3 = t2 * t;
    let h = [
        2.0 * t3 - 3.0 * t2 + 1.0,
        t3 - 2.0 * t2 + t,
        -2.0 * t3 + 3.0 * t2,
        t3 - t2,
    ];
    std::array::from_fn(|k| {
        h[0] * a.pos[k] + h[1] * a.outgoing[k] + h[2] * b.pos[k] + h[3] * b.incoming[k]
    })
}
pub fn position(scene: &SceneContext, id: u32, progress: f32) -> Result<[f32; 3]> {
    let object = scene.object(id)?;
    let resource = &scene.resources[&object.resource];
    let Path {
        locals,
        fitting,
        opened,
    } = resource
        .source
        .path(object.local)?
        .ok_or_else(|| Error("missing 3D path".into()))?;
    if locals.len() < 2 {
        return Err(Error("3D curve requires two control points".into()));
    }
    let matrix = scene.matrix(id)?;
    let inv = inverse(matrix)?;
    let mut points = Vec::new();
    for local in locals {
        let id = resource.mapping[local as usize];
        let obj = scene.object(id)?;
        let r = &scene.resources[&obj.resource];
        let Waypoint {
            tcb,
            linear,
            coefficients: [t, continuity, b],
            incoming,
            outgoing,
        } = r
            .source
            .waypoint(obj.local)?
            .ok_or_else(|| Error("missing path waypoint".into()))?;
        let pos = point(inv, scene.matrix(id)?[3][..3].try_into().unwrap());
        points.push(Control {
            pos,
            incoming,
            outgoing,
            linear,
            tcb,
            t,
            c: continuity,
            b,
            length: 0.0,
        });
    }
    let normalize = |i: isize| {
        if opened {
            i.clamp(0, points.len() as isize - 1) as usize
        } else {
            i.rem_euclid(points.len() as isize) as usize
        }
    };
    let mut updated = points.clone();
    for (i, p) in points.iter().enumerate() {
        let before = &points[normalize(i as isize - 1)];
        let after = &points[normalize(i as isize + 1)];
        if p.tcb {
            let dn: [f32; 3] = std::array::from_fn(|k| p.pos[k] - before.pos[k]);
            let dp: [f32; 3] = std::array::from_fn(|k| after.pos[k] - p.pos[k]);
            let t = 1.0 - p.t;
            let c = p.c;
            let b = p.b;
            updated[i].outgoing = std::array::from_fn(|k| {
                (t * (1.0 - c) * (1.0 - b) * dp[k] + t * (c + 1.0) * (b + 1.0) * dn[k]) * 0.5
            });
            updated[i].incoming = std::array::from_fn(|k| {
                (t * (1.0 - c) * (b + 1.0) * dn[k] + t * (c + 1.0) * (1.0 - b) * dp[k]) * 0.5
            });
        }
        if fitting > 0.0 {
            updated[i].pos = std::array::from_fn(|k| {
                p.pos[k] + ((before.pos[k] + after.pos[k]) * 0.5 - p.pos[k]) * fitting
            });
        }
    }
    let mut points = updated;
    let mut length = 0.0;
    for i in 0..if opened {
        points.len() - 1
    } else {
        points.len()
    } {
        points[i].length = length;
        let next = (i + 1) % points.len();
        let mut previous = points[i].pos;
        let samples = if points[i].linear { 1 } else { 100 };
        for j in 1..=samples {
            let current = sample(&points[i], &points[next], j as f32 / samples as f32);
            let d: [f32; 3] = std::array::from_fn(|k| current[k] - previous[k]);
            length += ((d[0] * d[0] + d[1] * d[1]) + d[2] * d[2]).sqrt();
            previous = current;
        }
        if next != 0 {
            points[next].length = length;
        }
    }
    let progress = if opened {
        progress.clamp(0.0, 1.0)
    } else {
        progress.rem_euclid(1.0)
    };
    let target = progress * length;
    let end = points
        .iter()
        .position(|p| p.length > target)
        .unwrap_or(if opened { points.len() - 1 } else { 0 });
    let start = if end == 0 {
        if opened { 0 } else { points.len() - 1 }
    } else {
        end - 1
    };
    let last = if end == 0 { length } else { points[end].length };
    let span = last - points[start].length;
    let t = if span == 0.0 {
        0.0
    } else {
        (target - points[start].length) / span
    };
    Ok(point(matrix, sample(&points[start], &points[end], t)))
}
