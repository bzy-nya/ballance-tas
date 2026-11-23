use crate::behavior::Dispatch;
use crate::{
    Error, Result,
    assets::parameter::*,
    behavior::{BlockContext, BlockResult},
    host::RuntimeContext,
};
use ballance_runtime::effect::Effect;
pub(super) fn execute(
    c: &mut BlockContext<'_>,
    r: &RuntimeContext<'_>,
) -> Result<Option<BlockResult>> {
    match c.dispatch() {
        Dispatch::Native(Effect::LookAt | Effect::LookAt3D48)
        | Dispatch::Legacy([0x26843971, 0x86249317] | [0x3d4861f8, 0x2861703d], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let position = c.input_value(0)?.vector()?;
            let reference = c.input_value(1)?.object_id()?;
            let mut speed = c.input_value(2)?.as_scalar()?;
            if c.local_value(0)?.boolean()? {
                speed = (f64::from(speed) * f64::from(c.input.delta_millis()) * f64::from(0.07_f32))
                    as f32;
            }
            speed = speed.min(1.0);
            let mode = c.local_value(1)?.as_int()?;
            let roll = c.local_value(2)?.as_scalar()?;
            let locked = if matches!(
                c.dispatch(),
                Dispatch::Native(Effect::LookAt3D48)
                    | Dispatch::Legacy([0x3d4861f8, 0x2861703d], 0x10000)
            ) {
                [
                    c.input_value(4)?.boolean()?,
                    c.input_value(5)?.boolean()?,
                    c.input_value(6)?.boolean()?,
                ]
            } else {
                [false; 3]
            };
            let mut scene = r.scene.borrow_mut();
            let destination = if let Some(reference) = reference {
                crate::context::point(scene.matrix(reference)?, position)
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
                        (f64::from(a[j]) * f64::from(b[k]) - f64::from(a[k]) * f64::from(b[j]))
                            as f32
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
                    let (direction, right, up) =
                        (normalize(direction), normalize(right), normalize(up));
                    let axes = match axis {
                        0 => [direction, up, right],
                        1 => [up, direction, right],
                        _ => [right, up, direction],
                    };
                    let mut matrix = crate::context::orientation_matrix(old, axes, None);
                    if roll != 0.0 {
                        let mut local_axis = [0.0; 3];
                        local_axis[axis] = 1.0;
                        matrix = crate::context::multiply(
                            crate::context::rotation_matrix(local_axis, roll),
                            matrix,
                        );
                        matrix[3] = old[3];
                    }
                    // Retail does not forward its Hierarchy pin to BB_Orientate;
                    // the helper's default keeps children attached.
                    scene.set_matrix(target, matrix, true)?;
                }
            }
            c.consume_input(0)?;
            c.activate_output(0)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetPosition)
        | Dispatch::Legacy([0xe456e78a, 0x456789aa], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let mut position = c.input_value(0)?.vector()?;
            let reference = c.input_value(1)?.object_id()?;
            let hierarchy = c
                .optional_input_value(2)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true);
            let mut scene = r.scene.borrow_mut();
            if let Some(reference) = reference {
                position = crate::context::point(scene.matrix(reference)?, position);
            }
            let mut matrix = scene.matrix(target)?;
            matrix[3] = [position[0], position[1], position[2], 1.0];
            scene.set_matrix(target, matrix, hierarchy)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::Rotate) | Dispatch::Legacy([0xffffffee, 0xeeffffff], 0x10000) => {
            let target = r
                .target(c)?
                .ok_or_else(|| Error("null Rotate target".into()))?;
            let mut axis = c
                .optional_input_value(0)?
                .map(|v| v.vector())
                .transpose()?
                .unwrap_or([0.0, 1.0, 0.0]);
            let angle = c
                .optional_input_value(1)?
                .map(|v| v.as_word().map(f32::from_bits))
                .transpose()?
                .unwrap_or(0.01);
            let reference = c
                .optional_input_value(2)?
                .map(|v| v.object_id())
                .transpose()?
                .flatten();
            let hierarchy = c
                .optional_input_value(3)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true);
            c.consume_input(0)?;
            c.activate_output(0)?;
            if angle.abs() >= f32::EPSILON {
                let mut scene = r.scene.borrow_mut();
                if let Some(reference) = reference {
                    axis = crate::context::vector(scene.matrix(reference)?, axis);
                }
                let rotation = crate::context::rotation_matrix(axis, angle);
                let old = scene.matrix(target)?;
                let mut matrix = crate::context::multiply(old, rotation);
                matrix[3] = old[3];
                scene.set_matrix(target, matrix, hierarchy)?;
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::RayIntersection)
        | Dispatch::Legacy([0x671e4a87, 0x383b2912], 0x10000) => {
            let mut origin = c.input_value(0)?.vector()?;
            let mut direction = c.input_value(1)?.vector()?;
            let reference = c
                .optional_input_value(2)?
                .map(|v| v.object_id())
                .transpose()?
                .flatten();
            let depth = c
                .optional_input_value(3)?
                .map(|v| v.float())
                .transpose()?
                .unwrap_or(100.0);
            let filter = c
                .optional_input_value(4)?
                .map(|v| v.object_id())
                .transpose()?
                .flatten();
            let update = c
                .optional_local_value(0)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true);
            let skip = if c
                .optional_local_value(1)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true)
            {
                r.target(c)?
            } else {
                None
            };
            let hidden = c
                .optional_local_value(2)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(false);
            let hit = {
                let scene = r.scene.borrow();
                if let Some(reference) = reference {
                    let m = scene.matrix(reference)?;
                    origin = crate::context::point(m, origin);
                    direction = crate::context::vector(m, direction);
                }
                let length = direction.iter().map(|v| v * v).sum::<f32>().sqrt();
                if length > 0.0 {
                    direction.iter_mut().for_each(|v| *v /= length);
                }
                let objects = if let Some(filter) = filter {
                    scene.object(filter)?.group.clone()
                } else {
                    scene
                        .objects()
                        .filter(|o| {
                            [34, 40, 41]
                                .iter()
                                .any(|&class| crate::value::is_child_class(o.class, class))
                        })
                        .map(|o| o.id)
                        .collect()
                };
                scene.raycast(objects, origin, direction, depth, skip, hidden)?
            };
            c.consume_input(0)?;
            if let Some(hit) = hit {
                c.set_output(0, Value::object(c.output_value(0)?.guid, Some(hit.object)))?;
                if update {
                    for (slot, value) in [
                        (1, Value::integer(hit.face as i32)),
                        (2, Value::integer(i32::from(hit.nearest_vertex))),
                        (3, Value::floats(VECTOR, hit.point)),
                        (4, Value::floats(VECTOR, hit.normal)),
                        (5, Value::real(FLOAT, hit.distance)),
                        (6, Value::object(ENTITY_3D, None)),
                    ] {
                        if slot < c.behavior.output_parameters.len() {
                            c.set_output(slot, value)?;
                        }
                    }
                }
                c.activate_output(0)?;
            } else {
                c.activate_output(1)?;
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SpeedOMeter)
        | Dispatch::Legacy([0x51bd5521, 0x672c67bf], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let relative = c.local_value(1)?.boolean()?;
            let delay = c.local_value(2)?.as_int()?;
            let mut delta = c.input.delta_millis();
            if delay > 1 {
                delta *= delay as f32;
            }
            if delta <= 0.0 {
                delta = 1.0;
            }
            let previous = c.local_value(0)?.vector()?;
            let position = r.scene.borrow().matrix(target)?[3];
            let mut speed = ((position[0] - previous[0]).powi(2)
                + (position[1] - previous[1]).powi(2)
                + (position[2] - previous[2]).powi(2))
            .sqrt()
                * 1000.0
                / delta;
            c.set_output(0, Value::real(FLOAT, speed))?;
            if relative && c.behavior.output_parameters.len() > 1 {
                let min = c
                    .optional_input_value(0)?
                    .map(|v| v.float())
                    .transpose()?
                    .unwrap_or(0.0);
                let max = c
                    .optional_input_value(1)?
                    .map(|v| v.float())
                    .transpose()?
                    .unwrap_or(0.0);
                let range = max - min;
                speed = if range != 0.0 {
                    (speed - min) / range
                } else {
                    0.0
                };
                speed = speed.clamp(0.0, 1.0);
                c.set_output(1, Value::real(FLOAT, speed))?;
            }
            c.set_local(0, Value::floats(VECTOR, position[..3].iter().copied()))?;
            c.consume_input(0)?;
            c.activate_output(0)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetParent)
        | Dispatch::Legacy([0x9d9d9d98, 0x7e7a7f75], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let parent = c
                .optional_input_value(0)?
                .map(|v| v.object_id())
                .transpose()?
                .flatten();
            r.scene.borrow_mut().set_parent(target, parent)?;
            c.consume_input(0)?;
            c.activate_output(0)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::GetNearestInGroup)
        | Dispatch::Legacy([0x085207eb, 0x584950d8], 0x10000) => {
            c.consume_input(0)?;
            c.activate_output(0)?;
            let Some(group) = c.input_value(0)?.object_id()? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Parameter,
                    retry: false,
                }));
            };
            let mut position = c
                .optional_input_value(1)?
                .map(|v| v.vector())
                .transpose()?
                .unwrap_or([0.0; 3]);
            let reference = c
                .optional_input_value(2)?
                .map(|v| v.object_id())
                .transpose()?
                .flatten();
            let scene = r.scene.borrow();
            if let Some(reference) = reference {
                position = crate::context::point(scene.matrix(reference)?, position);
            }
            let mut distance = f32::MAX;
            let mut nearest = None;
            for &id in &scene.object(group)?.group {
                if Some(id) == reference {
                    continue;
                }
                let object = scene.object(id)?;
                if crate::value::is_child_class(object.class, 33) {
                    let p = scene.matrix(id)?[3];
                    let d = (p[0] - position[0]).powi(2)
                        + (p[1] - position[1]).powi(2)
                        + (p[2] - position[2]).powi(2);
                    if d < distance {
                        distance = d;
                        nearest = Some(id);
                    }
                }
            }
            c.set_output(0, Value::object(c.output_value(0)?.guid, nearest))?;
            if c.behavior.output_parameters.len() > 1 {
                c.set_output(1, Value::real(FLOAT, distance.sqrt()))?;
            }
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetDynamicPosition)
        | Dispatch::Legacy([0x0fd4755f, 0x7de22dc8], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let reference = c.optional_input_with(10, |v| v.object_id())?.flatten();
            let (matrix, inverse) = {
                let scene = r.scene.borrow();
                if let Some(id) = reference {
                    let matrix = scene.matrix(id)?;
                    (Some(matrix), Some(scene.cached_matrix_inverse(id, matrix)?))
                } else {
                    (None, None)
                }
            };
            let position = |matrix: crate::context::Matrix| {
                let p = matrix[3][..3].try_into().unwrap();
                inverse.map_or(p, |m| crate::context::point(m, p))
            };
            let active = if c.input_active(1)? {
                c.consume_input(1)?;
                c.set_local(0, Value::truth(false))?;
                false
            } else if c.input_active(0)? {
                c.consume_input(0)?;
                c.activate_output(0)?;
                c.set_local(0, Value::truth(true))?;
                c.set_local(
                    1,
                    Value::floats(VECTOR, position(r.scene.borrow().matrix(target)?)),
                )?;
                return Ok(Some(BlockResult::ActivateNextFrame));
            } else {
                c.local_with(0, |v| v.boolean())?
            };
            let Some(object) = c.input_with(0, |v| v.object_id())? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let object = position(r.scene.borrow().matrix(object)?);
            let old = c.local_with(1, |v| v.vector())?;
            let mut transform = r.scene.borrow().matrix(target)?;
            let mut target_position = position(transform);
            c.set_local(1, Value::floats(VECTOR, target_position))?;
            let delta = std::array::from_fn::<_, 3, _>(|i| target_position[i] - old[i]);
            let time = f64::from(c.input.delta_millis()) * f64::from(0.001f32);
            for i in 0..3 {
                let force = (time * f64::from(c.input_with(i + 1, |v| v.float())?)) as f32;
                let damping = c.input_with(i + 4, |v| v.float())?;
                let offset = c.input_with(i + 7, |v| v.float())?;
                target_position[i] = ((f64::from(object[i] - target_position[i])
                    - f64::from(offset))
                    * f64::from(force)
                    + f64::from(delta[i]) * f64::from(damping)
                    + f64::from(target_position[i])) as f32;
            }
            let max = c.input_with(11, |v| v.float())?;
            let mut output = [0.0; 3];
            if max > 0.0 {
                let offset = std::array::from_fn::<_, 3, _>(|i| object[i] - target_position[i]);
                if offset.iter().map(|v| v * v).sum::<f32>().sqrt() > max {
                    output = offset.map(|v| v * max);
                    target_position = std::array::from_fn(|i| delta[i] - output[i]);
                }
            }
            let target_position = matrix.map_or(target_position, |m| {
                crate::context::point(m, target_position)
            });
            let mut scene = r.scene.borrow_mut();
            transform[3][..3].copy_from_slice(&target_position);
            scene.set_matrix(target, transform, true)?;
            c.set_output(0, Value::floats(VECTOR, output))?;
            return Ok(Some(if active {
                BlockResult::ActivateNextFrame
            } else {
                c.activate_output(1)?;
                BlockResult::Done
            }));
        }
        Dispatch::Native(Effect::Scale) | Dispatch::Legacy([0x41236987, 0xa54a87a6], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            let scale = c
                .optional_input_value(0)?
                .map(|v| v.vector())
                .transpose()?
                .unwrap_or([1.0; 3])
                .map(|v| if v == 0.0 { 1e-6 } else { v });
            let hierarchy = c
                .optional_input_value(1)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true);
            let absolute = c
                .optional_input_value(2)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(false);
            let mut scene = r.scene.borrow_mut();
            let mut matrix = scene.matrix(target)?;
            for (row, &scale) in matrix[..3].iter_mut().zip(&scale) {
                let factor = if absolute {
                    let length = row[..3].iter().map(|v| v * v).sum::<f32>().sqrt();
                    if length > 0.0 { scale / length } else { 0.0 }
                } else {
                    scale
                };
                for value in &mut row[..3] {
                    *value *= factor;
                }
            }
            scene.set_matrix(target, matrix, hierarchy)?;
            c.consume_input(0)?;
            c.activate_output(0)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::BoxBoxIntersection)
        | Dispatch::Legacy([0x64154401, 0x76cf37af], 0x10000) => {
            c.consume_input(0)?;
            let (a, b) = (
                c.input_value(0)?.object_id()?,
                c.input_value(1)?.object_id()?,
            );
            let hierarchy_a = c
                .optional_input_value(2)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(false);
            let hierarchy_b = c
                .optional_input_value(3)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(false);
            let intersects = if let (Some(a), Some(b)) = (a, b) {
                r.scene
                    .borrow()
                    .boxes_intersect(a, hierarchy_a, b, hierarchy_b)?
            } else {
                false
            };
            c.activate_output(usize::from(!intersects))?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetEulerOrientation)
        | Dispatch::Legacy([0x0c4966d8, 0x6c0c6d14], 0x10000) => {
            let Some(target) = r.target(c)? else {
                return Ok(Some(BlockResult::Fault {
                    error: crate::behavior::BehaviorError::Owner,
                    retry: false,
                }));
            };
            c.consume_input(0)?;
            c.activate_output(0)?;
            let merged = c.behavior.input_parameters.len() == 3
                || c.optional_local_value(0)?
                    .map(|v| v.boolean())
                    .transpose()?
                    .unwrap_or(false);
            let angles = if merged {
                let values = c.input_value(0)?.float_values()?;
                values
                    .try_into()
                    .map_err(|_| Error("invalid Euler angles".into()))?
            } else {
                [
                    c.input_value(0)?.as_word().map(f32::from_bits)?,
                    c.input_value(1)?.as_word().map(f32::from_bits)?,
                    c.input_value(2)?.as_word().map(f32::from_bits)?,
                ]
            };
            let offset = if merged { 0 } else { 2 };
            let hierarchy = c
                .optional_input_value(1 + offset)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true);
            let reference = c
                .optional_input_value(2 + offset)?
                .map(|v| v.object_id())
                .transpose()?
                .flatten();
            let cs = |angle: f32| {
                if angle.abs() <= f32::EPSILON {
                    (1.0, angle)
                } else {
                    // Retail evaluates both functions on the x87 stack,
                    // then stores each result as a float before building the axes.
                    let angle = f64::from(angle);
                    (angle.cos() as f32, angle.sin() as f32)
                }
            };
            let (cx, sx) = cs(angles[0]);
            let (cy, sy) = cs(angles[1]);
            let (cz, sz) = cs(angles[2]);
            let axes = [
                [cy * cz, cy * sz, -sy],
                [(sx * sy) * cz - cx * sz, (sx * sy) * sz + cx * cz, sx * cy],
                [(cx * sy) * cz + sx * sz, (cx * sy) * sz - sx * cz, cx * cy],
            ];
            let mut scene = r.scene.borrow_mut();
            let old = scene.matrix(target)?;
            let reference = reference.map(|id| scene.matrix(id)).transpose()?;
            let matrix = crate::context::orientation_matrix(old, axes, reference);
            scene.set_matrix(target, matrix, hierarchy)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::SetWorldMatrix)
        | Dispatch::Legacy([0xaa4aa6f0, 0xddefdef4], 0x10000) => {
            let target = r
                .target(c)?
                .ok_or_else(|| Error("null Set World Matrix target".into()))?;
            let values = c.input_value(0)?.float_values()?;
            if values.len() != 16 {
                return Err(Error("invalid matrix parameter length".into()));
            }
            let matrix = std::array::from_fn(|i| std::array::from_fn(|j| values[i * 4 + j]));
            let hierarchy = c
                .optional_input_value(1)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true);
            r.scene.borrow_mut().set_matrix(target, matrix, hierarchy)?;
            c.consume_input(0)?;
            c.activate_output(0)?;
            return Ok(Some(BlockResult::Done));
        }
        Dispatch::Native(Effect::PlayAnimation3Entity)
        | Dispatch::Legacy([0x64221225, 0x769a143f], 0x10000) => {
            let Some(animation) = c.input_value(0)?.object_id()? else {
                return Ok(Some(BlockResult::Done));
            };
            let duration = c.input_value(1)?;
            let duration = if duration.guid == INT {
                duration.as_int()? as f32
            } else {
                f32::from_bits(duration.as_word()?)
            };
            if duration < 0.001 {
                return Ok(Some(BlockResult::Done));
            }
            if c.input_active(1)? {
                c.consume_input(1)?;
                return Ok(Some(BlockResult::Done));
            }
            let mut step = c.local_value(0)?.as_word().map(f32::from_bits)?
                + c.input.delta_millis() / duration;
            if c.input_active(0)? {
                c.consume_input(0)?;
                step = 0.0;
            }
            let mut done = false;
            if step > 1.0 {
                c.activate_output(0)?;
                if c.input_value(3)?.boolean()? {
                    step -= (step as i32) as f32;
                } else {
                    step = 1.0;
                    done = true;
                }
            }
            c.set_local(0, Value::real(c.local_value(0)?.guid, step))?;
            c.set_output(0, Value::real(c.output_value(0)?.guid, step))?;
            let curve = crate::assets::curve::Curve::decode(&c.input_value(2)?)?;
            crate::assets::animation::apply(&mut r.scene.borrow_mut(), animation, curve.y(step))?;
            return Ok(Some(if done {
                BlockResult::Done
            } else {
                BlockResult::ActivateNextFrame
            }));
        }
        Dispatch::Native(Effect::PositionOnCurve)
        | Dispatch::Legacy([0x676776d0, 0x20d457bd], 0x10000) => {
            let target = r
                .target(c)?
                .ok_or_else(|| Error("null curve position target".into()))?;
            let curve = c
                .input_value(0)?
                .object_id()?
                .ok_or_else(|| Error("null 3D curve".into()))?;
            let progress = c
                .optional_input_value(1)?
                .map(|v| v.as_word().map(f32::from_bits))
                .transpose()?
                .unwrap_or(0.5);
            let follow = c
                .optional_input_value(2)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(false);
            let bank = c
                .optional_input_value(3)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(false);
            let hierarchy = c
                .optional_input_value(6)?
                .map(|v| v.boolean())
                .transpose()?
                .unwrap_or(true);
            if follow || bank {
                return Err(Error("curve follow/bank is not implemented".into()));
            }
            let pos = crate::assets::curve3d::position(&r.scene.borrow(), curve, progress)?;
            let mut scene = r.scene.borrow_mut();
            let mut matrix = scene.matrix(target)?;
            matrix[3][..3].copy_from_slice(&pos);
            scene.set_matrix(target, matrix, hierarchy)?;
        }
        _ => return Ok(None),
    }
    c.consume_input(0)?;
    c.activate_output(0)?;
    Ok(Some(BlockResult::Done))
}
