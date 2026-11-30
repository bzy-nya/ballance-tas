//! Rotate an entity toward a point in a chosen reference frame.
use crate::Result;
use ballance_host::scene::{self, SceneContext};
pub(crate) fn orient(
    scene: &mut SceneContext,
    target: u32,
    position: [f32; 3],
    reference: Option<u32>,
    speed: f32,
    mode: i32,
    roll: f32,
    locked: [bool; 3],
) -> Result<()> {
    let destination = if let Some(reference) = reference {
        scene::point(scene.matrix(reference)?, position)
    } else {
        position
    };
    let old = scene.matrix(target)?;
    let mut direction = std::array::from_fn::<_, 3, _>(|i| destination[i] - old[3][i]);
    if direction != [0.0; 3] {
        for i in 0..3 {
            if locked[i] {
                direction[i] = 0.0;
            }
        }
        let normalize = |v: [f32; 3]| {
            let square = v.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
            if square == 0.0 {
                v
            } else {
                v.map(|v| (f64::from(v) / square.sqrt()) as f32)
            }
        };
        let cross = |a: [f32; 3], b: [f32; 3]| {
            std::array::from_fn(|i| {
                let j = (i + 1) % 3;
                let k = (i + 2) % 3;
                (f64::from(a[j]) * f64::from(b[k]) - f64::from(a[k]) * f64::from(b[j])) as f32
            })
        };
        direction = normalize(direction);
        if mode & 1 == 0 {
            direction = direction.map(|v| -v);
        }
        let axis = match mode {
            1 | 2 => 0,
            3 | 4 => 1,
            5 | 6 => 2,
            _ => 3,
        };
        if axis < 3 {
            let previous = normalize(old[axis][..3].try_into().unwrap());
            direction = std::array::from_fn(|i| {
                // BB_Orientate stores the scaled difference before adding.
                let change = (direction[i] - previous[i]) * speed;
                previous[i] + change
            });
            let up = [0.0, 1.0, 0.0];
            let right = if axis == 2 {
                cross(up, direction)
            } else {
                cross(direction, up)
            };
            let up = if axis == 0 {
                cross(right, direction)
            } else {
                cross(direction, right)
            };
            let (direction, right, up) = (normalize(direction), normalize(right), normalize(up));
            let axes = match axis {
                0 => [direction, up, right],
                1 => [up, direction, right],
                _ => [right, up, direction],
            };
            let mut matrix = scene::orientation_matrix(old, axes, None);
            if roll != 0.0 {
                let mut local_axis = [0.0; 3];
                local_axis[axis] = 1.0;
                matrix = scene::multiply(scene::rotation_matrix(local_axis, roll), matrix);
                matrix[3] = old[3];
            }
            // Retail does not forward its Hierarchy pin to BB_Orientate;
            // the helper's default keeps children attached.
            scene.set_matrix(target, matrix, true)?;
        }
    }
    Ok(())
}
