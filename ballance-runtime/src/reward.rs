//! The phases and motion of a Ballance point reward.

pub type Position = [f32; 3];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Phase {
    Orbiting,
    Scattering { remaining_ms: f32, origin: Position },
    Collecting,
    Settled,
}

#[derive(Debug, Clone)]
pub struct Reward {
    pub phase: Phase,
    pub remaining_pieces: i32,
    release_ms: f32,
    sample_seconds: f32,
    next_sample: i32,
}

impl Reward {
    pub fn new(pieces: i32, release_ms: f32) -> Self {
        Self {
            phase: Phase::Orbiting,
            remaining_pieces: pieces,
            release_ms,
            sample_seconds: 0.,
            next_sample: 0,
        }
    }

    pub fn enable(&mut self, delta_ms: f32, sample_every: Option<i32>) {
        self.sample_seconds = delta_ms * 0.001;
        if let Some(interval) = sample_every {
            self.next_sample = interval;
        }
    }

    pub fn tick_clock<E>(
        &mut self,
        delta_ms: f32,
        exact: bool,
        sample_every: impl FnOnce() -> Result<i32, E>,
    ) -> Result<f32, E> {
        if exact {
            self.next_sample = self.next_sample.wrapping_sub(1);
            if self.next_sample == 0 {
                self.enable(delta_ms, Some(sample_every()?));
            }
        }
        Ok(self.sample_seconds)
    }

    pub fn trigger(&mut self, mut player: Position) {
        player[1] -= 2.1;
        self.phase = Phase::Scattering {
            remaining_ms: self.release_ms,
            origin: player,
        };
    }

    pub fn scatter_frame(&mut self, delta_ms: f32) -> Option<Position> {
        let Phase::Scattering {
            remaining_ms,
            mut origin,
        } = self.phase
        else {
            return None;
        };
        let remaining_ms = remaining_ms - delta_ms;
        if remaining_ms <= 0.0 {
            self.phase = Phase::Collecting;
            None
        } else {
            self.phase = Phase::Scattering {
                remaining_ms,
                origin,
            };
            origin[1] -= 3.0;
            Some(origin)
        }
    }
}

pub fn distance_squared(a: Position, b: Position) -> f32 {
    let [x, y, z] = std::array::from_fn(|i| a[i] - b[i]);
    (x * x + y * y) + z * z
}

pub fn scatter(
    p: Position,
    last: Position,
    origin: Position,
    damping: f32,
    force: f32,
) -> Position {
    std::array::from_fn(|i| p[i] + (p[i] - last[i]) * damping + (p[i] - origin[i]) * force)
}

pub fn pursue(
    p: Position,
    last: Position,
    player: Position,
    damping: f32,
    force: f32,
    dt: f32,
) -> Position {
    std::array::from_fn(|i| p[i] + (p[i] - last[i]) * damping + (player[i] - p[i]) * force * dt)
}
