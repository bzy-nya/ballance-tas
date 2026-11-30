//! Install the track's collision meshes, surface sounds, sky material and initial respawn point.
use crate::runtime::ActionHost;
use crate::{
    Error, Result,
    host::{Host, RuntimeContext},
};
use ballance_host::{
    assets::{
        parameter::{COLOR, Value},
        scene::SceneResource,
    },
    rigid_body::{CollisionShape, RigidBody},
    scene::{SceneContext, parameters::ParameterView},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FloorGroup {
    pub name: Vec<u8>,
    pub body: RigidBody,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Terrain {
    pub floors: Vec<FloorGroup>,
    pub hit_attribute: u32,
    pub roll_attribute: u32,
    pub shadow_attribute: u32,
    pub shadow_value: u32,
    pub sky_tint: [f32; 4],
    pub current_level: u32,
    pub reset_points: u32,
    pub start_reset: i32,
}

fn group_members(scene: &SceneContext, name: &[u8]) -> Result<Vec<u32>> {
    let Some(group) = scene.find_global(name, 23) else {
        return Ok(Vec::new());
    };
    Ok(scene.object(group)?.group.clone())
}

impl Terrain {
    pub(crate) fn valid(&self, scene: &SceneResource) -> bool {
        self.start_reset >= 0
            && scene.tables.contains_key(&self.reset_points)
            && [self.current_level, self.shadow_value]
                .iter()
                .all(|id| scene.parameters.entries.contains_key(id))
            && [
                self.hit_attribute,
                self.roll_attribute,
                self.shadow_attribute,
            ]
            .iter()
            .all(|&index| {
                scene
                    .attribute_types
                    .get(index as usize)
                    .is_some_and(Option::is_some)
            })
            && self.sky_tint.iter().all(|v| v.is_finite())
            && self.floors.iter().all(|floor| {
                !floor.name.is_empty()
                    && matches!(floor.body.shape, CollisionShape::CurrentConcaveMesh)
                    && floor.body.mass.is_finite()
                    && floor.body.mass > 0.
                    && floor.body.friction.is_finite()
                    && floor.body.elasticity.is_finite()
            })
    }

    pub(crate) fn install(
        &self,
        p: &ParameterView<'_>,
        game: &mut ActionHost<'_, impl Host>,
    ) -> Result<bool> {
        let r = game.context();
        for (attribute, groups) in [
            (
                self.hit_attribute,
                [
                    b"Sound_HitID_01".as_slice(),
                    b"Sound_HitID_02",
                    b"Sound_HitID_03",
                ],
            ),
            (
                self.roll_attribute,
                [
                    b"Sound_RollID_01".as_slice(),
                    b"Sound_RollID_02",
                    b"Sound_RollID_03",
                ],
            ),
        ] {
            for (i, group) in groups.iter().enumerate() {
                Self::tag_group(&r, group, attribute, &Value::integer(i as i32 + 1))?;
            }
        }
        // Registration order is also the contact traversal order used by the solver.
        for floor in &self.floors {
            let members = group_members(&r.scene.borrow(), &floor.name)?;
            for entity in members {
                let has_surface = {
                    let scene = r.scene.borrow();
                    scene
                        .object(entity)?
                        .current_mesh
                        .is_some_and(|mesh| scene.object(mesh).is_ok_and(|o| !o.name.is_empty()))
                };
                if has_surface {
                    game.host.mechanism_body(entity, Some(&floor.body), &r)?;
                } else {
                    let body = RigidBody {
                        collision: false,
                        shape: CollisionShape::Sphere { radius: 1. },
                        ..floor.body.clone()
                    };
                    game.host.mechanism_body(entity, Some(&body), &r)?;
                }
            }
        }
        self.initialize_sky(&mut r.scene.borrow_mut())?;
        Self::tag_group(
            &r,
            b"Shadow",
            self.shadow_attribute,
            &p.read(self.shadow_value)?,
        )?;
        let Some(level) = p.read_with(self.current_level, Value::object_id)? else {
            return Ok(false);
        };
        let reset = r.global(self.reset_points)?;
        let mut scene = r.scene.borrow_mut();
        let Some(matrix) = scene.tables[&reset].cell_value(self.start_reset, 0, r.parameters)?
        else {
            return Ok(false);
        };
        scene
            .tables
            .get_mut(&level)
            .ok_or_else(|| Error("missing current level table".into()))?
            .set_cell(0, 3, &matrix, r.parameters)
    }

    fn tag_group(
        r: &RuntimeContext<'_>,
        group: &[u8],
        attribute: u32,
        value: &Value,
    ) -> Result<()> {
        let scene = r.scene.borrow();
        let members = group_members(&scene, group)?;
        let source = scene.resources[r.resource].source.clone();
        drop(scene);
        let kind = source.attribute_types[attribute as usize]
            .as_ref()
            .expect("validated terrain attribute");
        for entity in members {
            r.set_attribute(entity, kind, Some(value))?;
        }
        Ok(())
    }

    fn initialize_sky(&self, scene: &mut SceneContext) -> Result<()> {
        if scene.headless_presentation() {
            return Ok(());
        }
        let Some(mesh) = scene
            .find_global(b"SkyLayer", 33)
            .and_then(|entity| scene.object(entity).ok()?.current_mesh)
        else {
            return Ok(());
        };
        let material = {
            let (data, mapping) = scene.mesh(mesh)?;
            data.materials
                .get(1)
                .copied()
                .flatten()
                .map(|id| mapping[id as usize])
        };
        let tint = self
            .sky_tint
            .map(|v| ((v * 255.) as u32 & 255) as f32 * (1. / 255.));
        let data = scene.mesh_mut(mesh)?;
        data.flags |= 0x80;
        data.colors.resize(data.positions.len(), tint);
        data.colors.fill(tint);
        scene
            .object_mut(mesh)?
            .properties
            .insert("vertex_specular".into(), Value::floats(COLOR, [0.; 4]));
        if let Some(material) = material {
            let props = &mut scene.object_mut(material)?.properties;
            props.insert("alpha_blend".into(), Value::truth(true));
            for key in ["source_blend", "destination_blend", "texture_blend"] {
                props.insert(key.into(), Value::integer(2));
            }
            props.insert("z_write".into(), Value::truth(false));
            props.insert("z_function".into(), Value::integer(4));
        }
        Ok(())
    }
}

/// Compute the rail's reflection coordinates relative to the level's reference frame.
pub(crate) fn reflect_rail(scene: &mut SceneContext, target: u32, camera: u32) -> Result<bool> {
    if scene.headless_presentation() {
        return Ok(true);
    }
    use ballance_host::scene;
    let camera = scene::point(
        scene::inverse(scene.matrix(target)?)?,
        scene.matrix(camera)?[3][..3].try_into().unwrap(),
    );
    let Some(mesh) = scene.object(target)?.current_mesh else {
        return Ok(false);
    };
    let mesh = scene.mesh_mut(mesh)?;
    mesh.uvs.resize(mesh.positions.len(), [0.0; 2]);
    for ((vertex, normal), uv) in mesh.positions.iter().zip(&mesh.normals).zip(&mut mesh.uvs) {
        let mut e = std::array::from_fn::<_, 3, _>(|i| camera[i] - vertex[i]);
        let length = e.iter().map(|v| v * v).sum::<f32>().sqrt();
        if length > 0.0 {
            e.iter_mut().for_each(|v| *v /= length);
        }
        let dot = normal.iter().zip(e).map(|(a, b)| a * b).sum::<f32>();
        let mut reflection = std::array::from_fn::<_, 3, _>(|i| 2.0 * dot * normal[i] - e[i]);
        let length = reflection.iter().map(|v| v * v).sum::<f32>().sqrt();
        if length > 0.0 {
            reflection.iter_mut().for_each(|v| *v /= length);
        }
        *uv = [(reflection[0] + 1.0) * 0.5, (reflection[2] + 1.0) * 0.5];
    }
    Ok(true)
}
