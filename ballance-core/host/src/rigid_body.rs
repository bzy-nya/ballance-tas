//! Material, collision geometry and joints attached to a game object.
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RigidBody {
    pub mass: f32,
    pub friction: f32,
    pub elasticity: f32,
    pub linear_damping: f32,
    pub angular_damping: f32,
    pub fixed: bool,
    pub frozen: bool,
    pub collision: bool,
    pub group: String,
    pub mass_center: Option<[f32; 3]>,
    pub shape: CollisionShape,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionShape {
    /// Use the instance's current convex mesh and register its surface by mesh name.
    CurrentMesh,
    /// Use the triangles of the instance's current mesh for a track or floor.
    CurrentConcaveMesh,
    Sphere {
        radius: f32,
    },
    Mesh {
        surface: Vec<u8>,
        convex: Vec<u32>,
        concave: Vec<u32>,
    },
}

/// Channels are resolved when both bodies exist. A mechanism may be
/// activated before its fixed anchor is added to the physics world.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Joint {
    Ball {
        other: u32,
        position: u32,
        reference: u32,
    },
    Hinge {
        other: u32,
        axis: u32,
        limited: u32,
        min_angle: u32,
        max_angle: u32,
    },
    Slider {
        other: u32,
        start: u32,
        end: u32,
        limited: u32,
        min_length: u32,
        max_length: u32,
    },
    Spring {
        other: u32,
        position: u32,
        reference: u32,
        other_position: u32,
        other_reference: u32,
        length: u32,
        stiffness: u32,
        damping: u32,
        global_damping: u32,
    },
}

impl Joint {
    pub fn channels(mut self) -> Vec<u32> {
        self.channels_mut().into_iter().map(|id| *id).collect()
    }

    pub fn channels_mut(&mut self) -> Vec<&mut u32> {
        match self {
            Self::Ball {
                other,
                position,
                reference,
            } => vec![other, position, reference],
            Self::Hinge {
                other,
                axis,
                limited,
                min_angle,
                max_angle,
            } => vec![other, axis, limited, min_angle, max_angle],
            Self::Slider {
                other,
                start,
                end,
                limited,
                min_length,
                max_length,
            } => vec![other, start, end, limited, min_length, max_length],
            Self::Spring {
                other,
                position,
                reference,
                other_position,
                other_reference,
                length,
                stiffness,
                damping,
                global_damping,
            } => vec![
                other,
                position,
                reference,
                other_position,
                other_reference,
                length,
                stiffness,
                damping,
                global_damping,
            ],
        }
    }
}

/// Live bindings for a persistent force in the body's or another object's frame.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
pub struct AppliedForce {
    pub handle: u32,
    pub target: u32,
    pub position: u32,
    pub position_frame: u32,
    pub direction: u32,
    pub direction_frame: u32,
    pub magnitude: u32,
}

impl AppliedForce {
    pub fn channels(&self) -> [u32; 6] {
        [
            self.target,
            self.position,
            self.position_frame,
            self.direction,
            self.direction_frame,
            self.magnitude,
        ]
    }
}

/// Relative speed thresholds and cooldown for one collision sound source.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImpactFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub material: Option<i32>,
    pub min_speed: f32,
    pub max_speed: f32,
    pub cooldown_seconds: f32,
}
