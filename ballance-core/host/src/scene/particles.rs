//! Particle process state, independent of rasterization.
use std::collections::VecDeque;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum ParticleMode {
    #[default]
    Full,
    /// Keep emission, lifetime and RNG state without updating particle visuals.
    Headless,
    /// Consume particle inputs and finish without creating an emitter or drawing from the RNG.
    Skip,
}

#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct HeadlessParticle {
    pub(crate) life_ms: f32,
    pub(crate) animated_texture: bool,
}

/// Equal lifetimes at a constant timestep share the exact floating-point
/// countdown. Each birth tick records how many particles start that countdown.
#[derive(Debug, Clone)]
#[doc(hidden)]
pub struct ParticleBirths {
    dt: f32,
    remaining: Vec<f32>,
    births: VecDeque<(u64, usize)>,
    tick: u64,
    count: usize,
}

impl ParticleBirths {
    fn new(life_ms: f32, dt: f32) -> Option<Self> {
        // Bound cache construction for unusual assets and tiny timesteps.
        if !(life_ms / dt <= 1024.0 && dt > 0.0) {
            return None;
        }
        let mut life = life_ms;
        let mut remaining = vec![life];
        while life > 0.0 {
            life -= dt.min(life);
            remaining.push(life);
        }
        Some(Self {
            dt,
            remaining,
            births: VecDeque::new(),
            tick: 0,
            count: 0,
        })
    }

    fn push(&mut self) {
        self.count += 1;
        if let Some((tick, count)) = self.births.back_mut()
            && *tick == self.tick
        {
            *count += 1;
        } else {
            self.births.push_back((self.tick, 1));
        }
    }

    fn advance(&mut self) {
        // Keep a particle on the tick that reduces its lifetime to zero.
        if let Some(&(tick, count)) = self.births.front()
            && self.tick.wrapping_sub(tick) == (self.remaining.len() - 1) as u64
        {
            self.count -= count;
            self.births.pop_front();
        }
        self.tick = self.tick.wrapping_add(1);
    }

    fn lifetimes(&self) -> impl DoubleEndedIterator<Item = f32> + '_ {
        self.births.iter().flat_map(|(tick, count)| {
            let life = self.remaining[self.tick.wrapping_sub(*tick) as usize];
            std::iter::repeat_n(life, *count)
        })
    }
}

#[derive(Debug, Clone)]
pub struct Particle {
    pub position: [f32; 3],
    pub velocity: [f32; 3],
    pub color: [f32; 4],
    pub color_delta: [f32; 4],
    pub size: f32,
    pub size_delta: f32,
    pub life_ms: f32,
    pub angle: f32,
    pub angular_speed: f32,
    pub texture_frame: i32,
    pub texture_time: f32,
    pub texture_interval: f32,
}
#[derive(Debug, Clone, Default)]
pub struct Emitter {
    pub owner: u32,
    pub emission_time: f32,
    pub previous_position: Option<[f32; 3]>,
    pub particles: Vec<Particle>,
    #[doc(hidden)]
    pub headless_particles: Vec<HeadlessParticle>,
    #[doc(hidden)]
    pub particle_births: Option<Box<ParticleBirths>>,
    pub active: bool,
    pub frozen: bool,
    /// Whether the owner's post-render callback is installed. Stopping
    /// emission and freezing particles do not remove that callback.
    pub visible: bool,
    pub texture: Option<u32>,
    pub render_mode: i32,
    pub source_blend: i32,
    pub destination_blend: i32,
}

impl Emitter {
    pub fn animated_headless_particle_count(&self) -> usize {
        self.headless_particles
            .iter()
            .filter(|p| p.animated_texture)
            .count()
    }

    pub fn particle_count(&self) -> usize {
        self.particles.len()
            + self.headless_particles.len()
            + self
                .particle_births
                .as_ref()
                .map_or(0, |births| births.count)
    }

    /// Remaining lifetime in the original newest-first traversal order.
    pub fn particle_lifetimes(&self) -> impl Iterator<Item = f32> + '_ {
        self.particles
            .iter()
            .map(|particle| particle.life_ms)
            .chain(
                self.headless_particles
                    .iter()
                    .rev()
                    .map(|particle| particle.life_ms),
            )
            .chain(
                self.particle_births
                    .iter()
                    .flat_map(|births| births.lifetimes().rev()),
            )
    }

    pub fn clear_particles(&mut self) {
        self.particles.clear();
        self.headless_particles.clear();
        self.particle_births = None;
    }

    fn expand_particle_births(&mut self) {
        if let Some(births) = self.particle_births.take() {
            self.headless_particles
                .extend(births.lifetimes().map(|life_ms| HeadlessParticle {
                    life_ms,
                    animated_texture: false,
                }));
        }
    }

    pub fn prepare_headless_particles(&mut self, dt: f32) {
        if self
            .particle_births
            .as_ref()
            .is_some_and(|births| births.dt != dt)
        {
            self.expand_particle_births();
        }
    }

    pub fn push_headless_particle(&mut self, life_ms: f32, animated_texture: bool, dt: f32) {
        if !animated_texture && self.headless_particles.is_empty() {
            if self.particle_births.is_none() {
                self.particle_births = ParticleBirths::new(life_ms, dt).map(Box::new);
            }
            if let Some(births) = &mut self.particle_births
                && births.dt == dt
                && births.remaining[0] == life_ms
            {
                births.push();
                return;
            }
        }
        self.expand_particle_births();
        self.headless_particles.push(HeadlessParticle {
            life_ms,
            animated_texture,
        });
    }

    pub fn advance_headless_particles(&mut self, dt: f32) -> bool {
        self.prepare_headless_particles(dt);
        if let Some(births) = &mut self.particle_births {
            births.advance();
            return false;
        }
        let mut animated = false;
        self.headless_particles.retain_mut(|particle| {
            if particle.life_ms > 0.0 {
                particle.life_ms -= dt.min(particle.life_ms);
                animated |= particle.animated_texture;
                true
            } else {
                false
            }
        });
        animated
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batched_lifetimes_match_each_floating_point_update_and_retirement() {
        let mut emitter = Emitter::default();
        let mut full = Vec::<f32>::new();
        let dt = 1000.0_f32 / 264.0;
        for tick in 0..650 {
            emitter.prepare_headless_particles(dt);
            if tick < 300 && tick % 5 != 0 {
                for _ in 0..=tick % 3 {
                    emitter.push_headless_particle(1000.0, false, dt);
                    full.push(1000.0);
                }
            }
            assert_eq!(emitter.particle_count(), full.len());
            assert!(!emitter.advance_headless_particles(dt));
            full.retain_mut(|life| {
                if *life > 0.0 {
                    *life -= dt.min(*life);
                    true
                } else {
                    false
                }
            });
            assert!(
                emitter
                    .particle_lifetimes()
                    .map(f32::to_bits)
                    .eq(full.iter().rev().map(|life| life.to_bits()))
            );
        }
        assert!(emitter.particle_births.is_some());
        assert_eq!(emitter.particle_count(), 0);
    }

    #[test]
    fn changing_timestep_lifetime_or_animation_preserves_existing_particles() {
        for (dt, life, animated) in [(3.5, 10.0, false), (3.0, 7.0, false), (3.0, 10.0, true)] {
            let mut emitter = Emitter::default();
            emitter.push_headless_particle(10.0, false, 3.0);
            emitter.advance_headless_particles(3.0);
            emitter.push_headless_particle(10.0, false, 3.0);
            emitter.advance_headless_particles(3.0);

            emitter.prepare_headless_particles(dt);
            emitter.push_headless_particle(life, animated, dt);
            assert_eq!(emitter.advance_headless_particles(dt), animated);
            assert_eq!(
                emitter.particle_lifetimes().collect::<Vec<_>>(),
                [life - dt, 7.0 - dt, 4.0 - dt,]
            );
            assert!(emitter.particle_births.is_none());
            emitter.clear_particles();
            assert_eq!(emitter.particle_count(), 0);
        }
    }

    #[test]
    fn changing_timestep_without_prepare_still_expands_batched_particles() {
        let mut emitter = Emitter::default();
        emitter.push_headless_particle(10.0, false, 3.0);
        emitter.advance_headless_particles(3.0);
        assert!(emitter.particle_births.is_some());

        // Advance directly with a new dt without calling prepare_headless_particles.
        assert!(!emitter.advance_headless_particles(2.5));
        assert!(emitter.particle_births.is_none());
        assert_eq!(emitter.particle_lifetimes().collect::<Vec<_>>(), [4.5]);
    }
}
