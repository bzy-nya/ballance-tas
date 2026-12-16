//! Driven platforms and pendulums apply forces in two alternating directions.
use crate::{
    Error, Result,
    host::{Host, Movement, MovementTarget, RuntimeContext},
    runtime::ActionHost,
};
use ballance_host::assets::scene::SceneResource;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Stroke {
    pub handle: u32,
    pub basis: u32,
    pub strength: u32,
    pub direction: [f32; 3],
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub enum Cycle {
    Platform {
        push_ms: [f32; 2],
        coast_ms: [f32; 2],
    },
    Pendulum {
        half_period_ms: f32,
        initial_direction: usize,
    },
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Swing {
    pub target: u32,
    pub wake: u32,
    pub strokes: [Stroke; 2],
    pub cycle: Cycle,
}

impl Swing {
    pub(super) fn valid(&self, scene: &SceneResource) -> bool {
        let parameter = |id| scene.parameters.entries.contains_key(&id);
        let positive = |ms: &f32| ms.is_finite() && *ms > 0.;
        let durations_valid = match &self.cycle {
            Cycle::Platform { push_ms, coast_ms } => push_ms.iter().chain(coast_ms).all(positive),
            Cycle::Pendulum {
                half_period_ms,
                initial_direction,
            } => positive(half_period_ms) && *initial_direction < 2,
        };
        durations_valid
            && parameter(self.target)
            && (self.wake as usize) < scene.objects.len()
            && self.strokes[0].handle != self.strokes[1].handle
            && self.strokes.iter().all(|s| {
                (s.handle as usize) < scene.objects.len()
                    && parameter(s.basis)
                    && parameter(s.strength)
                    && s.direction.iter().all(|v| v.is_finite())
            })
    }

    pub(super) fn release(&self, handle: u32, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let handle = game.scene.borrow().resolve(game.key, handle)?;
        game.host
            .movement(Movement::Release { handle }, game.scene, game.parameters)
    }

    fn push(&self, index: usize, game: &mut ActionHost<'_, impl Host>) -> Result<()> {
        let r = RuntimeContext {
            resource: game.key,
            scene: game.scene,
            parameters: game.parameters,
        };
        let stroke = self.strokes[index];
        let target = MovementTarget::Binding(r.global(self.target)?);
        game.host.movement(
            Movement::Push {
                handle: r.global(stroke.handle)?,
                target,
                camera: r.global(stroke.basis)?,
                strength: r.global(stroke.strength)?,
                direction: stroke.direction,
            },
            game.scene,
            game.parameters,
        )?;
        if index == 0 {
            game.host.movement(
                Movement::Wake {
                    handle: r.global(self.wake)?,
                    target,
                },
                game.scene,
                game.parameters,
            )?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct SwingState {
    stroke: usize,
    coasting: bool,
    elapsed_ms: f32,
    next_direction: Option<usize>,
    reverse_next_tick: bool,
}
impl SwingState {
    pub(super) fn advance(
        &mut self,
        swing: &Swing,
        start: bool,
        delta_ms: f32,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<()> {
        if let Cycle::Pendulum {
            half_period_ms,
            initial_direction,
        } = swing.cycle
        {
            if start || self.reverse_next_tick {
                let direction = self.next_direction.unwrap_or(initial_direction);
                // The mirrored drive releases the opposing force on every change.
                // A fresh activation continues from the direction of the previous swing.
                swing.release(swing.strokes[direction ^ 1].handle, game)?;
                swing.push(direction, game)?;
                self.next_direction = Some(direction ^ 1);
                self.elapsed_ms = 0.;
            }
            self.elapsed_ms += delta_ms;
            self.reverse_next_tick = self.elapsed_ms >= half_period_ms;
            return Ok(());
        }
        let Cycle::Platform { push_ms, coast_ms } = swing.cycle else {
            unreachable!()
        };
        if start {
            self.stroke = 0;
            self.coasting = false;
            self.elapsed_ms = 0.;
            swing.push(0, game)?;
        }
        // Each newly started timer samples this frame's delta too. With a long
        // frame a push and its coast can therefore finish on the same tick.
        for _ in 0..=4 {
            self.elapsed_ms += delta_ms;
            let s = swing.strokes[self.stroke];
            let duration = if self.coasting {
                coast_ms[self.stroke]
            } else {
                push_ms[self.stroke]
            };
            if self.elapsed_ms < duration {
                return Ok(());
            }
            self.elapsed_ms = 0.;
            if self.coasting {
                self.stroke ^= 1;
                swing.push(self.stroke, game)?;
            } else {
                swing.release(s.handle, game)?;
                if self.stroke == 0 {
                    swing.release(swing.strokes[1].handle, game)?;
                }
            }
            self.coasting = !self.coasting;
        }
        Err(Error("swing period exhausted within a single frame".into()))
    }
}
