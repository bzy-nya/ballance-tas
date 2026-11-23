//! Optional external solver for controlled comparisons. The scene host and
//! Physics_RT manager remain the same; a driver exclusively advances physics.
use super::*;

#[derive(Debug, Clone)]
pub enum WorldCommand {
    Reset(WorldConfig),
    Insert(BodyDefinition),
    MassCenter(u32, V),
    Remove(u32),
    Wake(u32),
    Force(u32, ForceController),
    RemoveForce(u32, u32),
    Impulse(u32, V, V),
    Globals([f32; 3]),
    Joint(ConstraintId, JointDefinition),
    Spring(ConstraintId, Spring),
    Limits(ConstraintId, f64, f64),
    RemoveConstraint(ConstraintId),
    ResetClock,
}

#[derive(Debug, Clone)]
pub struct DriverBody {
    pub id: u32,
    /// Object origin, not center of mass.
    pub position: V,
    pub orientation: [f64; 4],
    pub velocity: [f32; 3],
    pub angular_velocity: [f32; 3],
    pub sleeping: bool,
    /// Exact solver reads avoid quaternion/matrix round trips in scene updates.
    pub object_matrix: Option<[[f32; 4]; 4]>,
    pub core_matrix: Option<[[f64; 4]; 4]>,
}

#[derive(Default)]
pub struct DriverOutput {
    pub bodies: Vec<DriverBody>,
    pub collisions: Vec<CollisionEvent>,
    pub contacts: Vec<Contact>,
    pub time_seconds: f64,
    pub last_psi_seconds: f64,
    pub psi_steps: u64,
}

pub trait PhysicsDriver: Send + Sync {
    fn name(&self) -> &str;
    /// Apply manager operations in their original order, then advance the
    /// supplied already-smoothed physical dt. Zero dt still applies operations.
    /// Return every dynamic body's state. Fixed bodies may be omitted because
    /// Physics_RT never writes their poses back to the scene.
    /// Errors abort the owning Simulation; there is no Rust-solver fallback.
    fn advance(&mut self, commands: &[WorldCommand], delta_seconds: f32) -> Result<DriverOutput>;
}

impl ConstraintId {
    pub fn value(self) -> u64 {
        self.0
    }
}

impl PhysicsWorld {
    pub fn with_driver(config: WorldConfig, driver: Box<dyn PhysicsDriver>) -> Result<Self> {
        let mut world = Self::new(config.clone())?;
        world.driver = Some(driver);
        world.driver_commands.push(WorldCommand::Reset(config));
        Ok(world)
    }
    /// Physics Globals' reset recreates the selected solver, not its selection.
    pub fn reset(&mut self, config: WorldConfig) -> Result<()> {
        let mut world = Self::new(config.clone())?;
        world.inertia_cache = self.inertia_cache.clone();
        world.driver = self.driver.take();
        if world.driver.is_some() {
            world.driver_commands.push(WorldCommand::Reset(config));
        }
        *self = world;
        Ok(())
    }
    pub(super) fn record(&mut self, command: WorldCommand) {
        if self.driver.is_some() {
            self.driver_commands.push(command);
        }
    }
    pub(super) fn advance_driver(&mut self, dt: f32) -> Result<()> {
        let commands = std::mem::take(&mut self.driver_commands);
        let output = self.driver.as_mut().unwrap().advance(&commands, dt)?;
        let mut returned = BTreeSet::new();
        for state in &output.bodies {
            if !returned.insert(state.id)
                || state
                    .position
                    .iter()
                    .chain(&state.orientation)
                    .any(|v| !v.is_finite())
                || state
                    .velocity
                    .iter()
                    .chain(&state.angular_velocity)
                    .any(|v| !v.is_finite())
            {
                return Err(Error("duplicate/non-finite external body state".into()));
            }
        }
        if self
            .bodies
            .values()
            .any(|b| !b.fixed && !returned.contains(&b.id))
            || returned.iter().any(|id| !self.bodies.contains_key(id))
        {
            return Err(Error("external solver body inventory mismatch".into()));
        }
        if !output.time_seconds.is_finite() || !output.last_psi_seconds.is_finite() {
            return Err(Error("non-finite external physics clock".into()));
        }
        for state in output.bodies {
            let body = self.bodies.get_mut(&state.id).ok_or_else(|| {
                Error(format!(
                    "external solver returned unknown body {}",
                    state.id
                ))
            })?;
            body.orientation = state.orientation;
            body.position = add(
                state.position,
                transform(rotation(state.orientation), body.center_offset),
            );
            body.velocity = state.velocity;
            body.angular_velocity = state.angular_velocity;
            body.sleeping = state.sleeping;
            if let Some(pose) = &mut body.driver_pose {
                **pose = state;
            } else {
                body.driver_pose = Some(Box::new(state));
            }
        }
        self.collisions = output.collisions;
        self.contact_partners.take();
        self.contacts = output
            .contacts
            .into_iter()
            .map(|mut c| {
                if let Some(old) = self.contacts.get(&c.key) {
                    c.first_seen = old.first_seen;
                }
                (c.key, c)
            })
            .collect();
        self.clock.time_seconds = output.time_seconds;
        self.clock.last_psi_seconds = output.last_psi_seconds;
        self.clock.psi_steps = output.psi_steps;
        Ok(())
    }
}

impl Contact {
    /// External contact geometry. Internal accumulated solver impulses are not
    /// exported by this interface and are zero in this diagnostic projection.
    pub fn from_driver(key: ContactKey, point: V, normal: V, time: f64) -> Self {
        Self {
            key,
            point,
            normal,
            penetration: 0.0,
            normal_impulse: 0.0,
            friction_impulse: [0.0; 3],
            first_seen: time,
            last_seen: time,
            friction: None,
            exact_convex_order: None,
            target_velocity: 0.0,
        }
    }
}
