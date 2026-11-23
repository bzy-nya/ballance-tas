//! Lazy parameter operations and the shared operation function table.
use crate::assets::parameter::*;
use crate::value::convert;
use crate::{Error, Result};
use std::fmt::Debug;

/// Object/table queries are supplied by the live context, not cached at load.
/// `None` means the native function returned without writing its output.
pub trait Environment: Debug {
    fn operation(&self, guid: Guid, a: &Value, b: &Value, target: Guid) -> Result<Option<Value>>;
}

#[derive(Clone, Copy)]
pub(crate) enum Arithmetic {
    Add,
    Subtract,
    Multiply,
    Divide,
    Remainder,
    Min,
}

#[derive(Clone, Copy)]
pub(crate) struct BoundArithmetic {
    pub guid: Guid,
    pub calculation: Arithmetic,
    pub target: Guid,
}

impl Arithmetic {
    pub(crate) fn for_guid(guid: Guid) -> Option<Self> {
        Some(match guid {
            [0x33cc6b49, 0x3589282b] => Self::Add,
            [0x67641171, 0x6499077a] => Self::Subtract,
            [0x38996b85, 0x334e35c2] => Self::Multiply,
            [0x748c3502, 0x0fea0cf1] => Self::Divide,
            [0x2a3f4ab6, 0x753a4a20] => Self::Remainder,
            [0x6ea214cb, 0x43be6b56] => Self::Min,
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

    pub(crate) fn evaluate_words(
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
            if crate::value::float_type(guid) {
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

pub fn evaluate(
    guid: Guid,
    a: &Value,
    b: &Value,
    target: Guid,
    environment: Option<&dyn Environment>,
) -> Result<Option<Value>> {
    let result = match guid {
        [0x428009b4, 0x1caa5c78] => {
            if target == VECTOR2 {
                Value::floats(target, [a.as_scalar()?, b.as_scalar()?])
            } else if a.guid == STRING && crate::value::class_for_type(target).is_some() {
                return environment
                    .ok_or_else(|| Error("object conversion needs a live context".into()))?
                    .operation([0x599203f6, 0x23b06096], a, b, target);
            } else {
                convert(a, target)?
            }
        }
        [0x33cc6b49, 0x3589282b] if target == STRING => {
            let mut bytes = a.string()?.to_vec();
            bytes.extend_from_slice(b.string()?);
            Value::text(bytes)
        }
        [0x6ea214cb, 0x43be6b56] if target == VECTOR => {
            let v = a.float_values()?;
            if v.len() != 6 {
                return Err(Error("Min Box needs six float components".into()));
            }
            Value::floats(target, v[3..].iter().copied())
        }
        [0x556a69af, 0x076e3f09] if a.guid == STRING => Value::integer(a.string()?.len() as i32),
        [0x389f72bd, 0x7aef3482] if a.guid == VECTOR => Value::real(target, a.vector()?[1]),
        _ => {
            if let Some(op) = Arithmetic::for_guid(guid) {
                return op
                    .evaluate_words((a.guid, a.as_word()), (b.guid, b.as_word()), target)
                    .map(Some);
            }
            return environment
                .ok_or_else(|| Error(format!("operation {guid:08x?} needs a live context")))?
                .operation(guid, a, b, target);
        }
    };
    Ok(Some(result))
}
