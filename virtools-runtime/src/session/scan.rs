use super::SessionRunner;
use crate::Result;
use crate::assets::parameter::{FLOAT, Value};
use crate::behavior::{BlockContext, BlockResult};
use crate::host::Host;
use ballance_runtime::scan::{self, Condition, Outcome};

impl<R: Host> SessionRunner<'_, R> {
    pub(super) fn scan_group(
        &self,
        c: &mut BlockContext<'_>,
        condition: Condition,
    ) -> Result<BlockResult> {
        let Some(group) = c.optional_input_with(0, Value::object_id)?.flatten() else {
            return Ok(BlockResult::Scan(Outcome::Restart));
        };
        let restart = c.input_active(0)?;
        let previous = if restart {
            0
        } else {
            c.output_value(1)?.as_int()?
        };
        let index = scan::next_member(restart, previous);
        let scene = self.scene.borrow();
        let member = scene
            .object(group)?
            .group
            .get(index as usize)
            .copied()
            .map(|id| scene.object(id).ok().map(|object| (id, object)));
        c.consume_input(usize::from(!restart))?;
        let Some(member) = member else {
            return Ok(BlockResult::Scan(Outcome::Restart));
        };
        // The original Group Iterator publishes the member and index before
        // its same-frame consumer runs, including null slots left by deletes.
        c.set_output(
            0,
            Value::object(c.output_value(0)?.guid, member.map(|(id, _)| id)),
        )?;
        c.set_output(1, Value::integer(index))?;
        let hit = match condition {
            Condition::BelowDepth { height, limit } => {
                let y = if let Some((_, object)) = member {
                    let matrix = object
                        .matrix
                        .ok_or_else(|| crate::Error("object has no entity transform".into()))?;
                    Value::real(FLOAT, matrix[3][1])
                } else {
                    c.parameters.read(height)?
                };
                let altitude = y.float()?;
                c.parameters.write(height, y)?;
                altitude < c.parameters.read_with(limit, Value::float)?
            }
            Condition::BallIntersection {
                ball,
                member_hierarchy,
                ball_hierarchy,
            } => {
                let ball = c.parameters.read_with(ball, Value::object_id)?;
                let member_hierarchy = c.parameters.read_with(member_hierarchy, Value::boolean)?;
                let ball_hierarchy = c.parameters.read_with(ball_hierarchy, Value::boolean)?;
                if let (Some((member, _)), Some(ball)) = (member, ball) {
                    scene.boxes_intersect(member, member_hierarchy, ball, ball_hierarchy)?
                } else {
                    false
                }
            }
        };
        Ok(BlockResult::Scan(if hit {
            Outcome::Hit
        } else {
            Outcome::Continue
        }))
    }
}
