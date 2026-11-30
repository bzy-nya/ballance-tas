//! Lazy parameter operations and the shared operation function table.
use crate::assets::parameter::*;
use crate::scene::value::convert;
use crate::{Error, Result};
use std::fmt::Debug;

/// Operation selected when a level is compiled. Parameter values keep their runtime types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Operator {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Min,
    Convert,
    Length,
    Y,
    Class,
    FindObject,
    Rows,
    ScriptCount,
    Script,
    Name,
    MemberCount,
    Member,
    Mesh,
    Materials,
    Diffuse,
    Emissive,
    Material,
    Position,
    Matrix,
    Bounds,
    Unsupported,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Expression {
    pub operator: Operator,
    pub inputs: [Option<u32>; 2],
    pub output: u32,
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Calculation {
    pub operator: Operator,
    /// Numeric result type for the scalar fast path.
    pub scalar: Option<Guid>,
}

/// Object/table queries are supplied by the live context, not cached at load.
/// `None` means the native function returned without writing its output.
pub trait Environment: Debug {
    fn evaluate_operator(
        &self,
        operator: Operator,
        a: &Value,
        b: &Value,
        target: Guid,
    ) -> Result<Option<Value>>;
}

#[derive(Clone, Copy)]
pub enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Min,
}

impl Arithmetic {
    pub fn for_operator(operator: Operator) -> Option<Self> {
        Some(match operator {
            Operator::Add => Self::Add,
            Operator::Subtract => Self::Subtract,
            Operator::Multiply => Self::Multiply,
            Operator::Divide => Self::Divide,
            Operator::Remainder => Self::Remainder,
            Operator::Min => Self::Min,
            _ => return None,
        })
    }

    fn integer(self, a: i32, b: i32) -> Result<i32> {
        Ok(match self {
            Self::Add => a.wrapping_add(b),
            Self::Subtract => a.wrapping_sub(b),
            Self::Multiply => a.wrapping_mul(b),
            Self::Divide => a
                .checked_div(b)
                .ok_or_else(|| Error("integer division fault".into()))?,
            Self::Remainder => a
                .checked_rem(b)
                .ok_or_else(|| Error("integer modulo fault".into()))?,
            Self::Min => a.min(b),
        })
    }

    fn real(self, a: f32, b: f32) -> f32 {
        match self {
            Self::Add => a + b,
            Self::Subtract => a - b,
            Self::Multiply => a * b,
            Self::Divide => a / b,
            Self::Remainder => a % b,
            Self::Min => a.min(b),
        }
    }

    pub fn evaluate_words(
        self,
        (a_type, a): (Guid, Result<u32>),
        (b_type, b): (Guid, Result<u32>),
        target: Guid,
    ) -> Result<Value> {
        let (a, b) = (a?, b?);
        if target == INT && a_type == INT && b_type == INT {
            return self.integer(a as i32, b as i32).map(Value::integer);
        }
        let scalar = |guid, word| {
            if crate::scene::value::float_type(guid) {
                f32::from_bits(word)
            } else if guid == BOOL {
                f32::from(word != 0)
            } else {
                word as i32 as f32
            }
        };
        let result = self.real(scalar(a_type, a), scalar(b_type, b));
        Ok(if target == INT {
            Value::integer(result as i32)
        } else {
            Value::real(target, result)
        })
    }
}

pub fn evaluate_operator(
    operator: Operator,
    a: &Value,
    b: &Value,
    target: Guid,
    environment: Option<&dyn Environment>,
) -> Result<Option<Value>> {
    let result = match operator {
        Operator::Convert => {
            if target == VECTOR2 {
                Value::floats(target, [a.as_scalar()?, b.as_scalar()?])
            } else if a.guid == STRING && crate::scene::value::class_for_type(target).is_some() {
                return environment
                    .ok_or_else(|| Error("object conversion needs a live context".into()))?
                    .evaluate_operator(Operator::FindObject, a, b, target);
            } else {
                convert(a, target)?
            }
        }
        Operator::Add if target == STRING => {
            let mut bytes = a.string()?.to_vec();
            bytes.extend_from_slice(b.string()?);
            Value::text(bytes)
        }
        Operator::Min if target == VECTOR => {
            let v = a.float_values()?;
            if v.len() != 6 {
                return Err(Error("Min Box needs six float components".into()));
            }
            Value::floats(target, v[3..].iter().copied())
        }
        Operator::Length if a.guid == STRING => Value::integer(a.string()?.len() as i32),
        Operator::Y if a.guid == VECTOR => Value::real(target, a.vector()?[1]),
        _ => {
            if let Some(op) = Arithmetic::for_operator(operator) {
                return op
                    .evaluate_words((a.guid, a.as_word()), (b.guid, b.as_word()), target)
                    .map(Some);
            }
            return environment
                .ok_or_else(|| Error(format!("operation {operator:?} needs a live context")))?
                .evaluate_operator(operator, a, b, target);
        }
    };
    Ok(Some(result))
}

/// The live context used by both lazy parameter operations and forced `Op`
/// building blocks. Object/table queries never use a saved snapshot.
#[derive(Debug, Clone)]
pub struct ContextEnvironment {
    pub scene: crate::scene::SharedScene,
}
impl crate::scene::operation::Environment for ContextEnvironment {
    fn evaluate_operator(
        &self,
        operator: crate::scene::operation::Operator,
        a: &Value,
        b: &Value,
        target: Guid,
    ) -> Result<Option<Value>> {
        let scene = self.scene.borrow();
        let object = || {
            a.object_id()
                .map(|id| id.filter(|id| scene.object(*id).is_ok()))
        };
        use crate::scene::operation::Operator;
        let result = match operator {
            Operator::Class => {
                let Some(id) = object()? else { return Ok(None) };
                Value::word(target, scene.object(id)?.class)
            }
            Operator::FindObject => {
                let class = crate::scene::value::class_for_type(target)
                    .ok_or_else(|| Error("name lookup result is not an object type".into()))?;
                Value::object(target, scene.find_global(a.string()?, class))
            }
            Operator::Rows => Value::integer(
                object()?
                    .and_then(|id| scene.tables.get(&id))
                    .map_or(0, |table| table.rows.len() as i32),
            ),
            Operator::ScriptCount => Value::integer(
                object()?.map_or(0, |id| scene.object(id).unwrap().scripts.len() as i32),
            ),
            Operator::Script => {
                let id = if let Some(id) = object()? {
                    let scripts = &scene.object(id)?.scripts;
                    if b.guid == STRING {
                        let name = b.string()?;
                        scripts
                            .iter()
                            .find(|&&id| {
                                scene.object(id).is_ok_and(|o| {
                                    name.is_empty() || o.name.windows(name.len()).any(|s| s == name)
                                })
                            })
                            .copied()
                    } else {
                        usize::try_from(b.as_int()?)
                            .ok()
                            .and_then(|i| scripts.get(i))
                            .copied()
                    }
                } else {
                    None
                };
                Value::object(target, id)
            }
            Operator::Name => {
                let Some(id) = object()? else { return Ok(None) };
                Value::text(&scene.object(id)?.name)
            }
            Operator::MemberCount if a.guid == OBJECT_ARRAY => {
                Value::integer(a.object_array()?.len() as i32)
            }
            Operator::MemberCount => Value::integer(
                object()?.map_or(0, |id| scene.object(id).unwrap().group.len() as i32),
            ),
            Operator::Member if a.guid == OBJECT_ARRAY => Value::object(
                target,
                usize::try_from(b.as_int()?)
                    .ok()
                    .and_then(|i| a.object_array().ok()?.get(i).copied().flatten()),
            ),
            Operator::Member => {
                let id = object()?.and_then(|id| {
                    usize::try_from(b.as_int().ok()?)
                        .ok()
                        .and_then(|i| scene.object(id).ok()?.group.get(i).copied())
                });
                Value::object(target, id)
            }
            Operator::Mesh => Value::object(
                target,
                object()?.and_then(|id| scene.object(id).unwrap().current_mesh),
            ),
            Operator::Materials => {
                let Some(id) = object()? else { return Ok(None) };
                let (mesh, mapping) = scene.mesh(id)?;
                Value::objects(
                    target,
                    mesh.materials
                        .iter()
                        // Render group zero is the reserved unassigned group;
                        // CKMesh::GetMaterial(i) addresses group i + 1.
                        .skip(1)
                        .map(|id| id.map(|id| mapping[id as usize])),
                )
            }
            Operator::Diffuse | Operator::Emissive => {
                let Some(id) = object()? else { return Ok(None) };
                let object = scene.object(id)?;
                let key = if operator == Operator::Diffuse {
                    "diffuse"
                } else {
                    "emissive"
                };
                if let Some(value) = object.properties.get(key) {
                    crate::scene::value::convert(value, target)?
                } else {
                    let resource = &scene.resources[&object.resource];
                    let material = resource
                        .source
                        .material(object.local)
                        .ok_or_else(|| Error("color operation target is not a material".into()))?;
                    Value::floats(
                        target,
                        if key == "diffuse" {
                            material.diffuse
                        } else {
                            material.emissive
                        },
                    )
                }
            }
            Operator::Material => {
                let material = if let Some(id) = object()? {
                    if let Some(entity) = scene.entities_2d.get(&id) {
                        return Ok(Some(Value::object(target, entity.material)));
                    }
                    let (mesh, map) = scene.mesh(id)?;
                    usize::try_from(b.as_int()?)
                        .ok()
                        .and_then(|i| i.checked_add(1))
                        .and_then(|i| mesh.materials.get(i).copied().flatten())
                        .map(|id| map[id as usize])
                } else {
                    None
                };
                Value::object(target, material)
            }
            Operator::Position => {
                let Some(id) = object()? else { return Ok(None) };
                if let Some(entity) = scene.entities_2d.get(&id) {
                    let hom = b.guid == BOOL && b.boolean()?;
                    let o = scene.object(id)?;
                    if hom {
                        let homogeneous = o
                            .properties
                            .get("homogeneous_coordinates")
                            .map(|v| v.boolean())
                            .transpose()?
                            .unwrap_or(entity.flags & 0x200 != 0);
                        if !homogeneous {
                            return Ok(None);
                        }
                        if let Some(position) = o.properties.get("position_2d") {
                            crate::scene::value::convert(position, target)?
                        } else {
                            Value::floats(target, entity.rect[..2].iter().copied())
                        }
                    } else {
                        Value::floats(target, scene.rect_2d(id)?[..2].iter().copied())
                    }
                } else {
                    Value::floats(target, scene.matrix(id)?[3][..3].iter().copied())
                }
            }
            Operator::Y => {
                let Some(id) = object()? else { return Ok(None) };
                Value::real(target, scene.matrix(id)?[3][1])
            }
            Operator::Matrix => {
                let Some(id) = object()? else { return Ok(None) };
                Value::floats(target, scene.matrix(id)?.into_iter().flatten())
            }
            Operator::Bounds => {
                let Some(id) = object()? else { return Ok(None) };
                Value::floats(target, scene.bounding_box(id, false)?)
            }
            _ => {
                return Err(Error(format!(
                    "unregistered context operation {operator:?}, {:?}, {:?} -> {target:08x?}",
                    a.guid, b.guid
                )));
            }
        };
        Ok(Some(result))
    }
}
