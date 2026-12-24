//! Physics_RT callback assembly, following BallJoint/Hinge/Slider/Spring.
use super::*;
use crate::physics::world::{BallJoint, JointDefinition, JointKind, Spring};
impl LevelHost {
    pub(super) fn create_constraint(
        &mut self,
        callback: &Callback,
        target: u32,
        scene: &SceneContext,
        p: &ParameterGraph,
    ) -> Result<bool> {
        let block = &callback.block;
        let Some(other) = block.input(p, 0)?.object_id()? else {
            return Ok(!matches!(callback.kind, CallbackKind::Spring));
        };
        // All world-space inputs are sampled on the successful attempt, not
        // when a constraint request is queued before either body's creation.
        if self.world.body(target).is_err() || self.world.body(other).is_err() {
            return Ok(false);
        }
        let anchors = |a: V, b: V| -> Result<BallJoint> {
            let body_a = self.world.body(target).map_err(physics_error)?;
            let body_b = self.world.body(other).map_err(physics_error)?;
            Ok(BallJoint {
                a: target,
                b: other,
                anchor_a: inverse(rotation(body_a.orientation), sub(a, body_a.position)),
                anchor_b: inverse(rotation(body_b.orientation), sub(b, body_b.position)),
            })
        };
        let world_point = |position: usize, reference: usize| -> Result<V> {
            let local = block.input(p, position)?.vector()?;
            let reference = block.input(p, reference)?.object_id()?;
            Ok(reference
                .map_or(Ok(local), |id| Ok(point(scene.matrix(id)?, local)))?
                .map(f64::from))
        };
        let mut world_axis = None;
        let (definition, limits) = match callback.kind {
            CallbackKind::Ball => {
                let a = world_point(1, 2)?;
                let b = if block.inputs.len() >= 5 && block.local(p, 1)?.as_word()? != 0 {
                    world_point(3, 4)?
                } else {
                    a
                };
                (
                    JointDefinition {
                        anchors: anchors(a, b)?,
                        kind: JointKind::Ball,
                    },
                    None,
                )
            }
            CallbackKind::Hinge => {
                let Some(reference) = block.input(p, 1)?.object_id()? else {
                    return Ok(true);
                };
                let matrix = scene.matrix(reference)?;
                let axis = matrix[2][..3].try_into().unwrap();
                let axis: [f32; 3] = axis;
                if axis.iter().map(|v| v * v).sum::<f32>() <= 0.0001 {
                    return Ok(true);
                }
                let axis = orientation_direction(axis);
                let a = matrix[3][..3].try_into().unwrap();
                let a: [f32; 3] = a;
                let body_a = self.world.body(target).map_err(physics_error)?;
                let body_b = self.world.body(other).map_err(physics_error)?;
                let kind = JointKind::Hinge {
                    axis_a: body_a.constraint_axis(axis),
                    axis_b: body_b.constraint_axis(axis),
                };
                let limits = if block.input(p, 2)?.as_word()? != 0 {
                    Some((
                        f64::from(block.input(p, 3)?.float()?).to_radians(),
                        f64::from(block.input(p, 4)?.float()?).to_radians(),
                    ))
                } else {
                    None
                };
                if limits.is_none() {
                    world_axis = Some((a.map(f64::from), axis));
                }
                (
                    JointDefinition {
                        anchors: anchors(a.map(f64::from), a.map(f64::from))?,
                        kind,
                    },
                    limits,
                )
            }
            CallbackKind::Slider => {
                let (Some(a), Some(b)) = (
                    block.input(p, 1)?.object_id()?,
                    block.input(p, 2)?.object_id()?,
                ) else {
                    return Ok(true);
                };
                let start_matrix = scene.matrix(a)?;
                let start: V = std::array::from_fn(|i| f64::from(start_matrix[3][i]));
                let end = scene.matrix(b)?;
                let direction = std::array::from_fn(|i| f64::from(end[3][i] - start_matrix[3][i]));
                if dot(direction, direction) <= 0.0001 {
                    return Ok(true);
                }
                // SetPhysicsSlider.cpp uses the same world-space template
                // setup as the hinge with two fixed translation axes and
                // three fixed rotation axes (Physics_RT 0x100060c5).
                world_axis = Some((start, direction));
                let kind = JointKind::Slider {
                    axis_a: self
                        .world
                        .body(target)
                        .map_err(physics_error)?
                        .constraint_axis(direction),
                };
                let limits = if block.input(p, 3)?.as_word()? != 0 {
                    Some((
                        f64::from(block.input(p, 4)?.float()?),
                        f64::from(block.input(p, 5)?.float()?),
                    ))
                } else {
                    None
                };
                (
                    JointDefinition {
                        anchors: anchors(start, start)?,
                        kind,
                    },
                    limits,
                )
            }
            CallbackKind::Spring => {
                let spring = Spring {
                    anchors: BallJoint {
                        a: target,
                        b: other,
                        anchor_a: self
                            .world
                            .body(target)
                            .map_err(physics_error)?
                            .script_spring_anchor(world_point(1, 2)?),
                        anchor_b: self
                            .world
                            .body(other)
                            .map_err(physics_error)?
                            .script_spring_anchor(world_point(3, 4)?),
                    },
                    rest_length: f64::from(block.input(p, 5)?.float()?),
                    stiffness: f64::from(block.input(p, 6)?.float()?),
                    damping: f64::from(block.input(p, 7)?.float()?),
                    global_damping: f64::from(block.input(p, 8)?.float()?),
                };
                let handle = self.world.add_spring(spring).map_err(physics_error)?;
                self.handles.insert(block.id, Handle::Constraint(handle));
                return Ok(true);
            }
            _ => unreachable!(),
        };
        let handle = self
            .world
            .add_script_constraint(definition, world_axis)
            .map_err(physics_error)?;
        if let Some((lower, upper)) = limits {
            self.world
                .set_constraint_limits(handle, lower, upper)
                .map_err(physics_error)?;
        }
        self.handles.insert(block.id, Handle::Constraint(handle));
        Ok(true)
    }
}
