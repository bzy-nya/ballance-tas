//! Object animation controller records and live pose application.
use super::nmo::Cursor;
use crate::{
    Error, Result,
    context::{Matrix, SceneContext, identity, inverse, multiply},
};
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Track {
    pub kind: u32,
    pub keys: Vec<(f32, Vec<f32>)>,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Animation {
    pub entity: Option<u32>,
    pub length: f32,
    pub flags: u32,
    pub shared: Option<u32>,
    pub tracks: Vec<Track>,
}
impl Animation {
    pub fn decode(object: &super::nmo::Object) -> Result<Option<Self>> {
        if object.class_id != 15 {
            return Ok(None);
        }
        let chunk = object
            .chunk
            .as_ref()
            .ok_or_else(|| Error("missing animation chunk".into()))?;
        let shared = chunk.section(0x2000000)?;
        let Some(data) = shared.or(chunk.section(0x4000000)?) else {
            return Err(Error("legacy animation controllers".into()));
        };
        let mut c = Cursor::new(data);
        let reference = if shared.is_some() {
            super::geometry::reference(c.word()?)
        } else {
            None
        };
        c.take(7 * 4)?;
        let flags = c.word()?;
        let entity = super::geometry::reference(c.word()?);
        if flags & 0x80 != 0 {
            return Err(Error(
                "merged animation controllers are not implemented".into(),
            ));
        }
        if shared.is_some() {
            return Ok(Some(Self {
                entity,
                length: 0.0,
                flags,
                shared: reference,
                tracks: vec![],
            }));
        }
        let length = f32::from_bits(c.word()?);
        let mut tracks = Vec::new();
        loop {
            let kind = c.word()?;
            if kind == 0 {
                break;
            }
            let size = c.count(4)?;
            let data = c.take(size * 4)?;
            let mut keys = Cursor::new(data);
            let count = keys.count(16)?;
            let width = match kind {
                0x637c4301 | 0x654a3a04 => 3,
                0x49ed4002 | 0x2f200b08 => 4,
                _ => {
                    return Err(Error(format!(
                        "animation controller {kind:#x} is not implemented"
                    )));
                }
            };
            let mut values = Vec::with_capacity(count);
            for _ in 0..count {
                let time = f32::from_bits(keys.word()?);
                let value = (0..width)
                    .map(|_| keys.word().map(f32::from_bits))
                    .collect::<Result<Vec<_>>>()?;
                values.push((time, value));
            }
            keys.finish()?;
            tracks.push(Track { kind, keys: values });
        }
        c.finish()?;
        Ok(Some(Self {
            entity,
            length,
            flags,
            shared: None,
            tracks,
        }))
    }
}
pub fn slerp(mut a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let mut dot = a.iter().zip(b).map(|(a, b)| a * b).sum::<f32>();
    if dot < 0.0 {
        a = a.map(|v| -v);
        dot = -dot;
    }
    if dot > 0.9995 {
        return std::array::from_fn(|k| a[k] + (b[k] - a[k]) * t);
    }
    let theta = dot.clamp(-1.0, 1.0).acos();
    let denom = theta.sin();
    let x = ((1.0 - t) * theta).sin() / denom;
    let y = (t * theta).sin() / denom;
    std::array::from_fn(|k| a[k] * x + b[k] * y)
}
pub fn quaternion_matrix(q: [f32; 4]) -> Matrix {
    let [x, y, z, w] = q;
    [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y + z * w),
            2.0 * (x * z - y * w),
            0.0,
        ],
        [
            2.0 * (x * y - z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z + x * w),
            0.0,
        ],
        [
            2.0 * (x * z + y * w),
            2.0 * (y * z - x * w),
            1.0 - 2.0 * (x * x + y * y),
            0.0,
        ],
        [0.0, 0.0, 0.0, 1.0],
    ]
}
fn evaluate(track: &Track, time: f32) -> Option<Vec<f32>> {
    let first = track.keys.first()?;
    let last = track.keys.last()?;
    if time <= first.0 {
        return Some(first.1.clone());
    }
    if time >= last.0 {
        return Some(last.1.clone());
    }
    let index = track.keys.partition_point(|k| k.0 < time).max(1);
    let (a, b) = (&track.keys[index - 1], &track.keys[index]);
    let t = ((f64::from(time) - f64::from(a.0)) / (f64::from(b.0) - f64::from(a.0))) as f32;
    Some(if track.kind & 0xff == 2 || track.kind & 0xff == 8 {
        slerp(
            a.1.as_slice().try_into().unwrap(),
            b.1.as_slice().try_into().unwrap(),
            t,
        )
        .to_vec()
    } else {
        a.1.iter().zip(&b.1).map(|(a, b)| a + (b - a) * t).collect()
    })
}
pub fn apply(scene: &mut SceneContext, id: u32, step: f32) -> Result<()> {
    fn cached(scene: &mut SceneContext, id: u32) -> Result<std::sync::Arc<Animation>> {
        if let Some(animation) = scene.animations.get(&id) {
            return Ok(animation.clone());
        }
        let object = scene.object(id)?;
        let resource = &scene.resources[&object.resource];
        let animation = std::sync::Arc::new(
            resource
                .source
                .animation(object.local)?
                .ok_or_else(|| Error("target is not object animation".into()))?,
        );
        scene.animations.insert(id, animation.clone());
        Ok(animation)
    }
    let object = scene.object(id)?.clone();
    let mut data = cached(scene, id)?;
    let target = data
        .entity
        .map(|id| scene.resolve(&object.resource, id))
        .transpose()?;
    let mut seen = std::collections::BTreeSet::new();
    while let Some(shared) = data.shared {
        if !seen.insert(shared) {
            return Err(Error("animation sharing cycle".into()));
        }
        data = cached(scene, scene.resolve(&object.resource, shared)?)?;
    }
    let Some(target) = target else { return Ok(()) };
    let parent = scene
        .object(target)?
        .parent
        .map(|id| scene.matrix(id))
        .transpose()?;
    let world = scene.matrix(target)?;
    let mut local = if let Some(parent) = parent {
        multiply(world, inverse(parent)?)
    } else {
        world
    };
    let mut rotation = None;
    let mut scale = None;
    let mut axis = None;
    for track in &data.tracks {
        let Some(value) = evaluate(track, step * data.length) else {
            continue;
        };
        match track.kind & 0xff {
            1 => local[3][..3].copy_from_slice(&value),
            2 => rotation = Some(quaternion_matrix(value.try_into().unwrap())),
            4 => scale = Some(value),
            8 => axis = Some(quaternion_matrix(value.try_into().unwrap())),
            _ => {}
        }
    }
    if rotation.is_some() || scale.is_some() || axis.is_some() {
        let old_scale: [f32; 3] =
            std::array::from_fn(|k| local[k][..3].iter().map(|v| v * v).sum::<f32>().sqrt());
        let rotation = rotation.unwrap_or_else(|| {
            let mut m = local;
            for i in 0..3 {
                for value in &mut m[i][..3] {
                    *value /= old_scale[i].max(f32::MIN_POSITIVE);
                }
            }
            m[3] = [0.0, 0.0, 0.0, 1.0];
            m
        });
        let scale = scale.unwrap_or_else(|| old_scale.to_vec());
        let mut stretch = identity();
        if let Some(axis) = axis {
            for i in 0..3 {
                for j in 0..3 {
                    stretch[i][j] = axis[i][0] * axis[j][0] * scale[0]
                        + axis[i][1] * axis[j][1] * scale[1]
                        + axis[i][2] * axis[j][2] * scale[2];
                }
            }
        } else {
            for i in 0..3 {
                stretch[i][i] = scale[i];
            }
        }
        let pose = multiply(stretch, rotation);
        local[..3].copy_from_slice(&pose[..3]);
    }
    let world = parent.map_or(local, |parent| multiply(local, parent));
    scene.set_matrix(target, world, true)?;
    Ok(())
}
