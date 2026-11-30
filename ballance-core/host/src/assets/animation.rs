//! Object animation controller records and live pose application.
pub mod rotation;

use crate::{
    Error, Result,
    scene::{Matrix, SceneContext, identity, inverse, multiply},
};
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub enum TrackKind {
    Translation,
    Rotation,
    Scale,
    ScaleAxis,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Track {
    pub kind: TrackKind,
    pub keys: Vec<(f32, Vec<f32>)>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rotation_curve: Vec<rotation::RotationControl>,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Animation {
    pub entity: Option<u32>,
    pub length: f32,
    pub shared: Option<u32>,
    pub tracks: Vec<Track>,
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
    if !track.rotation_curve.is_empty() {
        return rotation::sample(track, index, time).map(|q| q.to_vec());
    }
    let (a, b) = (&track.keys[index - 1], &track.keys[index]);
    let t = ((f64::from(time) - f64::from(a.0)) / (f64::from(b.0) - f64::from(a.0))) as f32;
    Some(
        if matches!(track.kind, TrackKind::Rotation | TrackKind::ScaleAxis) {
            slerp(
                a.1.as_slice().try_into().unwrap(),
                b.1.as_slice().try_into().unwrap(),
                t,
            )
            .to_vec()
        } else {
            a.1.iter().zip(&b.1).map(|(a, b)| a + (b - a) * t).collect()
        },
    )
}
pub fn apply_group(scene: &mut SceneContext, id: u32, step: f32) -> Result<()> {
    let group = scene.object(id)?;
    let key = group.resource.clone();
    let source = scene.resources[&key].source.clone();
    let tracks = source
        .presentation
        .animation_groups
        .get(&group.local)
        .ok_or_else(|| Error("missing keyed animation".into()))?;
    let step = step.clamp(0., 1.);
    for &slot in tracks {
        let track = scene.resolve(&key, slot)?;
        apply(scene, track, step)?;
    }
    Ok(())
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
        match track.kind {
            TrackKind::Translation => local[3][..3].copy_from_slice(&value),
            TrackKind::Rotation => rotation = Some(quaternion_matrix(value.try_into().unwrap())),
            TrackKind::Scale => scale = Some(value),
            TrackKind::ScaleAxis => axis = Some(quaternion_matrix(value.try_into().unwrap())),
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
